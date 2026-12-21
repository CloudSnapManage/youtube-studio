use crate::system::run_capture;
use futures_util::StreamExt;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use studio_core::models::{Asset, DownloadRecord};
use studio_core::util::{new_id, now_rfc3339, safe_join, sanitize_filename, sha256_file};
use studio_core::{AppPaths, StudioError, StudioResult};
use studio_db::Database;
use tokio::io::AsyncWriteExt;

#[derive(Clone)]
pub struct DownloadManager {
    pub paths: AppPaths,
    pub db: Arc<Database>,
}

pub fn validate_url(url: &str) -> StudioResult<reqwest::Url> {
    let parsed = reqwest::Url::parse(url).map_err(|_| StudioError::validation("URL is not valid"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(StudioError::validation("Only http and https URLs are supported"));
    }
    Ok(parsed)
}

fn filename_from_url(url: &reqwest::Url) -> String {
    let last = url.path_segments().and_then(|s| s.last()).unwrap_or("");
    let decoded = urlencoding::decode(last).map(|s| s.to_string()).unwrap_or_else(|_| last.to_string());
    if decoded.trim().is_empty() {
        "download.bin".to_string()
    } else {
        sanitize_filename(&decoded)
    }
}

fn is_video_platform(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or("").to_lowercase();
    ["youtube.com", "youtu.be", "vimeo.com", "tiktok.com", "twitter.com", "x.com", "instagram.com", "facebook.com"]
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

fn large_limit(db: &Database) -> i64 {
    db.get_setting("assets.confirm_large_bytes")
        .ok()
        .flatten()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1_073_741_824)
}

impl DownloadManager {
    pub fn new(paths: AppPaths, db: Arc<Database>) -> Self {
        Self { paths, db }
    }

    pub async fn start_download(
        &self,
        url: &str,
        tags: Vec<String>,
        license: Option<String>,
        confirm_large: bool,
    ) -> StudioResult<DownloadRecord> {
        let parsed = validate_url(url)?;
        let now = now_rfc3339();
        let mut rec = DownloadRecord {
            id: new_id("dl"),
            url: parsed.to_string(),
            asset_id: None,
            status: "queued".into(),
            progress: 0.0,
            bytes_downloaded: 0,
            total_bytes: None,
            file_path: None,
            error: None,
            confirm_large,
            created_at: now.clone(),
            updated_at: now,
        };
        // Lightweight preflight for size confirmation.
        if !confirm_large {
            let limit = large_limit(&self.db);
            if is_video_platform(&parsed) {
                let args = ["--dump-single-json", "--no-download", "--no-playlist", "--no-warnings", parsed.as_str()];
                if let Ok((true, out, _)) = run_capture("yt-dlp", &args, 25).await {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
                        let size = v.get("filesize").or_else(|| v.get("filesize_approx")).and_then(|x| x.as_i64());
                        rec.total_bytes = size;
                        if size.map(|s| s > limit).unwrap_or(false) {
                            rec.status = "needs_confirmation".into();
                            rec.error = Some(format!("Estimated download is larger than {} GB. Confirm to continue.", limit as f64 / 1_073_741_824.0));
                            self.db.insert_download(&rec)?;
                            return Ok(rec);
                        }
                    }
                }
            } else if let Ok(resp) = reqwest::Client::new().head(parsed.clone()).timeout(Duration::from_secs(15)).send().await {
                if let Some(len) = resp.content_length() {
                    rec.total_bytes = Some(len as i64);
                    if len as i64 > limit {
                        rec.status = "needs_confirmation".into();
                        rec.error = Some(format!("File is {:.2} GB, larger than the {} GB confirmation threshold.", len as f64 / 1_073_741_824.0, limit as f64 / 1_073_741_824.0));
                        self.db.insert_download(&rec)?;
                        return Ok(rec);
                    }
                }
            }
        }
        self.db.insert_download(&rec)?;
        let mgr = self.clone();
        let rec2 = rec.clone();
        tokio::spawn(async move {
            let _ = mgr.execute(rec2, tags, license).await;
        });
        Ok(rec)
    }

    /// Execute a queued download to completion (also usable by workflow stages).
    pub async fn execute(&self, mut rec: DownloadRecord, tags: Vec<String>, license: Option<String>) -> StudioResult<Asset> {
        let parsed = validate_url(&rec.url)?;
        rec.status = "downloading".into();
        rec.updated_at = now_rfc3339();
        self.db.update_download(&rec)?;
        let result = if is_video_platform(&parsed) {
            self.run_ytdlp(&mut rec).await
        } else {
            self.run_http(&mut rec).await
        };
        match result {
            Ok((file_path, filename, mime, provenance)) => {
                let checksum = sha256_file(&file_path)?;
                if let Some(existing) = self.db.find_asset_by_checksum(&checksum)? {
                    let _ = std::fs::remove_file(&file_path);
                    rec.asset_id = Some(existing.id.clone());
                    rec.status = "completed".into();
                    rec.progress = 1.0;
                    rec.file_path = Some(existing.path.clone());
                    rec.error = None;
                    rec.updated_at = now_rfc3339();
                    self.db.update_download(&rec)?;
                    let _ = self.db.log_activity(None, None, "info", "asset_deduplicated", &format!("Downloaded file matched existing asset {} by checksum", existing.filename), json!({"asset_id": existing.id, "download_id": rec.id}));
                    return Ok(existing);
                }
                let size = std::fs::metadata(&file_path)?.len() as i64;
                let dir = safe_join(&self.paths.assets_dir, &checksum[..2])?.join(&checksum);
                std::fs::create_dir_all(&dir)?;
                let final_path = dir.join(sanitize_filename(&filename));
                if final_path.exists() {
                    let _ = std::fs::remove_file(&final_path);
                }
                if std::fs::rename(&file_path, &final_path).is_err() {
                    std::fs::copy(&file_path, &final_path)?;
                    let _ = std::fs::remove_file(&file_path);
                }
                let now = now_rfc3339();
                let asset = Asset {
                    id: new_id("asset"),
                    filename: filename.clone(),
                    path: final_path.to_string_lossy().to_string(),
                    mime,
                    size,
                    checksum: checksum.clone(),
                    source_url: Some(rec.url.clone()),
                    provenance,
                    license: license.clone().unwrap_or_else(|| "unknown".into()),
                    license_status: if license.is_some() { "user_declared".into() } else { "unverified".into() },
                    tags,
                    status: "ready".into(),
                    created_at: now,
                };
                self.db.insert_asset(&asset)?;
                rec.asset_id = Some(asset.id.clone());
                rec.status = "completed".into();
                rec.progress = 1.0;
                rec.file_path = Some(asset.path.clone());
                rec.error = None;
                rec.updated_at = now_rfc3339();
                self.db.update_download(&rec)?;
                let _ = self.db.log_activity(None, None, "info", "asset_downloaded", &format!("Downloaded asset {} ({} bytes)", asset.filename, asset.size), json!({"asset_id": asset.id, "download_id": rec.id}));
                Ok(asset)
            }
            Err(e) => {
                rec.status = "failed".to_string();
                rec.error = Some(format!("[{}] {}", e.code, e.message));
                rec.updated_at = now_rfc3339();
                let _ = self.db.update_download(&rec);
                Err(e)
            }
        }
    }

    async fn run_http(&self, rec: &mut DownloadRecord) -> StudioResult<(PathBuf, String, String, serde_json::Value)> {
        let url = validate_url(&rec.url)?;
        let filename = filename_from_url(&url);
        let part_path = safe_join(&self.paths.downloads_dir, &format!("{}.part", rec.id))?;
        let existing = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(1800))
            .redirect(reqwest::redirect::Policy::limited(8))
            .build()?;
        let mut req = client.get(url.clone());
        if existing > 0 {
            req = req.header("Range", format!("bytes={existing}-"));
        }
        let resp = req.send().await.map_err(|e| {
            StudioError::new("download_failed", format!("Download request failed: {e}")).retryable(true)
        })?;
        let status = resp.status();
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            let _ = std::fs::remove_file(&part_path);
            return Err(StudioError::new("download_failed", "Resume range was rejected; retry the download").retryable(true));
        }
        if !status.is_success() {
            return Err(StudioError::new("download_failed", format!("Server returned {status} for {}", url))
                .retryable(status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS));
        }
        let append = status == reqwest::StatusCode::PARTIAL_CONTENT && existing > 0;
        let total = resp.content_length().map(|n| n as i64 + if append { existing as i64 } else { 0 });
        rec.total_bytes = total;
        let mut file = if append {
            tokio::fs::OpenOptions::new().append(true).open(&part_path).await?
        } else {
            tokio::fs::File::create(&part_path).await?
        };
        let mut downloaded: i64 = if append { existing as i64 } else { 0 };
        let mut stream = resp.bytes_stream();
        let mut last_update = std::time::Instant::now();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| StudioError::new("download_failed", format!("Download stream interrupted: {e}")).retryable(true))?;
            file.write_all(&chunk).await?;
            downloaded += chunk.len() as i64;
            if last_update.elapsed() > Duration::from_millis(700) {
                rec.bytes_downloaded = downloaded;
                rec.progress = total.map(|t| (downloaded as f64 / t.max(1) as f64).clamp(0.0, 0.99)).unwrap_or(0.0);
                rec.updated_at = now_rfc3339();
                let _ = self.db.update_download(rec);
                last_update = std::time::Instant::now();
            }
        }
        file.flush().await?;
        file.sync_all().await?;
        rec.bytes_downloaded = downloaded;
        rec.total_bytes = total.or(Some(downloaded));
        rec.progress = 0.99;
        rec.updated_at = now_rfc3339();
        let _ = self.db.update_download(rec);
        let mime = mime_guess::from_path(&filename).first_or_octet_stream().essence_str().to_string();
        let provenance = json!({
            "source": "http_download",
            "source_url": rec.url,
            "download_id": rec.id,
            "retrieved_at": now_rfc3339(),
        });
        Ok((part_path, filename, mime, provenance))
    }

    async fn run_ytdlp(&self, rec: &mut DownloadRecord) -> StudioResult<(PathBuf, String, String, serde_json::Value)> {
        let out_template = self.paths.downloads_dir.join(format!("{}.%(ext)s", rec.id));
        let template_str = out_template.to_string_lossy().to_string();
        let mut child = tokio::process::Command::new("yt-dlp")
            .args([
                "--no-playlist",
                "--newline",
                "--no-warnings",
                "--restrict-filenames",
                "-o",
                &template_str,
                "--print",
                "after_move:filepath",
                &rec.url,
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| StudioError::new("ytdlp_missing", format!("Could not start yt-dlp: {e}"))
                .guidance("Install yt-dlp and make sure it is on PATH."))?;
        let stdout = child.stdout.take().ok_or_else(|| StudioError::internal("yt-dlp stdout unavailable"))?;
        let stderr = child.stderr.take().ok_or_else(|| StudioError::internal("yt-dlp stderr unavailable"))?;
        let stderr_task = tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            let mut text = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                text.push_str(&line);
                text.push('\n');
            }
            text
        });
        let work = async {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            let mut last_path: Option<String> = None;
            let mut last_update = std::time::Instant::now();
            while let Some(line) = lines.next_line().await? {
                let trimmed = line.trim();
                if let Some(pct_idx) = trimmed.find("%") {
                    let prefix = &trimmed[..pct_idx];
                    if let Some(num) = prefix.split_whitespace().last().and_then(|s| s.parse::<f64>().ok()) {
                        rec.progress = (num / 100.0).clamp(0.0, 0.99);
                        rec.updated_at = now_rfc3339();
                        if last_update.elapsed() > Duration::from_millis(700) {
                            let _ = self.db.update_download(rec);
                            last_update = std::time::Instant::now();
                        }
                    }
                } else if trimmed.starts_with('/') && Path::new(trimmed).exists() {
                    last_path = Some(trimmed.to_string());
                }
            }
            let status = child.wait().await?;
            let stderr_text = stderr_task.await.unwrap_or_default();
            Ok::<_, StudioError>((status, last_path, stderr_text))
        };
        let (status, last_path, stderr_text) = tokio::time::timeout(Duration::from_secs(1800), work)
            .await
            .map_err(|_| StudioError::new("download_timeout", "yt-dlp download timed out").retryable(true))??;
        if !status.success() {
            let tail: String = stderr_text.chars().rev().take(800).collect::<String>().chars().rev().collect();
            return Err(StudioError::new("download_failed", format!("yt-dlp failed: {}", tail.trim())).retryable(true));
        }
        let path = if let Some(p) = last_path {
            PathBuf::from(p)
        } else {
            let mut found = None;
            for entry in std::fs::read_dir(&self.paths.downloads_dir)? {
                let e = entry?;
                if e.file_name().to_string_lossy().starts_with(&rec.id) {
                    found = Some(e.path());
                    break;
                }
            }
            found.ok_or_else(|| StudioError::new("download_failed", "yt-dlp did not report an output file"))?
        };
        self.paths.require_inside(&path)?;
        let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("video.bin").to_string();
        let mime = mime_guess::from_path(&filename).first_or_octet_stream().essence_str().to_string();
        let provenance = json!({
            "source": "yt_dlp",
            "source_url": rec.url,
            "download_id": rec.id,
            "retrieved_at": now_rfc3339(),
        });
        Ok((path, filename, mime, provenance))
    }
}

/// Helper for the asset library to group assets by tags.
pub fn asset_tag_counts(assets: &[Asset]) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for a in assets {
        for t in &a.tags {
            *map.entry(t.clone()).or_insert(0) += 1;
        }
    }
    map
}
