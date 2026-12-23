use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use studio_core::models::VoiceProfile;
use studio_core::{StudioError, StudioResult};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QwenFile {
    pub id: String,
    pub path: String,
    pub sample_rate: i64,
    pub text: String,
    #[serde(default)]
    pub generation_config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QwenResult {
    pub files: Vec<QwenFile>,
    pub sample_rate: i64,
    pub seconds: f64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub model_revision: String,
    #[serde(default)]
    pub reproducibility: Value,
    #[serde(default)]
    pub metadata: Value,
}

fn setting(settings: &HashMap<String, String>, key: &str, default: &str) -> String {
    settings.get(key).cloned().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| default.to_string())
}

/// Best-effort local Hugging Face snapshot revision lookup. The worker also reports the exact
/// revision it actually loaded; this is used for preflight display and snapshot pinning.
pub fn local_model_revision(model: &str) -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    let slug = format!("models--{}", model.replace('/', "--"));
    let root = Path::new(&home).join(".cache/huggingface/hub").join(slug);
    let main_ref = root.join("refs/main");
    if let Ok(revision) = std::fs::read_to_string(&main_ref) {
        let revision = revision.trim().to_string();
        if !revision.is_empty() && root.join("snapshots").join(&revision).exists() {
            return Some(revision);
        }
    }
    let snapshots = root.join("snapshots");
    let mut found: Vec<String> = std::fs::read_dir(snapshots)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    found.sort();
    found.pop()
}

pub fn model_is_cached(model: &str) -> bool {
    local_model_revision(model).is_some()
}

/// Preflight a job's pinned voice profile before spending time starting the Python worker.
/// This never silently substitutes a model or voice.
pub fn preflight_voice_profile(profile: &VoiceProfile, settings: &HashMap<String, String>) -> StudioResult<()> {
    if profile.provider.trim().is_empty() {
        return Err(StudioError::new("voice_profile_invalid", "Voice profile has no provider")
            .guidance("Select a voice persona with a valid provider in the job."));
    }
    if profile.provider != "qwen_tts" {
        return Err(StudioError::new("voice_provider_unsupported", format!("Voice provider '{}' is not supported by this install", profile.provider))
            .guidance("Use the Qwen3-TTS VoiceDesign provider or install a provider adapter."));
    }
    if profile.model.trim().is_empty() {
        return Err(StudioError::new("voice_model_missing", "Voice profile has no pinned model ID")
            .guidance("Select or update a voice persona to pin a model."));
    }
    let configured = setting(settings, "qwen.model", "");
    if !configured.trim().is_empty() && configured.trim() != profile.model.trim() {
        return Err(StudioError::new(
            "voice_model_drift",
            format!("Voice profile model '{}' does not match the job-pinned qwen.model '{}'", profile.model, configured),
        )
        .guidance("Create a new production after changing the voice model; existing productions never switch models silently."));
    }
    if !model_is_cached(&profile.model) {
        return Err(StudioError::new(
            "voice_model_unavailable",
            format!("Voice model '{}' is not available in the local Hugging Face cache", profile.model),
        )
        .guidance("Pre-download the exact model with explicit storage approval, or select a cached model in the voice persona."));
    }
    if !profile.model_revision.trim().is_empty() {
        if let Some(actual) = local_model_revision(&profile.model) {
            if actual != profile.model_revision.trim() && actual != "local" {
                return Err(StudioError::new(
                    "voice_model_revision_mismatch",
                    format!("Cached model revision '{}' does not match the pinned revision '{}'", actual, profile.model_revision),
                )
                .guidance("Restore the pinned model revision or create a new voice profile with the new revision."));
            }
        }
    }
    if profile.persona_id.trim().is_empty() {
        return Err(StudioError::new("voice_profile_invalid", "Voice profile has no persona identity"));
    }
    if profile.language.trim().is_empty() {
        return Err(StudioError::new("voice_profile_invalid", "Voice profile has no language"));
    }
    if profile.instruct.trim().is_empty() {
        return Err(StudioError::new("voice_profile_invalid", "Voice profile has no voice design instruction"));
    }
    if !(0.5..=2.0).contains(&profile.speed) || !profile.speed.is_finite() {
        return Err(StudioError::new("voice_profile_invalid", "Voice speed must be between 0.5 and 2.0"));
    }
    Ok(())
}

fn request_from_profile(mode: &str, profile: &VoiceProfile, settings: &HashMap<String, String>, output_dir: &Path, extra: Value) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("mode".into(), json!(mode));
    obj.insert("provider".into(), json!(profile.provider));
    obj.insert("model".into(), json!(profile.model));
    obj.insert("model_revision".into(), json!(profile.model_revision));
    obj.insert("speaker_identity".into(), json!(profile.speaker_identity));
    obj.insert("device".into(), json!(setting(settings, "qwen.device", "cuda:0")));
    obj.insert("dtype".into(), json!(setting(settings, "qwen.dtype", "bfloat16")));
    obj.insert("language".into(), json!(profile.language));
    obj.insert("instruct".into(), json!(profile.instruct));
    obj.insert("dialect_accent".into(), json!(profile.dialect_accent));
    obj.insert("speed".into(), json!(profile.speed));
    obj.insert("seed".into(), json!(profile.seed));
    obj.insert("deterministic".into(), json!(true));
    obj.insert("reference_audio".into(), json!(profile.reference_audio));
    obj.insert("clone_config".into(), json!(profile.clone_config));
    obj.insert("supported_params".into(), json!(profile.supported_params));
    obj.insert("reproducibility".into(), json!(profile.reproducibility));
    obj.insert("persona_id".into(), json!(profile.persona_id));
    obj.insert("persona_name".into(), json!(profile.persona_name));
    obj.insert("approved_at".into(), json!(profile.approved_at));
    obj.insert("approved_by".into(), json!(profile.approved_by));
    obj.insert("output_dir".into(), json!(output_dir.to_string_lossy()));
    if let Some(map) = extra.as_object() {
        for (k, v) in map { obj.insert(k.clone(), v.clone()); }
    }
    Value::Object(obj)
}

async fn run_worker(
    paths: &studio_core::AppPaths,
    settings: &HashMap<String, String>,
    request: Value,
    progress: Option<&(dyn Fn(u8, String) + Send + Sync)>,
) -> StudioResult<QwenResult> {
    let python = setting(settings, "qwen.python", "/home/shrijan/qwen3-tts-env/bin/python");
    let timeout_secs: u64 = setting(settings, "qwen.timeout_seconds", "600").parse().unwrap_or(600);
    if !paths.python_worker.exists() {
        return Err(StudioError::new(
            "tts_worker_missing",
            format!("Qwen TTS worker script not found at {}", paths.python_worker.display()),
        )
        .guidance("Set STUDIO_PYTHON_WORKER or reinstall the studio package."));
    }
    let mut cmd = Command::new(&python);
    cmd.arg(&paths.python_worker)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTORCH_CUDA_ALLOC_CONF", "expandable_segments:True");
    let mut child = cmd.spawn().map_err(|e| {
        StudioError::new("tts_python_missing", format!("Could not start Qwen TTS Python at {python}: {e}"))
            .guidance("Set qwen.python in Settings to the uv-managed Qwen3-TTS environment.")
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let payload = serde_json::to_vec(&request)?;
        stdin.write_all(&payload).await?;
        drop(stdin);
    }
    let stdout = child.stdout.take().ok_or_else(|| StudioError::internal("worker stdout unavailable"))?;
    let stderr = child.stderr.take().ok_or_else(|| StudioError::internal("worker stderr unavailable"))?;
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut text = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    let read_loop = async {
        let mut lines = BufReader::new(stdout).lines();
        let mut result: Option<Value> = None;
        while let Some(line) = lines.next_line().await? {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("@studio-progress") {
                if let Ok(v) = serde_json::from_str::<Value>(rest.trim()) {
                    if let Some(cb) = progress {
                        cb(v.get("pct").and_then(|p| p.as_u64()).unwrap_or(0) as u8,
                           v.get("message").and_then(|m| m.as_str()).unwrap_or("Synthesizing").to_string());
                    }
                }
            } else if let Some(rest) = line.strip_prefix("@studio-result") {
                result = serde_json::from_str::<Value>(rest.trim()).ok();
            }
        }
        let status = child.wait().await?;
        let stderr_text = stderr_task.await.unwrap_or_default();
        Ok::<_, StudioError>((status, result, stderr_text))
    };
    let (status, result, stderr_text) = tokio::time::timeout(Duration::from_secs(timeout_secs), read_loop)
        .await
        .map_err(|_| {
            StudioError::new("tts_timeout", format!("Qwen TTS worker exceeded {timeout_secs}s"))
                .retryable(true)
                .guidance("Check GPU memory and retry, or raise qwen.timeout_seconds.")
        })??;
    if let Some(v) = result {
        let ok = v.get("ok").and_then(|b| b.as_bool()).unwrap_or(false);
        if !ok {
            let code = v.get("code").and_then(|c| c.as_str()).unwrap_or("tts_failed").to_string();
            let message = v.get("message").and_then(|m| m.as_str()).unwrap_or("Qwen TTS failed").to_string();
            let mut err = StudioError::new(code, message).retryable(v.get("retryable").and_then(|b| b.as_bool()).unwrap_or(true));
            if let Some(g) = v.get("guidance").and_then(|g| g.as_str()) {
                err = err.guidance(g);
            }
            return Err(err);
        }
        let files: Vec<QwenFile> = serde_json::from_value(v.get("files").cloned().unwrap_or(json!([])))?;
        return Ok(QwenResult {
            files,
            sample_rate: v.get("sample_rate").and_then(|x| x.as_i64()).unwrap_or(0),
            seconds: v.get("seconds").and_then(|x| x.as_f64()).unwrap_or(0.0),
            model: v.get("model").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            model_revision: v.get("model_revision").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            reproducibility: v.get("reproducibility").cloned().unwrap_or(Value::Null),
            metadata: v.get("generation_config").cloned().unwrap_or(Value::Null),
        });
    }
    let tail: String = stderr_text.chars().rev().take(1500).collect::<String>().chars().rev().collect();
    let lower = tail.to_lowercase();
    if lower.contains("out of memory") {
        return Err(StudioError::new("tts_oom", "Qwen TTS ran out of memory")
            .retryable(true)
            .guidance("Close other GPU applications and retry."));
    }
    Err(StudioError::new(
        "tts_worker_failed",
        format!("Qwen TTS worker exited with {status} without a result. stderr: {}", tail.trim()),
    )
    .retryable(true)
    .guidance("Check qwen.python, the cached VoiceDesign model, and GPU availability in Diagnostics."))
}

fn verify_worker_result(profile: &VoiceProfile, result: &QwenResult) -> StudioResult<()> {
    if !result.model.is_empty() && result.model != profile.model {
        return Err(StudioError::new(
            "tts_model_mismatch",
            format!("Worker generated with model '{}' but the approved profile pins '{}'", result.model, profile.model),
        )
        .guidance("Restore the pinned model in the local cache and retry; the studio will not mix voices/models."));
    }
    if !profile.model_revision.is_empty() && !result.model_revision.is_empty() && profile.model_revision != result.model_revision {
        return Err(StudioError::new(
            "tts_model_revision_mismatch",
            format!("Worker loaded model revision '{}' but the approved profile pins '{}'", result.model_revision, profile.model_revision),
        )
        .guidance("Restore the pinned revision or create a new voice profile and production."));
    }
    Ok(())
}

pub async fn synthesize_sample_with_profile(
    paths: &studio_core::AppPaths,
    settings: &HashMap<String, String>,
    profile: &VoiceProfile,
    text: &str,
    output_dir: &Path,
) -> StudioResult<QwenResult> {
    preflight_voice_profile(profile, settings)?;
    let request = request_from_profile("sample", profile, settings, output_dir, json!({"text": text}));
    let result = run_worker(paths, settings, request, None).await?;
    verify_worker_result(profile, &result)?;
    Ok(result)
}

pub async fn synthesize_scenes_with_profile(
    paths: &studio_core::AppPaths,
    settings: &HashMap<String, String>,
    profile: &VoiceProfile,
    scenes: &[(String, String)],
    output_dir: &Path,
    progress: &(dyn Fn(u8, String) + Send + Sync),
) -> StudioResult<QwenResult> {
    preflight_voice_profile(profile, settings)?;
    let scene_json: Vec<Value> = scenes.iter().map(|(id, text)| json!({"id": id, "text": text})).collect();
    let request = request_from_profile("narrate", profile, settings, output_dir, json!({"scenes": scene_json}));
    let result = run_worker(paths, settings, request, Some(progress)).await?;
    verify_worker_result(profile, &result)?;
    Ok(result)
}

/// Backwards-compatible helper for callers that only have language/instruct. Builds a complete
/// profile using the current model setting and local snapshot revision.
pub fn profile_from_fields(settings: &HashMap<String, String>, language: &str, instruct: &str) -> VoiceProfile {
    let model = setting(settings, "qwen.model", "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign");
    let revision = local_model_revision(&model).unwrap_or_default();
    VoiceProfile {
        persona_id: "custom".into(),
        persona_name: "Custom voice".into(),
        provider: "qwen_tts".into(),
        model,
        model_revision: revision,
        speaker_identity: String::new(),
        language: language.to_string(),
        instruct: instruct.to_string(),
        dialect_accent: String::new(),
        speed: 1.0,
        seed: None,
        reference_audio: None,
        clone_config: json!({}),
        supported_params: json!(["text", "language", "instruct", "seed", "do_sample"]),
        reproducibility: "deterministic_greedy".into(),
        approved_at: None,
        approved_by: None,
    }
}

pub async fn synthesize_sample(
    paths: &studio_core::AppPaths,
    settings: &HashMap<String, String>,
    language: &str,
    instruct: &str,
    text: &str,
    output_dir: &Path,
) -> StudioResult<QwenResult> {
    let profile = profile_from_fields(settings, language, instruct);
    synthesize_sample_with_profile(paths, settings, &profile, text, output_dir).await
}

pub async fn synthesize_scenes(
    paths: &studio_core::AppPaths,
    settings: &HashMap<String, String>,
    language: &str,
    instruct: &str,
    scenes: &[(String, String)],
    output_dir: &Path,
    progress: &(dyn Fn(u8, String) + Send + Sync),
) -> StudioResult<QwenResult> {
    let profile = profile_from_fields(settings, language, instruct);
    synthesize_scenes_with_profile(paths, settings, &profile, scenes, output_dir, progress).await
}

pub fn sample_output_dir(paths: &studio_core::AppPaths, persona_id: &str) -> PathBuf {
    paths.samples_dir.join(persona_id)
}
