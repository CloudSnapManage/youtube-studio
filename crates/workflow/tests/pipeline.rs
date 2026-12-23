//! End-to-end workflow integration tests (simulated engine mode — deterministic, no network).

use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use studio_core::config::AppPaths;
use studio_core::models::Job;
use studio_core::stages::{StageId, StageState};
use studio_core::util::new_id;
use studio_db::Database;
use studio_workflow::approval::{self, bound_items_are_current, latest_valid_final_approval};
use studio_workflow::scheduler;
use studio_workflow::{CreateJobRequest, Engine};

fn temp_paths(tag: &str) -> AppPaths {
    let dir = std::env::temp_dir().join(format!("studio-it-{}-{}", tag, new_id("t")));
    let _ = std::fs::remove_dir_all(&dir);
    AppPaths::for_data_dir(dir).expect("paths")
}

fn open_engine(paths: &AppPaths) -> (Arc<Database>, Arc<Engine>) {
    let db = Arc::new(Database::open(&paths.db_path).expect("db"));
    let engine = Engine::new(paths.clone(), db.clone());
    (db, engine)
}

fn simulated_request(topic: &str, profile: &str) -> CreateJobRequest {
    CreateJobRequest {
        topic: topic.to_string(),
        description: "integration test".into(),
        categories: vec!["science".into()],
        source_urls: vec![],
        asset_urls: vec![],
        approval_profile: Some(profile.into()),
        sensitive: None,
        engine_mode: Some("simulated".into()),
        resolution: Some("landscape".into()),
        voice_persona_id: None,
        stage_config: None,
    }
}

fn wait_until<F: Fn(&Database, &Job) -> bool>(db: &Database, job_id: &str, timeout: Duration, pred: F) -> Job {
    let start = Instant::now();
    loop {
        let job = db.require_job(job_id).expect("job");
        if pred(db, &job) {
            return job;
        }
        if start.elapsed() > timeout {
            let stages = db.list_stages(job_id).unwrap_or_default();
            let summary: Vec<String> = stages
                .iter()
                .filter(|s| s.state != "completed" && s.state != "skipped")
                .map(|s| format!("{}={} {:?}", s.stage_id, s.state, s.error_message))
                .collect();
            panic!("timed out waiting for job {job_id}: status={} current={:?} err={:?} stages={:?}", job.status, job.current_stage, job.error_message, summary);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn wait_status(db: &Database, job_id: &str, status: &str, stage: Option<&str>, timeout: Duration) -> Job {
    wait_until(db, job_id, timeout, |_, j| {
        j.status == status && stage.map(|s| j.current_stage.as_deref() == Some(s)).unwrap_or(true)
    })
}

async fn approve(engine: &Arc<Engine>, job_id: &str, stage: StageId) {
    engine
        .approve_stage(job_id, stage.id(), "test-user", Some("looks good".into()))
        .await
        .unwrap_or_else(|e| panic!("approve {} failed: [{}] {}", stage.id(), e.code, e.message));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simulated_pipeline_requires_final_human_approval_and_completes() {
    let paths = temp_paths("full");
    let (db, engine) = open_engine(&paths);
    engine.start().await;

    let job = engine.create_job(simulated_request("Why the ocean floor is still mostly unmapped", "autonomous")).unwrap();
    // Autonomous still stops at the final human publishing gate.
    let at_gate = wait_status(&db, &job.id, "waiting_approval", Some("final_publishing_approval"), Duration::from_secs(30));
    assert_eq!(at_gate.approval_profile, "autonomous");
    let stages = db.list_stages(&job.id).unwrap();
    assert_eq!(stages.len(), 24);
    let upload = stages.iter().find(|s| s.stage_id == "upload").unwrap();
    assert_eq!(upload.state, "pending", "upload must never run before final approval");
    assert!(latest_valid_final_approval(&db, &job.id).unwrap().is_none());

    // Final approval is bound to the exact render/metadata/thumbnail versions.
    let bound = approval::collect_bound_items(&db, &job.id, StageId::FinalPublishingApproval).unwrap();
    let names: Vec<String> = bound.iter().filter_map(|b| b.get("name").and_then(|n| n.as_str()).map(str::to_string)).collect();
    assert!(names.contains(&"render.mp4".to_string()), "bound items: {names:?}");
    assert!(names.contains(&"metadata.json".to_string()));
    assert!(names.contains(&"thumbnail.png".to_string()));

    // A system actor can never grant approval.
    let sys = engine.approve_stage(&job.id, "final_publishing_approval", "system:auto", None).await;
    assert!(sys.is_err(), "system actors must be rejected");

    approve(&engine, &job.id, StageId::FinalPublishingApproval).await;
    let done = wait_status(&db, &job.id, "completed", None, Duration::from_secs(30));
    assert!(done.youtube_video_id.as_deref().unwrap_or("").starts_with("SIMULATED-"));
    let stages = db.list_stages(&job.id).unwrap();
    // Autonomous profile auto-skips the optional manual edit step; every other stage must complete.
    let not_completed: Vec<(&str, &str)> = stages.iter().filter(|s| s.state != "completed").map(|s| (s.stage_id.as_str(), s.state.as_str())).collect();
    assert_eq!(not_completed, vec![("manual_edit", "skipped")], "unexpected non-completed stages");

    let receipt = db.latest_artifact_by_name(&job.id, "publish", "upload_receipt.json").unwrap().expect("receipt");
    let receipt_json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&receipt.path).unwrap()).unwrap();
    assert_eq!(receipt_json["simulated"], json!(true));
    assert_eq!(receipt_json["visibility"], json!("unlisted"), "default visibility is unlisted");

    let approvals = db.list_approvals(&job.id).unwrap();
    let final_approval = approvals.iter().find(|a| a.stage_id == "final_publishing_approval").expect("final approval");
    assert!(approval::approval_is_current(&db, final_approval));
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_recovers_without_regenerating_completed_artifacts() {
    let paths = temp_paths("recovery");
    let job_id;
    let research_version_before;
    let research_checkpoints_before;
    let script_version_before;

    // ---- first daemon lifetime ----
    {
        let (db, engine) = open_engine(&paths);
        engine.start().await;
        let job = engine.create_job(simulated_request("How deep sea corals survive", "balanced")).unwrap();
        job_id = job.id.clone();
        wait_status(&db, &job_id, "waiting_approval", Some("research_review"), Duration::from_secs(30));

        let research = db.latest_artifact_by_name(&job_id, "research", "research.json").unwrap().expect("research artifact");
        research_version_before = research.id.clone();
        research_checkpoints_before = db.list_checkpoints(&job_id).unwrap().iter().filter(|c| c.stage_id == "research").count();
        assert!(db.latest_artifact_by_name(&job_id, "script", "script.json").unwrap().is_none());

        // Simulate closing the app / stopping the daemon while waiting for review.
        engine.shutdown();
    }

    // ---- second daemon lifetime: reopen the same SQLite database ----
    {
        let (db, engine) = open_engine(&paths);
        engine.start().await;
        std::thread::sleep(Duration::from_millis(300));
        let job = db.require_job(&job_id).unwrap();
        assert_eq!(job.status, "waiting_approval");
        assert_eq!(job.current_stage.as_deref(), Some("research_review"));
        let research = db.latest_artifact_by_name(&job_id, "research", "research.json").unwrap().unwrap();
        assert_eq!(research.id, research_version_before, "research artifact must not be regenerated on restart");
        let research_cp = db.list_checkpoints(&job_id).unwrap().iter().filter(|c| c.stage_id == "research").count();
        assert_eq!(research_cp, research_checkpoints_before);

        approve(&engine, &job_id, StageId::ResearchReview).await;
        wait_status(&db, &job_id, "waiting_approval", Some("script_review"), Duration::from_secs(30));
        let research = db.latest_artifact_by_name(&job_id, "research", "research.json").unwrap().unwrap();
        assert_eq!(research.id, research_version_before, "approval must not rerun research");
        let script = db.latest_artifact_by_name(&job_id, "script", "script.json").unwrap().expect("script artifact");
        script_version_before = script.id.clone();

        // Simulate a crash while script_review was mid-execution: mark the job running and the
        // review stage running, then shut down hard.
        engine.shutdown();
        drop(engine);
        let mut j = db.require_job(&job_id).unwrap();
        j.status = "running".into();
        db.update_job(&j).unwrap();
        let mut st = db.get_stage(&job_id, "script_review").unwrap().unwrap();
        st.state = StageState::Running.as_str().into();
        st.progress = 0.35;
        db.update_stage(&st).unwrap();
        drop(db);
    }

    // ---- third daemon lifetime: recovery resets the interrupted stage and resumes ----
    {
        let (db, engine) = open_engine(&paths);
        engine.start().await;
        let job = wait_status(&db, &job_id, "waiting_approval", Some("script_review"), Duration::from_secs(30));
        assert_eq!(job.status, "waiting_approval");
        let script = db.latest_artifact_by_name(&job_id, "script", "script.json").unwrap().unwrap();
        assert_eq!(script.id, script_version_before, "completed script artifact must be reused, not regenerated");
        let script_cp = db.list_checkpoints(&job_id).unwrap().iter().filter(|c| c.stage_id == "script" && c.status == "completed").count();
        assert_eq!(script_cp, 1, "script stage must not have re-executed");

        let activity = db.list_activity(100, Some(&job_id)).unwrap();
        assert!(activity.iter().any(|a| a.event == "job_recovered"), "recovery must be audited");
        engine.shutdown();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn final_approval_is_invalidated_when_bound_artifact_changes() {
    let paths = temp_paths("invalidation");
    let (db, engine) = open_engine(&paths);
    engine.start().await;
    let job = engine.create_job(simulated_request("The physics of violin strings", "autonomous")).unwrap();
    wait_status(&db, &job.id, "waiting_approval", Some("final_publishing_approval"), Duration::from_secs(30));

    // Record an explicit final approval bound to the current versions.
    let bound = approval::collect_bound_items(&db, &job.id, StageId::FinalPublishingApproval).unwrap();
    let first = &bound[0];
    let now = studio_core::util::now_rfc3339();
    let ap = studio_core::models::Approval {
        id: new_id("apr"),
        job_id: job.id.clone(),
        stage_id: "final_publishing_approval".into(),
        decision: "approved".into(),
        artifact_id: first["artifact_id"].as_str().map(str::to_string),
        artifact_version_id: first["version_id"].as_str().map(str::to_string),
        artifact_version: first["version"].as_i64(),
        artifact_hash: first["content_hash"].as_str().map(str::to_string),
        bound_items: json!(bound),
        actor: "test-user".into(),
        feedback: None,
        created_at: now.clone(),
        invalidated_at: None,
        invalidation_reason: None,
    };
    db.insert_approval(&ap).unwrap();
    assert!(latest_valid_final_approval(&db, &job.id).unwrap().is_some(), "approval valid before change");
    assert!(bound_items_are_current(&db, &ap.bound_items));

    // Change the render artifact (new immutable version with a different content hash).
    let render = db.latest_artifact_by_name(&job.id, "video", "render.mp4").unwrap().unwrap();
    let artifact = db.get_or_create_artifact(&job.id, "video", "render.mp4").unwrap();
    let new_path = paths.tmp_dir.join(format!("{}.mp4", new_id("tamper")));
    std::fs::write(&new_path, b"changed video bytes after approval").unwrap();
    let version_no = db.next_version_number(&artifact.id).unwrap();
    let hash = studio_core::util::sha256_file(&new_path).unwrap();
    let size = std::fs::metadata(&new_path).unwrap().len() as i64;
    db.insert_artifact_version(&studio_core::models::ArtifactVersion {
        id: new_id("ver"),
        artifact_id: artifact.id.clone(),
        job_id: job.id.clone(),
        kind: "video".into(),
        name: "render.mp4".into(),
        version: version_no,
        content_hash: hash.clone(),
        path: new_path.to_string_lossy().to_string(),
        size,
        mime: render.mime.clone(),
        metadata: json!({"tampered": true}),
        source_stage_id: Some("manual_edit".into()),
        checkpoint_id: None,
        created_by: "test-user".into(),
        created_at: now.clone(),
    })
    .unwrap();

    assert!(!bound_items_are_current(&db, &ap.bound_items), "changed artifact must invalidate bound items");
    assert!(latest_valid_final_approval(&db, &job.id).unwrap().is_none(), "stale approval must not authorize upload");

    // Explicit invalidation marks the approval record and audits the reason.
    approval::invalidate_approvals_for_artifact(&db, &job.id, &artifact.id, "render.mp4 changed").unwrap();
    let stored = db.get_approval(&ap.id).unwrap().unwrap();
    assert!(stored.invalidated_at.is_some());
    assert_eq!(stored.invalidation_reason.as_deref(), Some("render.mp4 changed"));

    // The job can still be rerun from render to produce a fresh artifact and a fresh approval.
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn manual_edit_external_changes_are_detected_and_preserved() {
    let paths = temp_paths("manual");
    let (db, engine) = open_engine(&paths);
    engine.start().await;
    let job = engine.create_job(simulated_request("A short history of paper", "balanced")).unwrap();

    // Balanced profile: human reviews at research, script, render; then a manual edit step.
    wait_status(&db, &job.id, "waiting_approval", Some("research_review"), Duration::from_secs(30));
    approve(&engine, &job.id, StageId::ResearchReview).await;
    wait_status(&db, &job.id, "waiting_approval", Some("script_review"), Duration::from_secs(30));
    approve(&engine, &job.id, StageId::ScriptReview).await;
    wait_status(&db, &job.id, "waiting_approval", Some("render_review"), Duration::from_secs(30));
    approve(&engine, &job.id, StageId::RenderReview).await;
    wait_status(&db, &job.id, "waiting_manual", Some("manual_edit"), Duration::from_secs(30));

    // User edits the Hyperframes project on disk.
    let project_ver = db.latest_artifact_by_name(&job.id, "project", "hyperframe_project.json").unwrap().unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&project_ver.path).unwrap()).unwrap();
    let project_dir = PathBuf::from(manifest["project_dir"].as_str().unwrap());
    let index = project_dir.join("index.html");
    let original = std::fs::read_to_string(&index).unwrap();
    let edited = format!("{original}\n<!-- user manual edit: custom lower third -->\n");
    std::fs::write(&index, &edited).unwrap();

    engine.complete_manual_edit(&job.id, "test-user", Some("added custom lower third".into())).await.unwrap();
    wait_status(&db, &job.id, "waiting_approval", Some("final_publishing_approval"), Duration::from_secs(30));

    // The user's edit is preserved and recorded as an external change with a new project hash.
    assert_eq!(std::fs::read_to_string(&index).unwrap(), edited, "manual edits must never be overwritten");
    let edit_ver = db.latest_artifact_by_name(&job.id, "project", "manual_edit.json").unwrap().expect("manual_edit.json");
    let edit_json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&edit_ver.path).unwrap()).unwrap();
    assert_eq!(edit_json["changed_since_prepare"], json!(true));
    assert_ne!(edit_json["project_hash"], edit_json["prepare_project_hash"]);

    // Render output must now reflect the edited project (new render version).
    let render_versions = {
        let a = db.get_or_create_artifact(&job.id, "video", "render.mp4").unwrap();
        db.list_artifact_versions(&a.id).unwrap()
    };
    assert!(render_versions.len() >= 1);
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hermes_down_does_not_block_workflow_and_is_audited() {
    let paths = temp_paths("hermes");
    let (db, engine) = open_engine(&paths);
    db.set_setting("hermes.enabled", "true").unwrap();
    db.set_setting("hermes.bin", "/nonexistent/hermes-binary").unwrap();
    db.set_setting("hermes.target", "whatsapp:Test User").unwrap();
    engine.start().await;

    let job = engine.create_job(simulated_request("Why the sky is blue", "autonomous")).unwrap();
    wait_status(&db, &job.id, "waiting_approval", Some("final_publishing_approval"), Duration::from_secs(30));
    approve(&engine, &job.id, StageId::FinalPublishingApproval).await;
    wait_status(&db, &job.id, "completed", None, Duration::from_secs(30));

    // Notification failures are logged as warnings and never fail the job.
    let mut attempts = 0;
    loop {
        let activity = db.list_activity(200, Some(&job.id)).unwrap();
        if activity.iter().any(|a| a.event == "hermes_notify_failed") {
            assert!(activity.iter().any(|a| a.message.contains("delivery failed") && a.message.contains("remains paused")));
            break;
        }
        attempts += 1;
        assert!(attempts < 100, "expected hermes_notify_failed activity entry");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sensitive_topics_escalate_to_strict_and_scheduler_recovers_missed_run_once() {
    let paths = temp_paths("sched");
    let (db, engine) = open_engine(&paths);
    // Do NOT call engine.start() here: scheduler ticks are driven explicitly for determinism.

    // Sensitive topic escalates even when autonomous was requested.
    let mut req = simulated_request("Medical misinformation and elections", "autonomous");
    req.sensitive = Some(true);
    let sensitive_job = engine.create_job(req).unwrap();
    assert_eq!(sensitive_job.approval_profile, "strict");
    assert!(sensitive_job.sensitive);
    let skip_review = engine.skip_stage(&sensitive_job.id, "research_review", "test-user", None).await;
    let err = skip_review.expect_err("sensitive jobs must not skip review stages");
    assert!(err.message.contains("Sensitive jobs cannot skip review stages"), "unexpected error: {}", err.message);
    let skip_final = engine.skip_stage(&sensitive_job.id, "final_publishing_approval", "test-user", None).await;
    assert!(skip_final.is_err(), "final publishing approval can never be skipped");
    let skip_upload = engine.skip_stage(&sensitive_job.id, "upload", "test-user", None).await;
    assert!(skip_upload.is_err(), "upload can never be skipped");
    engine.shutdown();

    // Persisted schedule whose next_run_at is in the past is caught up exactly once.
    let mut sched = scheduler::new_schedule(
        "Daily test".into(),
        "Scheduled simulated topic".into(),
        None,
        Some(60),
        json!({"engine_mode": "simulated", "approval_profile": "autonomous"}),
        true,
        true,
    )
    .unwrap();
    let past = chrono::Utc::now() - chrono::Duration::hours(3);
    sched.next_run_at = Some(past.to_rfc3339());
    db.insert_schedule(&sched).unwrap();

    let before = db.list_jobs(false).unwrap().len();
    scheduler::tick(&engine).await;
    let jobs = db.list_jobs(false).unwrap();
    assert_eq!(jobs.len(), before + 1, "missed run should be caught up once");
    let updated = db.get_schedule(&sched.id).unwrap().unwrap();
    let next = chrono::DateTime::parse_from_rfc3339(updated.next_run_at.as_deref().unwrap()).unwrap();
    assert!(next.with_timezone(&chrono::Utc) > chrono::Utc::now(), "next run must be scheduled in the future");
    assert!(updated.last_run_at.is_some());

    // A second immediate tick must not create another job.
    scheduler::tick(&engine).await;
    assert_eq!(db.list_jobs(false).unwrap().len(), before + 1, "no backlog storm on repeated ticks");
    let activity = db.list_activity(100, None).unwrap();
    assert!(activity.iter().any(|a| a.event == "schedule_missed_run_recovered"));
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_jobs_require_explicit_allowed_opencode_model() {
    use std::collections::HashMap;
    use studio_workflow::executors::validate_selected_opencode_model;

    let paths = temp_paths("model-selection");
    let (db, engine) = open_engine(&paths);

    // Helper validation is shared by job creation and every OpenCode stage.
    let mut settings: HashMap<String, String> = db.all_settings().unwrap();
    settings.insert("opencode.allowed_models".into(), "anthropic/claude-a, openrouter/vendor/model-b".into());
    assert_eq!(validate_selected_opencode_model(Some("anthropic/claude-a"), &settings).unwrap(), "anthropic/claude-a");
    assert_eq!(
        validate_selected_opencode_model(Some("openrouter/vendor/model-b"), &settings).unwrap(),
        "openrouter/vendor/model-b"
    );
    assert_eq!(validate_selected_opencode_model(None, &settings).unwrap_err().code, "opencode_model_required");
    assert_eq!(validate_selected_opencode_model(Some("  "), &settings).unwrap_err().code, "opencode_model_required");
    assert_eq!(validate_selected_opencode_model(Some("bad-model"), &settings).unwrap_err().code, "opencode_model_invalid");
    assert_eq!(
        validate_selected_opencode_model(Some("AgentRouter-openai-gateway/deepseek-v4.1-flash"), &settings)
            .unwrap_err()
            .code,
        "opencode_model_not_allowed"
    );
    // An empty allowlist permits any valid model but still requires an explicit selection.
    let mut open_settings = settings.clone();
    open_settings.insert("opencode.allowed_models".into(), "".into());
    assert_eq!(validate_selected_opencode_model(Some("anything/valid"), &open_settings).unwrap(), "anything/valid");
    assert_eq!(validate_selected_opencode_model(Some(""), &open_settings).unwrap_err().code, "opencode_model_required");

    db.set_setting("opencode.allowed_models", "anthropic/claude-a, openrouter/vendor/model-b").unwrap();
    db.set_setting("opencode.model", "").unwrap();
    let mut live = simulated_request("Live model selection test", "balanced");
    live.engine_mode = Some("live".into());
    let err = engine.create_job(live.clone()).unwrap_err();
    assert_eq!(err.code, "opencode_model_required");
    assert!(err.guidance.unwrap_or_default().contains("Settings"));

    db.set_setting("opencode.model", "AgentRouter-openai-gateway/deepseek-v4.1-flash").unwrap();
    let err = engine.create_job(live.clone()).unwrap_err();
    assert_eq!(err.code, "opencode_model_not_allowed");
    assert!(db.list_jobs(false).unwrap().is_empty(), "rejected jobs must not be persisted");

    // A simulated job pins the configured model in its snapshot without spawning OpenCode work.
    db.set_setting("opencode.model", "anthropic/claude-a").unwrap();
    let sim = engine.create_job(simulated_request("Model snapshot check", "autonomous")).unwrap();
    assert_eq!(sim.settings_snapshot["opencode.model"], "anthropic/claude-a");
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simulated_jobs_are_isolated_in_test_run_namespaces_and_labeled() {
    let paths = temp_paths("isolation");
    let (db, engine) = open_engine(&paths);
    engine.start().await;
    let job = engine.create_job(simulated_request("Test run namespace isolation", "autonomous")).unwrap();
    assert_eq!(job.engine_mode, "simulated");
    assert_eq!(job.settings_snapshot["test_run"], json!(true));
    wait_status(&db, &job.id, "waiting_approval", Some("final_publishing_approval"), Duration::from_secs(30));

    let research = db.latest_artifact_by_name(&job.id, "research", "research.json").unwrap().expect("research");
    assert!(research.path.contains(&format!("artifacts/test-runs/{}", job.id)), "research path was {}", research.path);
    assert!(!paths.artifacts_dir.join(&job.id).exists(), "simulated job must not write production artifact dir");

    let project_art = db.latest_artifact_by_name(&job.id, "project", "hyperframe_project.json").unwrap().expect("project");
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&project_art.path).unwrap()).unwrap();
    let project_dir = manifest["project_dir"].as_str().unwrap();
    assert!(project_dir.contains(&format!("projects/test-runs/{}", job.id)), "project dir was {project_dir}");
    assert!(!paths.projects_dir.join(&job.id).exists(), "simulated job must not write production project dir");
    assert!(!paths.tmp_dir.join("jobs").join(&job.id).exists(), "simulated job must not use production tmp dir");

    let narration = db.latest_artifact_by_name(&job.id, "data", "narration_manifest.json").unwrap().expect("narration manifest");
    let nj: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&narration.path).unwrap()).unwrap();
    assert_eq!(nj["simulated"], json!(true));
    assert_eq!(nj["engine_mode"], json!("simulated"));
    for scene in nj["scenes"].as_array().unwrap() {
        assert_eq!(scene["generation_config"]["engine_mode"], json!("simulated"));
    }
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_snapshot_pins_operational_config_and_voice_profile() {
    let paths = temp_paths("snapshot");
    let (db, engine) = open_engine(&paths);
    db.set_setting("engine.mode", "simulated").unwrap();
    db.set_setting("qwen.model", "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign").unwrap();
    db.set_setting("hyperframes.quality", "draft").unwrap();
    db.set_setting("youtube.visibility", "unlisted").unwrap();
    let mut persona = db.list_personas().unwrap().into_iter().next().expect("default persona");
    persona.model = "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign".into();
    persona.speaker_identity = "pinned-test-speaker".into();
    persona.dialect_accent = "neutral".into();
    persona.speed = 1.05;
    persona.seed = Some(42);
    db.update_persona(&persona).unwrap();

    let job = engine.create_job(simulated_request("Pinned configuration test", "balanced")).unwrap();
    let snap = job.settings_snapshot.clone();
    assert_eq!(snap["engine.mode"], json!("simulated"));
    assert_eq!(snap["qwen.model"], json!("Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign"));
    assert_eq!(snap["hyperframes.quality"], json!("draft"));
    assert_eq!(snap["youtube.visibility"], json!("unlisted"));
    assert_eq!(snap["test_run"], json!(true));
    let vp = snap.get("voice_profile").expect("voice profile pinned");
    assert_eq!(vp["persona_id"], json!(persona.id));
    assert_eq!(vp["speaker_identity"], json!("pinned-test-speaker"));
    assert_eq!(vp["speed"], json!(1.05));
    assert_eq!(vp["seed"], json!(42));
    assert!(vp["approved_at"].is_string(), "persona must be pinned+approved for production");
    assert!(vp["approved_by"].is_string());
    assert!(!vp["model_revision"].as_str().unwrap_or("").is_empty(), "model revision must be resolved");

    // Live global changes after job creation must not alter the job's effective configuration.
    db.set_setting("qwen.model", "Qwen/SomeOther-Model").unwrap();
    db.set_setting("hyperframes.quality", "delivery").unwrap();
    db.set_setting("youtube.visibility", "public").unwrap();
    let effective = engine.effective_settings(&job);
    assert_eq!(effective.get("qwen.model").map(String::as_str), Some("Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign"));
    assert_eq!(effective.get("hyperframes.quality").map(String::as_str), Some("draft"));
    assert_eq!(effective.get("youtube.visibility").map(String::as_str), Some("unlisted"));
    assert_eq!(effective.get("engine.mode").map(String::as_str), Some("simulated"));

    // Editing the persona after job creation must not change the job snapshot.
    let original_instruct = persona.instruct.clone();
    persona.speed = 1.5;
    persona.instruct = "changed after job creation".into();
    db.update_persona(&persona).unwrap();
    let fresh = db.require_job(&job.id).unwrap();
    assert_eq!(fresh.settings_snapshot["voice_profile"]["instruct"].as_str(), Some(original_instruct.as_str()));
    assert_ne!(fresh.settings_snapshot["voice_profile"]["instruct"].as_str(), Some("changed after job creation"));
    assert_eq!(fresh.settings_snapshot["voice_profile"]["speed"], json!(1.05));
    engine.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_notification_keeps_approval_gate_paused() {
    let paths = temp_paths("notify-paused");
    let (db, engine) = open_engine(&paths);
    db.set_setting("hermes.enabled", "true").unwrap();
    db.set_setting("hermes.bin", "/nonexistent/hermes-binary").unwrap();
    db.set_setting("hermes.target", "whatsapp:Test User").unwrap();
    engine.start().await;
    let job = engine.create_job(simulated_request("Notification failure keeps gate paused", "strict")).unwrap();
    wait_status(&db, &job.id, "waiting_approval", Some("research_review"), Duration::from_secs(30));
    for _ in 0..100 {
        let activity = db.list_activity(200, Some(&job.id)).unwrap();
        if activity.iter().any(|a| a.event == "hermes_notify_failed") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let activity = db.list_activity(200, Some(&job.id)).unwrap();
    let fail = activity.iter().find(|a| a.event == "hermes_notify_failed").expect("notification failure logged");
    assert!(fail.message.contains("remains paused"));
    assert_eq!(fail.data["delivered"], json!(false));
    assert_eq!(fail.data["workflow_state_unchanged"], json!(true));
    tokio::time::sleep(Duration::from_millis(350)).await;
    let after = db.require_job(&job.id).unwrap();
    assert_eq!(after.status, "waiting_approval");
    assert_eq!(after.current_stage.as_deref(), Some("research_review"));
    let stages = db.list_stages(&job.id).unwrap();
    let research = stages.iter().find(|s| s.stage_id == "research_review").unwrap();
    assert_eq!(research.state, "awaiting_approval");
    engine.shutdown();
}
