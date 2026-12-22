use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use studio_core::models::{Dependency, GpuInfo, SystemResources};
use studio_core::util::now_rfc3339;
use studio_core::AppPaths;
use tokio::process::Command;

pub async fn run_capture(program: &str, args: &[&str], timeout_secs: u64) -> Result<(bool, String, String), String> {
    let mut cmd = Command::new(program);
    cmd.args(args).kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await {
        Err(_) => Err(format!("timed out after {timeout_secs}s")),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(out)) => Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )),
    }
}

async fn check_cli(name: &str, bin: &str, args: &[&str], extra: Value) -> Dependency {
    match run_capture(bin, args, 15).await {
        Ok((true, stdout, stderr)) => {
            let text = if stdout.trim().is_empty() { stderr } else { stdout };
            let version = text.lines().next().unwrap_or("").trim().chars().take(120).collect::<String>();
            Dependency {
                name: name.to_string(),
                status: "ok".to_string(),
                version: Some(version),
                details: json!({"bin": bin, "extra": extra}),
                checked_at: now_rfc3339(),
            }
        }
        Ok((false, stdout, stderr)) => Dependency {
            name: name.to_string(),
            status: "error".to_string(),
            version: None,
            details: json!({"bin": bin, "stdout": stdout.chars().take(300).collect::<String>(), "stderr": stderr.chars().take(300).collect::<String>()}),
            checked_at: now_rfc3339(),
        },
        Err(e) => Dependency {
            name: name.to_string(),
            status: "missing".to_string(),
            version: None,
            details: json!({"bin": bin, "error": e}),
            checked_at: now_rfc3339(),
        },
    }
}

pub async fn check_dependencies(paths: &AppPaths, settings: &std::collections::HashMap<String, String>) -> Vec<Dependency> {
    let mut deps = Vec::new();
    deps.push(check_cli("ffmpeg", "ffmpeg", &["-version"], json!({})).await);
    deps.push(check_cli("ffprobe", "ffprobe", &["-version"], json!({})).await);
    deps.push(check_cli("yt-dlp", "yt-dlp", &["--version"], json!({})).await);
    let hf_bin = settings.get("hyperframes.bin").cloned().unwrap_or_else(|| "hyperframes".into());
    deps.push(check_cli("hyperframes", &hf_bin, &["--version"], json!({})).await);
    let hermes_bin = settings.get("hermes.bin").cloned().unwrap_or_else(|| "hermes".into());
    deps.push(check_cli("hermes", &hermes_bin, &["--version"], json!({})).await);

    // OpenCode: CLI version + local service URL.
    let mut oc = check_cli("opencode", "opencode", &["--version"], json!({})).await;
    let service = run_capture("opencode", &["service", "status"], 10).await;
    let service_url = service
        .as_ref()
        .ok()
        .filter(|(ok, _, _)| *ok)
        .and_then(|(_, out, _)| out.lines().find(|l| l.trim().starts_with("http")).map(|l| l.trim().to_string()));
    let has_service_json = std::env::var("HOME")
        .map(|h| Path::new(&h).join(".config/opencode/service.json").exists())
        .unwrap_or(false);
    let ok = oc.status == "ok" && service_url.is_some() && has_service_json;
    oc.status = if ok { "ok".into() } else { "degraded".into() };
    oc.details = json!({
        "service_url": service_url,
        "auth_file_present": has_service_json,
        "note": "Auth password is read from the service config at runtime and never exposed here."
    });
    deps.push(oc);

    // Qwen3-TTS environment.
    let py = settings
        .get("qwen.python")
        .cloned()
        .unwrap_or_else(|| "/home/shrijan/qwen3-tts-env/bin/python".into());
    let mut qwen = check_cli("qwen3-tts", &py, &["--version"], json!({})).await;
    if qwen.status == "ok" {
        let pkg = run_capture(
            &py,
            &["-c", "import importlib.util; print('ok' if importlib.util.find_spec('qwen_tts') else 'missing')"],
            20,
        )
        .await;
        let pkg_ok = matches!(&pkg, Ok((true, out, _)) if out.trim() == "ok");
        let model = settings
            .get("qwen.model")
            .cloned()
            .unwrap_or_else(|| "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign".into());
        let cache_dir = std::env::var("HOME").ok().map(|h| {
            let slug = format!("models--{}", model.replace('/', "--"));
            Path::new(&h).join(".cache/huggingface/hub").join(slug)
        });
        let model_cached = cache_dir.as_ref().map(|p| p.exists()).unwrap_or(false);
        let worker_exists = paths.python_worker.exists();
        qwen.status = if pkg_ok && model_cached && worker_exists { "ok".into() } else { "degraded".into() };
        qwen.details = json!({
            "python": py,
            "qwen_tts_package": pkg_ok,
            "model": model,
            "model_cached": model_cached,
            "worker_script": paths.python_worker,
            "worker_exists": worker_exists,
            "capabilities": ["voice_design"],
            "note": "Only the cached VoiceDesign model is exposed; custom voice and voice cloning are not advertised."
        });
    }
    deps.push(qwen);

    // Hermes / WhatsApp.
    let mut hermes = check_cli("hermes_whatsapp", &hermes_bin, &["send", "--list", "whatsapp"], json!({})).await;
    if hermes.status == "ok" {
        let targets = run_capture(&hermes_bin, &["send", "--list", "whatsapp"], 10)
            .await
            .map(|(_, out, _)| out.lines().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect::<Vec<_>>())
            .unwrap_or_default();
        hermes.details = json!({"targets": targets, "note": "Outbound transport only. Inbound requires the optional Hermes plugin."});
    }
    deps.push(hermes);

    // YouTube status (no secrets exposed).
    let secret_path = settings.get("youtube.client_secret_path").cloned().unwrap_or_default();
    let secret_ok = !secret_path.is_empty() && Path::new(&secret_path).is_file();
    let token_path = paths.credentials_dir.join("youtube_oauth.json");
    let token_present = token_path.is_file();
    deps.push(Dependency {
        name: "youtube".to_string(),
        status: if secret_ok && token_present {
            "ok".into()
        } else if secret_ok {
            "auth_required".into()
        } else {
            "setup_required".into()
        },
        version: None,
        details: json!({
            "client_secret_present": secret_ok,
            "oauth_token_present": token_present,
            "note": "OAuth consent and YouTube Data API v3 enablement must be completed by the user."
        }),
        checked_at: now_rfc3339(),
    });

    // GPU (optional, low overhead).
    let gpu = read_gpu().await;
    deps.push(Dependency {
        name: "gpu".to_string(),
        status: if gpu.is_some() { "ok".into() } else { "unavailable".into() },
        version: gpu.as_ref().map(|g| g.name.clone()),
        details: json!({"gpu": gpu}),
        checked_at: now_rfc3339(),
    });

    deps
}

pub async fn read_gpu() -> Option<GpuInfo> {
    let out = run_capture(
        "nvidia-smi",
        &[
            "--query-gpu=name,memory.total,memory.used,utilization.gpu,temperature.gpu",
            "--format=csv,noheader,nounits",
        ],
        5,
    )
    .await
    .ok()?;
    if !out.0 {
        return None;
    }
    let line = out.1.lines().next()?.trim();
    let parts: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
    if parts.len() < 5 {
        return None;
    }
    Some(GpuInfo {
        name: parts[0].to_string(),
        vram_total_mb: parts[1].parse().ok(),
        vram_used_mb: parts[2].parse().ok(),
        utilization_pct: parts[3].parse().ok(),
        temperature_c: parts[4].parse().ok(),
    })
}

/// System resources including a best-effort (short-timeout) GPU probe for the UI.
pub async fn read_resources_with_gpu(paths: &AppPaths) -> SystemResources {
    let mut res = read_resources(paths);
    res.gpu = read_gpu().await;
    res
}

pub fn read_resources(paths: &AppPaths) -> SystemResources {
    let mut res = SystemResources::default();
    if let Ok(loadavg) = std::fs::read_to_string("/proc/loadavg") {
        res.cpu_load_1m = loadavg.split_whitespace().next().and_then(|s| s.parse().ok());
    }
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        let get = |key: &str| -> Option<u64> {
            meminfo
                .lines()
                .find(|l| l.starts_with(key))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
                .map(|kb| kb / 1024)
        };
        res.memory_total_mb = get("MemTotal:");
        res.memory_available_mb = get("MemAvailable:");
    }
    // statvfs on the data directory.
    if let Ok(cpath) = std::ffi::CString::new(paths.data_dir.to_string_lossy().as_bytes()) {
        unsafe {
            let mut stat: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(cpath.as_ptr(), &mut stat) == 0 {
                let frsize = stat.f_frsize as f64;
                res.disk_free_gb = Some((stat.f_bavail as f64 * frsize) / 1_073_741_824.0);
                res.disk_total_gb = Some((stat.f_blocks as f64 * frsize) / 1_073_741_824.0);
            }
        }
    }
    res
}

pub fn detect_sensitive(topic: &str, description: &str, keywords: &str) -> bool {
    let text = format!("{} {}", topic, description).to_lowercase();
    keywords
        .split(',')
        .map(|k| k.trim().to_lowercase())
        .filter(|k| k.len() >= 3)
        .any(|k| text.contains(&k))
}
