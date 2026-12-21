use crate::engine::{CreateJobRequest, Engine};
use chrono::{Local, NaiveDateTime, TimeZone, Utc};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use studio_core::models::Schedule;
use studio_core::stages::StageId;
use studio_core::util::{new_id, now_rfc3339};
use studio_core::StudioResult;

pub fn next_occurrence(schedule: &Schedule, after: NaiveDateTime) -> Result<NaiveDateTime, String> {
    if let Some(expr) = schedule.cron_expr.as_deref().filter(|s| !s.trim().is_empty()) {
        studio_core::cron::next_run(expr, after)
    } else if let Some(mins) = schedule.interval_minutes.filter(|m| *m > 0) {
        Ok(after + chrono::Duration::minutes(mins))
    } else {
        Err("Schedule needs either a cron expression or a positive interval".into())
    }
}

pub fn compute_next_run(schedule: &Schedule, after_utc: chrono::DateTime<Utc>) -> Result<String, String> {
    let local_after = after_utc.with_timezone(&Local).naive_local();
    let next_local = next_occurrence(schedule, local_after)?;
    let next_utc = Local
        .from_local_datetime(&next_local)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(after_utc + chrono::Duration::minutes(schedule.interval_minutes.unwrap_or(60).max(1)));
    Ok(next_utc.to_rfc3339())
}

pub fn schedule_to_request(schedule: &Schedule, settings: &std::collections::HashMap<String, String>) -> CreateJobRequest {
    let cfg = &schedule.config;
    let str_list = |key: &str| -> Vec<String> {
        cfg.get(key)
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    };
    let topic = if schedule.topic.trim().is_empty() {
        cfg.get("topic").and_then(|v| v.as_str()).unwrap_or("Scheduled topic").to_string()
    } else {
        schedule.topic.clone()
    };
    CreateJobRequest {
        topic,
        description: cfg.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        categories: str_list("categories"),
        source_urls: str_list("source_urls"),
        asset_urls: str_list("asset_urls"),
        approval_profile: cfg.get("approval_profile").and_then(|v| v.as_str()).map(str::to_string),
        sensitive: cfg.get("sensitive").and_then(|v| v.as_bool()),
        engine_mode: cfg
            .get("engine_mode")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| settings.get("engine.mode").cloned()),
        resolution: cfg.get("resolution").and_then(|v| v.as_str()).map(str::to_string),
        voice_persona_id: cfg.get("voice_persona_id").and_then(|v| v.as_str()).map(str::to_string),
        stage_config: cfg.get("stage_config").cloned(),
    }
}

/// Create a new schedule, validating the trigger and computing the first run time.
pub fn validate_and_prepare(schedule: &mut Schedule) -> StudioResult<()> {
    if schedule.topic.trim().is_empty() {
        return Err(studio_core::StudioError::validation("Schedule topic is required"));
    }
    let now = Utc::now();
    match compute_next_run(schedule, now) {
        Ok(next) => {
            schedule.next_run_at = Some(next);
            Ok(())
        }
        Err(e) => Err(studio_core::StudioError::validation(format!("Invalid schedule trigger: {e}"))),
    }
}

pub fn new_schedule(
    name: String,
    topic: String,
    cron_expr: Option<String>,
    interval_minutes: Option<i64>,
    config: Value,
    enabled: bool,
    catch_up: bool,
) -> StudioResult<Schedule> {
    let now = now_rfc3339();
    let mut s = Schedule {
        id: new_id("sch"),
        name: if name.trim().is_empty() { topic.chars().take(60).collect() } else { name },
        cron_expr: cron_expr.filter(|c| !c.trim().is_empty()),
        interval_minutes: interval_minutes.filter(|m| *m > 0),
        topic,
        config: if config.is_object() { config } else { json!({}) },
        enabled,
        catch_up,
        next_run_at: None,
        last_run_at: None,
        last_job_id: None,
        created_at: now.clone(),
        updated_at: now,
    };
    validate_and_prepare(&mut s)?;
    Ok(s)
}

/// Execute one schedule occurrence now (used by the scheduler loop and the "Run now" API).
pub async fn run_schedule(engine: &Arc<Engine>, schedule: &Schedule) -> StudioResult<String> {
    let settings = engine.settings();
    let req = schedule_to_request(schedule, &settings);
    let job = engine.create_job(req)?;
    let now = now_rfc3339();
    let mut updated = schedule.clone();
    updated.last_run_at = Some(now.clone());
    updated.last_job_id = Some(job.id.clone());
    updated.updated_at = now;
    match compute_next_run(&updated, Utc::now()) {
        Ok(next) => updated.next_run_at = Some(next),
        Err(e) => {
            tracing::warn!("schedule {} could not compute next run: {e}", schedule.id);
            updated.next_run_at = None;
        }
    }
    let _ = engine.db.update_schedule(&updated);
    let _ = engine.db.log_activity(
        Some(&job.id),
        Some(StageId::JobCreation.id()),
        "info",
        "schedule_triggered",
        &format!("Schedule '{}' created job {}", schedule.name, job.id),
        json!({"schedule_id": schedule.id, "job_id": job.id}),
    );
    Ok(job.id)
}

pub async fn scheduler_loop(engine: Arc<Engine>) {
    // Small initial delay so startup recovery gets priority.
    tokio::time::sleep(Duration::from_millis(800)).await;
    loop {
        if engine.is_shutting_down() {
            break;
        }
        tick(&engine).await;
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

pub async fn tick(engine: &Arc<Engine>) {
    let schedules = match engine.db.list_schedules() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("scheduler: failed to list schedules: {e}");
            return;
        }
    };
    let now = Utc::now();
    for mut schedule in schedules {
        if !schedule.enabled {
            continue;
        }
        let due = schedule
            .next_run_at
            .as_deref()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc) <= now);
        let Some(is_due) = due else {
            // Missing or invalid next_run_at: repair it.
            if let Ok(next) = compute_next_run(&schedule, now) {
                schedule.next_run_at = Some(next);
                schedule.updated_at = now_rfc3339();
                let _ = engine.db.update_schedule(&schedule);
            }
            continue;
        };
        if !is_due {
            continue;
        }
        // A due schedule either fires now (normal run or missed-run catch-up) or skips the missed
        // occurrences. Catch-up runs the missed occurrence once, never a backlog storm.
        if schedule.catch_up {
            let missed_secs = schedule
                .next_run_at
                .as_deref()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds())
                .unwrap_or(0);
            if missed_secs > 180 {
                let _ = engine.db.log_activity(
                    None,
                    None,
                    "warn",
                    "schedule_missed_run_recovered",
                    &format!("Schedule '{}' missed its run by {}s; catching up with a single run", schedule.name, missed_secs),
                    json!({"schedule_id": schedule.id, "missed_seconds": missed_secs}),
                );
            }
            if let Err(e) = run_schedule(engine, &schedule).await {
                tracing::warn!("scheduler: run failed for {}: {}", schedule.id, e.message);
                let _ = engine.db.log_activity(
                    None,
                    None,
                    "error",
                    "schedule_run_failed",
                    &format!("Schedule '{}' failed to create a job: {}", schedule.name, e.message),
                    json!({"schedule_id": schedule.id, "code": e.code}),
                );
            }
        } else {
            let mut updated = schedule.clone();
            updated.last_run_at = Some(now_rfc3339());
            updated.updated_at = now_rfc3339();
            updated.next_run_at = compute_next_run(&updated, now).ok();
            let _ = engine.db.update_schedule(&updated);
            let _ = engine.db.log_activity(
                None,
                None,
                "info",
                "schedule_missed_run_skipped",
                &format!("Schedule '{}' was due while the daemon was offline; catch-up is disabled so the missed run was skipped", schedule.name),
                json!({"schedule_id": schedule.id}),
            );
        }
    }
}
