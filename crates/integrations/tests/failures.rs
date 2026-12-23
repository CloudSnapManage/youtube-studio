//! Failure-injection tests for integrations: TTS OOM, Hyperframes render failure,
//! interrupted download resume and structured error classification.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use studio_core::models::DownloadRecord;
use studio_core::util::{new_id, now_rfc3339, sha256_bytes};
use studio_core::AppPaths;
use studio_db::Database;
use studio_integrations::assets::DownloadManager;
use studio_integrations::{hyperframe, qwen};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn temp_paths(tag: &str) -> AppPaths {
    let dir = std::env::temp_dir().join(format!("studio-int-{}-{}", tag, new_id("t")));
    let _ = std::fs::remove_dir_all(&dir);
    AppPaths::for_data_dir(dir).expect("paths")
}

fn write_script(dir: &std::path::Path, name: &str, body: &str) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path.to_string_lossy().to_string()
}

fn settings_with_python(python: &str) -> HashMap<String, String> {
    let mut s = HashMap::new();
    s.insert("qwen.python".into(), python.into());
    s.insert("qwen.timeout_seconds".into(), "20".into());
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tts_oom_is_classified_as_retryable_tts_oom() {
    let paths = temp_paths("tts-oom");
    let scripts = paths.tmp_dir.join("scripts");
    let out_dir = paths.tmp_dir.join("tts-out");

    // 1. Worker reports a structured OOM result.
    let py = write_script(
        &scripts,
        "fake_qwen_oom_result.sh",
        "#!/bin/sh\ncat >/dev/null\necho '@studio-result {\"ok\":false,\"code\":\"tts_oom\",\"message\":\"CUDA out of memory\",\"retryable\":true,\"guidance\":\"Close other GPU applications and retry.\"}'\nexit 1\n",
    );
    let err = qwen::synthesize_sample(&paths, &settings_with_python(&py), "English", "calm narrator", "hello", &out_dir)
        .await
        .expect_err("fake worker must fail");
    assert_eq!(err.code, "tts_oom");
    assert!(err.retryable);
    assert!(err.guidance.unwrap_or_default().contains("GPU"));

    // 2. Worker crashes without a result; stderr contains CUDA OOM -> classified as tts_oom.
    let py = write_script(
        &scripts,
        "fake_qwen_oom_stderr.sh",
        "#!/bin/sh\ncat >/dev/null\necho 'torch.OutOfMemoryError: CUDA out of memory. Tried to allocate 2.00 GiB' >&2\nexit 1\n",
    );
    let err = qwen::synthesize_sample(&paths, &settings_with_python(&py), "English", "calm narrator", "hello", &out_dir)
        .await
        .expect_err("fake worker must fail");
    assert_eq!(err.code, "tts_oom");
    assert!(err.retryable);

    // 3. Missing interpreter is reported with actionable guidance, not a silent cloud fallback.
    let mut s = HashMap::new();
    s.insert("qwen.python".into(), "/nonexistent/qwen-python".into());
    let err = qwen::synthesize_sample(&paths, &s, "English", "calm narrator", "hello", &out_dir)
        .await
        .expect_err("missing python must fail");
    assert_eq!(err.code, "tts_python_missing");
    assert!(err.guidance.unwrap_or_default().contains("qwen.python"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hyperframes_render_failure_and_missing_project_are_structured() {
    let paths = temp_paths("hf-fail");
    let project = paths.tmp_dir.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("index.html"), "<html><body>composition</body></html>").unwrap();
    std::fs::write(project.join("main.js"), "// timeline").unwrap();
    let output = paths.tmp_dir.join("out.mp4");

    // Project tree hash is deterministic and changes when a file is edited.
    let (h1, n1) = hyperframe::hash_project_tree(&project).unwrap();
    assert_eq!(n1, 2);
    std::fs::write(project.join("main.js"), "// timeline edited by user").unwrap();
    let (h2, _) = hyperframe::hash_project_tree(&project).unwrap();
    assert_ne!(h1, h2, "external project edits must change the project hash");

    // A failing renderer emits structured progress + result; error must be retryable render_failed.
    let scripts = paths.tmp_dir.join("scripts");
    let fake_hf = write_script(
        &scripts,
        "fake_hyperframes_fail.sh",
        "#!/bin/sh\necho '@hf-progress {\"pct\":42,\"code\":\"rendering\"}'\necho '@hf-result {\"ok\":false,\"error\":\"simulated boom\"}'\necho 'ffmpeg: simulated encoder failure' >&2\nexit 1\n",
    );
    let progress_seen = Arc::new(Mutex::new(Vec::<(u8, String)>::new()));
    let seen_clone = progress_seen.clone();
    let cb = move |pct: u8, msg: String| {
        seen_clone.lock().unwrap().push((pct, msg));
    };
    let err = hyperframe::render_project(&fake_hf, &project, &output, "landscape", 30, "draft", 30, &cb)
        .await
        .expect_err("fake renderer must fail");
    assert_eq!(err.code, "render_failed");
    assert!(err.retryable);
    assert!(err.message.contains("simulated encoder failure") || err.message.contains("simulated boom"), "message: {}", err.message);
    assert!(err.guidance.unwrap_or_default().contains("hyperframes check"));
    let seen = progress_seen.lock().unwrap().clone();
    assert_eq!(seen.first().map(|(p, _)| *p), Some(42), "progress must be parsed from @hf-progress: {seen:?}");

    // Missing project yields a specific error before spawning the CLI.
    let missing = paths.tmp_dir.join("does-not-exist");
    let err = hyperframe::render_project(&fake_hf, &missing, &output, "landscape", 30, "draft", 30, &|_, _| {})
        .await
        .expect_err("missing project must fail");
    assert_eq!(err.code, "hyperframe_project_missing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_download_resumes_from_partial_file() {
    let paths = temp_paths("download-resume");
    let db = Arc::new(Database::open(&paths.db_path).unwrap());
    let manager = DownloadManager::new(paths.clone(), db.clone());

    let data: Vec<u8> = (0..200_000u32).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let data = Arc::new(data);
    let expected_checksum = sha256_bytes(&data);
    let cut = 70_000usize;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ranges: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let connections = Arc::new(AtomicUsize::new(0));

    let data_srv = data.clone();
    let ranges_srv = ranges.clone();
    let conn_srv = connections.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let idx = conn_srv.fetch_add(1, Ordering::SeqCst);
            let data = data_srv.clone();
            let ranges = ranges_srv.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let range = req
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(|s| s.trim().to_string()));
                ranges.lock().unwrap().push(range.clone());
                let total = data.len();
                if idx == 0 {
                    // First attempt: advertise the full length, send only part of the body, then cut the connection.
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: bytes\r\nContent-Type: video/mp4\r\nConnection: close\r\n\r\n");
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&data[..cut]).await;
                    let _ = stream.flush().await;
                    drop(stream);
                } else {
                    // Second attempt: honour the Range header with 206 Partial Content.
                    let start: usize = range.as_deref().and_then(|r| r.trim_end_matches('-').parse().ok()).unwrap_or(0);
                    let body = &data[start.min(total)..];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{total}\r\nAccept-Ranges: bytes\r\nContent-Type: video/mp4\r\nConnection: close\r\n\r\n",
                        body.len(),
                        start,
                        total - 1
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                    let _ = stream.flush().await;
                }
            });
        }
    });

    let url = format!("http://{addr}/video/sample.mp4");
    let now = now_rfc3339();
    let mut rec = DownloadRecord {
        id: new_id("dl"),
        url: url.clone(),
        asset_id: None,
        status: "queued".into(),
        progress: 0.0,
        bytes_downloaded: 0,
        total_bytes: None,
        file_path: None,
        error: None,
        confirm_large: true,
        created_at: now.clone(),
        updated_at: now,
        source: "user".into(),
        metadata: serde_json::json!({}),
        license: None,
        license_status: None,
    };
    db.insert_download(&rec).unwrap();

    // Attempt 1 is interrupted mid-stream: it fails with a retryable structured error and keeps the .part file.
    let err = manager.execute(rec.clone(), vec!["test".into()], None).await.expect_err("first attempt must be interrupted");
    assert_eq!(err.code, "download_failed");
    assert!(err.retryable);
    let stored = db.get_download(&rec.id).unwrap().unwrap();
    assert_eq!(stored.status, "failed");
    assert!(stored.error.as_deref().unwrap_or("").contains("download_failed"));
    let part = paths.downloads_dir.join(format!("{}.part", rec.id));
    let partial_len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    assert!(partial_len >= cut as u64, "partial bytes must be preserved for resume (got {partial_len})");

    // Attempt 2 resumes from the partial file using an HTTP Range request and completes.
    rec.status = "failed".into();
    let asset = manager.execute(rec.clone(), vec!["test".into()], Some("CC0".into())).await.expect("resumed download must complete");
    assert_eq!(asset.size as usize, data.len());
    assert_eq!(asset.checksum, expected_checksum, "checksum must match the complete file");
    assert_eq!(asset.license_status, "user_declared");
    let stored = db.get_download(&rec.id).unwrap().unwrap();
    assert_eq!(stored.status, "completed");
    assert_eq!(stored.progress, 1.0);
    assert_eq!(stored.asset_id.as_deref(), Some(asset.id.as_str()));

    let seen = ranges.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "expected exactly two requests: {seen:?}");
    assert_eq!(seen[0], None, "first request has no Range header");
    assert_eq!(seen[1].as_deref(), Some(format!("{cut}-").as_str()), "second request must resume from the partial offset");
    assert_eq!(std::fs::read(&asset.path).unwrap().as_slice(), data.as_slice());
    assert!(!part.exists(), "part file should be moved into managed storage on completion");

    server.abort();
}
