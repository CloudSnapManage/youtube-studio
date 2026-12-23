mod migrations;

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use studio_core::models::*;
use studio_core::util::now_rfc3339;
use studio_core::{StudioError, StudioResult};

pub struct Database {
    conn: Mutex<Connection>,
}

fn json_vec(v: Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}
fn to_json<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}
fn parse_json(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

fn row_job(r: &Row<'_>) -> rusqlite::Result<Job> {
    let categories: String = r.get("categories")?;
    let sources: String = r.get("source_urls")?;
    let asset_urls: String = r.get("asset_urls")?;
    let stage_config: String = r.get("stage_config")?;
    let settings_snapshot: String = r.get("settings_snapshot")?;
    Ok(Job {
        id: r.get("id")?,
        topic: r.get("topic")?,
        description: r.get("description")?,
        categories: parse_json(&categories).pipe(json_vec),
        source_urls: parse_json(&sources).pipe(json_vec),
        asset_urls: parse_json(&asset_urls).pipe(json_vec),
        approval_profile: r.get("approval_profile")?,
        sensitive: r.get::<_, i64>("sensitive")? != 0,
        engine_mode: r.get("engine_mode")?,
        resolution: r.get("resolution")?,
        voice_persona_id: r.get("voice_persona_id")?,
        voice_persona_name: r.get("voice_persona_name")?,
        voice_instruct: r.get("voice_instruct")?,
        voice_language: r.get("voice_language")?,
        status: r.get("status")?,
        current_stage: r.get("current_stage")?,
        stage_config: parse_json(&stage_config),
        settings_snapshot: parse_json(&settings_snapshot),
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        started_at: r.get("started_at")?,
        completed_at: r.get("completed_at")?,
        archived: r.get::<_, i64>("archived")? != 0,
        error_code: r.get("error_code")?,
        error_message: r.get("error_message")?,
        progress: r.get("progress")?,
        youtube_video_id: r.get("youtube_video_id")?,
        title: r.get("title")?,
    })
}

trait Pipe: Sized {
    fn pipe<R>(self, f: impl FnOnce(Self) -> R) -> R {
        f(self)
    }
}
impl<T> Pipe for T {}

fn row_stage(r: &Row<'_>) -> rusqlite::Result<JobStage> {
    Ok(JobStage {
        job_id: r.get("job_id")?,
        stage_id: r.get("stage_id")?,
        ordinal: r.get("ordinal")?,
        state: r.get("state")?,
        attempt: r.get("attempt")?,
        progress: r.get("progress")?,
        input_hash: r.get("input_hash")?,
        output_hash: r.get("output_hash")?,
        config_hash: r.get("config_hash")?,
        current_checkpoint_id: r.get("current_checkpoint_id")?,
        approval_id: r.get("approval_id")?,
        error_code: r.get("error_code")?,
        error_message: r.get("error_message")?,
        guidance: r.get("guidance")?,
        retryable: r.get::<_, i64>("retryable")? != 0,
        feedback: r.get("feedback")?,
        force_rerun: r.get::<_, i64>("force_rerun")? != 0,
        started_at: r.get("started_at")?,
        completed_at: r.get("completed_at")?,
        updated_at: r.get("updated_at")?,
    })
}

fn row_checkpoint(r: &Row<'_>) -> rusqlite::Result<Checkpoint> {
    let input_refs: String = r.get("input_refs")?;
    let output_refs: String = r.get("output_refs")?;
    let config_snapshot: String = r.get("config_snapshot")?;
    let approval_info: Option<String> = r.get("approval_info")?;
    Ok(Checkpoint {
        id: r.get("id")?,
        job_id: r.get("job_id")?,
        stage_id: r.get("stage_id")?,
        attempt: r.get("attempt")?,
        status: r.get("status")?,
        input_refs: parse_json(&input_refs),
        output_refs: parse_json(&output_refs),
        artifact_version_id: r.get("artifact_version_id")?,
        artifact_hash: r.get("artifact_hash")?,
        input_hash: r.get("input_hash")?,
        output_hash: r.get("output_hash")?,
        config_snapshot: parse_json(&config_snapshot),
        ai_session_ref: r.get("ai_session_ref")?,
        started_at: r.get("started_at")?,
        finished_at: r.get("finished_at")?,
        duration_ms: r.get("duration_ms")?,
        error_code: r.get("error_code")?,
        error_message: r.get("error_message")?,
        retry_count: r.get("retry_count")?,
        retryable: r.get::<_, i64>("retryable")? != 0,
        approval_info: approval_info.map(|s| parse_json(&s)),
        logs: r.get("logs")?,
        created_at: r.get("created_at")?,
    })
}

fn row_artifact(r: &Row<'_>) -> rusqlite::Result<Artifact> {
    Ok(Artifact {
        id: r.get("id")?,
        job_id: r.get("job_id")?,
        kind: r.get("kind")?,
        name: r.get("name")?,
        created_at: r.get("created_at")?,
    })
}

fn row_artifact_version(r: &Row<'_>) -> rusqlite::Result<ArtifactVersion> {
    let metadata: String = r.get("metadata")?;
    Ok(ArtifactVersion {
        id: r.get("id")?,
        artifact_id: r.get("artifact_id")?,
        job_id: r.get("job_id")?,
        kind: r.get("kind")?,
        name: r.get("name")?,
        version: r.get("version")?,
        path: r.get("path")?,
        content_hash: r.get("content_hash")?,
        size: r.get("size")?,
        mime: r.get("mime")?,
        metadata: parse_json(&metadata),
        created_by: r.get("created_by")?,
        source_stage_id: r.get("source_stage_id")?,
        checkpoint_id: r.get("checkpoint_id")?,
        created_at: r.get("created_at")?,
    })
}

fn row_approval(r: &Row<'_>) -> rusqlite::Result<Approval> {
    let bound_items: String = r.get("bound_items")?;
    Ok(Approval {
        id: r.get("id")?,
        job_id: r.get("job_id")?,
        stage_id: r.get("stage_id")?,
        decision: r.get("decision")?,
        artifact_id: r.get("artifact_id")?,
        artifact_version_id: r.get("artifact_version_id")?,
        artifact_version: r.get("artifact_version")?,
        artifact_hash: r.get("artifact_hash")?,
        bound_items: parse_json(&bound_items),
        actor: r.get("actor")?,
        feedback: r.get("feedback")?,
        created_at: r.get("created_at")?,
        invalidated_at: r.get("invalidated_at")?,
        invalidation_reason: r.get("invalidation_reason")?,
    })
}

fn row_activity(r: &Row<'_>) -> rusqlite::Result<Activity> {
    let data: String = r.get("data")?;
    Ok(Activity {
        id: r.get("id")?,
        job_id: r.get("job_id")?,
        stage_id: r.get("stage_id")?,
        level: r.get("level")?,
        event: r.get("event")?,
        message: r.get("message")?,
        data: parse_json(&data),
        created_at: r.get("created_at")?,
    })
}

fn row_persona(r: &Row<'_>) -> rusqlite::Result<VoicePersona> {
    let tags: String = r.get("tags")?;
    Ok(VoicePersona {
        id: r.get("id")?,
        name: r.get("name")?,
        description: r.get("description")?,
        language: r.get("language")?,
        instruct: r.get("instruct")?,
        tags: parse_json(&tags).pipe(json_vec),
        is_default: r.get::<_, i64>("is_default")? != 0,
        sample_path: r.get("sample_path")?,
        sample_text: r.get("sample_text")?,
        sample_updated_at: r.get("sample_updated_at")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        provider: r.get("provider").unwrap_or_else(|_| "qwen_tts".into()),
        model: r.get("model").unwrap_or_else(|_| "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign".into()),
        model_revision: r.get("model_revision").unwrap_or_default(),
        speaker_identity: r.get("speaker_identity").unwrap_or_default(),
        dialect_accent: r.get("dialect_accent").unwrap_or_default(),
        speed: r.get("speed").unwrap_or(1.0),
        seed: r.get("seed").ok(),
        reference_audio: r.get("reference_audio").ok(),
        clone_config: r.get::<_, String>("clone_config").map(|s| parse_json(&s)).unwrap_or_else(|_| serde_json::json!({})),
        supported_params: r.get::<_, String>("supported_params").map(|s| parse_json(&s)).unwrap_or_else(|_| serde_json::json!(["text", "language", "instruct"])),
        approved_at: r.get("approved_at").ok(),
        approved_by: r.get("approved_by").ok(),
        reproducibility: r.get("reproducibility").unwrap_or_else(|_| "deterministic_greedy".into()),
    })
}

fn row_asset(r: &Row<'_>) -> rusqlite::Result<Asset> {
    let provenance: String = r.get("provenance")?;
    let tags: String = r.get("tags")?;
    Ok(Asset {
        id: r.get("id")?,
        filename: r.get("filename")?,
        path: r.get("path")?,
        mime: r.get("mime")?,
        size: r.get("size")?,
        checksum: r.get("checksum")?,
        source_url: r.get("source_url")?,
        provenance: parse_json(&provenance),
        license: r.get("license")?,
        license_status: r.get("license_status")?,
        tags: parse_json(&tags).pipe(json_vec),
        status: r.get("status")?,
        created_at: r.get("created_at")?,
    })
}

fn row_download(r: &Row<'_>) -> rusqlite::Result<DownloadRecord> {
    Ok(DownloadRecord {
        id: r.get("id")?,
        url: r.get("url")?,
        asset_id: r.get("asset_id")?,
        status: r.get("status")?,
        progress: r.get("progress")?,
        bytes_downloaded: r.get("bytes_downloaded")?,
        total_bytes: r.get("total_bytes")?,
        file_path: r.get("file_path")?,
        error: r.get("error")?,
        confirm_large: r.get::<_, i64>("confirm_large")? != 0,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        source: r.get("source").unwrap_or_else(|_| "user".into()),
        metadata: r.get::<_, String>("metadata").map(|s| parse_json(&s)).unwrap_or_else(|_| serde_json::json!({})),
        license: r.get("license").ok(),
        license_status: r.get("license_status").ok(),
    })
}

fn row_schedule(r: &Row<'_>) -> rusqlite::Result<Schedule> {
    let config: String = r.get("config")?;
    Ok(Schedule {
        id: r.get("id")?,
        name: r.get("name")?,
        cron_expr: r.get("cron_expr")?,
        interval_minutes: r.get("interval_minutes")?,
        topic: r.get("topic")?,
        config: parse_json(&config),
        enabled: r.get::<_, i64>("enabled")? != 0,
        catch_up: r.get::<_, i64>("catch_up")? != 0,
        next_run_at: r.get("next_run_at")?,
        last_run_at: r.get("last_run_at")?,
        last_job_id: r.get("last_job_id")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

fn row_hermes_command(r: &Row<'_>) -> rusqlite::Result<HermesCommandRecord> {
    let versions: String = r.get("artifact_versions")?;
    Ok(HermesCommandRecord {
        id: r.get("id")?,
        message_id: r.get("message_id")?,
        sender: r.get("sender")?,
        raw_command: r.get("raw_command")?,
        command: r.get("command")?,
        job_id: r.get("job_id")?,
        stage_id: r.get("stage_id")?,
        actor: r.get("actor")?,
        outcome: r.get("outcome")?,
        reply: r.get("reply")?,
        artifact_versions: parse_json(&versions),
        created_at: r.get("created_at")?,
    })
}

impl Database {
    pub fn open(path: &Path) -> StudioResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.configure(true)?;
        db.migrate()?;
        Ok(db)
    }

    pub fn open_memory() -> StudioResult<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: Mutex::new(conn),
        };
        db.configure(false)?;
        db.migrate()?;
        Ok(db)
    }

    fn configure(&self, wal: bool) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;
        if wal {
            let _ = conn.pragma_update(None, "journal_mode", "WAL");
        }
        Ok(())
    }

    fn migrate(&self) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL);",
        )?;
        for (name, sql) in migrations::MIGRATIONS {
            let exists: Option<String> = conn
                .query_row(
                    "SELECT name FROM schema_migrations WHERE name = ?1",
                    params![name],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                conn.execute_batch("BEGIN IMMEDIATE;")?;
                let res = conn.execute_batch(sql);
                if let Err(e) = res {
                    let _ = conn.execute_batch("ROLLBACK;");
                    return Err(e.into());
                }
                conn.execute(
                    "INSERT INTO schema_migrations(name, applied_at) VALUES (?1, ?2)",
                    params![name, now_rfc3339()],
                )?;
                conn.execute_batch("COMMIT;")?;
            }
        }
        let now = now_rfc3339();
        for (key, value) in migrations::DEFAULT_SETTINGS {
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3)",
                params![key, value, now],
            )?;
        }
        // Seed a default persona only when the table is empty.
        let persona_count: i64 = conn.query_row("SELECT COUNT(*) FROM voice_personas", [], |r| r.get(0))?;
        if persona_count == 0 {
            conn.execute(
                "INSERT INTO voice_personas(id, name, description, language, instruct, tags, is_default, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7)",
                params![
                    "persona_calm_curator",
                    "Calm Curator",
                    "A measured, curious documentary narrator. Good default for explainers.",
                    "English",
                    "A warm, measured adult narrator with a clear, curious tone. Speak at a relaxed documentary pace, articulate and thoughtful, with natural emphasis on key ideas.",
                    "[\"documentary\",\"default\"]",
                    now
                ],
            )?;
        }
        Ok(())
    }

    // ---------------- settings ----------------
    pub fn get_setting(&self, key: &str) -> StudioResult<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings(key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now_rfc3339()],
        )?;
        Ok(())
    }

    pub fn all_settings(&self) -> StudioResult<HashMap<String, String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut map = HashMap::new();
        for row in rows {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(map)
    }

    // ---------------- jobs ----------------
    pub fn create_job(&self, job: &Job, stages: &[JobStage]) -> StudioResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO jobs(id, topic, description, categories, source_urls, asset_urls, approval_profile, sensitive,
                engine_mode, resolution, voice_persona_id, voice_persona_name, voice_instruct, voice_language, status,
                current_stage, stage_config, settings_snapshot, created_at, updated_at, started_at, completed_at, archived,
                error_code, error_message, progress, youtube_video_id, title)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28)",
            params![
                job.id, job.topic, job.description, to_json(&job.categories), to_json(&job.source_urls),
                to_json(&job.asset_urls), job.approval_profile, job.sensitive as i64, job.engine_mode, job.resolution,
                job.voice_persona_id, job.voice_persona_name, job.voice_instruct, job.voice_language, job.status,
                job.current_stage, to_json(&job.stage_config), to_json(&job.settings_snapshot), job.created_at, job.updated_at,
                job.started_at, job.completed_at, job.archived as i64, job.error_code, job.error_message, job.progress,
                job.youtube_video_id, job.title
            ],
        )?;
        for s in stages {
            tx.execute(
                "INSERT INTO job_stages(job_id, stage_id, ordinal, state, attempt, progress, input_hash, output_hash,
                    config_hash, current_checkpoint_id, approval_id, error_code, error_message, guidance, retryable,
                    feedback, force_rerun, started_at, completed_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
                params![
                    s.job_id, s.stage_id, s.ordinal, s.state, s.attempt, s.progress, s.input_hash, s.output_hash,
                    s.config_hash, s.current_checkpoint_id, s.approval_id, s.error_code, s.error_message, s.guidance,
                    s.retryable as i64, s.feedback, s.force_rerun as i64, s.started_at, s.completed_at, s.updated_at
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn update_job(&self, job: &Job) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE jobs SET topic=?2, description=?3, categories=?4, source_urls=?5, asset_urls=?6,
                approval_profile=?7, sensitive=?8, engine_mode=?9, resolution=?10, voice_persona_id=?11,
                voice_persona_name=?12, voice_instruct=?13, voice_language=?14, status=?15, current_stage=?16,
                stage_config=?17, settings_snapshot=?18, updated_at=?19, started_at=?20, completed_at=?21,
                archived=?22, error_code=?23, error_message=?24, progress=?25, youtube_video_id=?26, title=?27
             WHERE id=?1",
            params![
                job.id, job.topic, job.description, to_json(&job.categories), to_json(&job.source_urls),
                to_json(&job.asset_urls), job.approval_profile, job.sensitive as i64, job.engine_mode, job.resolution,
                job.voice_persona_id, job.voice_persona_name, job.voice_instruct, job.voice_language, job.status,
                job.current_stage, to_json(&job.stage_config), to_json(&job.settings_snapshot), job.updated_at,
                job.started_at, job.completed_at, job.archived as i64, job.error_code, job.error_message, job.progress,
                job.youtube_video_id, job.title
            ],
        )?;
        Ok(())
    }

    pub fn get_job(&self, id: &str) -> StudioResult<Option<Job>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM jobs WHERE id = ?1", params![id], row_job)
            .optional()?)
    }

    pub fn require_job(&self, id: &str) -> StudioResult<Job> {
        self.get_job(id)?.ok_or_else(|| StudioError::not_found(format!("job {id}")))
    }

    pub fn list_jobs(&self, include_archived: bool) -> StudioResult<Vec<Job>> {
        let conn = self.conn.lock().unwrap();
        let sql = if include_archived {
            "SELECT * FROM jobs ORDER BY created_at DESC"
        } else {
            "SELECT * FROM jobs WHERE archived = 0 ORDER BY created_at DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], row_job)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn jobs_in_states(&self, states: &[&str]) -> StudioResult<Vec<Job>> {
        let jobs = self.list_jobs(true)?;
        Ok(jobs
            .into_iter()
            .filter(|j| states.contains(&j.status.as_str()))
            .collect())
    }

    // ---------------- stages ----------------
    pub fn list_stages(&self, job_id: &str) -> StudioResult<Vec<JobStage>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM job_stages WHERE job_id = ?1 ORDER BY ordinal ASC")?;
        let rows = stmt.query_map(params![job_id], row_stage)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_stage(&self, job_id: &str, stage_id: &str) -> StudioResult<Option<JobStage>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT * FROM job_stages WHERE job_id = ?1 AND stage_id = ?2",
                params![job_id, stage_id],
                row_stage,
            )
            .optional()?)
    }

    pub fn update_stage(&self, stage: &JobStage) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE job_stages SET state=?3, attempt=?4, progress=?5, input_hash=?6, output_hash=?7, config_hash=?8,
                current_checkpoint_id=?9, approval_id=?10, error_code=?11, error_message=?12, guidance=?13,
                retryable=?14, feedback=?15, force_rerun=?16, started_at=?17, completed_at=?18, updated_at=?19
             WHERE job_id=?1 AND stage_id=?2",
            params![
                stage.job_id, stage.stage_id, stage.state, stage.attempt, stage.progress, stage.input_hash,
                stage.output_hash, stage.config_hash, stage.current_checkpoint_id, stage.approval_id, stage.error_code,
                stage.error_message, stage.guidance, stage.retryable as i64, stage.feedback, stage.force_rerun as i64, stage.started_at,
                stage.completed_at, stage.updated_at
            ],
        )?;
        Ok(())
    }

    // ---------------- checkpoints ----------------
    pub fn create_checkpoint(&self, c: &Checkpoint) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO checkpoints(id, job_id, stage_id, attempt, status, input_refs, output_refs, artifact_version_id,
                artifact_hash, input_hash, output_hash, config_snapshot, ai_session_ref, started_at, finished_at,
                duration_ms, error_code, error_message, retry_count, retryable, approval_info, logs, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)",
            params![
                c.id, c.job_id, c.stage_id, c.attempt, c.status, to_json(&c.input_refs), to_json(&c.output_refs),
                c.artifact_version_id, c.artifact_hash, c.input_hash, c.output_hash, to_json(&c.config_snapshot),
                c.ai_session_ref, c.started_at, c.finished_at, c.duration_ms, c.error_code, c.error_message,
                c.retry_count, c.retryable as i64, c.approval_info.as_ref().map(to_json), c.logs, c.created_at
            ],
        )?;
        Ok(())
    }

    pub fn update_checkpoint(&self, c: &Checkpoint) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE checkpoints SET status=?2, input_refs=?3, output_refs=?4, artifact_version_id=?5, artifact_hash=?6,
                input_hash=?7, output_hash=?8, config_snapshot=?9, ai_session_ref=?10, started_at=?11, finished_at=?12,
                duration_ms=?13, error_code=?14, error_message=?15, retry_count=?16, retryable=?17, approval_info=?18, logs=?19
             WHERE id=?1",
            params![
                c.id, c.status, to_json(&c.input_refs), to_json(&c.output_refs), c.artifact_version_id, c.artifact_hash,
                c.input_hash, c.output_hash, to_json(&c.config_snapshot), c.ai_session_ref, c.started_at, c.finished_at,
                c.duration_ms, c.error_code, c.error_message, c.retry_count, c.retryable as i64,
                c.approval_info.as_ref().map(to_json), c.logs
            ],
        )?;
        Ok(())
    }

    pub fn get_checkpoint(&self, id: &str) -> StudioResult<Option<Checkpoint>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM checkpoints WHERE id = ?1", params![id], row_checkpoint)
            .optional()?)
    }

    pub fn list_checkpoints(&self, job_id: &str) -> StudioResult<Vec<Checkpoint>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM checkpoints WHERE job_id = ?1 ORDER BY created_at ASC")?;
        let rows = stmt.query_map(params![job_id], row_checkpoint)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // ---------------- artifacts ----------------
    pub fn get_or_create_artifact(&self, job_id: &str, kind: &str, name: &str) -> StudioResult<Artifact> {
        let conn = self.conn.lock().unwrap();
        if let Some(a) = conn
            .query_row(
                "SELECT * FROM artifacts WHERE job_id=?1 AND kind=?2 AND name=?3",
                params![job_id, kind, name],
                row_artifact,
            )
            .optional()?
        {
            return Ok(a);
        }
        let artifact = Artifact {
            id: studio_core::util::new_id("art"),
            job_id: job_id.to_string(),
            kind: kind.to_string(),
            name: name.to_string(),
            created_at: now_rfc3339(),
        };
        conn.execute(
            "INSERT INTO artifacts(id, job_id, kind, name, created_at) VALUES (?1,?2,?3,?4,?5)",
            params![artifact.id, artifact.job_id, artifact.kind, artifact.name, artifact.created_at],
        )?;
        Ok(artifact)
    }

    pub fn next_version_number(&self, artifact_id: &str) -> StudioResult<i64> {
        let conn = self.conn.lock().unwrap();
        let max: Option<i64> = conn.query_row(
            "SELECT MAX(version) FROM artifact_versions WHERE artifact_id = ?1",
            params![artifact_id],
            |r| r.get(0),
        )?;
        Ok(max.unwrap_or(0) + 1)
    }

    pub fn insert_artifact_version(&self, v: &ArtifactVersion) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO artifact_versions(id, artifact_id, version, path, content_hash, size, mime, metadata,
                created_by, source_stage_id, checkpoint_id, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                v.id, v.artifact_id, v.version, v.path, v.content_hash, v.size, v.mime, to_json(&v.metadata),
                v.created_by, v.source_stage_id, v.checkpoint_id, v.created_at
            ],
        )?;
        Ok(())
    }

    fn row_artifact_version_query(&self, sql: &str, params: &[&dyn rusqlite::ToSql]) -> StudioResult<Option<ArtifactVersion>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(sql, params, row_artifact_version).optional()?)
    }

    pub fn get_artifact_version(&self, id: &str) -> StudioResult<Option<ArtifactVersion>> {
        self.row_artifact_version_query(
            "SELECT av.*, a.job_id, a.kind, a.name FROM artifact_versions av JOIN artifacts a ON a.id = av.artifact_id WHERE av.id = ?1",
            &[&id],
        )
    }

    pub fn latest_artifact_version(&self, artifact_id: &str) -> StudioResult<Option<ArtifactVersion>> {
        self.row_artifact_version_query(
            "SELECT av.*, a.job_id, a.kind, a.name FROM artifact_versions av JOIN artifacts a ON a.id = av.artifact_id
             WHERE av.artifact_id = ?1 ORDER BY av.version DESC LIMIT 1",
            &[&artifact_id],
        )
    }

    pub fn latest_artifact_by_name(&self, job_id: &str, kind: &str, name: &str) -> StudioResult<Option<ArtifactVersion>> {
        self.row_artifact_version_query(
            "SELECT av.*, a.job_id, a.kind, a.name FROM artifact_versions av JOIN artifacts a ON a.id = av.artifact_id
             WHERE a.job_id = ?1 AND a.kind = ?2 AND a.name = ?3 ORDER BY av.version DESC LIMIT 1",
            &[&job_id, &kind, &name],
        )
    }

    pub fn list_artifact_versions(&self, artifact_id: &str) -> StudioResult<Vec<ArtifactVersion>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT av.*, a.job_id, a.kind, a.name FROM artifact_versions av JOIN artifacts a ON a.id = av.artifact_id
             WHERE av.artifact_id = ?1 ORDER BY av.version DESC",
        )?;
        let rows = stmt.query_map(params![artifact_id], row_artifact_version)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_artifact_versions_for_job(&self, job_id: &str) -> StudioResult<Vec<ArtifactVersion>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT av.*, a.job_id, a.kind, a.name FROM artifact_versions av JOIN artifacts a ON a.id = av.artifact_id
             WHERE a.job_id = ?1 ORDER BY a.kind, a.name, av.version DESC",
        )?;
        let rows = stmt.query_map(params![job_id], row_artifact_version)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // ---------------- approvals ----------------
    pub fn insert_approval(&self, a: &Approval) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO approvals(id, job_id, stage_id, decision, artifact_id, artifact_version_id, artifact_version,
                artifact_hash, bound_items, actor, feedback, created_at, invalidated_at, invalidation_reason)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                a.id, a.job_id, a.stage_id, a.decision, a.artifact_id, a.artifact_version_id, a.artifact_version,
                a.artifact_hash, to_json(&a.bound_items), a.actor, a.feedback, a.created_at, a.invalidated_at,
                a.invalidation_reason
            ],
        )?;
        Ok(())
    }

    pub fn get_approval(&self, id: &str) -> StudioResult<Option<Approval>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM approvals WHERE id = ?1", params![id], row_approval)
            .optional()?)
    }

    pub fn list_approvals(&self, job_id: &str) -> StudioResult<Vec<Approval>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM approvals WHERE job_id = ?1 ORDER BY created_at ASC")?;
        let rows = stmt.query_map(params![job_id], row_approval)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn invalidate_approval(&self, id: &str, reason: &str) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE approvals SET invalidated_at=?2, invalidation_reason=?3 WHERE id=?1 AND invalidated_at IS NULL",
            params![id, now_rfc3339(), reason],
        )?;
        Ok(())
    }

    // ---------------- activity ----------------
    pub fn log_activity(
        &self,
        job_id: Option<&str>,
        stage_id: Option<&str>,
        level: &str,
        event: &str,
        message: &str,
        data: Value,
    ) -> StudioResult<i64> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO activity_logs(job_id, stage_id, level, event, message, data, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![job_id, stage_id, level, event, message, to_json(&data), now_rfc3339()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_activity(&self, limit: i64, job_id: Option<&str>) -> StudioResult<Vec<Activity>> {
        let conn = self.conn.lock().unwrap();
        let mut out = Vec::new();
        if let Some(job) = job_id {
            let mut stmt = conn.prepare("SELECT * FROM activity_logs WHERE job_id = ?1 ORDER BY id DESC LIMIT ?2")?;
            let rows = stmt.query_map(params![job, limit], row_activity)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare("SELECT * FROM activity_logs ORDER BY id DESC LIMIT ?1")?;
            let rows = stmt.query_map(params![limit], row_activity)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    // ---------------- personas ----------------
    pub fn list_personas(&self) -> StudioResult<Vec<VoicePersona>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM voice_personas ORDER BY is_default DESC, name COLLATE NOCASE ASC")?;
        let rows = stmt.query_map([], row_persona)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_persona(&self, id: &str) -> StudioResult<Option<VoicePersona>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM voice_personas WHERE id = ?1", params![id], row_persona)
            .optional()?)
    }

    pub fn insert_persona(&self, p: &VoicePersona) -> StudioResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if p.is_default {
            tx.execute("UPDATE voice_personas SET is_default = 0", [])?;
        }
        tx.execute(
            "INSERT INTO voice_personas(id, name, description, language, instruct, tags, is_default, sample_path,
                sample_text, sample_updated_at, created_at, updated_at, provider, model, model_revision,
                speaker_identity, dialect_accent, speed, seed, reference_audio, clone_config, supported_params,
                approved_at, approved_by, reproducibility)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25)",
            params![
                p.id, p.name, p.description, p.language, p.instruct, to_json(&p.tags), p.is_default as i64,
                p.sample_path, p.sample_text, p.sample_updated_at, p.created_at, p.updated_at,
                p.provider, p.model, p.model_revision, p.speaker_identity, p.dialect_accent, p.speed, p.seed,
                p.reference_audio, to_json(&p.clone_config), to_json(&p.supported_params),
                p.approved_at, p.approved_by, p.reproducibility
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_persona(&self, p: &VoicePersona) -> StudioResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if p.is_default {
            tx.execute("UPDATE voice_personas SET is_default = 0 WHERE id <> ?1", params![p.id])?;
        }
        tx.execute(
            "UPDATE voice_personas SET name=?2, description=?3, language=?4, instruct=?5, tags=?6, is_default=?7,
                sample_path=?8, sample_text=?9, sample_updated_at=?10, updated_at=?11, provider=?12, model=?13,
                model_revision=?14, speaker_identity=?15, dialect_accent=?16, speed=?17, seed=?18,
                reference_audio=?19, clone_config=?20, supported_params=?21, approved_at=?22, approved_by=?23,
                reproducibility=?24 WHERE id=?1",
            params![
                p.id, p.name, p.description, p.language, p.instruct, to_json(&p.tags), p.is_default as i64,
                p.sample_path, p.sample_text, p.sample_updated_at, p.updated_at, p.provider, p.model,
                p.model_revision, p.speaker_identity, p.dialect_accent, p.speed, p.seed, p.reference_audio,
                to_json(&p.clone_config), to_json(&p.supported_params), p.approved_at, p.approved_by, p.reproducibility
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_persona(&self, id: &str) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM voice_personas WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---------------- assets & downloads ----------------
    pub fn find_asset_by_checksum(&self, checksum: &str) -> StudioResult<Option<Asset>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM assets WHERE checksum = ?1", params![checksum], row_asset)
            .optional()?)
    }

    pub fn get_asset(&self, id: &str) -> StudioResult<Option<Asset>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM assets WHERE id = ?1", params![id], row_asset)
            .optional()?)
    }

    pub fn insert_asset(&self, a: &Asset) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO assets(id, filename, path, mime, size, checksum, source_url, provenance, license, license_status,
                tags, status, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                a.id, a.filename, a.path, a.mime, a.size, a.checksum, a.source_url, to_json(&a.provenance), a.license,
                a.license_status, to_json(&a.tags), a.status, a.created_at
            ],
        )?;
        Ok(())
    }

    pub fn update_asset(&self, a: &Asset) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE assets SET filename=?2, path=?3, mime=?4, size=?5, source_url=?6, provenance=?7, license=?8,
                license_status=?9, tags=?10, status=?11 WHERE id=?1",
            params![
                a.id, a.filename, a.path, a.mime, a.size, a.source_url, to_json(&a.provenance), a.license,
                a.license_status, to_json(&a.tags), a.status
            ],
        )?;
        Ok(())
    }

    pub fn delete_asset(&self, id: &str) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM assets WHERE id=?1", params![id])?;
        Ok(())
    }

    pub fn list_assets(&self) -> StudioResult<Vec<Asset>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM assets ORDER BY created_at DESC")?;
        let rows = stmt.query_map([], row_asset)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn insert_download(&self, d: &DownloadRecord) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO downloads(id, url, asset_id, status, progress, bytes_downloaded, total_bytes, file_path, error,
                confirm_large, created_at, updated_at, source, metadata, license, license_status)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                d.id, d.url, d.asset_id, d.status, d.progress, d.bytes_downloaded, d.total_bytes, d.file_path, d.error,
                d.confirm_large as i64, d.created_at, d.updated_at, d.source, to_json(&d.metadata), d.license, d.license_status
            ],
        )?;
        Ok(())
    }

    pub fn update_download(&self, d: &DownloadRecord) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE downloads SET asset_id=?2, status=?3, progress=?4, bytes_downloaded=?5, total_bytes=?6,
                file_path=?7, error=?8, confirm_large=?9, updated_at=?10, source=?11, metadata=?12, license=?13,
                license_status=?14 WHERE id=?1",
            params![
                d.id, d.asset_id, d.status, d.progress, d.bytes_downloaded, d.total_bytes, d.file_path, d.error,
                d.confirm_large as i64, d.updated_at, d.source, to_json(&d.metadata), d.license, d.license_status
            ],
        )?;
        Ok(())
    }

    pub fn get_download(&self, id: &str) -> StudioResult<Option<DownloadRecord>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM downloads WHERE id = ?1", params![id], row_download)
            .optional()?)
    }

    pub fn list_downloads(&self) -> StudioResult<Vec<DownloadRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM downloads ORDER BY created_at DESC LIMIT 100")?;
        let rows = stmt.query_map([], row_download)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // ---------------- hermes command history ----------------
    pub fn find_hermes_command_by_message_id(&self, message_id: &str) -> StudioResult<Option<HermesCommandRecord>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM hermes_commands WHERE message_id = ?1", params![message_id], row_hermes_command)
            .optional()?)
    }

    pub fn insert_hermes_command(&self, c: &HermesCommandRecord) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO hermes_commands(id, message_id, sender, raw_command, command, job_id, stage_id, actor, outcome, reply, artifact_versions, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                c.id, c.message_id, c.sender, c.raw_command, c.command, c.job_id, c.stage_id, c.actor, c.outcome,
                c.reply, to_json(&c.artifact_versions), c.created_at
            ],
        )?;
        Ok(())
    }

    pub fn list_hermes_commands(&self, limit: i64) -> StudioResult<Vec<HermesCommandRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM hermes_commands ORDER BY created_at DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit], row_hermes_command)?;
        let mut out = Vec::new();
        for r in rows { out.push(r?); }
        Ok(out)
    }

    // ---------------- schedules ----------------
    pub fn list_schedules(&self) -> StudioResult<Vec<Schedule>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM schedules ORDER BY created_at DESC")?;
        let rows = stmt.query_map([], row_schedule)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_schedule(&self, id: &str) -> StudioResult<Option<Schedule>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row("SELECT * FROM schedules WHERE id = ?1", params![id], row_schedule)
            .optional()?)
    }

    pub fn insert_schedule(&self, s: &Schedule) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO schedules(id, name, cron_expr, interval_minutes, topic, config, enabled, catch_up, next_run_at,
                last_run_at, last_job_id, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                s.id, s.name, s.cron_expr, s.interval_minutes, s.topic, to_json(&s.config), s.enabled as i64,
                s.catch_up as i64, s.next_run_at, s.last_run_at, s.last_job_id, s.created_at, s.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn update_schedule(&self, s: &Schedule) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE schedules SET name=?2, cron_expr=?3, interval_minutes=?4, topic=?5, config=?6, enabled=?7,
                catch_up=?8, next_run_at=?9, last_run_at=?10, last_job_id=?11, updated_at=?12 WHERE id=?1",
            params![
                s.id, s.name, s.cron_expr, s.interval_minutes, s.topic, to_json(&s.config), s.enabled as i64,
                s.catch_up as i64, s.next_run_at, s.last_run_at, s.last_job_id, s.updated_at
            ],
        )?;
        Ok(())
    }

    pub fn delete_schedule(&self, id: &str) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM schedules WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---------------- dependencies ----------------
    pub fn replace_dependencies(&self, deps: &[Dependency]) -> StudioResult<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM system_dependencies", [])?;
        for d in deps {
            tx.execute(
                "INSERT INTO system_dependencies(name, status, version, details, checked_at) VALUES (?1,?2,?3,?4,?5)",
                params![d.name, d.status, d.version, to_json(&d.details), d.checked_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_dependencies(&self) -> StudioResult<Vec<Dependency>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM system_dependencies ORDER BY name")?;
        let rows = stmt.query_map([], |r| {
            let details: String = r.get("details")?;
            Ok(Dependency {
                name: r.get("name")?,
                status: r.get("status")?,
                version: r.get("version")?,
                details: parse_json(&details),
                checked_at: r.get("checked_at")?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn backup_database(&self, target: &Path) -> StudioResult<()> {
        let conn = self.conn.lock().unwrap();
        let escaped = target.to_string_lossy().replace('\'', "''");
        conn.execute_batch(&format!("VACUUM INTO '{}'", escaped))?;
        Ok(())
    }

    pub fn now() -> String {
        Utc::now().to_rfc3339()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use studio_core::stages::ALL_STAGES;

    #[test]
    fn migrations_and_defaults() {
        let db = Database::open_memory().unwrap();
        assert_eq!(db.get_setting("engine.mode").unwrap().as_deref(), Some("live"));
        let personas = db.list_personas().unwrap();
        assert_eq!(personas.len(), 1);
        let _ = ALL_STAGES.len();
    }

    #[test]
    fn persists_across_reopen_and_backup_restores() {
        let dir = std::env::temp_dir().join(format!("studio-db-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("studio.db");
        {
            let db = Database::open(&path).unwrap();
            db.set_setting("engine.mode", "simulated").unwrap();
        }
        {
            let db = Database::open(&path).unwrap();
            assert_eq!(db.get_setting("engine.mode").unwrap().as_deref(), Some("simulated"), "settings survive reopen (WAL)");
            let backup = dir.join("backup.db");
            db.backup_database(&backup).unwrap();
            db.set_setting("engine.mode", "live").unwrap();
        }
        {
            let restored = Database::open(&dir.join("backup.db")).unwrap();
            assert_eq!(restored.get_setting("engine.mode").unwrap().as_deref(), Some("simulated"), "backup contains the earlier consistent state");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_roundtrip() {
        let db = Database::open_memory().unwrap();
        db.set_setting("opencode.model", "a/b").unwrap();
        assert_eq!(db.get_setting("opencode.model").unwrap().as_deref(), Some("a/b"));
    }
}
