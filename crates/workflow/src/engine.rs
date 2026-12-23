use crate::approval::{
    approval_is_current, collect_bound_items, invalidate_approvals_for_artifact, invalidate_approvals_from,
    latest_valid_final_approval,
};
use crate::executors::{self, ExecContext};
use crate::scheduler;
use crate::PendingArtifact;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use studio_core::models::*;
use studio_core::stages::*;
use studio_core::util::{new_id, now_rfc3339, sanitize_filename, sha256_bytes, sha256_file, sha256_str, short_id};
use studio_core::{AppPaths, StudioError, StudioResult};
use studio_db::Database;
use studio_integrations::hermes;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Default)]
pub struct CreateJobRequest {
    pub topic: String,
    pub description: String,
    pub categories: Vec<String>,
    pub source_urls: Vec<String>,
    pub asset_urls: Vec<String>,
    pub approval_profile: Option<String>,
    pub sensitive: Option<bool>,
    pub engine_mode: Option<String>,
    pub resolution: Option<String>,
    pub voice_persona_id: Option<String>,
    pub stage_config: Option<Value>,
}

enum StageFlow {
    Continue,
    Stop,
}

pub struct Engine {
    pub paths: AppPaths,
    pub db: Arc<Database>,
    tasks: Mutex<HashMap<String, JoinHandle<()>>>,
    action_lock: tokio::sync::Mutex<()>,
    shutdown: AtomicBool,
}

impl Engine {
    pub fn new(paths: AppPaths, db: Arc<Database>) -> Arc<Self> {
        Arc::new(Self {
            paths,
            db,
            tasks: Mutex::new(HashMap::new()),
            action_lock: tokio::sync::Mutex::new(()),
            shutdown: AtomicBool::new(false),
        })
    }

    pub fn settings(&self) -> HashMap<String, String> {
        self.db.all_settings().unwrap_or_default()
    }

    /// Resolve the effective configuration for a job from its pinned snapshot. Values present in
    /// the snapshot are authoritative for every stage; legacy jobs without a full snapshot fall
    /// back to current settings only for keys that were never captured.
    pub fn effective_settings(&self, job: &Job) -> HashMap<String, String> {
        let mut map = self.settings();
        map.remove("api-token");
        if let Some(obj) = job.settings_snapshot.as_object() {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    map.insert(k.clone(), s.to_string());
                } else if v.is_boolean() || v.is_number() {
                    map.insert(k.clone(), v.to_string());
                }
            }
        }
        map.insert("engine.mode".into(), job.engine_mode.clone());
        map
    }

    /// Mode-aware storage dirs for a job (simulated test runs live in `test-runs` namespaces).
    fn job_tmp_dir(&self, job: &Job) -> std::path::PathBuf {
        self.paths.job_tmp_dir_for_mode(&job.id, &job.engine_mode)
    }

    pub fn setting(&self, key: &str, default: &str) -> String {
        self.db
            .get_setting(key)
            .ok()
            .flatten()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| default.to_string())
    }

    pub async fn start(self: &Arc<Self>) {
        self.recover_jobs().await;
        let engine = self.clone();
        tokio::spawn(async move {
            scheduler::scheduler_loop(engine).await;
        });
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let mut tasks = self.tasks.lock().unwrap();
        for (_, handle) in tasks.drain() {
            handle.abort();
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    fn log(&self, job_id: Option<&str>, stage_id: Option<&str>, level: &str, event: &str, message: &str, data: Value) {
        let _ = self.db.log_activity(job_id, stage_id, level, event, message, data);
    }

    pub fn spawn_job(self: &Arc<Self>, job_id: &str) {
        if self.is_shutting_down() {
            return;
        }
        let mut tasks = self.tasks.lock().unwrap();
        if let Some(handle) = tasks.get(job_id) {
            if !handle.is_finished() {
                return;
            }
        }
        let engine = self.clone();
        let id = job_id.to_string();
        let handle = tokio::spawn(async move {
            engine.run_job_loop(id).await;
        });
        tasks.insert(job_id.to_string(), handle);
    }

    async fn recover_jobs(self: &Arc<Self>) {
        let now = now_rfc3339();
        let jobs = match self.db.jobs_in_states(&["running"]) {
            Ok(j) => j,
            Err(e) => {
                tracing::error!("recovery: failed to list jobs: {e}");
                return;
            }
        };
        let mut recovered = Vec::new();
        for mut job in jobs {
            if job.archived {
                continue;
            }
            // Any stage that was running when the daemon stopped is reset to pending. Completed
            // stages and their checkpoints/artifacts are left untouched.
            if let Ok(stages) = self.db.list_stages(&job.id) {
                for mut stage in stages {
                    if stage.state == StageState::Running.as_str() {
                        stage.state = StageState::Pending.as_str().into();
                        stage.progress = 0.0;
                        stage.error_code = None;
                        stage.error_message = None;
                        stage.guidance = None;
                        stage.updated_at = now.clone();
                        let _ = self.db.update_stage(&stage);
                    }
                }
            }
            if let Ok(checkpoints) = self.db.list_checkpoints(&job.id) {
                for mut cp in checkpoints {
                    if cp.status == "running" {
                        cp.status = "interrupted".into();
                        cp.error_code = Some("interrupted".into());
                        cp.error_message = Some("Daemon stopped while this stage was running; checkpoint preserved for recovery".into());
                        cp.finished_at = Some(now.clone());
                        cp.retryable = true;
                        let _ = self.db.update_checkpoint(&cp);
                    }
                }
            }
            job.status = JobState::Running.as_str().into();
            job.updated_at = now.clone();
            job.error_code = None;
            job.error_message = None;
            let _ = self.db.update_job(&job);
            self.log(
                Some(&job.id),
                job.current_stage.as_deref(),
                "info",
                "job_recovered",
                "Recovered job after daemon restart; completed stages and checkpoints were preserved",
                json!({"status": job.status, "current_stage": job.current_stage}),
            );
            recovered.push(job.id);
        }
        for id in recovered {
            self.spawn_job(&id);
        }
    }

    async fn run_job_loop(self: Arc<Self>, job_id: String) {
        loop {
            if self.is_shutting_down() {
                break;
            }
            let mut job = match self.db.get_job(&job_id) {
                Ok(Some(j)) => j,
                _ => break,
            };
            let state = job.state();
            if job.archived || matches!(state, JobState::Paused | JobState::Cancelled | JobState::Failed | JobState::Completed | JobState::Archived) {
                break;
            }
            if matches!(state, JobState::WaitingApproval | JobState::WaitingManual) {
                break;
            }
            let mut stages = match self.db.list_stages(&job_id) {
                Ok(s) => s,
                Err(_) => break,
            };
            let next_idx = stages.iter().position(|s| !s.state_enum().is_terminal());
            let Some(idx) = next_idx else {
                // Everything is completed or skipped.
                job.status = JobState::Completed.as_str().into();
                job.progress = 1.0;
                job.completed_at = Some(now_rfc3339());
                job.updated_at = now_rfc3339();
                job.current_stage = None;
                job.error_code = None;
                job.error_message = None;
                let _ = self.db.update_job(&job);
                self.log(Some(&job.id), None, "info", "job_completed", "Job completed all stages", json!({"title": job.display_title()}));
                self.notify_job(&job, None, &format!("✅ Job {} completed: {}", short_id(&job.id), job.display_title()));
                break;
            };
            let stage_id = stages[idx].stage_id.clone();
            job.current_stage = Some(stage_id.clone());
            job.updated_at = now_rfc3339();
            let _ = self.db.update_job(&job);
            let mut stage = stages.remove(idx);
            let settings = self.effective_settings(&job);
            let flow = match self.process_stage(&mut job, &mut stage, &settings).await {
                Ok(f) => f,
                Err(e) => {
                    tracing::error!("stage {} for job {} failed outside executor: {}", stage.stage_id, job.id, e);
                    let _ = self.fail_stage_without_checkpoint(&mut job, &mut stage, &e);
                    StageFlow::Stop
                }
            };
            // Refresh progress after each stage.
            if let Ok(all) = self.db.list_stages(&job_id) {
                let done = all.iter().filter(|s| s.state_enum().is_terminal()).count() as f64;
                let active = all.iter().find(|s| s.state == "running").map(|s| s.progress).unwrap_or(0.0);
                let p = ((done + active) / ALL_STAGES.len() as f64).clamp(0.0, 1.0);
                if let Ok(Some(mut fresh)) = self.db.get_job(&job_id) {
                    if (fresh.progress - p).abs() > 0.001 && fresh.state() == JobState::Running {
                        fresh.progress = p;
                        fresh.updated_at = now_rfc3339();
                        let _ = self.db.update_job(&fresh);
                    }
                }
            }
            match flow {
                StageFlow::Continue => continue,
                StageFlow::Stop => break,
            }
        }
    }

    async fn fail_stage_without_checkpoint(&self, job: &mut Job, stage: &mut JobStage, e: &StudioError) -> StudioResult<()> {
        let now = now_rfc3339();
        stage.state = StageState::Failed.as_str().into();
        stage.error_code = Some(e.code.clone());
        stage.error_message = Some(e.message.clone());
        stage.guidance = e.guidance.clone();
        stage.retryable = e.retryable;
        stage.updated_at = now.clone();
        self.db.update_stage(stage)?;
        job.status = JobState::Failed.as_str().into();
        job.error_code = Some(e.code.clone());
        job.error_message = Some(e.message.clone());
        job.updated_at = now;
        self.db.update_job(job)?;
        Ok(())
    }

    fn stage_config_snapshot(&self, job: &Job, stage: StageId, settings: &HashMap<String, String>) -> Value {
        let mut keys: Vec<&str> = vec!["engine.mode"];
        match stage {
            StageId::Research => {
                keys.extend([
                    "opencode.model",
                    "opencode.allow_tools",
                    "opencode.max_tool_calls",
                    "research.timeout_seconds",
                    "research.max_sources",
                ]);
            }
            StageId::Script | StageId::Metadata => {
                keys.extend(["opencode.model", "opencode.allow_tools", "opencode.max_tool_calls", "opencode.timeout_seconds"]);
            }
            StageId::VoiceSample | StageId::Narration => {
                keys.extend(["qwen.model", "qwen.device", "qwen.dtype", "qwen.timeout_seconds"]);
            }
            StageId::Render => {
                keys.extend(["hyperframes.quality", "hyperframes.fps", "hyperframes.bin", "render.timeout_seconds"]);
            }
            StageId::HyperframePrepare | StageId::MediaPreparation => {
                keys.extend(["hyperframes.fps"]);
            }
            StageId::Metadata | StageId::Thumbnail => {
                keys.extend(["youtube.visibility", "youtube.category_id"]);
            }
            StageId::Upload | StageId::PublicationConfirmation => {
                keys.extend(["youtube.visibility", "youtube.timeout_seconds"]);
            }
            _ => {}
        }
        let mut map = serde_json::Map::new();
        for k in keys {
            if let Some(v) = settings.get(k) {
                map.insert(k.to_string(), json!(v));
            }
        }
        map.insert("job_fingerprint".into(), json!({
            "topic": job.topic,
            "description": job.description,
            "categories": job.categories,
            "source_urls": job.source_urls,
            "asset_urls": job.asset_urls,
            "resolution": job.resolution,
            "engine_mode": job.engine_mode,
            "voice_persona_name": job.voice_persona_name,
            "voice_instruct": job.voice_instruct,
            "voice_language": job.voice_language,
        }));
        if let Some(fb) = job.stage_config.get("extra") {
            map.insert("extra".into(), fb.clone());
        }
        Value::Object(map)
    }

    fn compute_input_refs(&self, job: &Job, stage: StageId) -> StudioResult<Vec<Value>> {
        let deps = stage.deps();
        let all = self.db.list_artifact_versions_for_job(&job.id)?;
        let mut latest: HashMap<String, ArtifactVersion> = HashMap::new();
        for v in all {
            latest.entry(v.artifact_id.clone()).or_insert(v);
        }
        let mut refs: Vec<Value> = latest
            .into_values()
            .filter(|v| v.source_stage_id.as_deref().map(|s| deps.iter().any(|d| d.id() == s)).unwrap_or(false))
            .map(|v| {
                json!({
                    "stage_id": v.source_stage_id,
                    "artifact_id": v.artifact_id,
                    "kind": v.kind,
                    "name": v.name,
                    "version_id": v.id,
                    "version": v.version,
                    "content_hash": v.content_hash,
                })
            })
            .collect();
        refs.sort_by(|a, b| a.to_string().cmp(&b.to_string()));
        // Live project files can change outside the database (manual Hyperframes edits).
        if stage == StageId::Render {
            if let Some(v) = self.db.latest_artifact_by_name(&job.id, "project", "hyperframe_project.json")? {
                if let Ok(meta) = serde_json::from_str::<Value>(&std::fs::read_to_string(&v.path).unwrap_or_default()) {
                    if let Some(dir) = meta.get("project_dir").and_then(|d| d.as_str()) {
                        if let Ok((hash, _)) = studio_integrations::hyperframe::hash_project_tree(Path::new(dir)) {
                            refs.push(json!({"stage_id": "live_project", "kind": "project_live", "name": "hyperframe_project_live", "version_id": null, "content_hash": hash}));
                        }
                    }
                }
            }
        }
        // Asset library files tagged for this job can change independently of artifacts.
        if matches!(stage, StageId::AssetAcquisition | StageId::HyperframePrepare | StageId::Thumbnail) {
            let job_tag = format!("job:{}", &job.id[..job.id.len().min(8)]);
            let mut assets: Vec<Value> = self
                .db
                .list_assets()?
                .into_iter()
                .filter(|a| a.tags.iter().any(|t| t == &job_tag))
                .map(|a| json!({"asset_id": a.id, "checksum": a.checksum, "path": a.path}))
                .collect();
            assets.sort_by(|a, b| a.to_string().cmp(&b.to_string()));
            if !assets.is_empty() {
                refs.push(json!({"stage_id": "asset_library", "kind": "asset_library", "name": "tagged_assets", "version_id": null, "content_hash": sha256_str(&serde_json::to_string(&assets)?)}));
            }
        }
        Ok(refs)
    }

    fn find_reusable_checkpoint(&self, job_id: &str, stage_id: &str, input_hash: &str) -> Option<Checkpoint> {
        let checkpoints = self.db.list_checkpoints(job_id).ok()?;
        for cp in checkpoints.into_iter().rev() {
            if cp.stage_id == stage_id && cp.status == "completed" && cp.input_hash.as_deref() == Some(input_hash) {
                if crate::approval::bound_items_are_current(&self.db, &cp.output_refs) {
                    return Some(cp);
                }
            }
        }
        None
    }

    fn store_artifact(
        &self,
        job_id: &str,
        stage_id: &str,
        checkpoint_id: Option<&str>,
        p: PendingArtifact,
    ) -> StudioResult<(ArtifactVersion, bool)> {
        if !p.path.is_file() {
            return Err(StudioError::new("artifact_missing", format!("Stage did not produce expected file {}", p.path.display())));
        }
        let content_hash = sha256_file(&p.path)?;
        let size = std::fs::metadata(&p.path)?.len() as i64;
        let art = self.db.get_or_create_artifact(job_id, &p.kind, &p.name)?;
        if let Some(latest) = self.db.latest_artifact_version(&art.id)? {
            if latest.content_hash == content_hash && Path::new(&latest.path).is_file() {
                let _ = std::fs::remove_file(&p.path);
                return Ok((latest, false));
            }
        }
        let version = self.db.next_version_number(&art.id)?;
        let mode = self.db.get_job(job_id).ok().flatten().map(|j| j.engine_mode).unwrap_or_else(|| "live".into());
        let dir = self.paths.job_dir_for_mode(job_id, &mode).join(&art.id).join(format!("v{version}"));
        std::fs::create_dir_all(&dir)?;
        let filename = sanitize_filename(
            p.path.file_name().and_then(|s| s.to_str()).unwrap_or(&p.name),
        );
        let target = dir.join(&filename);
        if target.exists() {
            let _ = std::fs::remove_file(&target);
        }
        if std::fs::rename(&p.path, &target).is_err() {
            std::fs::copy(&p.path, &target)?;
            let _ = std::fs::remove_file(&p.path);
        }
        let v = ArtifactVersion {
            id: new_id("ver"),
            artifact_id: art.id.clone(),
            job_id: job_id.to_string(),
            kind: art.kind.clone(),
            name: art.name.clone(),
            version,
            path: target.to_string_lossy().to_string(),
            content_hash: content_hash.clone(),
            size,
            mime: p.mime,
            metadata: p.metadata,
            created_by: p.created_by,
            source_stage_id: Some(stage_id.to_string()),
            checkpoint_id: checkpoint_id.map(str::to_string),
            created_at: now_rfc3339(),
        };
        self.db.insert_artifact_version(&v)?;
        let reason = format!("artifact {}/{} changed to v{}", art.kind, art.name, version);
        invalidate_approvals_for_artifact(&self.db, job_id, &art.id, &reason)?;
        Ok((v, true))
    }

    async fn process_stage(self: &Arc<Self>, job: &mut Job, stage: &mut JobStage, settings: &HashMap<String, String>) -> StudioResult<StageFlow> {
        let stage_id = StageId::parse(&stage.stage_id).ok_or_else(|| StudioError::internal("Unknown stage id"))?;
        let asset_review_human = settings.get("approval.asset_review_human").map(|s| s == "true").unwrap_or(false);
        let manual_edit_enabled = settings.get("approval.manual_edit_enabled").map(|s| s != "false").unwrap_or(true);
        let requirement = human_requirement(stage_id, job.profile(), job.sensitive, asset_review_human, manual_edit_enabled);
        let now = now_rfc3339();

        if stage_id.is_review() || stage_id == StageId::FinalPublishingApproval {
            match requirement {
                HumanRequirement::Auto => {
                    return self.auto_approve(job, stage, stage_id);
                }
                _ => {
                    stage.state = StageState::AwaitingApproval.as_str().into();
                    stage.progress = 0.0;
                    stage.updated_at = now.clone();
                    self.db.update_stage(stage)?;
                    job.status = JobState::WaitingApproval.as_str().into();
                    job.updated_at = now;
                    self.db.update_job(job)?;
                    let what = if stage_id == StageId::FinalPublishingApproval {
                        "Final publishing approval requires explicit human approval before any upload."
                    } else {
                        "Waiting for human review"
                    };
                    self.log(Some(&job.id), Some(stage_id.id()), "info", "approval_requested", what, json!({"profile": job.approval_profile, "sensitive": job.sensitive}));
                    self.notify_approval(job, stage_id).await;
                    return Ok(StageFlow::Stop);
                }
            }
        }
        if stage_id == StageId::ManualEdit {
            match requirement {
                HumanRequirement::SkipIfDisabled => {
                    stage.state = StageState::Skipped.as_str().into();
                    stage.progress = 1.0;
                    stage.completed_at = Some(now.clone());
                    stage.updated_at = now;
                    self.db.update_stage(stage)?;
                    self.log(Some(&job.id), Some(stage_id.id()), "info", "stage_skipped", "Manual edit step disabled for this profile/setting", json!({}));
                    return Ok(StageFlow::Continue);
                }
                _ => {
                    let project = self.db.latest_artifact_by_name(&job.id, "project", "hyperframe_project.json")?;
                    let project_dir = project
                        .and_then(|v| serde_json::from_str::<Value>(&std::fs::read_to_string(&v.path).unwrap_or_default()).ok())
                        .and_then(|m| m.get("project_dir").and_then(|d| d.as_str()).map(str::to_string))
                        .unwrap_or_default();
                    stage.state = StageState::AwaitingManual.as_str().into();
                    stage.progress = 0.0;
                    stage.updated_at = now.clone();
                    self.db.update_stage(stage)?;
                    job.status = JobState::WaitingManual.as_str().into();
                    job.updated_at = now;
                    self.db.update_job(job)?;
                    self.log(Some(&job.id), Some(stage_id.id()), "info", "manual_edit_requested", &format!("Optional manual edit step: project at {project_dir}. Finish editing or skip to continue."), json!({"project_dir": project_dir}));
                    self.notify_job(job, Some(stage_id.id()), &format!("✏️ Job {} is waiting at manual edit. Open the Hyperframes project, then click Finish editing (or Skip) in the studio.", short_id(&job.id)));
                    return Ok(StageFlow::Stop);
                }
            }
        }

        // Automatic stage.
        let config_snapshot = self.stage_config_snapshot(job, stage_id, settings);
        let config_hash = sha256_str(&serde_json::to_string(&config_snapshot)?);
        let input_refs = self.compute_input_refs(job, stage_id)?;
        let feedback = stage.feedback.clone();
        let input_hash = sha256_str(&serde_json::to_string(&json!({
            "config_hash": config_hash,
            "config": config_snapshot,
            "refs": input_refs,
            "feedback": feedback,
        }))?);

        if !stage.force_rerun {
            if let Some(cp) = self.find_reusable_checkpoint(&job.id, &stage.stage_id, &input_hash) {
                let now = now_rfc3339();
                stage.state = StageState::Completed.as_str().into();
                stage.input_hash = Some(input_hash.clone());
                stage.output_hash = cp.output_hash.clone();
                stage.current_checkpoint_id = Some(cp.id.clone());
                stage.progress = 1.0;
                stage.error_code = None;
                stage.error_message = None;
                stage.guidance = None;
                stage.completed_at = Some(now.clone());
                stage.updated_at = now.clone();
                self.db.update_stage(stage)?;
                self.log(Some(&job.id), Some(&stage.stage_id), "info", "stage_reused", "Inputs unchanged; reused completed checkpoint without regenerating", json!({"checkpoint_id": cp.id, "output_hash": cp.output_hash}));
                return Ok(StageFlow::Continue);
            }
        }

        let started = std::time::Instant::now();
        let attempt = stage.attempt + 1;
        let checkpoint_id = new_id("chk");
        let started_at = now_rfc3339();
        stage.attempt = attempt;
        stage.state = StageState::Running.as_str().into();
        stage.progress = 0.0;
        stage.input_hash = Some(input_hash.clone());
        stage.config_hash = Some(config_hash.clone());
        stage.current_checkpoint_id = Some(checkpoint_id.clone());
        stage.approval_id = None;
        stage.error_code = None;
        stage.error_message = None;
        stage.guidance = None;
        stage.retryable = false;
        stage.started_at = Some(started_at.clone());
        stage.completed_at = None;
        stage.updated_at = started_at.clone();
        self.db.update_stage(stage)?;
        job.status = JobState::Running.as_str().into();
        job.error_code = None;
        job.error_message = None;
        job.updated_at = started_at.clone();
        self.db.update_job(job)?;

        let checkpoint = Checkpoint {
            id: checkpoint_id.clone(),
            job_id: job.id.clone(),
            stage_id: stage.stage_id.clone(),
            attempt,
            status: "running".into(),
            input_refs: json!(input_refs),
            output_refs: json!([]),
            artifact_version_id: None,
            artifact_hash: None,
            input_hash: Some(input_hash.clone()),
            output_hash: None,
            config_snapshot: config_snapshot.clone(),
            ai_session_ref: None,
            started_at: Some(started_at.clone()),
            finished_at: None,
            duration_ms: None,
            error_code: None,
            error_message: None,
            retry_count: attempt - 1,
            retryable: false,
            approval_info: None,
            logs: String::new(),
            created_at: started_at.clone(),
        };
        self.db.create_checkpoint(&checkpoint)?;
        self.log(Some(&job.id), Some(&stage.stage_id), "info", "stage_started", &format!("Stage '{}' started (attempt {})", stage_id.label(), attempt), json!({"attempt": attempt, "input_hash": input_hash}));

        let temp_dir = self.job_tmp_dir(job).join(format!("{}-{}", stage.stage_id, attempt));
        if temp_dir.exists() {
            let _ = std::fs::remove_dir_all(&temp_dir);
        }
        std::fs::create_dir_all(&temp_dir)?;

        let db_for_progress = self.db.clone();
        let jid = job.id.clone();
        let sid = stage.stage_id.clone();
        let ordinal = stage.ordinal;
        let cid_for_progress = checkpoint_id.clone();
        // Remember the last progress state so live progress messages are written to the
        // running checkpoint only when they actually change (visible in the workspace).
        let last_progress: Arc<Mutex<(u8, String)>> = Arc::new(Mutex::new((255, String::new())));
        let progress_cb = move |pct: u8, msg: String| {
            let changed = {
                let mut last = last_progress.lock().unwrap();
                if last.0 == pct && last.1 == msg {
                    false
                } else {
                    last.0 = pct;
                    last.1 = msg.clone();
                    true
                }
            };
            if let Ok(Some(mut st)) = db_for_progress.get_stage(&jid, &sid) {
                st.progress = (pct as f64 / 100.0).clamp(0.0, 1.0);
                st.updated_at = now_rfc3339();
                let _ = db_for_progress.update_stage(&st);
                if changed && !msg.is_empty() {
                    if let Ok(Some(mut cp)) = db_for_progress.get_checkpoint(&cid_for_progress) {
                        cp.logs = msg.clone();
                        let _ = db_for_progress.update_checkpoint(&cp);
                    }
                }
                if let Ok(Some(mut j)) = db_for_progress.get_job(&jid) {
                    if j.state() == JobState::Running {
                        let base = ordinal as f64 / ALL_STAGES.len() as f64;
                        let p = base + (1.0 / ALL_STAGES.len() as f64) * st.progress;
                        if p > j.progress {
                            j.progress = p.clamp(0.0, 1.0);
                            let _ = db_for_progress.update_job(&j);
                        }
                    }
                }
            }
        };

        let ctx = ExecContext {
            paths: &self.paths,
            db: &self.db,
            settings,
            job,
            stage,
            attempt,
            temp_dir: temp_dir.clone(),
            feedback,
            progress: &progress_cb,
        };
        let exec_result = executors::execute_automatic(ctx).await;
        match exec_result {
            Ok(exec) => {
                if exec.artifacts.is_empty() {
                    let e = StudioError::new("empty_stage_output", "Stage completed without producing any artifacts");
                    let mut cp = checkpoint.clone();
                    cp.status = "failed".into();
                    cp.finished_at = Some(now_rfc3339());
                    cp.duration_ms = Some(started.elapsed().as_millis() as i64);
                    cp.error_code = Some(e.code.clone());
                    cp.error_message = Some(e.message.clone());
                    let _ = self.db.update_checkpoint(&cp);
                    self.fail_stage(job, stage, &e).await?;
                    return Ok(StageFlow::Stop);
                }
                let mut output_refs: Vec<Value> = Vec::new();
                let mut primary: Option<ArtifactVersion> = None;
                let mut logs = exec.logs.clone();
                for pending in exec.artifacts {
                    match self.store_artifact(&job.id, &stage.stage_id, Some(&checkpoint_id), pending) {
                        Ok((v, is_new)) => {
                            if !is_new {
                                logs.push_str(&format!("\nReused identical artifact version {}/{} v{}", v.kind, v.name, v.version));
                            }
                            output_refs.push(json!({
                                "artifact_id": v.artifact_id,
                                "kind": v.kind,
                                "name": v.name,
                                "version_id": v.id,
                                "version": v.version,
                                "content_hash": v.content_hash,
                                "path": v.path,
                                "size": v.size,
                                "mime": v.mime,
                            }));
                            if primary.is_none() {
                                primary = Some(v);
                            }
                        }
                        Err(e) => {
                            let mut cp = checkpoint.clone();
                            cp.status = "failed".into();
                            cp.finished_at = Some(now_rfc3339());
                            cp.duration_ms = Some(started.elapsed().as_millis() as i64);
                            cp.error_code = Some(e.code.clone());
                            cp.error_message = Some(e.message.clone());
                            cp.retryable = e.retryable;
                            cp.logs = logs.clone();
                            let _ = self.db.update_checkpoint(&cp);
                            self.fail_stage(job, stage, &e).await?;
                            return Ok(StageFlow::Stop);
                        }
                    }
                }
                let primary = primary.unwrap();
                let output_hash = sha256_str(&serde_json::to_string(&output_refs)?);
                let finished_at = now_rfc3339();
                let duration_ms = started.elapsed().as_millis() as i64;
                let mut cp = checkpoint.clone();
                cp.status = "completed".into();
                cp.output_refs = json!(output_refs);
                cp.artifact_version_id = Some(primary.id.clone());
                cp.artifact_hash = Some(primary.content_hash.clone());
                cp.output_hash = Some(output_hash.clone());
                cp.ai_session_ref = exec.ai_session_ref.clone();
                cp.finished_at = Some(finished_at.clone());
                cp.duration_ms = Some(duration_ms);
                cp.logs = logs.clone();
                self.db.update_checkpoint(&cp)?;
                stage.state = StageState::Completed.as_str().into();
                stage.progress = 1.0;
                stage.output_hash = Some(output_hash.clone());
                stage.current_checkpoint_id = Some(checkpoint_id.clone());
                stage.force_rerun = false;
                stage.error_code = None;
                stage.error_message = None;
                stage.guidance = None;
                stage.completed_at = Some(finished_at.clone());
                stage.updated_at = finished_at.clone();
                self.db.update_stage(stage)?;

                // Update denormalized job fields used by the dashboard.
                if stage_id == StageId::Metadata {
                    if let Some(meta_v) = self.db.latest_artifact_by_name(&job.id, "metadata", "metadata.json")? {
                        if let Ok(m) = serde_json::from_str::<Value>(&std::fs::read_to_string(&meta_v.path).unwrap_or_default()) {
                            if let Some(t) = m.get("title").and_then(|t| t.as_str()) {
                                job.title = Some(t.to_string());
                            }
                        }
                    }
                }
                if stage_id == StageId::Upload || stage_id == StageId::PublicationConfirmation {
                    if let Some(rv) = self.db.latest_artifact_by_name(&job.id, "publish", "upload_receipt.json")? {
                        if let Ok(r) = serde_json::from_str::<Value>(&std::fs::read_to_string(&rv.path).unwrap_or_default()) {
                            if let Some(vid) = r.get("video_id").and_then(|v| v.as_str()) {
                                job.youtube_video_id = Some(vid.to_string());
                            }
                        }
                    }
                }
                job.updated_at = finished_at;
                self.db.update_job(job)?;
                self.log(
                    Some(&job.id),
                    Some(&stage.stage_id),
                    "info",
                    "stage_completed",
                    &format!("Stage '{}' completed", stage_id.label()),
                    json!({"duration_ms": duration_ms, "output_hash": output_hash, "artifacts": output_refs, "ai_session_ref": exec.ai_session_ref, "logs": logs.chars().rev().take(1500).collect::<String>().chars().rev().collect::<String>()}),
                );
                let _ = std::fs::remove_dir_all(&temp_dir);
                Ok(StageFlow::Continue)
            }
            Err(e) => {
                let mut cp = checkpoint.clone();
                cp.status = "failed".into();
                cp.finished_at = Some(now_rfc3339());
                cp.duration_ms = Some(started.elapsed().as_millis() as i64);
                cp.error_code = Some(e.code.clone());
                cp.error_message = Some(e.message.clone());
                cp.retryable = e.retryable;
                cp.logs = format!("{:?}", e);
                let _ = self.db.update_checkpoint(&cp);
                self.fail_stage(job, stage, &e).await?;
                let _ = std::fs::remove_dir_all(&temp_dir);
                Ok(StageFlow::Stop)
            }
        }
    }

    async fn fail_stage(&self, job: &mut Job, stage: &mut JobStage, e: &StudioError) -> StudioResult<()> {
        let now = now_rfc3339();
        stage.state = StageState::Failed.as_str().into();
        stage.error_code = Some(e.code.clone());
        stage.error_message = Some(e.message.clone());
        stage.guidance = e.guidance.clone();
        stage.retryable = e.retryable;
        stage.updated_at = now.clone();
        self.db.update_stage(stage)?;
        job.status = JobState::Failed.as_str().into();
        job.error_code = Some(e.code.clone());
        job.error_message = Some(e.message.clone());
        job.updated_at = now;
        self.db.update_job(job)?;
        self.log(
            Some(&job.id),
            Some(&stage.stage_id),
            "error",
            "stage_failed",
            &format!("Stage '{}' failed: {}", stage.stage_id, e.message),
            json!({"code": e.code, "retryable": e.retryable, "guidance": e.guidance}),
        );
        self.notify_job(job, Some(&stage.stage_id), &format!(
            "⚠️ Job {} failed at {}: [{}] {}{}\nRetry the stage in the studio after resolving the issue.",
            short_id(&job.id),
            stage.stage_id,
            e.code,
            e.message.chars().take(300).collect::<String>(),
            e.guidance.as_ref().map(|g| format!("\nGuidance: {g}")).unwrap_or_default()
        ));
        Ok(())
    }

    fn auto_approve(&self, job: &mut Job, stage: &mut JobStage, stage_id: StageId) -> StudioResult<StageFlow> {
        let now = now_rfc3339();
        let bound = collect_bound_items(&self.db, &job.id, stage_id)?;
        if bound.is_empty() {
            return Err(StudioError::new("approval_artifacts_missing", "No artifacts available to review").retryable(true));
        }
        let approval_id = new_id("apr");
        let checkpoint_id = new_id("chk");
        let first = &bound[0];
        let approval = Approval {
            id: approval_id.clone(),
            job_id: job.id.clone(),
            stage_id: stage_id.id().to_string(),
            decision: "approved".into(),
            artifact_id: first.get("artifact_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version_id: first.get("version_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version: first.get("version").and_then(|v| v.as_i64()),
            artifact_hash: first.get("content_hash").and_then(|v| v.as_str()).map(str::to_string),
            bound_items: json!(bound),
            actor: "system:auto".into(),
            feedback: None,
            created_at: now.clone(),
            invalidated_at: None,
            invalidation_reason: None,
        };
        self.db.insert_approval(&approval)?;
        let approval_doc = json!({
            "stage": stage_id.id(),
            "decision": "approved",
            "actor": "system:auto",
            "bound_items": bound,
            "approval_id": approval_id,
            "created_at": now,
            "note": "Automatically approved by the configured approval profile. Final publishing approval is never automatic."
        });
        let path = self.job_tmp_dir(job).join(format!("{}-{}-approval.json", stage_id.id(), checkpoint_id));
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, serde_json::to_string_pretty(&approval_doc)?)?;
        let (ver, _) = self.store_artifact(
            &job.id,
            stage_id.id(),
            Some(&checkpoint_id),
            PendingArtifact {
                kind: "approval".into(),
                name: format!("{}_approval.json", stage_id.id()),
                path,
                mime: "application/json".into(),
                metadata: json!({"actor": "system:auto", "decision": "approved", "bound_items": bound}),
                created_by: "system:auto".into(),
            },
        )?;
        let output_refs = json!([{
            "artifact_id": ver.artifact_id, "kind": ver.kind, "name": ver.name, "version_id": ver.id,
            "version": ver.version, "content_hash": ver.content_hash, "path": ver.path, "size": ver.size, "mime": ver.mime
        }]);
        let input_hash = sha256_str(&serde_json::to_string(&bound)?);
        let output_hash = sha256_str(&serde_json::to_string(&output_refs)?);
        let started = now_rfc3339();
        let cp = Checkpoint {
            id: checkpoint_id.clone(),
            job_id: job.id.clone(),
            stage_id: stage_id.id().to_string(),
            attempt: stage.attempt + 1,
            status: "completed".into(),
            input_refs: json!(bound),
            output_refs,
            artifact_version_id: Some(ver.id.clone()),
            artifact_hash: Some(ver.content_hash.clone()),
            input_hash: Some(input_hash.clone()),
            output_hash: Some(output_hash.clone()),
            config_snapshot: json!({"approval_policy": {"profile": job.approval_profile, "sensitive": job.sensitive, "actor": "system:auto"}}),
            ai_session_ref: None,
            started_at: Some(started.clone()),
            finished_at: Some(started.clone()),
            duration_ms: Some(0),
            error_code: None,
            error_message: None,
            retry_count: 0,
            retryable: false,
            approval_info: Some(json!({"approval_id": approval_id, "decision": "approved", "actor": "system:auto", "bound_items": bound})),
            logs: "Auto-approved by profile policy".into(),
            created_at: started.clone(),
        };
        self.db.create_checkpoint(&cp)?;
        stage.attempt += 1;
        stage.state = StageState::Completed.as_str().into();
        stage.progress = 1.0;
        stage.input_hash = Some(input_hash);
        stage.output_hash = Some(output_hash);
        stage.current_checkpoint_id = Some(checkpoint_id);
        stage.approval_id = Some(approval_id);
        stage.completed_at = Some(started.clone());
        stage.updated_at = started.clone();
        stage.error_code = None;
        stage.error_message = None;
        stage.guidance = None;
        self.db.update_stage(stage)?;
        self.log(Some(&job.id), Some(stage_id.id()), "info", "stage_auto_approved", &format!("Review '{}' auto-approved by policy", stage_id.label()), json!({"actor": "system:auto", "approval_id": approval.id}));
        Ok(StageFlow::Continue)
    }

    // ---------------- job creation ----------------
    pub fn create_job(self: &Arc<Self>, req: CreateJobRequest) -> StudioResult<Job> {
        let topic = req.topic.trim().to_string();
        if topic.is_empty() {
            return Err(StudioError::validation("Topic is required"));
        }
        if topic.chars().count() > 300 {
            return Err(StudioError::validation("Topic must be 300 characters or fewer"));
        }
        for url in req.source_urls.iter().chain(req.asset_urls.iter()) {
            studio_integrations::assets::validate_url(url)?;
        }
        let settings = self.settings();
        let default_profile = settings.get("approval.default_profile").cloned().unwrap_or_else(|| "balanced".into());
        let mut approval_profile = req.approval_profile.clone().unwrap_or(default_profile);
        if ApprovalProfile::parse(&approval_profile).is_none() {
            return Err(StudioError::validation("approval_profile must be strict, balanced, or autonomous"));
        }
        let mode = req.engine_mode.clone().unwrap_or_else(|| settings.get("engine.mode").cloned().unwrap_or_else(|| "live".into()));
        if mode != "live" && mode != "simulated" {
            return Err(StudioError::validation("engine_mode must be live or simulated"));
        }
        let resolution = req.resolution.clone().unwrap_or_else(|| "landscape".into());
        if !["landscape", "portrait", "square"].contains(&resolution.as_str()) {
            return Err(StudioError::validation("resolution must be landscape, portrait, or square"));
        }
        let keywords = settings.get("sensitive.keywords").cloned().unwrap_or_default();
        let sensitive = req.sensitive.unwrap_or(false)
            || studio_integrations::system::detect_sensitive(&topic, &req.description, &keywords);
        if sensitive {
            // Sensitive topics always run under Strict review rules.
            approval_profile = "strict".into();
        }
        let personas = self.db.list_personas()?;
        let persona = match &req.voice_persona_id {
            Some(id) if !id.trim().is_empty() => personas
                .iter()
                .find(|p| p.id == *id)
                .cloned()
                .ok_or_else(|| StudioError::validation("Selected voice persona does not exist"))?,
            _ => personas
                .iter()
                .find(|p| p.is_default)
                .or_else(|| personas.first())
                .cloned()
                .ok_or_else(|| StudioError::validation("No voice persona exists; create one first"))?,
        };
        let mut voice_profile = persona.profile();
        if voice_profile.model.trim().is_empty() {
            voice_profile.model = settings.get("qwen.model").cloned().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign".into());
        }
        if voice_profile.model_revision.trim().is_empty() {
            voice_profile.model_revision = studio_integrations::qwen::local_model_revision(&voice_profile.model).unwrap_or_default();
        }
        let mut pinned_persona = persona.clone();
        if pinned_persona.approved_at.is_none() || pinned_persona.approved_by.is_none() {
            let now_approval = now_rfc3339();
            pinned_persona.approved_at = Some(now_approval.clone());
            pinned_persona.approved_by = Some("local-user".into());
            pinned_persona.model_revision = voice_profile.model_revision.clone();
            pinned_persona.speed = voice_profile.speed;
            pinned_persona.updated_at = now_approval.clone();
            voice_profile.approved_at = pinned_persona.approved_at.clone();
            voice_profile.approved_by = pinned_persona.approved_by.clone();
            let _ = self.db.update_persona(&pinned_persona);
            self.log(None, None, "info", "voice_profile_pinned", &format!("Voice profile '{}' pinned and approved for production {}", voice_profile.persona_name, voice_profile.model), json!({"persona_id": voice_profile.persona_id, "model": voice_profile.model, "model_revision": voice_profile.model_revision, "approved_by": voice_profile.approved_by}));
        }
        // Live productions must use an explicitly chosen OpenCode model. Never fall back to
        // OpenCode's own default model silently.
        let selected_live_model = if mode == "live" {
            Some(crate::executors::validate_selected_opencode_model(
                settings.get("opencode.model").map(String::as_str),
                &settings,
            )?)
        } else {
            None
        };
        let id = new_id("job");
        let now = now_rfc3339();
        let mut stage_config = req.stage_config.clone().unwrap_or_else(|| json!({}));
        if !stage_config.is_object() {
            stage_config = json!({});
        }
        if stage_config.get("skipped_stages").is_none() {
            stage_config["skipped_stages"] = json!([]);
        }
        let skipped: Vec<String> = stage_config
            .get("skipped_stages")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let mut stages = Vec::new();
        let mut skip_upload = false;
        for (ord, sid) in ALL_STAGES.iter().enumerate() {
            let mut state = StageState::Pending.as_str().to_string();
            if skipped.iter().any(|s| s == sid.id()) {
                let allowed = sid.skippable() && !(sensitive && sid.is_review());
                if allowed {
                    if *sid == StageId::Upload {
                        skip_upload = true;
                    }
                    state = StageState::Skipped.as_str().to_string();
                }
            }
            if skip_upload && *sid == StageId::PublicationConfirmation {
                state = StageState::Skipped.as_str().to_string();
            }
            stages.push(JobStage {
                job_id: id.clone(),
                stage_id: sid.id().to_string(),
                ordinal: ord as i64,
                state,
                attempt: 0,
                progress: 0.0,
                input_hash: None,
                output_hash: None,
                config_hash: None,
                current_checkpoint_id: None,
                approval_id: None,
                error_code: None,
                error_message: None,
                guidance: None,
                retryable: false,
                feedback: None,
                force_rerun: false,
                started_at: None,
                completed_at: None,
                updated_at: now.clone(),
            });
        }
        let categories = if req.categories.is_empty() { vec!["general".to_string()] } else { req.categories.clone() };
        // Pin the complete effective configuration plus the approved voice voice_profile at job
        // creation. Stages resolve settings from this snapshot so later global settings changes
        // never silently alter an in-flight production, and simulated runs carry no live config.
        let mut snap_map = serde_json::Map::new();
        for (k, v) in &settings {
            if k == "api-token" {
                continue;
            }
            snap_map.insert(k.clone(), json!(v));
        }
        snap_map.insert("engine.mode".into(), json!(mode));
        snap_map.insert(
            "opencode.model".into(),
            json!(selected_live_model.clone().or_else(|| settings.get("opencode.model").map(|s| s.trim().to_string()).filter(|s| !s.is_empty()))),
        );
        snap_map.insert("qwen.model".into(), json!(voice_profile.model));
        snap_map.insert("voice_profile".into(), serde_json::to_value(&voice_profile)?);
        snap_map.insert("test_run".into(), json!(mode == "simulated"));
        let snapshot = Value::Object(snap_map);
        let job = Job {
            id: id.clone(),
            topic: topic.clone(),
            description: req.description.trim().to_string(),
            categories,
            source_urls: req.source_urls.clone(),
            asset_urls: req.asset_urls.clone(),
            approval_profile: approval_profile.clone(),
            sensitive,
            engine_mode: mode.clone(),
            resolution,
            voice_persona_id: Some(persona.id.clone()),
            voice_persona_name: persona.name.clone(),
            voice_instruct: persona.instruct.clone(),
            voice_language: persona.language.clone(),
            status: JobState::Running.as_str().into(),
            current_stage: Some(StageId::JobCreation.id().to_string()),
            stage_config,
            settings_snapshot: snapshot,
            created_at: now.clone(),
            updated_at: now.clone(),
            started_at: Some(now.clone()),
            completed_at: None,
            archived: false,
            error_code: None,
            error_message: None,
            progress: 0.0,
            youtube_video_id: None,
            title: None,
        };
        self.db.create_job(&job, &stages)?;
        self.log(Some(&id), Some("job_creation"), "info", "job_created", &format!("Job created: {topic}"), json!({
            "voice_profile": voice_profile, "sensitive": sensitive, "engine_mode": mode, "voice_persona": persona.name,
            "source_urls": req.source_urls.len(), "asset_urls": req.asset_urls.len(), "resolution": job.resolution,
            "test_run": mode == "simulated"
        }));
        if sensitive {
            self.log(Some(&id), None, "warn", "sensitive_topic_detected", "Sensitive topic detected: Strict approval rules enforced for all reviews", json!({}));
        }
        self.spawn_job(&id);
        Ok(job)
    }

    // ---------------- approvals ----------------
    pub async fn approve_stage(self: &Arc<Self>, job_id: &str, stage_id_str: &str, actor: &str, feedback: Option<String>) -> StudioResult<Job> {
        let _guard = self.action_lock.lock().await;
        let mut job = self.db.require_job(job_id)?;
        if job.archived {
            return Err(StudioError::validation("Archived jobs cannot be approved; restore the job first"));
        }
        let mut stage = self.db.get_stage(job_id, stage_id_str)?.ok_or_else(|| StudioError::not_found("stage"))?;
        let stage_id = StageId::parse(stage_id_str).ok_or_else(|| StudioError::validation("Unknown stage"))?;
        if !(stage_id.is_review() || stage_id == StageId::FinalPublishingApproval) {
            return Err(StudioError::validation("This stage is not an approval stage"));
        }
        if stage.state != StageState::AwaitingApproval.as_str() {
            return Err(StudioError::validation(format!("Stage is '{}', not awaiting approval", stage.state)));
        }
        let actor = if actor.trim().is_empty() { "local-user" } else { actor.trim() };
        if actor.starts_with("system:") {
            return Err(StudioError::validation("Human approval must come from a human actor"));
        }
        let bound = collect_bound_items(&self.db, job_id, stage_id)?;
        if bound.is_empty() {
            return Err(StudioError::new("approval_artifacts_missing", "No current artifacts are available to bind this approval to"));
        }
        let now = now_rfc3339();
        let approval_id = new_id("apr");
        let checkpoint_id = new_id("chk");
        let first = &bound[0];
        let approval = Approval {
            id: approval_id.clone(),
            job_id: job_id.to_string(),
            stage_id: stage_id.id().to_string(),
            decision: "approved".into(),
            artifact_id: first.get("artifact_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version_id: first.get("version_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version: first.get("version").and_then(|v| v.as_i64()),
            artifact_hash: first.get("content_hash").and_then(|v| v.as_str()).map(str::to_string),
            bound_items: json!(bound),
            actor: actor.to_string(),
            feedback: feedback.clone().filter(|f| !f.trim().is_empty()),
            created_at: now.clone(),
            invalidated_at: None,
            invalidation_reason: None,
        };
        self.db.insert_approval(&approval)?;
        let doc = json!({
            "stage": stage_id.id(),
            "decision": "approved",
            "actor": actor,
            "feedback": feedback,
            "bound_items": bound,
            "approval_id": approval_id,
            "created_at": now,
            "note": if stage_id == StageId::FinalPublishingApproval { "Explicit human approval bound to the exact video, metadata and thumbnail versions." } else { "Human review approval bound to exact artifact versions." }
        });
        let path = self.paths.job_tmp_dir_for_mode(job_id, &job.engine_mode).join(format!("{}-{}-approval.json", stage_id.id(), checkpoint_id));
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, serde_json::to_string_pretty(&doc)?)?;
        let (ver, _) = self.store_artifact(
            job_id,
            stage_id.id(),
            Some(&checkpoint_id),
            PendingArtifact {
                kind: "approval".into(),
                name: format!("{}_approval.json", stage_id.id()),
                path,
                mime: "application/json".into(),
                metadata: json!({"actor": actor, "decision": "approved", "bound_items": bound, "feedback": feedback}),
                created_by: actor.to_string(),
            },
        )?;
        let output_refs = json!([{
            "artifact_id": ver.artifact_id, "kind": ver.kind, "name": ver.name, "version_id": ver.id,
            "version": ver.version, "content_hash": ver.content_hash, "path": ver.path, "size": ver.size, "mime": ver.mime
        }]);
        let input_hash = sha256_str(&serde_json::to_string(&bound)?);
        let output_hash = sha256_str(&serde_json::to_string(&output_refs)?);
        let cp = Checkpoint {
            id: checkpoint_id.clone(),
            job_id: job_id.to_string(),
            stage_id: stage_id.id().to_string(),
            attempt: stage.attempt + 1,
            status: "completed".into(),
            input_refs: json!(bound),
            output_refs,
            artifact_version_id: Some(ver.id.clone()),
            artifact_hash: Some(ver.content_hash.clone()),
            input_hash: Some(input_hash.clone()),
            output_hash: Some(output_hash.clone()),
            config_snapshot: json!({"approval_policy": {"profile": job.approval_profile, "sensitive": job.sensitive, "actor": actor}}),
            ai_session_ref: None,
            started_at: Some(now.clone()),
            finished_at: Some(now.clone()),
            duration_ms: Some(0),
            error_code: None,
            error_message: None,
            retry_count: 0,
            retryable: false,
            approval_info: Some(json!({"approval_id": approval_id, "decision": "approved", "actor": actor, "feedback": feedback, "bound_items": bound})),
            logs: format!("Approved by {actor}"),
            created_at: now.clone(),
        };
        self.db.create_checkpoint(&cp)?;
        stage.attempt += 1;
        stage.state = StageState::Completed.as_str().into();
        stage.progress = 1.0;
        stage.input_hash = Some(input_hash);
        stage.output_hash = Some(output_hash);
        stage.current_checkpoint_id = Some(checkpoint_id);
        stage.approval_id = Some(approval_id.clone());
        stage.error_code = None;
        stage.error_message = None;
        stage.guidance = None;
        stage.completed_at = Some(now.clone());
        stage.updated_at = now.clone();
        self.db.update_stage(&stage)?;
        job.status = JobState::Running.as_str().into();
        job.error_code = None;
        job.error_message = None;
        job.current_stage = Some(stage_id.id().to_string());
        job.updated_at = now;
        self.db.update_job(&job)?;
        self.log(Some(job_id), Some(stage_id.id()), "info", "approval_granted", &format!("{} approved by {actor}", stage_id.label()), json!({"approval_id": approval_id, "bound_items": bound, "feedback": feedback}));
        if stage_id == StageId::FinalPublishingApproval {
            self.notify_job(&job, Some(stage_id.id()), &format!("✅ Final publishing approval recorded for job {} by {}. Upload stage is now authorized for the exact approved versions.", short_id(job_id), actor));
        }
        self.spawn_job(job_id);
        Ok(job)
    }

    pub async fn request_changes(self: &Arc<Self>, job_id: &str, stage_id_str: &str, actor: &str, feedback: &str) -> StudioResult<Job> {
        let _guard = self.action_lock.lock().await;
        let feedback = feedback.trim();
        if feedback.is_empty() {
            return Err(StudioError::validation("Feedback is required when requesting changes"));
        }
        let mut job = self.db.require_job(job_id)?;
        let stage = self.db.get_stage(job_id, stage_id_str)?.ok_or_else(|| StudioError::not_found("stage"))?;
        let stage_id = StageId::parse(stage_id_str).ok_or_else(|| StudioError::validation("Unknown stage"))?;
        if !(stage_id.is_review() || stage_id == StageId::FinalPublishingApproval) {
            return Err(StudioError::validation("Request changes is only valid on review stages or the final publishing approval"));
        }
        if stage.state != StageState::AwaitingApproval.as_str() {
            return Err(StudioError::validation(format!("Stage is '{}', not awaiting approval", stage.state)));
        }
        let actor = if actor.trim().is_empty() { "local-user" } else { actor.trim() };
        if actor.starts_with("system:") {
            return Err(StudioError::validation("Human changes request must come from a human actor"));
        }
        let target = stage_id.revision_target().unwrap_or(stage_id);
        let target_ord = target.ordinal();
        let now = now_rfc3339();
        invalidate_approvals_from(&self.db, job_id, target_ord, &format!("changes requested at {}", stage_id.id()))?;
        let bound = collect_bound_items(&self.db, job_id, stage_id).unwrap_or_default();
        let first = bound.first().cloned().unwrap_or(Value::Null);
        let approval = Approval {
            id: new_id("apr"),
            job_id: job_id.to_string(),
            stage_id: stage_id.id().to_string(),
            decision: "changes_requested".into(),
            artifact_id: first.get("artifact_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version_id: first.get("version_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version: first.get("version").and_then(|v| v.as_i64()),
            artifact_hash: first.get("content_hash").and_then(|v| v.as_str()).map(str::to_string),
            bound_items: json!(bound),
            actor: actor.to_string(),
            feedback: Some(feedback.to_string()),
            created_at: now.clone(),
            invalidated_at: None,
            invalidation_reason: None,
        };
        self.db.insert_approval(&approval)?;
        let stages = self.db.list_stages(job_id)?;
        for mut s in stages {
            if s.ordinal >= target_ord {
                s.state = StageState::Pending.as_str().into();
                s.progress = 0.0;
                s.approval_id = None;
                s.error_code = None;
                s.error_message = None;
                s.guidance = None;
                s.retryable = false;
                s.force_rerun = false;
                s.current_checkpoint_id = None;
                s.started_at = None;
                s.completed_at = None;
                s.feedback = if s.stage_id == target.id() { Some(feedback.to_string()) } else { None };
                s.updated_at = now.clone();
                self.db.update_stage(&s)?;
            }
        }
        job.status = JobState::Running.as_str().into();
        job.error_code = None;
        job.error_message = None;
        job.current_stage = Some(target.id().to_string());
        job.completed_at = None;
        job.updated_at = now.clone();
        self.db.update_job(&job)?;
        self.log(Some(job_id), Some(stage_id.id()), "info", "changes_requested", &format!("Changes requested by {actor}; regenerating from '{}'", target.label()), json!({"feedback": feedback, "revision_target": target.id(), "approval_id": approval.id}));
        self.spawn_job(job_id);
        Ok(job)
    }

    pub async fn reject_stage(self: &Arc<Self>, job_id: &str, stage_id_str: &str, actor: &str, feedback: Option<String>) -> StudioResult<Job> {
        let _guard = self.action_lock.lock().await;
        let mut job = self.db.require_job(job_id)?;
        let mut stage = self.db.get_stage(job_id, stage_id_str)?.ok_or_else(|| StudioError::not_found("stage"))?;
        let stage_id = StageId::parse(stage_id_str).ok_or_else(|| StudioError::validation("Unknown stage"))?;
        if !(stage_id.is_review() || stage_id == StageId::FinalPublishingApproval) {
            return Err(StudioError::validation("This stage is not an approval stage"));
        }
        if stage.state != StageState::AwaitingApproval.as_str() {
            return Err(StudioError::validation(format!("Stage is '{}', not awaiting approval", stage.state)));
        }
        let actor = if actor.trim().is_empty() { "local-user" } else { actor.trim() };
        if actor.starts_with("system:") {
            return Err(StudioError::validation("Human rejection must come from a human actor"));
        }
        let now = now_rfc3339();
        let bound = collect_bound_items(&self.db, job_id, stage_id).unwrap_or_default();
        let first = bound.first().cloned().unwrap_or(Value::Null);
        let approval = Approval {
            id: new_id("apr"),
            job_id: job_id.to_string(),
            stage_id: stage_id.id().to_string(),
            decision: "rejected".into(),
            artifact_id: first.get("artifact_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version_id: first.get("version_id").and_then(|v| v.as_str()).map(str::to_string),
            artifact_version: first.get("version").and_then(|v| v.as_i64()),
            artifact_hash: first.get("content_hash").and_then(|v| v.as_str()).map(str::to_string),
            bound_items: json!(bound),
            actor: actor.to_string(),
            feedback: feedback.clone().filter(|f| !f.trim().is_empty()),
            created_at: now.clone(),
            invalidated_at: None,
            invalidation_reason: None,
        };
        self.db.insert_approval(&approval)?;
        invalidate_approvals_from(&self.db, job_id, stage_id.ordinal(), &format!("rejected at {}", stage_id.id()))?;
        stage.state = StageState::Rejected.as_str().into();
        stage.error_code = Some("review_rejected".into());
        stage.error_message = Some(feedback.clone().unwrap_or_else(|| "Rejected by reviewer".into()));
        stage.updated_at = now.clone();
        self.db.update_stage(&stage)?;
        job.status = JobState::Cancelled.as_str().into();
        job.error_code = Some("review_rejected".into());
        job.error_message = Some(format!("{} rejected by {}", stage_id.label(), actor));
        job.updated_at = now;
        self.db.update_job(&job)?;
        self.log(Some(job_id), Some(stage_id.id()), "warn", "review_rejected", &format!("{} rejected by {actor}; job cancelled", stage_id.label()), json!({"feedback": feedback, "approval_id": approval.id}));
        self.notify_job(&job, Some(stage_id.id()), &format!("⛔ Job {} was rejected at {} by {}. Use Retry/Rerun to restart from that stage.", short_id(job_id), stage_id.id(), actor));
        Ok(job)
    }

    // ---------------- job controls ----------------
    pub fn pause_job(&self, job_id: &str) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        if job.state() != JobState::Running {
            return Err(StudioError::validation(format!("Only running jobs can be paused (job is '{}')", job.status)));
        }
        job.status = JobState::Paused.as_str().into();
        job.updated_at = now_rfc3339();
        self.db.update_job(&job)?;
        self.log(Some(job_id), job.current_stage.as_deref(), "info", "job_paused", "Pause requested; the current stage will checkpoint before stopping", json!({}));
        Ok(job)
    }

    pub fn resume_job(self: &Arc<Self>, job_id: &str) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        if job.archived {
            return Err(StudioError::validation("Archived jobs cannot be resumed; restore the job first"));
        }
        if job.state() != JobState::Paused {
            return Err(StudioError::validation(format!("Only paused jobs can be resumed (job is '{}')", job.status)));
        }
        job.status = JobState::Running.as_str().into();
        job.updated_at = now_rfc3339();
        self.db.update_job(&job)?;
        self.log(Some(job_id), job.current_stage.as_deref(), "info", "job_resumed", "Job resumed from persisted checkpoint state", json!({}));
        self.spawn_job(job_id);
        Ok(job)
    }

    pub fn cancel_job(&self, job_id: &str) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        if matches!(job.state(), JobState::Completed | JobState::Cancelled | JobState::Archived) {
            return Err(StudioError::validation(format!("Job is already '{}'", job.status)));
        }
        job.status = JobState::Cancelled.as_str().into();
        job.updated_at = now_rfc3339();
        self.db.update_job(&job)?;
        self.log(Some(job_id), job.current_stage.as_deref(), "warn", "job_cancelled", "Job cancelled by user; completed checkpoints and artifacts were preserved", json!({}));
        Ok(job)
    }

    pub fn archive_job(&self, job_id: &str) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        if matches!(job.state(), JobState::Running | JobState::WaitingApproval | JobState::WaitingManual) {
            return Err(StudioError::validation("Pause or cancel an active job before archiving it"));
        }
        job.archived = true;
        job.updated_at = now_rfc3339();
        self.db.update_job(&job)?;
        self.log(Some(job_id), None, "info", "job_archived", "Job archived (artifacts and history preserved)", json!({}));
        Ok(job)
    }

    pub fn restore_job(&self, job_id: &str) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        job.archived = false;
        job.updated_at = now_rfc3339();
        self.db.update_job(&job)?;
        self.log(Some(job_id), None, "info", "job_restored", "Job restored from archive", json!({}));
        Ok(job)
    }

    pub async fn retry_or_rerun_stage(self: &Arc<Self>, job_id: &str, stage_id_str: &str, actor: &str, action: &str) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        if job.archived {
            return Err(StudioError::validation("Archived jobs cannot be modified; restore the job first"));
        }
        let stage_id = StageId::parse(stage_id_str).ok_or_else(|| StudioError::validation("Unknown stage"))?;
        let stage = self.db.get_stage(job_id, stage_id_str)?.ok_or_else(|| StudioError::not_found("stage"))?;
        if stage.state == StageState::Running.as_str() {
            return Err(StudioError::validation("Cannot rerun a stage while it is running; pause or cancel the job first"));
        }
        let now = now_rfc3339();
        let target_ord = stage_id.ordinal();
        invalidate_approvals_from(&self.db, job_id, target_ord, &format!("stage {} rerun", stage_id.id()))?;
        for mut s in self.db.list_stages(job_id)? {
            if s.ordinal >= target_ord {
                let is_target = s.stage_id == stage_id.id();
                let target_feedback = s.feedback.clone();
                s.state = StageState::Pending.as_str().into();
                s.progress = 0.0;
                s.approval_id = None;
                s.error_code = None;
                s.error_message = None;
                s.guidance = None;
                s.retryable = false;
                s.current_checkpoint_id = None;
                s.started_at = None;
                s.completed_at = None;
                s.feedback = if is_target { target_feedback } else { None };
                s.force_rerun = is_target;
                s.updated_at = now.clone();
                self.db.update_stage(&s)?;
            }
        }
        job.status = JobState::Running.as_str().into();
        job.error_code = None;
        job.error_message = None;
        job.completed_at = None;
        job.current_stage = Some(stage_id.id().to_string());
        job.updated_at = now.clone();
        self.db.update_job(&job)?;
        self.log(Some(job_id), Some(stage_id.id()), "info", if action == "retry" { "stage_retry" } else { "stage_rerun" }, &format!("Stage '{}' {} by {actor}; downstream stages were invalidated", stage_id.label(), if action == "retry" { "retried" } else { "rerun" }), json!({"from_stage": stage_id.id(), "downstream_invalidated": true}));
        self.spawn_job(job_id);
        Ok(job)
    }

    pub async fn skip_stage(self: &Arc<Self>, job_id: &str, stage_id_str: &str, actor: &str, reason: Option<String>) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        if job.archived {
            return Err(StudioError::validation("Archived jobs cannot be modified; restore the job first"));
        }
        let stage_id = StageId::parse(stage_id_str).ok_or_else(|| StudioError::validation("Unknown stage"))?;
        if !stage_id.skippable() || stage_id.never_skippable() {
            return Err(StudioError::validation(format!("Stage '{}' cannot be skipped", stage_id.label())));
        }
        if job.sensitive && stage_id.is_review() {
            return Err(StudioError::validation("Sensitive jobs cannot skip review stages (Strict policy)"));
        }
        let mut stage = self.db.get_stage(job_id, stage_id_str)?.ok_or_else(|| StudioError::not_found("stage"))?;
        if stage.state == StageState::Running.as_str() {
            return Err(StudioError::validation("Cannot skip a stage while it is running"));
        }
        if stage.state == StageState::Completed.as_str() {
            return Err(StudioError::validation("Stage is already completed; use Rerun if you want to redo it"));
        }
        let actor = if actor.trim().is_empty() { "local-user" } else { actor.trim() };
        let now = now_rfc3339();
        let mut mark_skipped = |st: &mut JobStage, db: &Database, reason: &str| -> StudioResult<()> {
            let cp_id = new_id("chk");
            st.state = StageState::Skipped.as_str().into();
            st.progress = 1.0;
            st.error_code = None;
            st.error_message = None;
            st.guidance = None;
            st.approval_id = None;
            st.force_rerun = false;
            st.completed_at = Some(now.clone());
            st.updated_at = now.clone();
            st.current_checkpoint_id = Some(cp_id.clone());
            let cp = Checkpoint {
                id: cp_id,
                job_id: job_id.to_string(),
                stage_id: st.stage_id.clone(),
                attempt: st.attempt + 1,
                status: "completed".into(),
                input_refs: json!([]),
                output_refs: json!([]),
                artifact_version_id: None,
                artifact_hash: None,
                input_hash: None,
                output_hash: None,
                config_snapshot: json!({"skipped": true, "actor": actor, "reason": reason}),
                ai_session_ref: None,
                started_at: Some(now.clone()),
                finished_at: Some(now.clone()),
                duration_ms: Some(0),
                error_code: None,
                error_message: None,
                retry_count: 0,
                retryable: false,
                approval_info: Some(json!({"skipped": true, "actor": actor, "reason": reason})),
                logs: format!("Skipped by {actor}: {reason}"),
                created_at: now.clone(),
            };
            db.create_checkpoint(&cp)?;
            st.attempt += 1;
            db.update_stage(st)
        };
        mark_skipped(&mut stage, &self.db, reason.as_deref().unwrap_or("skipped by user"))?;
        if stage_id == StageId::Upload {
            if let Some(mut pc) = self.db.get_stage(job_id, StageId::PublicationConfirmation.id())? {
                if pc.state != StageState::Completed.as_str() {
                    mark_skipped(&mut pc, &self.db, "upload stage skipped")?;
                }
            }
        }
        job.status = JobState::Running.as_str().into();
        job.error_code = None;
        job.error_message = None;
        job.completed_at = None;
        job.current_stage = Some(stage_id.id().to_string());
        job.updated_at = now.clone();
        self.db.update_job(&job)?;
        self.log(Some(job_id), Some(stage_id.id()), "warn", "stage_skipped", &format!("Stage '{}' skipped by {actor}", stage_id.label()), json!({"reason": reason}));
        self.spawn_job(job_id);
        Ok(job)
    }

    pub async fn complete_manual_edit(self: &Arc<Self>, job_id: &str, actor: &str, note: Option<String>) -> StudioResult<Job> {
        let mut job = self.db.require_job(job_id)?;
        if job.archived {
            return Err(StudioError::validation("Archived jobs cannot be modified"));
        }
        let mut stage = self.db.get_stage(job_id, StageId::ManualEdit.id())?.ok_or_else(|| StudioError::not_found("manual_edit stage"))?;
        if stage.state != StageState::AwaitingManual.as_str() {
            return Err(StudioError::validation(format!("Manual edit stage is '{}', not awaiting manual completion", stage.state)));
        }
        let actor = if actor.trim().is_empty() { "local-user" } else { actor.trim() };
        let project_ver = self.db.latest_artifact_by_name(job_id, "project", "hyperframe_project.json")?.ok_or_else(|| StudioError::new("hyperframe_project_missing", "No prepared project is available"))?;
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(&project_ver.path).map_err(|e| StudioError::new("hyperframe_project_missing", format!("Project manifest cannot be read: {e}")))?)?;
        let project_dir = manifest.get("project_dir").and_then(|d| d.as_str()).ok_or_else(|| StudioError::new("invalid_project", "Project manifest has no project_dir"))?;
        let previous_hash = manifest.get("project_hash").and_then(|h| h.as_str()).unwrap_or("").to_string();
        let (current_hash, file_count) = studio_integrations::hyperframe::hash_project_tree(Path::new(project_dir))?;
        let changed = current_hash != previous_hash;
        let now = now_rfc3339();
        let doc = json!({
            "project_dir": project_dir,
            "project_hash": current_hash,
            "prepare_project_hash": previous_hash,
            "changed_since_prepare": changed,
            "file_count": file_count,
            "completed_by": actor,
            "note": note,
            "completed_at": now,
        });
        let checkpoint_id = new_id("chk");
        let path = self.paths.job_tmp_dir_for_mode(job_id, &job.engine_mode).join(format!("manual-edit-{checkpoint_id}.json"));
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, serde_json::to_string_pretty(&doc)?)?;
        let (ver, _) = self.store_artifact(
            job_id,
            StageId::ManualEdit.id(),
            Some(&checkpoint_id),
            PendingArtifact {
                kind: "project".into(),
                name: "manual_edit.json".into(),
                path,
                mime: "application/json".into(),
                metadata: json!({"project_dir": project_dir, "project_hash": current_hash, "changed": changed}),
                created_by: actor.to_string(),
            },
        )?;
        let output_refs = json!([{
            "artifact_id": ver.artifact_id, "kind": ver.kind, "name": ver.name, "version_id": ver.id,
            "version": ver.version, "content_hash": ver.content_hash, "path": ver.path, "size": ver.size, "mime": ver.mime
        }]);
        let output_hash = sha256_str(&serde_json::to_string(&output_refs)?);
        let cp = Checkpoint {
            id: checkpoint_id.clone(),
            job_id: job_id.to_string(),
            stage_id: StageId::ManualEdit.id().to_string(),
            attempt: stage.attempt + 1,
            status: "completed".into(),
            input_refs: json!([{"project_dir": project_dir, "prepare_project_hash": previous_hash}]),
            output_refs,
            artifact_version_id: Some(ver.id.clone()),
            artifact_hash: Some(ver.content_hash.clone()),
            input_hash: Some(sha256_str(&previous_hash)),
            output_hash: Some(output_hash.clone()),
            config_snapshot: json!({"manual_edit": true}),
            ai_session_ref: None,
            started_at: Some(now.clone()),
            finished_at: Some(now.clone()),
            duration_ms: Some(0),
            error_code: None,
            error_message: None,
            retry_count: 0,
            retryable: false,
            approval_info: Some(json!({"completed_by": actor, "external_changes": changed, "note": note})),
            logs: if changed { "Manual Hyperframes edits detected and captured".into() } else { "Manual edit step completed without changes".into() },
            created_at: now.clone(),
        };
        self.db.create_checkpoint(&cp)?;
        stage.attempt += 1;
        stage.state = StageState::Completed.as_str().into();
        stage.progress = 1.0;
        stage.output_hash = Some(output_hash);
        stage.current_checkpoint_id = Some(checkpoint_id);
        stage.completed_at = Some(now.clone());
        stage.updated_at = now.clone();
        self.db.update_stage(&stage)?;
        job.status = JobState::Running.as_str().into();
        job.error_code = None;
        job.error_message = None;
        job.current_stage = Some(StageId::ManualEdit.id().to_string());
        job.updated_at = now;
        self.db.update_job(&job)?;
        self.log(Some(job_id), Some(StageId::ManualEdit.id()), "info", "manual_edit_completed", if changed { "Manual Hyperframes edits detected and versioned; existing project files were not overwritten" } else { "Manual edit step completed with no external changes" }, json!({"changed": changed, "project_hash": current_hash, "project_dir": project_dir}));
        self.spawn_job(job_id);
        Ok(job)
    }

    // ---------------- notifications ----------------
    fn notify_job(&self, job: &Job, stage_id: Option<&str>, message: &str) {
        let settings = self.settings();
        if settings.get("hermes.enabled").map(|s| s != "true").unwrap_or(true) {
            return;
        }
        let target = settings.get("hermes.target").cloned().unwrap_or_default();
        if target.trim().is_empty() {
            return;
        }
        let bin = settings.get("hermes.bin").cloned().unwrap_or_else(|| "hermes".into());
        let db = self.db.clone();
        let job_id = job.id.clone();
        let stage = stage_id.map(str::to_string);
        let stage_hint = stage_id.unwrap_or("job");
        let msg = format!(
            "{}\n\nJob: {}  •  Stage: {}  •  Status: {}{}\nReply with: STATUS, APPROVE {} {}, REJECT {} {}, or FEEDBACK {} {}: <notes>",
            message,
            short_id(&job.id),
            stage_hint,
            job.status,
            if job.engine_mode == "simulated" { "  •  TEST RUN (simulated)" } else { "" },
            short_id(&job.id),
            stage_hint,
            short_id(&job.id),
            stage_hint,
            short_id(&job.id),
            stage_hint,
        );
        tokio::spawn(async move {
            match hermes::send_message(&bin, &target, &msg).await {
                Ok(_) => {
                    let _ = db.log_activity(Some(&job_id), stage.as_deref(), "info", "hermes_notified", "WhatsApp notification sent via Hermes", json!({"target": target}));
                }
                Err(e) => {
                    let _ = db.log_activity(Some(&job_id), stage.as_deref(), "warn", "hermes_notify_failed", &format!("WhatsApp notification delivery failed; job state is unchanged and any pending approval remains paused in the studio until acted on: {}", e.message), json!({"code": e.code, "delivered": false, "workflow_state_unchanged": true}));
                }
            }
        });
    }

    async fn notify_approval(&self, job: &Job, stage_id: StageId) {
        let mut body = format!("🔔 Job {} is waiting for {} approval: {}", short_id(&job.id), stage_id.label(), job.display_title());
        if stage_id == StageId::ResearchReview {
            if let Ok(Some(v)) = self.db.latest_artifact_by_name(&job.id, "research", "research.json") {
                if let Ok(text) = std::fs::read_to_string(&v.path) {
                    if let Ok(r) = serde_json::from_str::<Value>(&text) {
                        if let Some(s) = r.get("summary").and_then(|s| s.as_str()) {
                            body.push_str(&format!("\n\nResearch brief: {}", s.chars().take(700).collect::<String>()));
                        }
                    }
                }
            }
        }
        if stage_id == StageId::FinalPublishingApproval {
            body.push_str("\n\nThis is the final human gate. Approving binds your decision to the exact video, metadata and thumbnail versions. Upload will only run while that approval remains current.");
        }
        self.notify_job(job, Some(stage_id.id()), &body);
    }
}
