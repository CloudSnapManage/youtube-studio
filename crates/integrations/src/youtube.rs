use crate::ffmpeg;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use studio_core::util::{atomic_write, now_rfc3339};
use studio_core::{AppPaths, StudioError, StudioResult};

pub const YOUTUBE_SCOPES: &str =
    "https://www.googleapis.com/auth/youtube.upload https://www.googleapis.com/auth/youtube.readonly";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: i64,
    pub scope: Option<String>,
    pub token_type: Option<String>,
    pub obtained_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClientSecret {
    pub client_id: String,
    pub client_secret: String,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub kind: String,
}

#[derive(Deserialize)]
struct RawSecret {
    #[serde(default)]
    installed: Option<RawSecretInner>,
    #[serde(default)]
    web: Option<RawSecretInner>,
}
#[derive(Deserialize)]
struct RawSecretInner {
    client_id: String,
    client_secret: String,
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    project_id: Option<String>,
}

pub fn token_path(paths: &AppPaths) -> PathBuf {
    paths.credentials_dir.join("youtube_oauth.json")
}

pub fn load_client_secret(path: &str) -> StudioResult<ClientSecret> {
    if path.trim().is_empty() {
        return Err(StudioError::new("youtube_setup_required", "No Google OAuth client secret is configured")
            .guidance("Choose a client_secret_*.json file from Google Cloud Console in Settings → YouTube."));
    }
    let raw = std::fs::read_to_string(path).map_err(|e| {
        StudioError::new("youtube_setup_required", format!("Could not read client secret file: {e}"))
            .guidance("Pick a valid OAuth client secret JSON file in Settings.")
    })?;
    let parsed: RawSecret = serde_json::from_str(&raw).map_err(|_| {
        StudioError::new("youtube_setup_required", "The selected file is not a Google OAuth client secret JSON")
    })?;
    if let Some(inner) = parsed.installed {
        Ok(ClientSecret {
            client_id: inner.client_id,
            client_secret: inner.client_secret,
            redirect_uris: inner.redirect_uris,
            project_id: inner.project_id,
            kind: "installed".into(),
        })
    } else if let Some(inner) = parsed.web {
        Ok(ClientSecret {
            client_id: inner.client_id,
            client_secret: inner.client_secret,
            redirect_uris: inner.redirect_uris,
            project_id: inner.project_id,
            kind: "web".into(),
        })
    } else {
        Err(StudioError::new("youtube_setup_required", "Client secret JSON has neither 'installed' nor 'web' credentials"))
    }
}

pub fn load_token(paths: &AppPaths) -> Option<OAuthToken> {
    let raw = std::fs::read_to_string(token_path(paths)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_token(paths: &AppPaths, token: &OAuthToken) -> StudioResult<()> {
    let path = token_path(paths);
    atomic_write(&path, serde_json::to_string_pretty(token)?.as_bytes())?;
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(&path)?.permissions();
    perms.set_mode(0o600);
    std::fs::set_permissions(&path, perms)?;
    Ok(())
}

pub fn oauth_status(paths: &AppPaths, client_secret_path: &str) -> Value {
    let secret_ok = !client_secret_path.trim().is_empty() && Path::new(client_secret_path).is_file();
    let token = load_token(paths);
    json!({
        "client_secret_present": secret_ok,
        "connected": token.is_some(),
        "has_refresh_token": token.as_ref().and_then(|t| t.refresh_token.as_ref()).is_some(),
        "expires_at": token.as_ref().map(|t| t.expires_at),
        "scope": token.as_ref().and_then(|t| t.scope.clone()),
        "redirect_uri": "http://127.0.0.1:47822/oauth2callback",
        "note": "OAuth tokens are stored with 0600 permissions and are never returned by the API."
    })
}

pub fn auth_url(secret: &ClientSecret, redirect_uri: &str, state: &str) -> String {
    format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&access_type=offline&prompt=consent&state={}",
        urlencoding::encode(&secret.client_id),
        urlencoding::encode(redirect_uri),
        urlencoding::encode(YOUTUBE_SCOPES),
        urlencoding::encode(state),
    )
}

fn now_epoch() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn parse_token_response(v: &Value, existing_refresh: Option<String>) -> StudioResult<OAuthToken> {
    let access = v
        .get("access_token")
        .and_then(|t| t.as_str())
        .ok_or_else(|| StudioError::new("youtube_auth_failed", "Google token response contained no access_token"))?;
    let expires_in = v.get("expires_in").and_then(|x| x.as_i64()).unwrap_or(3600);
    Ok(OAuthToken {
        access_token: access.to_string(),
        refresh_token: v
            .get("refresh_token")
            .and_then(|t| t.as_str())
            .map(str::to_string)
            .or(existing_refresh),
        expires_at: now_epoch() + expires_in,
        scope: v.get("scope").and_then(|s| s.as_str()).map(str::to_string),
        token_type: v.get("token_type").and_then(|s| s.as_str()).map(str::to_string),
        obtained_at: now_rfc3339(),
    })
}

pub async fn exchange_code(paths: &AppPaths, client_secret_path: &str, code: &str, redirect_uri: &str) -> StudioResult<OAuthToken> {
    let secret = load_client_secret(client_secret_path)?;
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("code", code),
            ("client_id", secret.client_id.as_str()),
            ("client_secret", secret.client_secret.as_str()),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let hint = if text.contains("redirect_uri_mismatch") {
            " Add http://127.0.0.1:47822/oauth2callback as an authorized redirect URI for this OAuth client, or use a Desktop app client."
        } else {
            ""
        };
        return Err(StudioError::new(
            "youtube_auth_failed",
            format!("Google OAuth code exchange failed ({status}).{hint}"),
        ));
    }
    let v: Value = serde_json::from_str(&text).map_err(|_| StudioError::new("youtube_auth_failed", "Google token response was not JSON"))?;
    let token = parse_token_response(&v, None)?;
    save_token(paths, &token)?;
    Ok(token)
}

pub async fn ensure_valid_token(paths: &AppPaths, client_secret_path: &str) -> StudioResult<OAuthToken> {
    let token = load_token(paths).ok_or_else(|| {
        StudioError::new("youtube_auth_required", "YouTube is not connected yet")
            .guidance("Open Diagnostics → YouTube and click Connect YouTube to complete OAuth consent.")
    })?;
    if token.expires_at > now_epoch() + 90 {
        return Ok(token);
    }
    let refresh = token.refresh_token.clone().ok_or_else(|| {
        StudioError::new("youtube_auth_required", "YouTube OAuth token expired and has no refresh token")
            .guidance("Reconnect YouTube in Diagnostics.")
    })?;
    let secret = load_client_secret(client_secret_path)?;
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let resp = client
        .post("https://oauth2.googleapis.com/token")
        .form(&[
            ("client_id", secret.client_id.as_str()),
            ("client_secret", secret.client_secret.as_str()),
            ("refresh_token", refresh.as_str()),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(StudioError::new("youtube_auth_failed", format!("YouTube token refresh failed ({status})"))
            .guidance("Reconnect YouTube in Diagnostics."));
    }
    let v: Value = serde_json::from_str(&text).map_err(|_| StudioError::new("youtube_auth_failed", "Token refresh response was not JSON"))?;
    let new_token = parse_token_response(&v, Some(refresh))?;
    save_token(paths, &new_token)?;
    Ok(new_token)
}

fn classify_google_error(status: StatusCode, body: &str) -> StudioError {
    let lower = body.to_lowercase();
    if status == StatusCode::UNAUTHORIZED {
        return StudioError::new("youtube_auth_required", "YouTube authorization expired or was revoked")
            .guidance("Reconnect YouTube in Diagnostics.");
    }
    if lower.contains("quotaexceeded") || lower.contains("dailylimitexceeded") || status == StatusCode::TOO_MANY_REQUESTS {
        return StudioError::new("youtube_quota_exceeded", "YouTube Data API quota exceeded")
            .retryable(true)
            .guidance("Wait for the quota to reset (usually midnight Pacific Time) or request a quota increase, then retry the upload stage.");
    }
    StudioError::new("youtube_api_error", format!("YouTube API error ({status}): {}", body.chars().take(400).collect::<String>()))
        .retryable(status.is_server_error())
}

pub async fn verify_video(paths: &AppPaths, client_secret_path: &str, video_id: &str) -> StudioResult<Value> {
    let token = ensure_valid_token(paths, client_secret_path).await?;
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let resp = client
        .get(format!("https://www.googleapis.com/youtube/v3/videos?part=snippet,status,processingDetails&id={}", urlencoding::encode(video_id)))
        .bearer_auth(&token.access_token)
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(classify_google_error(status, &text));
    }
    let v: Value = serde_json::from_str(&text)?;
    let item = v.get("items").and_then(|i| i.as_array()).and_then(|a| a.first()).cloned();
    Ok(json!({
        "found": item.is_some(),
        "video_id": video_id,
        "item": item,
        "checked_at": now_rfc3339(),
    }))
}

/// Upload a video with the YouTube Data API v3 resumable upload protocol, then set its thumbnail and verify it.
pub async fn upload_video(
    paths: &AppPaths,
    client_secret_path: &str,
    video_path: &Path,
    thumbnail_path: Option<&Path>,
    title: &str,
    description: &str,
    tags: &[String],
    category_id: &str,
    visibility: &str,
    timeout_secs: u64,
    progress: &(dyn Fn(u8, String) + Send + Sync),
) -> StudioResult<Value> {
    let token = ensure_valid_token(paths, client_secret_path).await?;
    let total = std::fs::metadata(video_path)?.len();
    if total == 0 {
        return Err(StudioError::new("upload_empty_file", "Rendered video file is empty"));
    }
    let client = Client::builder().connect_timeout(Duration::from_secs(20)).timeout(Duration::from_secs(300)).build()?;
    let body = json!({
        "snippet": {"title": title.chars().take(100).collect::<String>(), "description": description, "tags": tags, "categoryId": category_id},
        "status": {"privacyStatus": visibility, "selfDeclaredMadeForKids": false}
    });
    progress(2, "Requesting resumable upload session".into());
    let init = client
        .post("https://www.googleapis.com/upload/youtube/v3/videos?uploadType=resumable&part=snippet,status")
        .bearer_auth(&token.access_token)
        .header("X-Upload-Content-Length", total.to_string())
        .header("X-Upload-Content-Type", "video/mp4")
        .json(&body)
        .send()
        .await?;
    let init_status = init.status();
    let location = init.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_string);
    if !init_status.is_success() || location.is_none() {
        let text = init.text().await.unwrap_or_default();
        return Err(classify_google_error(init_status, &text));
    }
    let location = location.unwrap();
    let data = std::fs::read(video_path)?;
    let chunk_size: usize = 8 * 1024 * 1024;
    let started = std::time::Instant::now();
    let mut offset: usize = 0;
    let mut video_id: Option<String> = None;
    let mut retries = 0u32;
    while offset < data.len() {
        if started.elapsed() > Duration::from_secs(timeout_secs) {
            return Err(StudioError::new("upload_timeout", "YouTube upload exceeded the configured timeout").retryable(true));
        }
        let end = (offset + chunk_size).min(data.len());
        let chunk = data[offset..end].to_vec();
        let content_range = format!("bytes {}-{}/{}", offset, end - 1, data.len());
        let resp = client
            .put(&location)
            .bearer_auth(&token.access_token)
            .header("Content-Length", chunk.len().to_string())
            .header("Content-Range", content_range)
            .header("Content-Type", "video/mp4")
            .body(chunk)
            .send()
            .await;
        match resp {
            Ok(r) => {
                let status = r.status();
                if status.as_u16() == 308 {
                    // Resume incomplete: advance based on the Range response when available.
                    let range = r.headers().get("range").and_then(|v| v.to_str().ok()).map(str::to_string);
                    let next = range
                        .as_deref()
                        .and_then(|s| s.rsplit('-').next())
                        .and_then(|s| s.trim().parse::<usize>().ok())
                        .map(|last| last + 1)
                        .unwrap_or(end);
                    offset = next.max(end).min(data.len());
                    retries = 0;
                    let pct = (offset as f64 / data.len() as f64 * 86.0 + 8.0) as u8;
                    progress(pct, format!("Uploading video ({}%)", (offset as f64 / data.len() as f64 * 100.0) as u32));
                } else if status.is_success() {
                    let text = r.text().await.unwrap_or_default();
                    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    video_id = v.get("id").and_then(|i| i.as_str()).map(str::to_string);
                    offset = end;
                    break;
                } else if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                    retries += 1;
                    if retries > 4 {
                        let text = r.text().await.unwrap_or_default();
                        return Err(classify_google_error(status, &text));
                    }
                    tokio::time::sleep(Duration::from_secs(2u64.pow(retries.min(4)))).await;
                } else {
                    let text = r.text().await.unwrap_or_default();
                    return Err(classify_google_error(status, &text));
                }
            }
            Err(e) => {
                retries += 1;
                if retries > 4 {
                    return Err(StudioError::new("upload_interrupted", format!("Upload interrupted: {e}"))
                        .retryable(true)
                        .guidance("Retry the upload stage; a new resumable session will be created."));
                }
                tokio::time::sleep(Duration::from_secs(2u64.pow(retries.min(4)))).await;
            }
        }
    }
    let video_id = video_id.ok_or_else(|| StudioError::new("upload_failed", "YouTube upload finished without returning a video id").retryable(true))?;
    progress(92, "Video uploaded; setting thumbnail".into());
    let mut thumbnail_uploaded = false;
    let mut thumbnail_error: Option<String> = None;
    if let Some(thumb) = thumbnail_path {
        if thumb.exists() {
            match client
                .post(format!("https://www.googleapis.com/upload/youtube/v3/thumbnails/set?videoId={}&uploadType=media", urlencoding::encode(&video_id)))
                .bearer_auth(&token.access_token)
                .header("Content-Type", "image/png")
                .body(std::fs::read(thumb)?)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => thumbnail_uploaded = true,
                Ok(r) => {
                    let st = r.status();
                    let txt = r.text().await.unwrap_or_default();
                    thumbnail_error = Some(format!("thumbnail upload failed ({st}): {}", txt.chars().take(240).collect::<String>()));
                }
                Err(e) => thumbnail_error = Some(format!("thumbnail upload failed: {e}")),
            }
        }
    }
    progress(96, "Verifying uploaded video".into());
    let verification = match verify_video(paths, client_secret_path, &video_id).await {
        Ok(v) => v,
        Err(e) => json!({"found": false, "error": e.message}),
    };
    progress(100, "Upload complete".into());
    let duration = ffmpeg::probe_duration(video_path).await.unwrap_or(0.0);
    Ok(json!({
        "video_id": video_id,
        "url": format!("https://www.youtube.com/watch?v={video_id}"),
        "studio_url": format!("https://studio.youtube.com/video/{video_id}/edit"),
        "visibility": visibility,
        "title": title,
        "uploaded_at": now_rfc3339(),
        "video_path": video_path.to_string_lossy(),
        "video_bytes": total,
        "duration_secs": duration,
        "thumbnail_uploaded": thumbnail_uploaded,
        "thumbnail_error": thumbnail_error,
        "verification": verification,
        "simulated": false,
    }))
}
