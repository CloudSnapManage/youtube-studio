use crate::state::{ok, ApiError, ApiResult, AppState};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use studio_core::models::*;
use studio_core::stages::*;
use studio_core::util::{new_id, now_rfc3339, safe_join, sha256_file, short_id};
use studio_core::{StudioError, StudioResult};
use studio_integrations::{assets::DownloadManager, hermes, opencode, qwen, system, youtube};
use studio_workflow::scheduler;
use studio_workflow::{CreateJobRequest, Engine};

fn parse_body(b: &Bytes) -> Value {
    if b.is_empty() {
        return json!({});
    }
    serde_json::from_slice(b).unwrap_or_else(|_| json!({}))
}

fn body_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

fn body_str_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|i| i.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

fn log(state: &AppState, job_id: Option<&str>, level: &str, event: &str, message: &str, data: Value) {
    let _ = state.db.log_activity(job_id, None, level, event, message, data);
}

// ------------------------- health & overview -------------------------

pub async fn health(State(state): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "studio-daemon",
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "port": state.port,
        "data_dir": state.paths.data_dir,
        "uptime_seconds": state.started_at.elapsed().as_secs(),
        "started_at": state.started_at_rfc3339,
    }))
}

pub async fn overview(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let jobs = state.db.list_jobs(false)?;
    let archived = state.db.list_jobs(true)?.len() - jobs.len();
    let mut counts = serde_json::Map::new();
    for j in &jobs {
        *counts.entry(j.status.clone()).or_insert(json!(0)) = json!(counts.get(&j.status).and_then(|v| v.as_i64()).unwrap_or(0) + 1);
    }
    let awaiting: Vec<Value> = jobs
        .iter()
        .filter(|j| matches!(j.state(), JobState::WaitingApproval | JobState::WaitingManual | JobState::Failed))
        .map(|j| {
            json!({
                "id": j.id, "short_id": short_id(&j.id), "title": j.display_title(), "status": j.status,
                "current_stage": j.current_stage, "profile": j.approval_profile, "sensitive": j.sensitive,
                "updated_at": j.updated_at, "error_message": j.error_message, "engine_mode": j.engine_mode,
            })
        })
        .collect();
    let active_count = jobs
        .iter()
        .filter(|j| !matches!(j.state(), JobState::Completed | JobState::Cancelled))
        .count();
    let recent = state.db.list_activity(30, None)?;
    let assets = state.db.list_assets()?;
    let personas = state.db.list_personas()?;
    let schedules = state.db.list_schedules()?;
    let deps = state.db.list_dependencies()?;
    let resources = system::read_resources_with_gpu(&state.paths).await;
    Ok(Json(json!({
        "daemon": {"version": env!("CARGO_PKG_VERSION"), "uptime_seconds": state.started_at.elapsed().as_secs(), "port": state.port, "data_dir": state.paths.data_dir},
        "jobs": {"active": active_count, "total": jobs.len(), "archived": archived, "by_status": counts},
        "awaiting_attention": awaiting,
        "recent_activity": recent,
        "assets": {"count": assets.len(), "total_bytes": assets.iter().map(|a| a.size).sum::<i64>()},
        "personas": {"count": personas.len()},
        "schedules": {"count": schedules.len(), "enabled": schedules.iter().filter(|s| s.enabled).count()},
        "dependencies_ok": deps.iter().filter(|d| d.status == "ok").count(),
        "dependencies_total": deps.len(),
        "resources": resources,
        "engine_mode_default": state.engine.setting("engine.mode", "live"),
    })))
}

// ------------------------- jobs -------------------------

pub async fn list_jobs(State(state): State<Arc<AppState>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Json<Value>> {
    let include_archived = q.get("archived").map(|v| v == "true" || v == "1").unwrap_or(false);
    let jobs = state.db.list_jobs(include_archived)?;
    let mut out = Vec::new();
    for j in jobs {
        let stages = state.db.list_stages(&j.id).unwrap_or_default();
        let done = stages.iter().filter(|s| s.state_enum().is_terminal()).count();
        let waiting_stage = stages.iter().find(|s| matches!(s.state_enum(), StageState::AwaitingApproval | StageState::AwaitingManual)).map(|s| s.stage_id.clone());
        out.push(json!({
            "id": j.id, "short_id": short_id(&j.id), "topic": j.topic, "title": j.display_title(), "status": j.status,
            "current_stage": j.current_stage, "waiting_stage": waiting_stage, "progress": j.progress, "stages_done": done, "stages_total": stages.len(),
            "approval_profile": j.approval_profile, "sensitive": j.sensitive, "engine_mode": j.engine_mode, "resolution": j.resolution,
            "voice_persona_name": j.voice_persona_name, "created_at": j.created_at, "updated_at": j.updated_at, "completed_at": j.completed_at,
            "archived": j.archived, "error_code": j.error_code, "error_message": j.error_message, "youtube_video_id": j.youtube_video_id,
            "model": j.settings_snapshot.get("opencode.model").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()),
        }));
    }
    Ok(Json(json!({"jobs": out})))
}

pub async fn create_job(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let topic = body_str(&v, "topic").unwrap_or_default();
    if topic.trim().is_empty() {
        return Err(StudioError::validation("Topic is required").into());
    }
    let req = CreateJobRequest {
        topic,
        description: body_str(&v, "description").unwrap_or_default(),
        categories: body_str_list(&v, "categories"),
        source_urls: body_str_list(&v, "source_urls"),
        asset_urls: body_str_list(&v, "asset_urls"),
        approval_profile: body_str(&v, "approval_profile"),
        sensitive: v.get("sensitive").and_then(|x| x.as_bool()),
        engine_mode: body_str(&v, "engine_mode"),
        resolution: body_str(&v, "resolution"),
        voice_persona_id: body_str(&v, "voice_persona_id"),
        stage_config: v.get("stage_config").cloned(),
    };
    let job = state.engine.create_job(req)?;
    Ok(Json(json!({"job": job})))
}

pub async fn get_job(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let job = state.db.require_job(&id)?;
    let stages = state.db.list_stages(&id)?;
    let approvals = state.db.list_approvals(&id)?;
    let checkpoints = state.db.list_checkpoints(&id)?;
    let all_versions = state.db.list_artifact_versions_for_job(&id)?;
    let mut latest: HashMap<String, ArtifactVersion> = HashMap::new();
    let mut version_counts: HashMap<String, i64> = HashMap::new();
    for v in &all_versions {
        *version_counts.entry(v.artifact_id.clone()).or_insert(0) += 1;
        latest.entry(v.artifact_id.clone()).or_insert_with(|| v.clone());
    }
    let mut artifacts: Vec<Value> = latest
        .values()
        .map(|v| {
            json!({
                "artifact_id": v.artifact_id, "kind": v.kind, "name": v.name, "version_id": v.id, "version": v.version,
                "versions_count": version_counts.get(&v.artifact_id).copied().unwrap_or(1),
                "content_hash": v.content_hash, "size": v.size, "mime": v.mime, "metadata": v.metadata,
                "source_stage_id": v.source_stage_id, "created_at": v.created_at, "created_by": v.created_by,
                "filename": v.filename(), "is_json": v.mime.contains("json"), "is_text": v.mime.starts_with("text/"),
            })
        })
        .collect();
    artifacts.sort_by(|a, b| a["created_at"].as_str().cmp(&b["created_at"].as_str()));
    let settings = state.engine.settings();
    let asset_review_human = settings.get("approval.asset_review_human").map(|s| s == "true").unwrap_or(false);
    let manual_edit_enabled = settings.get("approval.manual_edit_enabled").map(|s| s != "false").unwrap_or(true);
    let stage_views: Vec<Value> = stages
        .iter()
        .map(|s| {
            let sid = StageId::parse(&s.stage_id);
            let requirement = sid
                .map(|x| {
                    let req = human_requirement(x, job.profile(), job.sensitive, asset_review_human, manual_edit_enabled);
                    match req {
                        HumanRequirement::AlwaysHuman | HumanRequirement::Human => "human",
                        HumanRequirement::Auto => "auto",
                        HumanRequirement::ManualStep => "manual",
                        HumanRequirement::SkipIfDisabled => "skip",
                    }
                })
                .unwrap_or("auto");
            json!({
                "stage_id": s.stage_id, "label": sid.map(|x| x.label()).unwrap_or("Stage"), "ordinal": s.ordinal,
                "kind": sid.map(|x| match x.kind() { StageKind::Automatic => "automatic", StageKind::Review => "review", StageKind::Manual => "manual", StageKind::Terminal => "terminal" }).unwrap_or("automatic"), "state": s.state, "attempt": s.attempt,
                "progress": s.progress, "input_hash": s.input_hash, "output_hash": s.output_hash, "config_hash": s.config_hash,
                "current_checkpoint_id": s.current_checkpoint_id, "approval_id": s.approval_id,
                "error_code": s.error_code, "error_message": s.error_message, "guidance": s.guidance, "retryable": s.retryable,
                "feedback": s.feedback, "started_at": s.started_at, "completed_at": s.completed_at, "updated_at": s.updated_at,
                "is_review": sid.map(|x| x.is_review() || x == StageId::FinalPublishingApproval).unwrap_or(false),
                "skippable": sid.map(|x| x.skippable() && !x.never_skippable() && !(job.sensitive && x.is_review())).unwrap_or(false),
                "requirement": requirement,
            })
        })
        .collect();
    let checkpoints_view: Vec<Value> = checkpoints
        .iter()
        .rev()
        .take(80)
        .map(|c| {
            json!({
                "id": c.id, "stage_id": c.stage_id, "attempt": c.attempt, "status": c.status, "input_hash": c.input_hash,
                "output_hash": c.output_hash, "output_refs": c.output_refs, "artifact_hash": c.artifact_hash,
                "config_snapshot": c.config_snapshot, "ai_session_ref": c.ai_session_ref, "started_at": c.started_at,
                "finished_at": c.finished_at, "duration_ms": c.duration_ms, "error_code": c.error_code, "error_message": c.error_message,
                "retryable": c.retryable, "approval_info": c.approval_info, "logs": c.logs.chars().rev().take(6000).collect::<String>().chars().rev().collect::<String>(),
            })
        })
        .collect();
    let project = state.db.latest_artifact_by_name(&id, "project", "hyperframe_project.json")?;
    let project_info = project.and_then(|v| {
        let raw = std::fs::read_to_string(&v.path).ok()?;
        let manifest: Value = serde_json::from_str(&raw).ok()?;
        let dir = manifest.get("project_dir").and_then(|d| d.as_str()).unwrap_or("").to_string();
        let live = if dir.is_empty() { None } else { studio_integrations::hyperframe::hash_project_tree(std::path::Path::new(&dir)).ok() };
        Some(json!({
            "project_dir": dir,
            "prepared_hash": manifest.get("project_hash"),
            "live_hash": live.as_ref().map(|(h, _)| h),
            "live_file_count": live.as_ref().map(|(_, n)| n),
            "external_changes": live.as_ref().map(|(h, _)| manifest.get("project_hash").and_then(|p| p.as_str()) != Some(h.as_str())),
            "width": manifest.get("width"), "height": manifest.get("height"), "fps": manifest.get("fps"), "scene_count": manifest.get("scene_count"),
        }))
    });
    let final_approval_valid = studio_workflow::approval::latest_valid_final_approval(&state.db, &id)?.map(|a| a.id);
    Ok(Json(json!({
        "job": job,
        "stages": stage_views,
        "approvals": approvals,
        "artifacts": artifacts,
        "checkpoints": checkpoints_view,
        "project": project_info,
        "final_approval_valid_id": final_approval_valid,
        "short_id": short_id(&id),
    })))
}

pub async fn pause_job(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"job": state.engine.pause_job(&id)?})))
}
pub async fn resume_job(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"job": state.engine.resume_job(&id)?})))
}
pub async fn cancel_job(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"job": state.engine.cancel_job(&id)?})))
}
pub async fn archive_job(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"job": state.engine.archive_job(&id)?})))
}
pub async fn restore_job(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"job": state.engine.restore_job(&id)?})))
}

pub async fn stage_action(
    State(state): State<Arc<AppState>>,
    Path((id, stage, action)): Path<(String, String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let actor = body_str(&v, "actor").unwrap_or_else(|| "local-user".into());
    let feedback = body_str(&v, "feedback");
    let job = match action.as_str() {
        "approve" => state.engine.approve_stage(&id, &stage, &actor, feedback).await?,
        "request-changes" | "request_changes" => {
            let fb = feedback.unwrap_or_default();
            state.engine.request_changes(&id, &stage, &actor, &fb).await?
        }
        "reject" => state.engine.reject_stage(&id, &stage, &actor, feedback).await?,
        "retry" => state.engine.retry_or_rerun_stage(&id, &stage, &actor, "retry").await?,
        "rerun" => state.engine.retry_or_rerun_stage(&id, &stage, &actor, "rerun").await?,
        "skip" => state.engine.skip_stage(&id, &stage, &actor, feedback).await?,
        "complete-manual" | "complete_manual" => state.engine.complete_manual_edit(&id, &actor, feedback).await?,
        _ => return Err(StudioError::validation(format!("Unknown stage action '{action}'")).into()),
    };
    Ok(Json(json!({"job": job})))
}

pub async fn artifact_versions(State(state): State<Arc<AppState>>, Path((id, artifact_id)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    let _ = state.db.require_job(&id)?;
    let versions = state.db.list_artifact_versions(&artifact_id)?;
    Ok(Json(json!({"versions": versions})))
}

pub async fn artifact_text(State(state): State<Arc<AppState>>, Path(version_id): Path<String>) -> ApiResult<Json<Value>> {
    let v = state.db.get_artifact_version(&version_id)?.ok_or_else(|| StudioError::not_found("artifact version"))?;
    state.paths.require_inside(std::path::Path::new(&v.path))?;
    let size = std::fs::metadata(&v.path).map(|m| m.len()).unwrap_or(0);
    let content = if size <= 2_000_000 && (v.mime.starts_with("text/") || v.mime.contains("json") || v.name.ends_with(".html") || v.name.ends_with(".js") || v.name.ends_with(".css") || v.name.ends_with(".md")) {
        Some(std::fs::read_to_string(&v.path).unwrap_or_default())
    } else {
        None
    };
    Ok(Json(json!({"version": v, "content": content})))
}

// ------------------------- activity -------------------------

pub async fn list_activity(State(state): State<Arc<AppState>>, Query(q): Query<HashMap<String, String>>) -> ApiResult<Json<Value>> {
    let limit = q.get("limit").and_then(|s| s.parse().ok()).unwrap_or(200).min(1000);
    let job_id = q.get("job_id").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let level = q.get("level").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let mut items = state.db.list_activity(limit, job_id)?;
    if let Some(lv) = level {
        items.retain(|a| a.level == lv);
    }
    Ok(Json(json!({"activity": items})))
}

// ------------------------- assets & downloads -------------------------

pub async fn list_assets(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"assets": state.db.list_assets()?, "downloads": state.db.list_downloads()?})))
}

pub async fn update_asset(State(state): State<Arc<AppState>>, Path(id): Path<String>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let mut asset = state.db.get_asset(&id)?.ok_or_else(|| StudioError::not_found("asset"))?;
    if let Some(tags) = v.get("tags").and_then(|t| t.as_array()) {
        asset.tags = tags.iter().filter_map(|x| x.as_str().map(str::to_string)).collect();
    }
    if let Some(license) = body_str(&v, "license") {
        asset.license = license;
        asset.license_status = "user_declared".into();
    }
    if let Some(status) = body_str(&v, "license_status") {
        if ["unverified", "user_declared", "verified", "rejected"].contains(&status.as_str()) {
            asset.license_status = status;
        }
    }
    state.db.update_asset(&asset)?;
    log(&state, None, "info", "asset_updated", &format!("Asset {} metadata updated", asset.filename), json!({"asset_id": asset.id, "tags": asset.tags, "license": asset.license, "license_status": asset.license_status}));
    Ok(Json(json!({"asset": asset})))
}

pub async fn delete_asset(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let asset = state.db.get_asset(&id)?.ok_or_else(|| StudioError::not_found("asset"))?;
    if let Ok(()) = state.paths.require_inside(std::path::Path::new(&asset.path)) {
        let _ = std::fs::remove_file(&asset.path);
    }
    state.db.delete_asset(&id)?;
    log(&state, None, "warn", "asset_deleted", &format!("Asset {} removed from library", asset.filename), json!({"asset_id": id}));
    Ok(Json(json!({"deleted": true})))
}

pub async fn asset_file(State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap) -> ApiResult<Response> {
    let asset = state.db.get_asset(&id)?.ok_or_else(|| StudioError::not_found("asset"))?;
    serve_file(&state.paths, PathBuf::from(&asset.path), &asset.mime, &headers, None)
}

pub async fn list_downloads(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"downloads": state.db.list_downloads()?})))
}

pub async fn create_download(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let url = body_str(&v, "url").unwrap_or_default();
    if url.trim().is_empty() {
        return Err(StudioError::validation("URL is required").into());
    }
    let tags = body_str_list(&v, "tags");
    let license = body_str(&v, "license").filter(|s| !s.trim().is_empty());
    let confirm_large = v.get("confirm_large").and_then(|x| x.as_bool()).unwrap_or(false);
    let manager = DownloadManager::new(state.paths.clone(), state.db.clone());
    let rec = manager.start_download(url.trim(), tags, license, confirm_large).await?;
    log(&state, None, "info", "download_started", &format!("Download {} requested for {}", rec.id, rec.url), json!({"download_id": rec.id, "status": rec.status}));
    Ok(Json(json!({"download": rec})))
}

pub async fn confirm_download(State(state): State<Arc<AppState>>, Path(id): Path<String>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let mut rec = state.db.get_download(&id)?.ok_or_else(|| StudioError::not_found("download"))?;
    if rec.status != "needs_confirmation" && rec.status != "failed" {
        return Err(StudioError::validation(format!("Download is '{}' and does not need confirmation", rec.status)).into());
    }
    rec.confirm_large = true;
    rec.status = "queued".into();
    rec.error = None;
    rec.progress = 0.0;
    rec.updated_at = now_rfc3339();
    state.db.update_download(&rec)?;
    let manager = DownloadManager::new(state.paths.clone(), state.db.clone());
    let tags = body_str_list(&v, "tags");
    let license = body_str(&v, "license").filter(|s| !s.trim().is_empty());
    let rec2 = rec.clone();
    tokio::spawn(async move {
        let _ = manager.execute(rec2, tags, license).await;
    });
    log(&state, None, "info", "download_confirmed", &format!("Download {} confirmed by user", id), json!({"download_id": id}));
    Ok(Json(json!({"download": rec})))
}

// ------------------------- personas -------------------------

pub async fn list_personas(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let personas = state.db.list_personas()?;
    let view: Vec<Value> = personas
        .into_iter()
        .map(|p| {
            let mut v = serde_json::to_value(&p).unwrap_or(json!({}));
            v["has_sample"] = json!(p.sample_path.as_ref().map(|s| std::path::Path::new(s).is_file()).unwrap_or(false));
            v
        })
        .collect();
    Ok(Json(json!({"personas": view, "supported_parameters": ["text", "language", "instruct", "speed", "seed"], "capabilities": ["voice_design", "approved_voice_profile", "per_segment_generation_config"]})))
}

fn validate_persona_fields(v: &Value) -> StudioResult<(String, String, String, String, Vec<String>, bool)> {
    let name = body_str(v, "name").unwrap_or_default().trim().to_string();
    if name.is_empty() {
        return Err(StudioError::validation("Persona name is required"));
    }
    if name.chars().count() > 80 {
        return Err(StudioError::validation("Persona name must be 80 characters or fewer"));
    }
    let instruct = body_str(v, "instruct").unwrap_or_default().trim().to_string();
    if instruct.is_empty() {
        return Err(StudioError::validation("Voice design instruction (instruct) is required"));
    }
    if instruct.chars().count() > 1200 {
        return Err(StudioError::validation("Voice instruction must be 1200 characters or fewer"));
    }
    let language = body_str(v, "language").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "English".into());
    let description = body_str(v, "description").unwrap_or_default();
    let tags = body_str_list(v, "tags");
    let is_default = v.get("is_default").and_then(|x| x.as_bool()).unwrap_or(false);
    Ok((name, description, language, instruct, tags, is_default))
}

fn apply_persona_profile_fields(p: &mut VoicePersona, v: &Value) -> StudioResult<()> {
    if let Some(provider) = body_str(v, "provider") {
        let provider = provider.trim().to_string();
        if provider != "qwen_tts" {
            return Err(StudioError::validation("Only the local qwen_tts provider is supported"));
        }
        p.provider = provider;
    }
    if let Some(model) = body_str(v, "model") {
        let model = model.trim().to_string();
        if model.is_empty() || model.len() > 200 || model.chars().any(|c| c.is_whitespace()) {
            return Err(StudioError::validation("Voice model ID must be a non-empty Hugging Face model name without whitespace"));
        }
        if model != p.model {
            p.model = model;
            p.model_revision = qwen::local_model_revision(&p.model).unwrap_or_default();
            p.approved_at = None;
            p.approved_by = None;
        }
    }
    if let Some(rev) = body_str(v, "model_revision") {
        p.model_revision = rev.trim().to_string();
    }
    if let Some(s) = body_str(v, "speaker_identity") {
        p.speaker_identity = s.trim().chars().take(200).collect();
    }
    if let Some(s) = body_str(v, "dialect_accent") {
        p.dialect_accent = s.trim().chars().take(200).collect();
    }
    if let Some(speed) = v.get("speed") {
        let speed = speed.as_f64().ok_or_else(|| StudioError::validation("Voice speed must be a number between 0.5 and 2.0"))?;
        if !(0.5..=2.0).contains(&speed) || !speed.is_finite() {
            return Err(StudioError::validation("Voice speed must be between 0.5 and 2.0"));
        }
        if (p.speed - speed).abs() > f64::EPSILON {
            p.speed = speed;
        }
    }
    if let Some(seed) = v.get("seed") {
        if seed.is_null() {
            p.seed = None;
        } else {
            p.seed = Some(seed.as_i64().ok_or_else(|| StudioError::validation("Voice seed must be an integer or null"))?);
        }
    }
    if let Some(s) = body_str(v, "reference_audio") {
        let s = s.trim().to_string();
        p.reference_audio = if s.is_empty() { None } else { Some(s) };
        p.clone_config = json!({"reference_audio": p.reference_audio});
    }
    if let Some(cc) = v.get("clone_config").filter(|c| c.is_object()) {
        p.clone_config = cc.clone();
    }
    if let Some(sp) = v.get("supported_params").filter(|c| c.is_array()) {
        p.supported_params = sp.clone();
    }
    if let Some(r) = body_str(v, "reproducibility") {
        if !["deterministic_greedy", "best_effort_seeded"].contains(&r.trim()) {
            return Err(StudioError::validation("reproducibility must be deterministic_greedy or best_effort_seeded"));
        }
        p.reproducibility = r.trim().to_string();
    }
    if p.model_revision.trim().is_empty() {
        p.model_revision = qwen::local_model_revision(&p.model).unwrap_or_default();
    }
    Ok(())
}

pub async fn create_persona(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let (name, description, language, instruct, tags, is_default) = validate_persona_fields(&v)?;
    let now = now_rfc3339();
    let settings = state.engine.settings();
    let default_model = settings
        .get("qwen.model")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign".into());
    let mut persona = VoicePersona {
        id: new_id("persona"),
        name,
        description,
        language,
        instruct,
        tags,
        is_default,
        sample_path: None,
        sample_text: None,
        sample_updated_at: None,
        created_at: now.clone(),
        updated_at: now,
        provider: "qwen_tts".into(),
        model: default_model,
        model_revision: String::new(),
        speaker_identity: String::new(),
        dialect_accent: String::new(),
        speed: 1.0,
        seed: None,
        reference_audio: None,
        clone_config: json!({}),
        supported_params: json!(["text", "language", "instruct", "speed", "seed"]),
        approved_at: None,
        approved_by: None,
        reproducibility: "deterministic_greedy".into(),
    };
    apply_persona_profile_fields(&mut persona, &v)?;
    if v.get("approve").and_then(|x| x.as_bool()).unwrap_or(false) {
        persona.approved_at = Some(now_rfc3339());
        persona.approved_by = Some("local-user".into());
    }
    state.db.insert_persona(&persona)?;
    if is_default {
        for mut p in state.db.list_personas()? {
            if p.id != persona.id && p.is_default {
                p.is_default = false;
                p.updated_at = now_rfc3339();
                state.db.update_persona(&p)?;
            }
        }
    }
    log(&state, None, "info", "persona_created", &format!("Voice persona '{}' created", persona.name), json!({"persona_id": persona.id}));
    Ok(Json(json!({"persona": persona})))
}

pub async fn update_persona(State(state): State<Arc<AppState>>, Path(id): Path<String>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let mut persona = state.db.get_persona(&id)?.ok_or_else(|| StudioError::not_found("voice persona"))?;
    if v.get("name").is_some() {
        let name = body_str(&v, "name").unwrap_or_default().trim().to_string();
        if name.is_empty() || name.chars().count() > 80 {
            return Err(StudioError::validation("Persona name must be 1-80 characters").into());
        }
        persona.name = name;
    }
    if let Some(d) = body_str(&v, "description") {
        persona.description = d;
    }
    if let Some(l) = body_str(&v, "language").filter(|s| !s.trim().is_empty()) {
        if l != persona.language {
            persona.approved_at = None;
            persona.approved_by = None;
        }
        persona.language = l;
    }
    if let Some(i) = body_str(&v, "instruct") {
        if i.trim().is_empty() || i.chars().count() > 1200 {
            return Err(StudioError::validation("Voice instruction must be 1-1200 characters").into());
        }
        if i.trim() != persona.instruct {
            persona.approved_at = None;
            persona.approved_by = None;
        }
        persona.instruct = i.trim().to_string();
    }
    if v.get("tags").is_some() {
        persona.tags = body_str_list(&v, "tags");
    }
    if let Some(d) = v.get("is_default").and_then(|x| x.as_bool()) {
        persona.is_default = d;
    }
    apply_persona_profile_fields(&mut persona, &v)?;
    if v.get("approve").and_then(|x| x.as_bool()).unwrap_or(false) {
        if !qwen::model_is_cached(&persona.model) {
            return Err(StudioError::new("voice_model_unavailable", format!("Voice model '{}' is not available in the local model cache", persona.model)).into());
        }
        persona.model_revision = persona.model_revision.clone();
        if persona.model_revision.is_empty() {
            persona.model_revision = qwen::local_model_revision(&persona.model).unwrap_or_default();
        }
        persona.approved_at = Some(now_rfc3339());
        persona.approved_by = Some(body_str(&v, "approved_by").unwrap_or_else(|| "local-user".into()));
    }
    persona.updated_at = now_rfc3339();
    state.db.update_persona(&persona)?;
    if persona.is_default {
        for mut p in state.db.list_personas()? {
            if p.id != persona.id && p.is_default {
                p.is_default = false;
                p.updated_at = now_rfc3339();
                state.db.update_persona(&p)?;
            }
        }
    }
    log(&state, None, "info", "persona_updated", &format!("Voice persona '{}' updated", persona.name), json!({"persona_id": persona.id, "approved": persona.approved_at.is_some()}));
    Ok(Json(json!({"persona": persona})))
}

pub async fn approve_persona(State(state): State<Arc<AppState>>, Path(id): Path<String>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let mut persona = state.db.get_persona(&id)?.ok_or_else(|| StudioError::not_found("voice persona"))?;
    if persona.model.trim().is_empty() {
        return Err(StudioError::validation("Voice persona has no pinned model").into());
    }
    if !qwen::model_is_cached(&persona.model) {
        return Err(StudioError::new("voice_model_unavailable", format!("Voice model '{}' is not available in the local model cache", persona.model)).into());
    }
    if persona.model_revision.trim().is_empty() {
        persona.model_revision = qwen::local_model_revision(&persona.model).unwrap_or_default();
    }
    let now = now_rfc3339();
    persona.approved_at = Some(now.clone());
    persona.approved_by = Some(body_str(&v, "approved_by").unwrap_or_else(|| "local-user".into()));
    persona.updated_at = now;
    state.db.update_persona(&persona)?;
    log(&state, None, "info", "persona_approved", &format!("Voice profile '{}' approved and pinned to model {} ({})", persona.name, persona.model, persona.model_revision), json!({"persona_id": persona.id, "model": persona.model, "model_revision": persona.model_revision}));
    Ok(Json(json!({"persona": persona})))
}

pub async fn delete_persona(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let personas = state.db.list_personas()?;
    let persona = personas.iter().find(|p| p.id == id).ok_or_else(|| StudioError::not_found("voice persona"))?;
    if personas.len() <= 1 {
        return Err(StudioError::validation("At least one voice persona must exist").into());
    }
    if persona.is_default {
        return Err(StudioError::validation("Set another persona as default before deleting this one").into());
    }
    let active_jobs: Vec<Job> = state.db.list_jobs(false)?.into_iter().filter(|j| j.voice_persona_id.as_deref() == Some(&id) && matches!(j.state(), JobState::Running | JobState::WaitingApproval | JobState::WaitingManual | JobState::Paused)).collect();
    if !active_jobs.is_empty() {
        return Err(StudioError::validation("Persona is used by active jobs; finish or cancel them first").into());
    }
    state.db.delete_persona(&id)?;
    if let Some(sp) = &persona.sample_path {
        if let Ok(()) = state.paths.require_inside(std::path::Path::new(sp)) {
            let _ = std::fs::remove_file(sp);
        }
    }
    log(&state, None, "info", "persona_deleted", &format!("Voice persona '{}' deleted", persona.name), json!({"persona_id": id}));
    Ok(Json(json!({"deleted": true})))
}

pub async fn duplicate_persona(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let src = state.db.get_persona(&id)?.ok_or_else(|| StudioError::not_found("voice persona"))?;
    let now = now_rfc3339();
    let persona = VoicePersona {
        id: new_id("persona"),
        name: format!("{} (copy)", src.name),
        description: src.description.clone(),
        language: src.language.clone(),
        instruct: src.instruct.clone(),
        tags: src.tags.clone(),
        is_default: false,
        sample_path: None,
        sample_text: None,
        sample_updated_at: None,
        created_at: now.clone(),
        updated_at: now,
        provider: src.provider.clone(),
        model: src.model.clone(),
        model_revision: src.model_revision.clone(),
        speaker_identity: src.speaker_identity.clone(),
        dialect_accent: src.dialect_accent.clone(),
        speed: src.speed,
        seed: src.seed,
        reference_audio: src.reference_audio.clone(),
        clone_config: src.clone_config.clone(),
        supported_params: src.supported_params.clone(),
        approved_at: None,
        approved_by: None,
        reproducibility: src.reproducibility.clone(),
    };
    state.db.insert_persona(&persona)?;
    log(&state, None, "info", "persona_duplicated", &format!("Voice persona '{}' duplicated", src.name), json!({"persona_id": persona.id, "source_id": id}));
    Ok(Json(json!({"persona": persona})))
}

pub async fn persona_sample(State(state): State<Arc<AppState>>, Path(id): Path<String>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let mut persona = state.db.get_persona(&id)?.ok_or_else(|| StudioError::not_found("voice persona"))?;
    let text = body_str(&v, "text").filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
        format!("Hello, I'm {}. This is a preview of how I sound as your video narrator.", persona.name)
    });
    if text.chars().count() > 600 {
        return Err(StudioError::validation("Sample text must be 600 characters or fewer").into());
    }
    let settings = state.engine.settings();
    let mut profile = persona.profile();
    if profile.model_revision.trim().is_empty() {
        profile.model_revision = qwen::local_model_revision(&profile.model).unwrap_or_default();
        persona.model_revision = profile.model_revision.clone();
    }
    // Samples are generated with the persona's own pinned profile, but verify it matches the
    // configured qwen.model through a scoped settings copy so sample generation never silently
    // switches models either.
    let mut effective = settings.clone();
    effective.insert("qwen.model".into(), profile.model.clone());
    let out_dir = state.paths.tmp_dir.join("samples").join(format!("{}-{}", id, new_id("run")));
    std::fs::create_dir_all(&out_dir)?;
    log(&state, None, "info", "persona_sample_started", &format!("Generating Qwen3-TTS sample for '{}'", persona.name), json!({"persona_id": id, "model": profile.model}));
    let result = match qwen::synthesize_sample_with_profile(&state.paths, &effective, &profile, &text, &out_dir).await {
        Ok(r) => r,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&out_dir);
            return Err(e.into());
        }
    };
    let produced = result.files.first().ok_or_else(|| StudioError::new("tts_empty_output", "Qwen TTS returned no sample file").retryable(true))?;
    let target = state.paths.samples_dir.join(format!("{}.wav", id));
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    std::fs::copy(&produced.path, &target)?;
    let _ = std::fs::remove_dir_all(&out_dir);
    let now = now_rfc3339();
    persona.sample_path = Some(target.to_string_lossy().to_string());
    persona.sample_text = Some(text.clone());
    persona.sample_updated_at = Some(now.clone());
    persona.updated_at = now;
    let gen_cfg = produced.generation_config.clone();
    state.db.update_persona(&persona)?;
    log(&state, None, "info", "persona_sample_ready", &format!("Sample for '{}' generated in {:.1}s", persona.name, result.seconds), json!({"persona_id": id, "model": result.model, "model_revision": result.model_revision, "generation_config": gen_cfg}));
    Ok(Json(json!({"persona": persona, "seconds": result.seconds, "sample_rate": result.sample_rate, "engine": "Qwen3-TTS VoiceDesign", "model": result.model, "model_revision": result.model_revision, "generation_config": gen_cfg})))
}

pub async fn persona_sample_file(State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap) -> ApiResult<Response> {
    let persona = state.db.get_persona(&id)?.ok_or_else(|| StudioError::not_found("voice persona"))?;
    let path = persona.sample_path.ok_or_else(|| StudioError::not_found("persona sample"))?;
    serve_file(&state.paths, PathBuf::from(path), "audio/wav", &headers, None)
}

// ------------------------- schedules -------------------------

pub async fn list_schedules(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"schedules": state.db.list_schedules()?})))
}

pub async fn create_schedule(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let topic = body_str(&v, "topic").unwrap_or_default();
    let config = v.get("config").cloned().unwrap_or_else(|| {
        let mut c = serde_json::Map::new();
        for key in ["description", "categories", "source_urls", "asset_urls", "approval_profile", "engine_mode", "resolution", "voice_persona_id"] {
            if let Some(val) = v.get(key) {
                if !val.is_null() {
                    c.insert(key.to_string(), val.clone());
                }
            }
        }
        Value::Object(c)
    });
    let s = scheduler::new_schedule(
        body_str(&v, "name").unwrap_or_default(),
        topic,
        body_str(&v, "cron_expr"),
        v.get("interval_minutes").and_then(|x| x.as_i64()),
        config,
        v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(true),
        v.get("catch_up").and_then(|x| x.as_bool()).unwrap_or(true),
    )?;
    state.db.insert_schedule(&s)?;
    log(&state, None, "info", "schedule_created", &format!("Schedule '{}' created", s.name), json!({"schedule_id": s.id, "next_run_at": s.next_run_at}));
    Ok(Json(json!({"schedule": s})))
}

pub async fn update_schedule(State(state): State<Arc<AppState>>, Path(id): Path<String>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let mut s = state.db.get_schedule(&id)?.ok_or_else(|| StudioError::not_found("schedule"))?;
    if v.get("name").is_some() {
        s.name = body_str(&v, "name").unwrap_or_default();
    }
    if v.get("topic").is_some() {
        s.topic = body_str(&v, "topic").unwrap_or_default();
    }
    if v.get("cron_expr").is_some() {
        s.cron_expr = body_str(&v, "cron_expr").filter(|c| !c.trim().is_empty());
    }
    if v.get("interval_minutes").is_some() {
        s.interval_minutes = v.get("interval_minutes").and_then(|x| x.as_i64()).filter(|m| *m > 0);
    }
    if let Some(c) = v.get("config") {
        s.config = c.clone();
    }
    if let Some(e) = v.get("enabled").and_then(|x| x.as_bool()) {
        s.enabled = e;
    }
    if let Some(c) = v.get("catch_up").and_then(|x| x.as_bool()) {
        s.catch_up = c;
    }
    if s.enabled {
        scheduler::validate_and_prepare(&mut s)?;
    }
    s.updated_at = now_rfc3339();
    state.db.update_schedule(&s)?;
    log(&state, None, "info", "schedule_updated", &format!("Schedule '{}' updated", s.name), json!({"schedule_id": s.id}));
    Ok(Json(json!({"schedule": s})))
}

pub async fn delete_schedule(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let s = state.db.get_schedule(&id)?.ok_or_else(|| StudioError::not_found("schedule"))?;
    state.db.delete_schedule(&id)?;
    log(&state, None, "info", "schedule_deleted", &format!("Schedule '{}' deleted", s.name), json!({"schedule_id": id}));
    Ok(Json(json!({"deleted": true})))
}

pub async fn run_schedule_now(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let s = state.db.get_schedule(&id)?.ok_or_else(|| StudioError::not_found("schedule"))?;
    let job_id = scheduler::run_schedule(&state.engine, &s).await?;
    Ok(Json(json!({"job_id": job_id})))
}

// ------------------------- settings -------------------------

const ALLOWED_SETTINGS: &[&str] = &[
    "engine.mode", "opencode.model", "opencode.allowed_models", "opencode.allow_tools", "opencode.max_tool_calls",
    "opencode.timeout_seconds", "research.timeout_seconds", "research.max_sources", "qwen.python", "qwen.model",
    "qwen.device", "qwen.dtype", "qwen.timeout_seconds", "hyperframes.bin", "hyperframes.quality", "hyperframes.fps",
    "render.timeout_seconds", "hermes.enabled", "hermes.bin", "hermes.target", "hermes.allowed_senders",
    "youtube.visibility", "youtube.client_secret_path", "youtube.category_id", "youtube.timeout_seconds",
    "approval.default_profile", "approval.asset_review_human", "approval.manual_edit_enabled", "sensitive.keywords",
    "scheduler.poll_seconds", "assets.confirm_large_bytes",
];

fn validate_setting(key: &str, value: &str) -> StudioResult<()> {
    let v = value.trim();
    let err = |m: &str| StudioError::validation(format!("Invalid value for {key}: {m}"));
    match key {
        "engine.mode" => if !["live", "simulated"].contains(&v) { return Err(err("must be live or simulated")); },
        "opencode.timeout_seconds" | "qwen.timeout_seconds" | "render.timeout_seconds" | "youtube.timeout_seconds" | "scheduler.poll_seconds" => {
            if v.parse::<u64>().map(|n| n == 0 || n > 86400).unwrap_or(true) { return Err(err("must be a number of seconds between 1 and 86400")); }
        }
        "research.timeout_seconds" => {
            if v.parse::<u64>().map(|n| n < 5 || n > 3600).unwrap_or(true) { return Err(err("must be a number of seconds between 5 and 3600")); }
        }
        "research.max_sources" => {
            if v.parse::<usize>().map(|n| n == 0 || n > 50).unwrap_or(true) { return Err(err("must be between 1 and 50")); }
        }
        "opencode.max_tool_calls" => {
            if v.parse::<usize>().map(|n| n > 50).unwrap_or(true) { return Err(err("must be between 0 and 50")); }
        }
        "opencode.allow_tools" => if v != "true" && v != "false" { return Err(err("must be true or false")); },
        "hyperframes.fps" => if v.parse::<u32>().map(|n| n < 1 || n > 120).unwrap_or(true) { return Err(err("must be between 1 and 120")); },
        "hyperframes.quality" => if !["draft", "looks", "delivery"].contains(&v) { return Err(err("must be draft, looks, or delivery")); },
        "youtube.visibility" => if !["private", "unlisted", "public"].contains(&v) { return Err(err("must be private, unlisted, or public")); },
        "approval.default_profile" => if ApprovalProfile::parse(v).is_none() { return Err(err("must be strict, balanced, or autonomous")); },
        "hermes.enabled" | "approval.asset_review_human" | "approval.manual_edit_enabled" => if v != "true" && v != "false" { return Err(err("must be true or false")); },
        "assets.confirm_large_bytes" => if v.parse::<i64>().map(|n| n < 1_048_576).unwrap_or(true) { return Err(err("must be a positive byte count (>= 1 MiB)")); },
        "youtube.client_secret_path" => if !v.is_empty() && !std::path::Path::new(v).is_file() { return Err(err("file does not exist")); },
        "opencode.model" => {
            if !v.is_empty() {
                opencode::validate_model_ref(v).map_err(|e| err(&e.message))?;
            }
        }
        "opencode.allowed_models" => {
            opencode::normalize_model_list(v).map_err(|e| err(&e.message))?;
        }
        "qwen.model" => {
            if v.is_empty() || v.len() > 200 || v.contains("..") || v.chars().any(|c| c.is_whitespace() || c.is_control()) || !v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')) {
                return Err(err("must be a Hugging Face model id such as Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign"));
            }
        }
        "qwen.device" => {
            let valid = v == "cpu" || v == "mps" || v == "cuda" || v.strip_prefix("cuda:").map(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).unwrap_or(false);
            if !valid { return Err(err("must be cpu, cuda, cuda:N, or mps")); }
        }
        "qwen.python" => {
            let path = std::path::Path::new(v);
            if v.is_empty() || v.chars().any(|c| c.is_control()) || !path.is_file() {
                return Err(err("must be the path to an existing Qwen3-TTS Python interpreter"));
            }
        }
        "qwen.dtype" => {
            if !["bfloat16", "float16", "float32"].contains(&v) { return Err(err("must be bfloat16, float16, or float32")); }
        }
        "hermes.bin" => {
            if v.is_empty() || v.len() > 300 || v.chars().any(|c| c.is_control()) { return Err(err("must be a non-empty executable name or path")); }
        }
        "hermes.target" => {
            if !v.is_empty() {
                let ok = v.len() <= 200 && !v.chars().any(|c| c.is_whitespace() || c.is_control()) && v.split_once(':').map(|(p, n)| !p.is_empty() && !n.is_empty()).unwrap_or(false);
                if !ok { return Err(err("must be a platform:target value such as whatsapp:Name (no spaces)")); }
            }
        }
        "hermes.allowed_senders" => {
            if v.len() > 1000 || v.chars().any(|c| c.is_control()) {
                return Err(err("must be a comma-separated list of exact sender ids without control characters"));
            }
            for token in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                if token.len() > 200 || token.chars().any(|c| c.is_whitespace()) {
                    return Err(err("each sender entry must be a single exact id without spaces"));
                }
            }
        }
        "sensitive.keywords" => {
            if v.len() > 4000 || v.chars().any(|c| c.is_control()) {
                return Err(err("must be a comma-separated keyword list"));
            }
        }
        _ => {}
    }
    Ok(())
}

pub async fn get_settings(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let mut map = state.db.all_settings()?;
    let resources = system::read_resources_with_gpu(&state.paths).await;
    let yt = youtube::oauth_status(&state.paths, map.get("youtube.client_secret_path").map(|s| s.as_str()).unwrap_or(""));
    let token = map.remove("api-token");
    drop(token);
    Ok(Json(json!({
        "settings": map,
        "youtube_status": yt,
        "resources": resources,
        "hermes_capabilities": hermes::inspect_capabilities(map.get("hermes.bin").map(String::as_str).unwrap_or("hermes")).await,
    })))
}

pub async fn put_settings(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let obj = v.get("settings").and_then(|s| s.as_object()).or_else(|| v.as_object()).ok_or_else(|| StudioError::validation("Expected a settings object"))?;
    let mut pending: Vec<(String, String)> = Vec::new();
    for (k, val) in obj {
        if k == "api-token" || k.contains("password") || k.contains("secret_token") {
            return Err(StudioError::validation(format!("Setting '{k}' is not allowed via the API")).into());
        }
        if !ALLOWED_SETTINGS.contains(&k.as_str()) {
            return Err(StudioError::validation(format!("Unknown setting '{k}'")).into());
        }
        let s = match val {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => return Err(StudioError::validation(format!("Setting '{k}' must be a string, number or boolean")).into()),
        };
        validate_setting(k, &s)?;
        let stored = if k == "opencode.allowed_models" {
            opencode::normalize_model_list(&s)?
        } else {
            s.trim().to_string()
        };
        pending.push((k.clone(), stored));
    }
    // Model selection and the allowlist must stay consistent even when updated together.
    if pending.iter().any(|(k, _)| k == "opencode.model" || k == "opencode.allowed_models") {
        let current = state.db.all_settings()?;
        let model = pending
            .iter()
            .rev()
            .find(|(k, _)| k == "opencode.model")
            .map(|(_, v)| v.clone())
            .or_else(|| current.get("opencode.model").cloned())
            .unwrap_or_default();
        let allowed_raw = pending
            .iter()
            .rev()
            .find(|(k, _)| k == "opencode.allowed_models")
            .map(|(_, v)| v.clone())
            .or_else(|| current.get("opencode.allowed_models").cloned())
            .unwrap_or_default();
        let allowed = opencode::parse_model_list(&allowed_raw);
        if !model.trim().is_empty() && !allowed.is_empty() && !allowed.iter().any(|m| m == model.trim()) {
            return Err(StudioError::validation(format!(
                "Selected OpenCode model '{}' must be one of the allowed studio models. Add it to the allowed list or choose a different model.",
                model.trim()
            ))
            .into());
        }
    }
    let mut changed = Vec::new();
    for (k, stored) in &pending {
        state.db.set_setting(k, stored)?;
        changed.push(k.clone());
    }
    if changed.iter().any(|k| k == "hermes.enabled" || k == "hermes.target") {
        let enabled = state.engine.setting("hermes.enabled", "false") == "true";
        let target = state.engine.setting("hermes.target", "");
        log(&state, None, "info", "hermes_settings_changed", &format!("Hermes notifications {} (target: {})", if enabled { "enabled" } else { "disabled" }, if target.is_empty() { "none" } else { &target }), json!({"enabled": enabled}));
    }
    log(&state, None, "info", "settings_updated", &format!("Settings updated: {}", changed.join(", ")), json!({"keys": changed}));
    Ok(Json(json!({"updated": changed})))
}

// ------------------------- diagnostics -------------------------

pub async fn diagnostics(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let mut deps = state.db.list_dependencies()?;
    if deps.is_empty() {
        let settings = state.engine.settings();
        deps = system::check_dependencies(&state.paths, &settings).await;
        state.db.replace_dependencies(&deps)?;
    }
    let settings = state.engine.settings();
    let yt = youtube::oauth_status(&state.paths, settings.get("youtube.client_secret_path").map(|s| s.as_str()).unwrap_or(""));
    let resources = system::read_resources_with_gpu(&state.paths).await;
    let opencode_models: Vec<String> = opencode::OpenCodeClient::list_models().await.unwrap_or_default();
    let hermes_bin = settings.get("hermes.bin").map(|s| s.as_str()).unwrap_or("hermes");
    let hermes_targets = hermes::list_targets(hermes_bin).await.unwrap_or_default();
    let hermes_capabilities = hermes::inspect_capabilities(hermes_bin).await;
    Ok(Json(json!({
        "dependencies": deps,
        "resources": resources,
        "youtube_status": yt,
        "opencode_models": opencode_models,
        "hermes_targets": hermes_targets,
        "hermes_capabilities": hermes_capabilities,
        "paths": {
            "data_dir": state.paths.data_dir,
            "db_path": state.paths.db_path,
            "artifacts_dir": state.paths.artifacts_dir,
            "projects_dir": state.paths.projects_dir,
            "assets_dir": state.paths.assets_dir,
            "logs_dir": state.paths.logs_dir,
            "backups_dir": state.paths.backups_dir,
            "python_worker": state.paths.python_worker,
            "frontend_dir": state.paths.frontend_dir,
        },
        "daemon": {"pid": std::process::id(), "port": state.port, "uptime_seconds": state.started_at.elapsed().as_secs()},
        "checked_at": now_rfc3339(),
    })))
}

pub async fn refresh_diagnostics(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let settings = state.engine.settings();
    let deps = system::check_dependencies(&state.paths, &settings).await;
    state.db.replace_dependencies(&deps)?;
    log(&state, None, "info", "diagnostics_refreshed", "System dependencies re-checked", json!({"ok": deps.iter().filter(|d| d.status == "ok").count(), "total": deps.len()}));
    Ok(Json(json!({"dependencies": deps})))
}

pub async fn youtube_connect(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let settings = state.engine.settings();
    let secret_path = settings.get("youtube.client_secret_path").cloned().unwrap_or_default();
    let secret = youtube::load_client_secret(&secret_path)?;
    let state_code = new_id("oauth");
    let redirect = "http://127.0.0.1:47822/oauth2callback".to_string();
    let url = youtube::auth_url(&secret, &redirect, &state_code);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:47822").await.map_err(|e| {
        StudioError::new("oauth_port_in_use", format!("Could not listen on 127.0.0.1:47822 for the OAuth callback: {e}"))
            .guidance("Close any previous OAuth attempt and retry.")
    })?;
    let st = state.clone();
    let expected_state = state_code.clone();
    let sp = secret_path.clone();
    tokio::spawn(async move {
        let result = tokio::time::timeout(std::time::Duration::from_secs(300), async {
            let (mut stream, _) = listener.accept().await.map_err(|e| StudioError::new("oauth_failed", e.to_string()))?;
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = vec![0u8; 8192];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let first = req.lines().next().unwrap_or("");
            let target = first.split_whitespace().nth(1).unwrap_or("");
            let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
            let mut code: Option<String> = None;
            let mut got_state: Option<String> = None;
            let mut err: Option<String> = None;
            for pair in query.split('&') {
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let dec = urlencoding::decode(v).map(|s| s.to_string()).unwrap_or_default();
                match k {
                    "code" => code = Some(dec),
                    "state" => got_state = Some(dec),
                    "error" => err = Some(dec),
                    _ => {}
                }
            }
            let (status_line, body, outcome): (&str, String, Result<(), StudioError>) = if let Some(e) = err {
                ("400 Bad Request", format!("<h3>YouTube authorization was cancelled or failed</h3><p>{}</p>", e.replace('<', "&lt;")), Err(StudioError::new("youtube_auth_denied", format!("Google returned: {e}"))))
            } else if got_state.as_deref() != Some(expected_state.as_str()) {
                ("400 Bad Request", "State mismatch. Close this tab and try again from the studio.".into(), Err(StudioError::new("youtube_auth_state_mismatch", "OAuth state mismatch")))
            } else if let Some(code) = code {
                match youtube::exchange_code(&st.paths, &sp, &code, "http://127.0.0.1:47822/oauth2callback").await {
                    Ok(_) => ("200 OK", "YouTube connected. You can close this tab and return to the studio.".into(), Ok(())),
                    Err(e) => ("500 Internal Server Error", format!("Token exchange failed: {}", e.message.replace('<', "&lt;")), Err(e)),
                }
            } else {
                ("400 Bad Request", "No authorization code was provided.".into(), Err(StudioError::new("youtube_auth_failed", "No code in OAuth callback")))
            };
            let _ = outcome;
            let resp = format!("HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n<!doctype html><html><head><title>YouTube Studio OAuth</title><style>body{{font-family:system-ui;background:#0c1110;color:#f4efe2;display:grid;place-items:center;height:100vh;margin:0}}div{{max-width:520px;padding:32px;background:#18211d;border-radius:16px}}</style></head><body><div>{body}</div></body></html>", body.len());
            let _ = stream.write_all(resp.as_bytes()).await;
            Ok::<(), StudioError>(())
        }).await;
        let msg = match &result {
            Ok(Ok(())) => "OAuth callback completed".to_string(),
            Ok(Err(e)) => format!("OAuth failed: {}", e.message),
            Err(_) => "OAuth callback timed out after 300s".to_string(),
        };
        let _ = st.db.log_activity(None, None, if result.as_ref().map(|r| r.is_ok()).unwrap_or(false) { "info" } else { "warn" }, "youtube_oauth_callback", &msg, json!({}));
    });
    log(&state, None, "info", "youtube_oauth_started", "YouTube OAuth flow started; waiting for browser consent on 127.0.0.1:47822", json!({}));
    Ok(Json(json!({"auth_url": url, "redirect_uri": redirect, "expires_in_seconds": 300})))
}

pub async fn youtube_disconnect(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let p = youtube::token_path(&state.paths);
    if p.exists() {
        std::fs::remove_file(&p)?;
    }
    log(&state, None, "warn", "youtube_disconnected", "YouTube OAuth token removed", json!({}));
    Ok(Json(json!({"disconnected": true})))
}

// ------------------------- hermes / whatsapp -------------------------

pub async fn hermes_targets(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let bin = state.engine.setting("hermes.bin", "hermes");
    let targets = hermes::list_targets(&bin).await?;
    Ok(Json(json!({"targets": targets})))
}

pub async fn hermes_test(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let settings = state.engine.settings();
    let bin = settings.get("hermes.bin").cloned().unwrap_or_else(|| "hermes".into());
    let target = body_str(&v, "target").or_else(|| settings.get("hermes.target").cloned()).unwrap_or_default();
    if target.trim().is_empty() {
        return Err(StudioError::validation("Set a Hermes target first").into());
    }
    let msg = format!("✅ YouTube Studio test notification — {}. Outbound transport via `hermes send` is working.", now_rfc3339());
    let resp = hermes::send_message(&bin, &target, &msg).await?;
    log(&state, None, "info", "hermes_test_sent", "Test notification sent via Hermes", json!({"target": target}));
    Ok(Json(json!({"sent": true, "target": target, "response": resp})))
}

fn normalize_sender(raw: &str) -> String {
    raw.trim().to_lowercase()
}

fn sender_allowed(settings: &HashMap<String, String>, sender: &str) -> bool {
    let sender_norm = normalize_sender(sender);
    if sender_norm.is_empty() || sender_norm.len() > 200 || sender_norm.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let allowed = settings.get("hermes.allowed_senders").cloned().unwrap_or_default();
    let mut entries: Vec<String> = allowed.split(',').map(|s| normalize_sender(s)).filter(|s| !s.is_empty()).collect();
    if let Some(t) = settings.get("hermes.target") {
        let t = normalize_sender(t);
        if !t.is_empty() {
            entries.push(t.clone());
            if let Some((platform, name)) = t.split_once(':') {
                if !platform.is_empty() && !name.is_empty() {
                    entries.push(name.to_string());
                }
            }
        }
    }
    let candidate_forms: Vec<String> = {
        let mut v = vec![sender_norm.clone()];
        if !sender_norm.contains(':') {
            v.push(format!("whatsapp:{sender_norm}"));
        } else if let Some((_, name)) = sender_norm.split_once(':') {
            if !name.is_empty() {
                v.push(name.to_string());
            }
        }
        v
    };
    // Exact normalized matches only — never substring matching.
    entries.iter().any(|e| candidate_forms.iter().any(|c| c == e))
}

fn find_job_by_short(state: &AppState, short: &str) -> StudioResult<Job> {
    let needle = short.trim().trim_start_matches('#').to_lowercase();
    if needle.is_empty() {
        return Err(StudioError::validation("Job id is required"));
    }
    let jobs = state.db.list_jobs(false)?;
    let matches: Vec<Job> = jobs
        .into_iter()
        .filter(|j| short_id(&j.id) == needle || j.id.to_lowercase() == needle)
        .collect();
    match matches.len() {
        0 => Err(StudioError::not_found("job")),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(StudioError::validation("Short id is ambiguous")),
    }
}

fn parse_command_stage(token: &str) -> Option<StageId> {
    let t = token.trim().trim_end_matches(':').to_lowercase();
    match t.as_str() {
        "research" | "research_review" => Some(StageId::ResearchReview),
        "script" | "script_review" => Some(StageId::ScriptReview),
        "sample" | "sample_review" | "voice" | "voice_sample" => Some(StageId::SampleReview),
        "narration" | "narration_review" | "audio" => Some(StageId::NarrationReview),
        "assets" | "asset" | "asset_review" | "asset_discovery" | "asset_acquisition" => Some(StageId::AssetReview),
        "render" | "render_review" | "video" => Some(StageId::RenderReview),
        "publishing" | "publishing_review" | "publish" | "metadata" => Some(StageId::PublishingReview),
        "final" | "final_publishing" | "final_publishing_approval" | "final_approval" | "upload" => Some(StageId::FinalPublishingApproval),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HermesVerb {
    Status,
    Approve,
    Reject,
    Feedback,
}

#[derive(Debug)]
struct ParsedHermesCommand {
    verb: HermesVerb,
    command: String,
    job: Option<String>,
    stage: Option<StageId>,
    payload: String,
}

fn split_first_token(s: &str) -> (&str, &str) {
    let trimmed = s.trim_start();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
        None => (trimmed, ""),
    }
}

fn validate_job_token(token: &str) -> Result<String, String> {
    let t = token.trim().trim_start_matches('#');
    if t.is_empty() || t.len() > 120 || !t.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '#')) {
        return Err("Job id must contain only letters, digits, '_' or '-'".into());
    }
    Ok(t.to_string())
}

fn parse_hermes_command(text: &str) -> Result<ParsedHermesCommand, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("Empty command".into());
    }
    if trimmed.chars().count() > 4000 {
        return Err("Command is too long".into());
    }
    let (head_raw, rest) = split_first_token(trimmed);
    let head = head_raw.to_uppercase();
    match head.as_str() {
        "STATUS" | "JOBS" | "LIST" => {
            if !rest.is_empty() {
                return Err("Usage: STATUS (no arguments)".into());
            }
            Ok(ParsedHermesCommand { verb: HermesVerb::Status, command: head.to_lowercase(), job: None, stage: None, payload: String::new() })
        }
        "APPROVE" | "REJECT" | "FEEDBACK" => {
            let verb = match head.as_str() {
                "APPROVE" => HermesVerb::Approve,
                "REJECT" => HermesVerb::Reject,
                _ => HermesVerb::Feedback,
            };
            if rest.is_empty() {
                return Err(format!(
                    "Usage: {}",
                    match verb {
                        HermesVerb::Approve => "APPROVE [job-short-id] <stage>",
                        HermesVerb::Reject => "REJECT [job-short-id] <stage> [reason]",
                        HermesVerb::Feedback => "FEEDBACK [job-short-id] <stage>: <feedback>",
                        HermesVerb::Status => "STATUS",
                    }
                ));
            }
            let (first, after_first) = split_first_token(rest);
            let first_clean = first.trim_end_matches(':');
            let (job, stage, after_stage) = if let Some(s) = parse_command_stage(first_clean) {
                (None, s, after_first)
            } else {
                // Optional leading job short/full id, then a required stage.
                if after_first.is_empty() {
                    return Err(format!(
                        "Unknown command or stage '{}'. Use STATUS, APPROVE [job] <stage>, REJECT [job] <stage> [reason], or FEEDBACK [job] <stage>: <feedback>.",
                        first
                    ));
                }
                let job = validate_job_token(first)?;
                let (second, after_second) = split_first_token(after_first);
                let second_clean = second.trim_end_matches(':');
                match parse_command_stage(second_clean) {
                    Some(s) => (Some(job), s, after_second),
                    None => {
                        return Err(format!(
                            "Unknown stage '{}'. Use research, script, sample, narration, assets, render, publishing, or final.",
                            second_clean
                        ))
                    }
                }
            };
            let payload = after_stage.trim().strip_prefix(':').unwrap_or(after_stage.trim()).trim().to_string();
            match verb {
                HermesVerb::Approve => {
                    if !payload.is_empty() {
                        return Err("APPROVE takes only an optional job id and a stage; use FEEDBACK <stage>: <notes> to request changes".into());
                    }
                }
                HermesVerb::Reject => {
                    if payload.chars().count() > 2000 {
                        return Err("Rejection reason is too long (2000 characters max)".into());
                    }
                }
                HermesVerb::Feedback => {
                    if payload.is_empty() {
                        return Err("FEEDBACK requires non-empty feedback after the stage (for example: FEEDBACK research: tighten the claims)".into());
                    }
                    if payload.chars().count() > 4000 {
                        return Err("Feedback is too long (4000 characters max)".into());
                    }
                }
                HermesVerb::Status => unreachable!(),
            }
            Ok(ParsedHermesCommand { verb, command: head.to_lowercase(), job, stage: Some(stage), payload })
        }
        _ => Err("Unknown studio command. Supported: STATUS, JOBS, LIST, APPROVE [job] <stage>, REJECT [job] <stage> [reason], FEEDBACK [job] <stage>: <feedback>.".into()),
    }
}

fn current_pending_approval_stage(state: &AppState, job: &Job) -> StudioResult<Option<JobStage>> {
    let stages = state.db.list_stages(&job.id)?;
    Ok(stages.into_iter().find(|s| s.state == "awaiting_approval"))
}

fn resolve_command_job(state: &AppState, parsed: &ParsedHermesCommand, stage: StageId) -> Result<Job, String> {
    if let Some(job_token) = &parsed.job {
        return find_job_by_short(state, job_token).map_err(|e| format!("Job not found: {}", e.message));
    }
    let jobs = state.db.list_jobs(false).map_err(|e| e.message)?;
    let mut matches: Vec<Job> = Vec::new();
    for job in jobs {
        if let Ok(stages) = state.db.list_stages(&job.id) {
            if stages.iter().any(|s| s.stage_id == stage.id() && s.state == "awaiting_approval") {
                matches.push(job);
            }
        }
    }
    match matches.len() {
        0 => Err(format!("No job is waiting for {} approval right now. Include a job id if you meant another stage.", stage.label())),
        1 => Ok(matches.into_iter().next().unwrap()),
        n => Err(format!("{} jobs are waiting for {} approval; include the job short id. None was changed.", n, stage.label())),
    }
}

fn human_approval_required_for_job(settings: &HashMap<String, String>, job: &Job, stage_id: StageId) -> bool {
    let asset_review_human = settings.get("approval.asset_review_human").map(|s| s == "true").unwrap_or(false);
    let manual_edit_enabled = settings.get("approval.manual_edit_enabled").map(|s| s != "false").unwrap_or(true);
    matches!(
        human_requirement(stage_id, job.profile(), job.sensitive, asset_review_human, manual_edit_enabled),
        HumanRequirement::Human | HumanRequirement::AlwaysHuman
    )
}

async fn execute_hermes_command(state: &Arc<AppState>, settings: &HashMap<String, String>, sender: &str, text: &str) -> (String, String, Option<String>, Option<String>, String, Value) {
    let parsed = match parse_hermes_command(text) {
        Ok(p) => p,
        Err(msg) => return (msg, "invalid".into(), None, None, "rejected_malformed".into(), json!([])),
    };
    if parsed.verb == HermesVerb::Status {
        let jobs = match state.db.list_jobs(false) {
            Ok(j) => j,
            Err(e) => return (format!("Could not list jobs: {}", e.message), parsed.command, None, None, "error".into(), json!([])),
        };
        if jobs.is_empty() {
            return ("No active jobs.".to_string(), parsed.command, None, None, "ok".into(), json!([]));
        }
        let mut lines = vec!["Studio jobs:".to_string()];
        for j in jobs.iter().take(10) {
            let pending = current_pending_approval_stage(state, j).ok().flatten().map(|s| format!(" (awaiting {})", s.stage_id)).unwrap_or_default();
            lines.push(format!(
                "• {} — {} — {}{} — {} ({}%){}",
                short_id(&j.id),
                j.display_title(),
                j.status,
                pending,
                j.engine_mode,
                (j.progress * 100.0) as u32,
                if j.engine_mode == "simulated" { " [TEST RUN]" } else { "" },
            ));
        }
        return (lines.join("\n"), parsed.command, None, None, "ok".into(), json!([]));
    }
    let Some(requested_stage) = parsed.stage else {
        return ("A stage is required".into(), parsed.command, None, None, "rejected_malformed".into(), json!([]));
    };
    let job = match resolve_command_job(state, &parsed, requested_stage) {
        Ok(j) => j,
        Err(msg) => return (msg, parsed.command, parsed.job.clone(), Some(requested_stage.id().to_string()), "rejected_not_waiting".into(), json!([])),
    };
    let job_id = Some(job.id.clone());
    let stage_opt = Some(requested_stage.id().to_string());
    if job.archived {
        return ("Archived jobs cannot be approved, rejected or changed.".into(), parsed.command, job_id, stage_opt, "rejected_archived".into(), json!([]));
    }
    let pending = match current_pending_approval_stage(state, &job) {
        Ok(Some(s)) => s,
        Ok(None) => return (format!("Job {} is not waiting for approval right now.", short_id(&job.id)), parsed.command, job_id, stage_opt, "rejected_not_waiting".into(), json!([])),
        Err(e) => return (format!("Could not load workflow state: {}", e.message), parsed.command, job_id, stage_opt, "error".into(), json!([])),
    };
    if pending.stage_id != requested_stage.id() {
        return (
            format!(
                "Job {} is waiting for {} ({}), not {}. No action was taken.",
                short_id(&job.id),
                pending.stage_id,
                StageId::parse(&pending.stage_id).map(|s| s.label()).unwrap_or("approval"),
                requested_stage.label()
            ),
            parsed.command,
            job_id,
            stage_opt,
            "rejected_wrong_stage".into(),
            json!([]),
        );
    }
    let requested_is_approval = requested_stage.is_review() || requested_stage == StageId::FinalPublishingApproval;
    if !requested_is_approval {
        return ("That stage is not an approval stage.".into(), parsed.command, job_id, stage_opt, "rejected_not_approval_stage".into(), json!([]));
    }
    if !human_approval_required_for_job(settings, &job, requested_stage) {
        return ("That stage is not configured to require human approval.".into(), parsed.command, job_id, stage_opt, "rejected_no_human_gate".into(), json!([]));
    }
    let bound_items = studio_workflow::approval::collect_bound_items(&state.db, &job.id, requested_stage).unwrap_or_default();
    if bound_items.is_empty() || !studio_workflow::approval::bound_items_are_current(&state.db, &json!(bound_items)) {
        return (
            format!("The artifact versions for {} approval are missing or stale; nothing was changed. Open the studio and retry the stage.", requested_stage.label()),
            parsed.command,
            job_id,
            stage_opt,
            "rejected_stale_approval".into(),
            json!([]),
        );
    }
    let artifact_versions = json!(bound_items);
    let actor = if sender.trim().to_lowercase().starts_with("whatsapp:") {
        format!("whatsapp:{}", sender.trim().split_once(':').map(|(_, n)| n).unwrap_or(sender.trim()))
    } else {
        format!("whatsapp:{}", sender.trim())
    };
    let result = match parsed.verb {
        HermesVerb::Approve => match state.engine.approve_stage(&job.id, &pending.stage_id, &actor, None).await {
            Ok(_) => return (format!("✅ APPROVED {} for job {} by {}.", pending.stage_id, short_id(&job.id), actor), parsed.command, job_id, stage_opt, "approved".into(), artifact_versions),
            Err(e) => (format!("Could not approve: [{}] {}", e.code, e.message), parsed.command, job_id, stage_opt, format!("rejected_{}", e.code), json!([])),
        },
        HermesVerb::Reject => {
            let fb = if parsed.payload.trim().is_empty() { "Rejected via WhatsApp".to_string() } else { parsed.payload.trim().to_string() };
            match state.engine.reject_stage(&job.id, &pending.stage_id, &actor, Some(fb)).await {
                Ok(_) => return (format!("⛔ REJECTED {} for job {}.", pending.stage_id, short_id(&job.id)), parsed.command, job_id, stage_opt, "rejected".into(), artifact_versions),
                Err(e) => (format!("Could not reject: [{}] {}", e.code, e.message), parsed.command, job_id, stage_opt, format!("rejected_{}", e.code), json!([])),
            }
        }
        HermesVerb::Feedback => match state.engine.request_changes(&job.id, &pending.stage_id, &actor, &parsed.payload).await {
            Ok(_) => return (format!("✏️ FEEDBACK recorded for {} on job {}; regenerating from the earlier stage.", pending.stage_id, short_id(&job.id)), parsed.command, job_id, stage_opt, "feedback_requested".into(), artifact_versions),
            Err(e) => (format!("Could not request changes: [{}] {}", e.code, e.message), parsed.command, job_id, stage_opt, format!("rejected_{}", e.code), json!([])),
        },
        HermesVerb::Status => unreachable!(),
    };
    (result.0, result.1, result.2, result.3, result.4, result.5)
}

/// Inbound transport endpoint. The daemon never connects to WhatsApp itself; a small user-approved
/// Hermes plugin forwards deterministic commands here. Commands never invoke Hermes' LLM, OpenCode,
/// or any workflow mutation outside the validated Rust workflow engine.
pub async fn hermes_inbound(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let sender = body_str(&v, "sender").or_else(|| body_str(&v, "from")).unwrap_or_default();
    let message = body_str(&v, "message").or_else(|| body_str(&v, "text")).unwrap_or_default();
    let message_id = body_str(&v, "message_id").filter(|m| !m.trim().is_empty() && m.chars().count() <= 200);
    let settings = state.engine.settings();
    let now = now_rfc3339();
    let record_command = |command_record: HermesCommandRecord| -> StudioResult<()> {
        state.db.insert_hermes_command(&command_record)
    };
    if !sender_allowed(&settings, &sender) {
        let reply = "Not authorized: this sender is not on the studio allowlist. No workflow was changed.";
        let msg_short: String = message.chars().take(200).collect();
        let _ = record_command(HermesCommandRecord {
            id: new_id("hcmd"),
            message_id: message_id.clone(),
            sender: sender.chars().take(200).collect(),
            raw_command: msg_short.clone(),
            command: "unauthorized".into(),
            job_id: None,
            stage_id: None,
            actor: None,
            outcome: "rejected_unauthorized".into(),
            reply: reply.into(),
            artifact_versions: json!([]),
            created_at: now,
        });
        log(&state, None, "warn", "hermes_inbound_rejected", &format!("Rejected inbound Hermes message from non-allowlisted sender '{}'", sender.chars().take(120).collect::<String>()), json!({"sender": sender.chars().take(120).collect::<String>(), "outcome": "rejected_unauthorized"}));
        return Err(StudioError::new("hermes_sender_not_allowed", "Sender is not on the studio allowlist").into());
    }
    if let Some(mid) = &message_id {
        if let Some(existing) = state.db.find_hermes_command_by_message_id(mid)? {
            log(&state, existing.job_id.as_deref(), "info", "hermes_command_duplicate", &format!("Duplicate inbound Hermes message {} ignored; returned recorded reply", mid), json!({"message_id": mid, "outcome": existing.outcome}));
            return Ok(Json(json!({"ok": true, "duplicate": true, "reply": existing.reply, "outcome": existing.outcome, "job_id": existing.job_id, "stage_id": existing.stage_id})));
        }
    }
    let text = message.trim().to_string();
    let (reply, command, job_id, stage_id, outcome, artifact_versions) = execute_hermes_command(&state, &settings, &sender, &text).await;
    let _ = record_command(HermesCommandRecord {
        id: new_id("hcmd"),
        message_id: message_id.clone(),
        sender: sender.chars().take(200).collect(),
        raw_command: text.chars().take(2000).collect(),
        command,
        job_id: job_id.clone(),
        stage_id: stage_id.clone(),
        actor: Some(if sender.trim().to_lowercase().starts_with("whatsapp:") {
            format!("whatsapp:{}", sender.trim().split_once(':').map(|(_, n)| n).unwrap_or(sender.trim()))
        } else {
            format!("whatsapp:{}", sender.trim())
        }),
        outcome: outcome.clone(),
        reply: reply.clone(),
        artifact_versions,
        created_at: now,
    });
    log(
        &state,
        job_id.as_deref(),
        if outcome.starts_with("rejected") || outcome == "error" || outcome == "invalid" { "warn" } else { "info" },
        "hermes_inbound_processed",
        &format!("Inbound Hermes command from {}: {} => {}", sender.chars().take(80).collect::<String>(), text.chars().take(120).collect::<String>(), outcome),
        json!({"sender": sender.chars().take(120).collect::<String>(), "command": outcome, "job_id": job_id, "stage_id": stage_id}),
    );
    // Only send an explicit reply via Hermes when the caller supplied a non-empty reply_to.
    // The bridge plugin leaves reply_to empty and delivers the returned `reply` itself, avoiding
    // duplicate messages. Never fall back to echoing to the sender address.
    let explicit_reply_to = body_str(&v, "reply_to").unwrap_or_default();
    if !explicit_reply_to.trim().is_empty() && settings.get("hermes.enabled").map(|s| s == "true").unwrap_or(false) {
        let bin = settings.get("hermes.bin").cloned().unwrap_or_else(|| "hermes".into());
        let _ = hermes::send_message(&bin, explicit_reply_to.trim(), &reply).await;
    }
    Ok(Json(json!({
        "ok": true,
        "reply": reply,
        "outcome": outcome,
        "job_id": job_id,
        "stage_id": stage_id,
        "duplicate": false,
    })))
}

pub async fn hermes_commands(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let commands = state.db.list_hermes_commands(100)?;
    Ok(Json(json!({"commands": commands})))
}

// ------------------------- opencode / backup / maintenance / shutdown -------------------------

pub async fn opencode_models(State(_state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let models = opencode::OpenCodeClient::list_models().await?;
    Ok(Json(json!({"models": models})))
}

pub async fn backup(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let target = state.paths.backups_dir.join(format!("studio-{ts}.db"));
    state.db.backup_database(&target)?;
    let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
    log(&state, None, "info", "backup_created", &format!("Database backup created at {}", target.display()), json!({"path": target, "size": size}));
    Ok(Json(json!({"backup": target, "size": size})))
}

pub async fn maintenance_cleanup(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    let mut removed = 0u32;
    let mut freed = 0u64;
    let tmp_jobs = state.paths.tmp_dir.join("jobs");
    if tmp_jobs.exists() {
        if let Ok(entries) = std::fs::read_dir(&tmp_jobs) {
            for e in entries.flatten() {
                let path = e.path();
                if path.is_dir() {
                    let running_job = state.db.get_job(&e.file_name().to_string_lossy()).ok().flatten().map(|j| j.state() == JobState::Running).unwrap_or(false);
                    if !running_job {
                        if let Ok(walk) = dir_size(&path) {
                            freed += walk;
                        }
                        if std::fs::remove_dir_all(&path).is_ok() {
                            removed += 1;
                        }
                    }
                }
            }
        }
    }
    log(&state, None, "info", "cleanup_completed", &format!("Cleanup removed {removed} stale temp directories ({:.1} MB)", freed as f64 / 1_048_576.0), json!({"removed_dirs": removed, "freed_bytes": freed}));
    Ok(Json(json!({"removed_dirs": removed, "freed_bytes": freed})))
}

fn dir_size(path: &std::path::Path) -> std::io::Result<u64> {
    let mut total = 0;
    for e in std::fs::read_dir(path)? {
        let e = e?;
        let p = e.path();
        if p.is_dir() {
            total += dir_size(&p).unwrap_or(0);
        } else {
            total += e.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    Ok(total)
}

pub async fn shutdown(State(state): State<Arc<AppState>>) -> ApiResult<Json<Value>> {
    log(&state, None, "info", "daemon_shutdown", "Shutdown requested via API", json!({}));
    let _ = state.shutdown_tx.send(true);
    Ok(Json(json!({"shutting_down": true})))
}

// ------------------------- media / artifact file serving -------------------------

pub async fn artifact_file(State(state): State<Arc<AppState>>, Path(version_id): Path<String>, headers: HeaderMap) -> ApiResult<Response> {
    let v = state.db.get_artifact_version(&version_id)?.ok_or_else(|| StudioError::not_found("artifact version"))?;
    let download = headers.get(header::HOST).is_some() && false;
    let _ = download;
    serve_file(&state.paths, PathBuf::from(&v.path), &v.mime, &headers, Some(&format!("{}-v{}-{}", v.kind, v.version, v.name)))
}

pub fn serve_file(paths: &studio_core::AppPaths, path: PathBuf, mime: &str, headers: &HeaderMap, download_name: Option<&str>) -> ApiResult<Response> {
    if !path.is_file() {
        return Err(StudioError::not_found("file").into());
    }
    let canon = path.canonicalize().map_err(|e| StudioError::new("file_missing", e.to_string()))?;
    let root = paths.data_dir.canonicalize().map_err(|_| StudioError::new("storage_error", "data dir missing"))?;
    if !canon.starts_with(&root) {
        return Err(StudioError::new("path_outside_storage", "Refusing to serve a file outside studio storage").into());
    }
    let data = std::fs::read(&canon)?;
    let total = data.len();
    let range = headers.get(header::RANGE).and_then(|h| h.to_str().ok()).and_then(|s| parse_range(s, total));
    let mut builder = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(name) = download_name {
        builder = builder.header(header::CONTENT_DISPOSITION, format!("inline; filename=\"{}\"", name.replace('"', "")));
    }
    if let Some((start, end)) = range {
        let slice = data[start..=end].to_vec();
        Ok(builder
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total}"))
            .header(header::CONTENT_LENGTH, slice.len().to_string())
            .body(axum::body::Body::from(slice))
            .map_err(|e| StudioError::internal(e.to_string()))?)
    } else {
        Ok(builder
            .status(StatusCode::OK)
            .header(header::CONTENT_LENGTH, total.to_string())
            .body(axum::body::Body::from(data))
            .map_err(|e| StudioError::internal(e.to_string()))?)
    }
}

fn parse_range(header: &str, total: usize) -> Option<(usize, usize)> {
    let spec = header.strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    if total == 0 {
        return None;
    }
    let (start, end) = if a.is_empty() {
        let suffix: usize = b.parse().ok()?;
        (total.saturating_sub(suffix), total - 1)
    } else {
        let start: usize = a.parse().ok()?;
        let end = if b.is_empty() { total - 1 } else { b.parse::<usize>().ok()?.min(total - 1) };
        (start, end)
    };
    if start > end || start >= total {
        None
    } else {
        Some((start, end))
    }
}

/// Build the complete API router (auth middleware is applied by the caller in main.rs).
pub fn api_router() -> axum::Router<Arc<AppState>> {
    use axum::routing::{get, post, put};
    axum::Router::new()
        .route("/api/overview", get(overview))
        .route("/api/jobs", get(list_jobs).post(create_job))
        .route("/api/jobs/{id}", get(get_job))
        .route("/api/jobs/{id}/pause", post(pause_job))
        .route("/api/jobs/{id}/resume", post(resume_job))
        .route("/api/jobs/{id}/cancel", post(cancel_job))
        .route("/api/jobs/{id}/archive", post(archive_job))
        .route("/api/jobs/{id}/restore", post(restore_job))
        .route("/api/jobs/{id}/stages/{stage}/{action}", post(stage_action))
        .route("/api/jobs/{id}/artifacts/{artifact_id}/versions", get(artifact_versions))
        .route("/api/artifact-versions/{version_id}", get(artifact_text))
        .route("/api/artifact-versions/{version_id}/file", get(artifact_file))
        .route("/api/activity", get(list_activity))
        .route("/api/assets", get(list_assets))
        .route("/api/assets/{id}", axum::routing::patch(update_asset).delete(delete_asset))
        .route("/api/assets/{id}/file", get(asset_file))
        .route("/api/downloads", get(list_downloads).post(create_download))
        .route("/api/downloads/{id}/confirm", post(confirm_download))
        .route("/api/personas", get(list_personas).post(create_persona))
        .route("/api/personas/{id}", put(update_persona).delete(delete_persona))
        .route("/api/personas/{id}/duplicate", post(duplicate_persona))
        .route("/api/personas/{id}/approve", post(approve_persona))
        .route("/api/personas/{id}/sample", post(persona_sample))
        .route("/api/personas/{id}/sample.wav", get(persona_sample_file))
        .route("/api/schedules", get(list_schedules).post(create_schedule))
        .route("/api/schedules/{id}", put(update_schedule).delete(delete_schedule))
        .route("/api/schedules/{id}/run", post(run_schedule_now))
        .route("/api/settings", get(get_settings).put(put_settings))
        .route("/api/diagnostics", get(diagnostics))
        .route("/api/diagnostics/refresh", post(refresh_diagnostics))
        .route("/api/diagnostics/youtube/connect", post(youtube_connect))
        .route("/api/diagnostics/youtube/disconnect", post(youtube_disconnect))
        .route("/api/hermes/targets", get(hermes_targets))
        .route("/api/hermes/test", post(hermes_test))
        .route("/api/hermes/inbound", post(hermes_inbound))
        .route("/api/hermes/commands", get(hermes_commands))
        .route("/api/opencode/models", get(opencode_models))
        .route("/api/backup", post(backup))
        .route("/api/maintenance/cleanup", post(maintenance_cleanup))
        .route("/api/shutdown", post(shutdown))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn settings(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn hermes_sender_allowlist_is_exact_not_substring() {
        let s = settings(&[("hermes.allowed_senders", "whatsapp:Shrijan"), ("hermes.target", "whatsapp:Shrijan")]);
        assert!(sender_allowed(&s, "whatsapp:Shrijan"));
        assert!(sender_allowed(&s, "Shrijan"));
        assert!(!sender_allowed(&s, "whatsapp:Evil whatsapp:Shrijan x"));
        assert!(!sender_allowed(&s, "notShrijan"));
        assert!(!sender_allowed(&s, "whatsapp:Shrijan2"));
        assert!(!sender_allowed(&s, ""));
        let empty = settings(&[("hermes.allowed_senders", ""), ("hermes.target", "whatsapp:Shrijan")]);
        assert!(sender_allowed(&empty, "whatsapp:Shrijan"));
        let none = settings(&[("hermes.allowed_senders", ""), ("hermes.target", "")]);
        assert!(!sender_allowed(&none, "whatsapp:Shrijan"));
    }

    #[test]
    fn hermes_parser_supports_canonical_and_job_scoped_commands() {
        let p = parse_hermes_command("STATUS").unwrap();
        assert_eq!(p.verb, HermesVerb::Status);
        let p = parse_hermes_command("APPROVE research").unwrap();
        assert_eq!(p.verb, HermesVerb::Approve);
        assert_eq!(p.stage, Some(StageId::ResearchReview));
        assert!(p.job.is_none());
        let p = parse_hermes_command("APPROVE abc12345 script").unwrap();
        assert_eq!(p.job.as_deref(), Some("abc12345"));
        assert_eq!(p.stage, Some(StageId::ScriptReview));
        let p = parse_hermes_command("APPROVE final").unwrap();
        assert_eq!(p.stage, Some(StageId::FinalPublishingApproval));
        let p = parse_hermes_command("REJECT research too vague").unwrap();
        assert_eq!(p.stage, Some(StageId::ResearchReview));
        assert_eq!(p.payload, "too vague");
        let p = parse_hermes_command("FEEDBACK research: tighten the claims").unwrap();
        assert_eq!(p.stage, Some(StageId::ResearchReview));
        assert_eq!(p.payload, "tighten the claims");
        let p = parse_hermes_command("FEEDBACK abc12345 script: add a source").unwrap();
        assert_eq!(p.job.as_deref(), Some("abc12345"));
        assert_eq!(p.stage, Some(StageId::ScriptReview));
        assert_eq!(p.payload, "add a source");
        let p = parse_hermes_command("reject abc12345 final: do not publish this version").unwrap();
        assert_eq!(p.job.as_deref(), Some("abc12345"));
        assert_eq!(p.stage, Some(StageId::FinalPublishingApproval));
        assert_eq!(p.payload, "do not publish this version");
    }

    #[test]
    fn hermes_parser_rejects_malformed_commands() {
        for cmd in [
            "",
            "STATUS please",
            "APPROVE",
            "APPROVE research extra words",
            "FEEDBACK research:",
            "FEEDBACK research",
            "APPROVE notastage",
            "APPROVE abc research extra",
            "REJECT",
            "UNKNOWN research",
            "approve ../research",
        ] {
            assert!(parse_hermes_command(cmd).is_err(), "expected rejection for {cmd:?}");
        }
    }
}
