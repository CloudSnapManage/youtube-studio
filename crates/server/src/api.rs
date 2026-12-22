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
    Ok(Json(json!({"personas": view, "supported_parameters": ["text", "language", "instruct"], "capabilities": ["voice_design"]})))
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

pub async fn create_persona(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let (name, description, language, instruct, tags, is_default) = validate_persona_fields(&v)?;
    let now = now_rfc3339();
    let persona = VoicePersona {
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
    };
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
        persona.language = l;
    }
    if let Some(i) = body_str(&v, "instruct") {
        if i.trim().is_empty() || i.chars().count() > 1200 {
            return Err(StudioError::validation("Voice instruction must be 1-1200 characters").into());
        }
        persona.instruct = i.trim().to_string();
    }
    if v.get("tags").is_some() {
        persona.tags = body_str_list(&v, "tags");
    }
    if let Some(d) = v.get("is_default").and_then(|x| x.as_bool()) {
        persona.is_default = d;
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
    log(&state, None, "info", "persona_updated", &format!("Voice persona '{}' updated", persona.name), json!({"persona_id": persona.id}));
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
    let out_dir = state.paths.tmp_dir.join("samples").join(format!("{}-{}", id, new_id("run")));
    std::fs::create_dir_all(&out_dir)?;
    log(&state, None, "info", "persona_sample_started", &format!("Generating Qwen3-TTS sample for '{}'", persona.name), json!({"persona_id": id}));
    let result = qwen::synthesize_sample(&state.paths, &settings, &persona.language, &persona.instruct, &text, &out_dir).await?;
    let produced = result.files.first().ok_or_else(|| StudioError::new("tts_empty_output", "Qwen TTS returned no sample file").retryable(true))?;
    let target = state.paths.samples_dir.join(format!("{}.wav", id));
    if target.exists() {
        let _ = std::fs::remove_file(&target);
    }
    std::fs::copy(&produced.path, &target)?;
    let _ = std::fs::remove_dir_all(&out_dir);
    persona.sample_path = Some(target.to_string_lossy().to_string());
    persona.sample_text = Some(text);
    persona.sample_updated_at = Some(now_rfc3339());
    persona.updated_at = now_rfc3339();
    state.db.update_persona(&persona)?;
    log(&state, None, "info", "persona_sample_ready", &format!("Sample for '{}' generated in {:.1}s", persona.name, result.seconds), json!({"persona_id": id}));
    Ok(Json(json!({"persona": persona, "seconds": result.seconds, "sample_rate": result.sample_rate, "engine": "Qwen3-TTS VoiceDesign"})))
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
        "hermes_installed": system::run_capture("hermes", &["--version"], 5).await.map(|(ok, _, _)| ok).unwrap_or(false),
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
    let hermes_targets = match settings.get("hermes.bin").map(|s| s.as_str()).unwrap_or("hermes") {
        bin => hermes::list_targets(bin).await.unwrap_or_default(),
    };
    Ok(Json(json!({
        "dependencies": deps,
        "resources": resources,
        "youtube_status": yt,
        "opencode_models": opencode_models,
        "hermes_targets": hermes_targets,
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

fn sender_allowed(settings: &HashMap<String, String>, sender: &str) -> bool {
    let sender_norm = sender.trim().to_lowercase();
    if sender_norm.is_empty() {
        return false;
    }
    let allowed = settings.get("hermes.allowed_senders").cloned().unwrap_or_default();
    let mut entries: Vec<String> = allowed.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
    if let Some(t) = settings.get("hermes.target") {
        let t = t.trim().to_lowercase();
        if !t.is_empty() {
            entries.push(t.clone());
            // Allow matching the bare display name as well as the full target.
            if let Some((_, name)) = t.split_once(':') {
                entries.push(name.to_string());
            }
        }
    }
    entries.iter().any(|e| {
        e == &sender_norm
            || sender_norm.contains(e.as_str())
            || sender_norm.split_once(':').map(|(_, n)| n == e).unwrap_or(false)
            || sender_norm.split('@').next() == Some(e.as_str())
    })
}

fn find_job_by_short(state: &AppState, short: &str) -> StudioResult<Job> {
    let jobs = state.db.list_jobs(false)?;
    let matches: Vec<Job> = jobs.into_iter().filter(|j| short_id(&j.id) == short.to_lowercase() || j.id == short).collect();
    match matches.len() {
        0 => Err(StudioError::not_found("job")),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(StudioError::validation("Short id is ambiguous")),
    }
}

/// Inbound transport endpoint. The daemon never connects to WhatsApp itself; a small user-approved
/// Hermes plugin forwards allowlisted inbound messages here. Requests from non-allowlisted senders
/// are rejected and audited.
pub async fn hermes_inbound(State(state): State<Arc<AppState>>, body: Bytes) -> ApiResult<Json<Value>> {
    let v = parse_body(&body);
    let sender = body_str(&v, "sender").or_else(|| body_str(&v, "from")).unwrap_or_default();
    let message = body_str(&v, "message").or_else(|| body_str(&v, "text")).unwrap_or_default();
    let settings = state.engine.settings();
    if !sender_allowed(&settings, &sender) {
        log(&state, None, "warn", "hermes_inbound_rejected", &format!("Rejected inbound Hermes message from non-allowlisted sender '{sender}'"), json!({"sender": sender}));
        return Err(StudioError::new("hermes_sender_not_allowed", "Sender is not on the studio allowlist").into());
    }
    let text = message.trim();
    let lower = text.to_lowercase();
    let reply = if lower == "status" || lower == "jobs" || lower == "list" {
        let jobs = state.db.list_jobs(false)?;
        if jobs.is_empty() {
            "No active jobs.".to_string()
        } else {
            let mut lines = vec!["Studio jobs:".to_string()];
            for j in jobs.iter().take(10) {
                lines.push(format!("• {} — {} — {} ({}%)", short_id(&j.id), j.display_title(), j.status, (j.progress * 100.0) as u32));
            }
            lines.join("\n")
        }
    } else if lower.starts_with("approve ") || lower.starts_with("reject ") {
        let approve = lower.starts_with("approve ");
        let parts: Vec<&str> = text.split_whitespace().collect();
        if parts.len() < 2 {
            "Usage: approve <job-short-id> [stage] or reject <job-short-id> [reason]".to_string()
        } else {
            match find_job_by_short(&state, parts[1].trim_start_matches('#')) {
                Ok(job) => {
                    let stages = state.db.list_stages(&job.id)?;
                    let awaiting = stages.iter().find(|s| s.state == "awaiting_approval").cloned();
                    let wanted_stage = parts.get(2).map(|s| s.to_string());
                    let target_stage = match (&awaiting, &wanted_stage) {
                        (Some(a), Some(w)) if StageId::parse(w).map(|x| x.id() == a.stage_id).unwrap_or(false) => Some(a.stage_id.clone()),
                        (Some(a), _) => Some(a.stage_id.clone()),
                        _ => None,
                    };
                    match target_stage {
                        Some(stage_id) => {
                            let actor = format!("whatsapp:{sender}");
                            if approve {
                                match state.engine.approve_stage(&job.id, &stage_id, &actor, None).await {
                                    Ok(_) => format!("✅ Approved {} for job {} as {}.", stage_id, short_id(&job.id), actor),
                                    Err(e) => format!("Could not approve: [{}] {}", e.code, e.message),
                                }
                            } else {
                                let reason: String = parts[2..].join(" ");
                                let fb = if reason.is_empty() || StageId::parse(&reason).is_some() { "Rejected via WhatsApp".to_string() } else { reason };
                                match state.engine.reject_stage(&job.id, &stage_id, &actor, Some(fb)).await {
                                    Ok(_) => format!("⛔ Rejected {} for job {}.", stage_id, short_id(&job.id)),
                                    Err(e) => format!("Could not reject: [{}] {}", e.code, e.message),
                                }
                            }
                        }
                        None => format!("Job {} is not waiting for approval right now.", short_id(&job.id)),
                    }
                }
                Err(e) => format!("Job not found: {}", e.message),
            }
        }
    } else if lower.starts_with("changes ") {
        let parts: Vec<&str> = text.splitn(3, ' ').collect();
        if parts.len() < 3 {
            "Usage: changes <job-short-id> <feedback>".to_string()
        } else {
            match find_job_by_short(&state, parts[1].trim_start_matches('#')) {
                Ok(job) => {
                    let stages = state.db.list_stages(&job.id)?;
                    match stages.iter().find(|s| s.state == "awaiting_approval") {
                        Some(st) => match state.engine.request_changes(&job.id, &st.stage_id, &format!("whatsapp:{sender}"), parts[2]).await {
                            Ok(_) => format!("✏️ Changes requested for {} on job {}.", st.stage_id, short_id(&job.id)),
                            Err(e) => format!("Could not request changes: [{}] {}", e.code, e.message),
                        },
                        None => format!("Job {} is not waiting for approval right now.", short_id(&job.id)),
                    }
                }
                Err(e) => format!("Job not found: {}", e.message),
            }
        }
    } else {
        "Studio commands:\nstatus — list jobs\napprove <job-id> [stage]\nreject <job-id> [reason]\nchanges <job-id> <feedback>\nNote: final publishing approval can also be granted with `approve <job-id>` while that stage is waiting.".to_string()
    };
    log(&state, None, "info", "hermes_inbound_processed", &format!("Inbound Hermes command from {sender}: {}", text.chars().take(120).collect::<String>()), json!({"sender": sender}));
    let bin = settings.get("hermes.bin").cloned().unwrap_or_else(|| "hermes".into());
    let target = body_str(&v, "reply_to").unwrap_or_else(|| sender.clone());
    if settings.get("hermes.enabled").map(|s| s == "true").unwrap_or(false) && !target.is_empty() {
        let _ = hermes::send_message(&bin, &target, &reply).await;
    }
    Ok(Json(json!({"ok": true, "reply": reply})))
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
        .route("/api/opencode/models", get(opencode_models))
        .route("/api/backup", post(backup))
        .route("/api/maintenance/cleanup", post(maintenance_cleanup))
        .route("/api/shutdown", post(shutdown))
}
