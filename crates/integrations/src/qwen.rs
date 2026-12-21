use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use studio_core::{StudioError, StudioResult};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QwenFile {
    pub id: String,
    pub path: String,
    pub sample_rate: i64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QwenResult {
    pub files: Vec<QwenFile>,
    pub sample_rate: i64,
    pub seconds: f64,
}

fn setting(settings: &HashMap<String, String>, key: &str, default: &str) -> String {
    settings.get(key).cloned().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| default.to_string())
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

pub async fn synthesize_sample(
    paths: &studio_core::AppPaths,
    settings: &HashMap<String, String>,
    language: &str,
    instruct: &str,
    text: &str,
    output_dir: &Path,
) -> StudioResult<QwenResult> {
    let request = json!({
        "mode": "sample",
        "model": setting(settings, "qwen.model", "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign"),
        "device": setting(settings, "qwen.device", "cuda:0"),
        "dtype": setting(settings, "qwen.dtype", "bfloat16"),
        "language": language,
        "instruct": instruct,
        "text": text,
        "output_dir": output_dir.to_string_lossy(),
    });
    run_worker(paths, settings, request, None).await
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
    let scene_json: Vec<Value> = scenes.iter().map(|(id, text)| json!({"id": id, "text": text})).collect();
    let request = json!({
        "mode": "narrate",
        "model": setting(settings, "qwen.model", "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign"),
        "device": setting(settings, "qwen.device", "cuda:0"),
        "dtype": setting(settings, "qwen.dtype", "bfloat16"),
        "language": language,
        "instruct": instruct,
        "scenes": scene_json,
        "output_dir": output_dir.to_string_lossy(),
    });
    run_worker(paths, settings, request, Some(progress)).await
}

pub fn sample_output_dir(paths: &studio_core::AppPaths, persona_id: &str) -> PathBuf {
    paths.samples_dir.join(persona_id)
}
