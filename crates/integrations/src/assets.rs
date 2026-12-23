use crate::system::run_capture;
use futures_util::StreamExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use studio_core::models::{Asset, DownloadRecord};
use studio_core::util::{new_id, now_rfc3339, safe_join, sanitize_filename, sha256_file};
use studio_core::{AppPaths, StudioError, StudioResult};
use studio_db::Database;
use tokio::io::AsyncWriteExt;

pub const DEFAULT_LARGE_CONFIRM_BYTES: i64 = 1_073_741_824;
const WEBPAGE_MAX_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_OPENVERSE_API: &str = "https://api.openverse.org/v1/images/";

#[derive(Clone)]
pub struct DownloadManager {
    pub paths: AppPaths,
    pub db: Arc<Database>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaCandidate {
    pub url: String,
    pub media_type: String,
    pub source: String,
    #[serde(default)]
    pub page_url: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub creator: Option<String>,
    #[serde(default)]
    pub publisher: Option<String>,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub license_url: Option<String>,
    #[serde(default)]
    pub attribution: String,
    #[serde(default)]
    pub metadata: Value,
}

#[derive(Debug, Clone, Default)]
pub struct PageMetadata {
    pub title: Option<String>,
    pub description: Option<String>,
    pub creator: Option<String>,
    pub publisher: Option<String>,
    pub license: Option<String>,
    pub license_url: Option<String>,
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
        .unwrap_or(DEFAULT_LARGE_CONFIRM_BYTES)
}

fn lower(s: &str) -> String {
    s.trim().to_lowercase()
}

fn is_media_mime(mime: &str) -> bool {
    let m = mime.split(';').next().unwrap_or("").trim().to_lowercase();
    m.starts_with("image/") || m.starts_with("video/") || m.starts_with("audio/")
}

fn is_html_mime(mime: &str) -> bool {
    let m = mime.to_lowercase();
    m.contains("text/html") || m.contains("application/xhtml")
}

fn media_kind_from_mime(mime: &str) -> &'static str {
    let m = mime.to_lowercase();
    if m.starts_with("video/") { "video" } else if m.starts_with("audio/") { "audio" } else { "image" }
}

fn media_kind_from_path(path: &str) -> Option<&'static str> {
    let p = path.split('?').next().unwrap_or(path).to_lowercase();
    for (ext, kind) in [
        (".jpg", "image"), (".jpeg", "image"), (".png", "image"), (".webp", "image"), (".gif", "image"), (".svg", "image"), (".avif", "image"),
        (".mp4", "video"), (".webm", "video"), (".mov", "video"), (".mkv", "video"),
        (".mp3", "audio"), (".wav", "audio"), (".m4a", "audio"), (".ogg", "audio"),
    ] {
        if p.ends_with(ext) { return Some(kind); }
    }
    None
}

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

fn clean_text(s: &str) -> String {
    let t = decode_entities(s);
    t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(500).collect()
}

fn strip_tags(s: &str) -> String {
    let re = Regex::new(r"(?is)<[^>]+>").unwrap();
    clean_text(&re.replace_all(s, " "))
}

fn parse_attrs(tag: &str) -> HashMap<String, String> {
    let re = Regex::new(r#"(?is)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#).unwrap();
    let mut out = HashMap::new();
    for cap in re.captures_iter(tag) {
        let key = cap.get(1).map(|m| m.as_str().to_lowercase()).unwrap_or_default();
        let val = cap.get(2).or_else(|| cap.get(3)).or_else(|| cap.get(4)).map(|m| decode_entities(m.as_str())).unwrap_or_default();
        if !key.is_empty() {
            out.entry(key).or_insert(val);
        }
    }
    out
}

fn resolve_url(base: &reqwest::Url, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("data:") || raw.starts_with("javascript:") || raw.starts_with("#") {
        return None;
    }
    let joined = base.join(raw).ok()?;
    if matches!(joined.scheme(), "http" | "https") {
        Some(joined.to_string())
    } else {
        None
    }
}

fn attribution(meta: &PageMetadata, page_url: Option<&str>, source: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(c) = &meta.creator { parts.push(c.clone()); }
    if let Some(p) = &meta.publisher { parts.push(p.clone()); }
    let lic = meta.license.clone().unwrap_or_else(|| "unknown".into());
    parts.push(format!("license: {lic}"));
    if let Some(u) = page_url {
        parts.push(u.to_string());
    } else if !source.is_empty() {
        parts.push(source.to_string());
    }
    parts.join(" · ")
}

fn parse_html_media(base: &reqwest::Url, html: &str, meta: &PageMetadata, limit: usize) -> Vec<MediaCandidate> {
    let mut urls: Vec<(String, &'static str, Option<String>)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |raw: &str, hint: &'static str, alt: Option<String>, urls: &mut Vec<(String, &'static str, Option<String>)>, seen: &mut HashSet<String>| {
        if urls.len() >= limit { return; }
        if let Some(u) = resolve_url(base, raw) {
            if seen.insert(u.clone()) {
                urls.push((u, hint, alt));
            }
        }
    };

    // OpenGraph / Twitter meta tags.
    let meta_re = Regex::new(r"(?is)<meta\s+[^>]*>").unwrap();
    for m in meta_re.find_iter(html) {
        let attrs = parse_attrs(m.as_str());
        let key = attrs.get("property").or_else(|| attrs.get("name")).map(|s| s.to_lowercase()).unwrap_or_default();
        let Some(content) = attrs.get("content") else { continue };
        let hint = match key.as_str() {
            "og:image" | "og:image:url" | "og:image:secure_url" | "twitter:image" | "twitter:image:src" => Some("image"),
            "og:video" | "og:video:url" | "og:video:secure_url" | "twitter:player:stream" => Some("video"),
            _ => None,
        };
        if let Some(h) = hint {
            push(content, h, None, &mut urls, &mut seen);
        }
    }

    // Inline images/videos/sources and links to obvious media files.
    let tag_re = Regex::new(r"(?is)<(?:img|video|source|a|link)\b[^>]*>").unwrap();
    for m in tag_re.find_iter(html) {
        let tag_text = m.as_str();
        let tag_name = tag_text.trim_start_matches('<').split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or("").to_lowercase();
        let attrs = parse_attrs(tag_text);
        let alt = attrs.get("alt").or_else(|| attrs.get("title")).map(|s| clean_text(s));
        let rel = attrs.get("rel").map(|s| s.to_lowercase()).unwrap_or_default();
        if tag_name == "link" && rel.contains("license") {
            continue;
        }
        let mut candidates: Vec<(&str, &'static str)> = Vec::new();
        if tag_name == "img" {
            for k in ["src", "data-src", "data-original"] {
                if let Some(v) = attrs.get(k) { candidates.push((v.as_str(), "image")); }
            }
        } else if tag_name == "video" {
            for k in ["src", "data-src"] {
                if let Some(v) = attrs.get(k) { candidates.push((v.as_str(), "video")); }
            }
            if let Some(v) = attrs.get("poster") { candidates.push((v.as_str(), "image")); }
        } else if tag_name == "source" {
            let kind = attrs.get("type").map(|t| if t.starts_with("video/") { "video" } else if t.starts_with("audio/") { "audio" } else { "image" }).unwrap_or("video");
            if let Some(v) = attrs.get("src") { candidates.push((v.as_str(), kind)); }
        } else if tag_name == "a" {
            if let Some(v) = attrs.get("href") {
                if let Some(kind) = media_kind_from_path(v) {
                    candidates.push((v.as_str(), kind));
                }
            }
        }
        for (v, kind) in candidates {
            push(v, kind, alt.clone(), &mut urls, &mut seen);
        }
    }

    urls.into_iter()
        .map(|(url, media_type, alt)| {
            let mut md = meta.clone();
            if md.title.is_none() {
                md.title = alt.clone();
            }
            let attr = attribution(&md, Some(base.as_str()), "webpage");
            let mut metadata = json!({
                "source": "webpage",
                "page_url": base.to_string(),
                "landing_url": base.to_string(),
                "title": md.title,
                "description": md.description,
                "creator": md.creator,
                "publisher": md.publisher,
                "license": md.license.clone().unwrap_or_else(|| "unknown".into()),
                "license_url": md.license_url,
                "media_type": media_type,
                "attribution": attr,
            });
            if let Some(obj) = metadata.as_object_mut() {
                if let Some(a) = alt { obj.insert("alt_text".into(), json!(a)); }
            }
            MediaCandidate {
                url,
                media_type: media_type.to_string(),
                source: "webpage".into(),
                page_url: Some(base.to_string()),
                title: md.title.clone(),
                creator: md.creator.clone(),
                publisher: md.publisher.clone(),
                license: md.license.clone().unwrap_or_else(|| "unknown".into()),
                license_url: md.license_url.clone(),
                attribution: attr,
                metadata,
            }
        })
        .collect()
}

pub fn extract_page_metadata(html: &str) -> PageMetadata {
    let mut meta = PageMetadata::default();
    let title_re = Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap();
    if let Some(c) = title_re.captures(html) {
        meta.title = Some(strip_tags(c.get(1).map(|m| m.as_str()).unwrap_or("")));
    }
    let meta_re = Regex::new(r"(?is)<meta\s+[^>]*>").unwrap();
    for m in meta_re.find_iter(html) {
        let attrs = parse_attrs(m.as_str());
        let key = attrs.get("property").or_else(|| attrs.get("name")).or_else(|| attrs.get("itemprop")).map(|s| s.to_lowercase()).unwrap_or_default();
        let Some(content) = attrs.get("content").map(|s| clean_text(s)).filter(|s| !s.is_empty()) else { continue };
        match key.as_str() {
            "og:title" | "twitter:title" | "title" => if meta.title.as_deref().map(|s| s.is_empty()).unwrap_or(true) { meta.title = Some(content); },
            "description" | "og:description" | "twitter:description" => { meta.description = Some(content); }
            "author" | "article:author" | "og:article:author" | "creator" => { if meta.creator.is_none() { meta.creator = Some(content); } }
            "og:site_name" | "publisher" | "application-name" => { meta.publisher = Some(content); }
            "license" | "dc:rights" | "dcterms:license" => { meta.license = Some(content); }
            _ => {}
        }
    }
    let link_re = Regex::new(r"(?is)<link\s+[^>]*>").unwrap();
    for m in link_re.find_iter(html) {
        let attrs = parse_attrs(m.as_str());
        let rel = attrs.get("rel").map(|s| s.to_lowercase()).unwrap_or_default();
        if rel.split_whitespace().any(|r| r == "license") {
            if let Some(href) = attrs.get("href") {
                meta.license_url = Some(href.clone());
                if meta.license.is_none() {
                    meta.license = Some(href.clone());
                }
            }
        }
    }
    meta
}

fn direct_candidate(url: &reqwest::Url, content_type: Option<&str>) -> MediaCandidate {
    let ct = content_type.unwrap_or("").to_lowercase();
    let media_type = if is_media_mime(&ct) {
        media_kind_from_mime(&ct)
    } else {
        media_kind_from_path(url.path()).unwrap_or("media")
    };
    let meta = PageMetadata::default();
    let attr = attribution(&meta, None, &url.to_string());
    MediaCandidate {
        url: url.to_string(),
        media_type: media_type.to_string(),
        source: "direct_url".into(),
        page_url: None,
        title: None,
        creator: None,
        publisher: None,
        license: "unknown".into(),
        license_url: None,
        attribution: attr.clone(),
        metadata: json!({
            "source": "direct_url",
            "media_type": media_type,
            "content_type": content_type,
            "license": "unknown",
            "attribution": attr,
            "note": "License was not supplied by the URL owner; human review is required before publishing."
        }),
    }
}

async fn fetch_html_limited(resp: reqwest::Response) -> StudioResult<String> {
    let mut stream = resp.bytes_stream();
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| StudioError::new("webpage_read_failed", format!("Could not read webpage: {e}")).retryable(true))?;
        let remaining = WEBPAGE_MAX_BYTES.saturating_sub(bytes.len());
        if remaining == 0 { break; }
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

/// Inspect an HTML page and return media candidates plus page metadata.
pub async fn inspect_webpage(url: &str, limit: usize) -> StudioResult<(PageMetadata, Vec<MediaCandidate>)> {
    let parsed = validate_url(url)?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(8))
        .user_agent("youtube-studio-asset-discovery/1.0")
        .build()?;
    let resp = client.get(parsed.clone()).send().await.map_err(|e| {
        StudioError::new("webpage_fetch_failed", format!("Could not fetch webpage {url}: {e}")).retryable(true)
    })?;
    let status = resp.status();
    if !status.is_success() {
        return Err(StudioError::new("webpage_fetch_failed", format!("Webpage {url} returned HTTP {status}"))
            .retryable(status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS));
    }
    let ct = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if !is_html_mime(&ct) {
        return Err(StudioError::new("not_webpage", format!("URL {url} is not an HTML webpage (content-type: {})", if ct.is_empty() { "unknown" } else { &ct }))
            .guidance("Use the URL as a direct media URL instead."));
    }
    let final_url = resp.url().clone();
    let html = fetch_html_limited(resp).await?;
    let meta = extract_page_metadata(&html);
    let media = parse_html_media(&final_url, &html, &meta, limit.clamp(1, 50));
    Ok((meta, media))
}

/// Resolve any user URL into one or more media candidates. Direct image/video/audio URLs
/// return one candidate without downloading the body; HTML pages are parsed for media links.
pub async fn inspect_url_candidates(url: &str, limit: usize) -> StudioResult<Vec<MediaCandidate>> {
    let parsed = validate_url(url)?;
    if is_video_platform(&parsed) {
        return Ok(vec![MediaCandidate {
            url: parsed.to_string(),
            media_type: "video".into(),
            source: "video_platform".into(),
            page_url: Some(parsed.to_string()),
            title: None,
            creator: None,
            publisher: None,
            license: "unknown".into(),
            license_url: None,
            attribution: format!("Video platform source · license: unknown · {parsed}"),
            metadata: json!({
                "source": "video_platform",
                "source_url": parsed.to_string(),
                "page_url": parsed.to_string(),
                "media_type": "video",
                "license": "unknown",
                "note": "yt-dlp downloads the platform media; verify rights before publishing."
            }),
        }]);
    }
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(8))
        .user_agent("youtube-studio-asset-discovery/1.0")
        .build()?;
    let resp = client.get(parsed.clone()).send().await.map_err(|e| {
        StudioError::new("asset_inspect_failed", format!("Could not inspect {url}: {e}")).retryable(true)
    })?;
    let status = resp.status();
    if !status.is_success() {
        return Err(StudioError::new("asset_inspect_failed", format!("{url} returned HTTP {status}"))
            .retryable(status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS));
    }
    let ct = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if is_html_mime(&ct) {
        let final_url = resp.url().clone();
        let html = fetch_html_limited(resp).await?;
        let meta = extract_page_metadata(&html);
        let media = parse_html_media(&final_url, &html, &meta, limit.clamp(1, 50));
        if media.is_empty() {
            return Err(StudioError::new("no_media_found", format!("Webpage {url} contains no usable image, video or audio URLs"))
                .guidance("Add direct media URLs to the production or choose a different page."));
        }
        return Ok(media);
    }
    if is_media_mime(&ct) || ct.to_lowercase().contains("application/octet-stream") {
        let mut c = direct_candidate(resp.url(), Some(&ct));
        c.url = parsed.to_string();
        return Ok(vec![c]);
    }
    if media_kind_from_path(parsed.path()).is_some() && ct.trim().is_empty() {
        return Ok(vec![direct_candidate(&parsed, Some(&ct))]);
    }
    Err(StudioError::new("unsupported_content_type", format!("URL {url} returned non-media content-type '{}'", if ct.is_empty() { "unknown" } else { &ct }))
        .guidance("Only direct image/video/audio files and HTML pages containing media are supported."))
}

/// Search Openverse for openly licensed images. The provider-reported license and attribution
/// metadata are preserved verbatim; no license is inferred when the provider omits it.
pub async fn search_openverse(query: &str, max_results: usize) -> StudioResult<Vec<MediaCandidate>> {
    let base = std::env::var("STUDIO_OPENVERSE_API_URL").unwrap_or_else(|_| DEFAULT_OPENVERSE_API.to_string());
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .user_agent("youtube-studio-asset-discovery/1.0")
        .build()?;
    let resp = client
        .get(&base)
        .query(&[("q", query), ("page_size", &max_results.clamp(1, 20).to_string()), ("license_type", &"all".to_string())])
        .send()
        .await
        .map_err(|e| StudioError::new("asset_discovery_failed", format!("Openverse request failed: {e}")).retryable(true))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(StudioError::new("asset_discovery_failed", format!("Openverse returned HTTP {status}"))
            .retryable(status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS));
    }
    let body: Value = resp.json().await.map_err(|e| StudioError::new("asset_discovery_failed", format!("Openverse returned invalid JSON: {e}")))?;
    let mut out = Vec::new();
    for item in body.get("results").and_then(|r| r.as_array()).cloned().unwrap_or_default().into_iter().take(max_results) {
        let Some(url) = item.get("url").and_then(|u| u.as_str()).and_then(|u| validate_url(u).ok()) else { continue };
        let title = item.get("title").and_then(|v| v.as_str()).map(clean_text).filter(|s| !s.is_empty());
        let creator = item.get("creator").and_then(|v| v.as_str()).map(clean_text).filter(|s| !s.is_empty());
        let provider = item.get("provider").and_then(|v| v.as_str()).map(clean_text).filter(|s| !s.is_empty());
        let source_name = item.get("source").and_then(|v| v.as_str()).map(clean_text).filter(|s| !s.is_empty());
        let license = item.get("license").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let license_version = item.get("license_version").and_then(|v| v.as_str()).map(str::to_string);
        let license_url = item.get("license_url").and_then(|v| v.as_str()).map(str::to_string);
        let landing = item.get("foreign_landing_url").and_then(|v| v.as_str()).map(str::to_string);
        let filesize = item.get("filesize").and_then(|v| v.as_i64());
        let license_display = match (license.clone(), license_version.clone()) {
            (Some(l), Some(v)) if !l.to_lowercase().starts_with("cc0") => format!("{l} {v}"),
            (Some(l), _) => l,
            _ => "unknown".into(),
        };
        let meta = PageMetadata {
            title: title.clone(),
            description: item.get("description").and_then(|v| v.as_str()).map(clean_text),
            creator: creator.clone(),
            publisher: provider.clone().or_else(|| source_name.clone()),
            license: Some(license_display.clone()),
            license_url: license_url.clone(),
        };
        let attr = attribution(&meta, None, "Openverse");
        let mut metadata = json!({
            "source": "openverse",
            "attribution": attr,
            "discovered_via": "openverse",
            "query": query,
            "title": title,
            "creator": creator,
            "publisher": provider.clone().or(source_name.clone()),
            "provider": provider,
            "provider_source": source_name,
            "license": license_display,
            "license_version": license_version,
            "license_url": license_url,
            "landing_url": landing,
            "page_url": landing,
            "filesize": filesize,
            "width": item.get("width").cloned().unwrap_or(Value::Null),
            "height": item.get("height").cloned().unwrap_or(Value::Null),
            "media_type": "image",
            "attribution_required": true,
            "note": "License and attribution are provider-reported by Openverse; keep attribution with the asset and review before publishing."
        });
        if let (Some(obj), Some(fs)) = (metadata.as_object_mut(), filesize) {
            obj.insert("expected_bytes".into(), json!(fs));
        }
        out.push(MediaCandidate {
            url: url.to_string(),
            media_type: "image".into(),
            source: "openverse".into(),
            page_url: landing,
            title,
            creator,
            publisher: provider,
            license: license_display,
            license_url,
            attribution: attr,
            metadata,
        });
    }
    Ok(out)
}

/// Run a bounded Openverse discovery pass over several queries, collecting failures instead of
/// aborting the whole stage when one query fails.
pub async fn discover_openverse_assets(queries: &[String], per_query: usize, max_total: usize) -> (Vec<MediaCandidate>, Vec<Value>) {
    let mut candidates: Vec<MediaCandidate> = Vec::new();
    let mut failures: Vec<Value> = Vec::new();
    let mut seen_queries: HashSet<String> = HashSet::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    for raw in queries {
        let q = raw.trim();
        if q.is_empty() { continue; }
        let key = q.to_lowercase();
        if !seen_queries.insert(key) { continue; }
        if seen_queries.len() > 4 { break; }
        match search_openverse(q, per_query).await {
            Ok(found) => {
                for c in found {
                    if candidates.len() >= max_total { break; }
                    if seen_urls.insert(c.url.clone()) {
                        candidates.push(c);
                    }
                }
            }
            Err(e) => {
                failures.push(json!({
                    "stage": "asset_discovery",
                    "provider": "openverse",
                    "query": q,
                    "code": e.code,
                    "message": e.message,
                    "retryable": e.retryable,
                }));
            }
        }
        if candidates.len() >= max_total { break; }
    }
    (candidates, failures)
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
        self.start_download_with(url, tags, license, None, json!({}), confirm_large, "user").await
    }

    /// Start a download with preserved provider/page attribution metadata.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_download_with(
        &self,
        url: &str,
        tags: Vec<String>,
        license: Option<String>,
        license_status: Option<String>,
        metadata: Value,
        confirm_large: bool,
        source: &str,
    ) -> StudioResult<DownloadRecord> {
        let parsed = validate_url(url)?;
        let now = now_rfc3339();
        let meta_license = metadata.get("license").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty() && s != "unknown");
        let license = license.filter(|s| !s.trim().is_empty() && s != "unknown").or(meta_license);
        let status = license_status.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            if license.is_some() {
                match source {
                    "user" => "user_declared".to_string(),
                    _ => "provider_reported".to_string(),
                }
            } else {
                "unverified".to_string()
            }
        });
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
            source: source.to_string(),
            metadata,
            license,
            license_status: Some(status),
        };
        let limit = large_limit(&self.db);
        // Provider-declared size can trigger confirmation without any network transfer.
        if !confirm_large {
            if let Some(expected) = rec.metadata.get("expected_bytes").or_else(|| rec.metadata.get("filesize")).and_then(|v| v.as_i64()) {
                rec.total_bytes = Some(expected);
                if expected > limit {
                    rec.status = "needs_confirmation".into();
                    rec.error = Some(format!("File is {:.2} GB, larger than the {} GB confirmation threshold.", expected as f64 / 1_073_741_824.0, limit as f64 / 1_073_741_824.0));
                    self.db.insert_download(&rec)?;
                    return Ok(rec);
                }
            }
        }
        // Lightweight preflight for size confirmation and content validation.
        if is_video_platform(&parsed) {
            if !confirm_large {
                let args = ["--dump-single-json", "--no-download", "--no-playlist", "--no-warnings", parsed.as_str()];
                if let Ok((true, out, _)) = run_capture("yt-dlp", &args, 25).await {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&out) {
                        let size = v.get("filesize").or_else(|| v.get("filesize_approx")).and_then(|x| x.as_i64());
                        rec.total_bytes = size;
                        if let Some(obj) = rec.metadata.as_object_mut() {
                            for key in ["title", "uploader", "channel", "webpage_url", "license"] {
                                if let Some(val) = v.get(key).filter(|x| !x.is_null()) {
                                    obj.entry(key.to_string()).or_insert_with(|| val.clone());
                                }
                            }
                        }
                        if size.map(|s| s > limit).unwrap_or(false) {
                            rec.status = "needs_confirmation".into();
                            rec.error = Some(format!("Estimated download is larger than {} GB. Confirm to continue.", limit as f64 / 1_073_741_824.0));
                            self.db.insert_download(&rec)?;
                            return Ok(rec);
                        }
                    }
                }
            }
        } else {
            let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::limited(8)).build()?;
            if let Ok(resp) = client.head(parsed.clone()).send().await {
                let ct = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                if is_html_mime(&ct) {
                    return Err(StudioError::new("webpage_not_media", format!("{url} is an HTML webpage, not a direct media file"))
                        .guidance("The studio inspects webpages for media automatically during asset discovery; for manual downloads use a direct image/video/audio URL."));
                }
                if !ct.is_empty() && !is_media_mime(&ct) && !ct.to_lowercase().contains("application/octet-stream") {
                    return Err(StudioError::new("unsupported_content_type", format!("{url} returned non-media content-type '{ct}'"))
                        .guidance("Only direct image/video/audio files can be downloaded as assets."));
                }
                let declared_len = resp
                    .headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok());
                if let Some(len) = declared_len {
                    rec.total_bytes = Some(len as i64);
                    if len as i64 > limit && !confirm_large {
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
        let tags2 = tags.clone();
        let license2 = rec.license.clone();
        tokio::spawn(async move {
            let _ = mgr.execute(rec2, tags2, license2).await;
        });
        Ok(rec)
    }

    /// Execute a queued download to completion (also usable by workflow stages).
    pub async fn execute(&self, mut rec: DownloadRecord, tags: Vec<String>, license: Option<String>) -> StudioResult<Asset> {
        let parsed = validate_url(&rec.url)?;
        if license.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
            rec.license = license.clone();
        }
        rec.status = "downloading".into();
        rec.updated_at = now_rfc3339();
        self.db.update_download(&rec)?;
        let result = if is_video_platform(&parsed) {
            self.run_ytdlp(&mut rec).await
        } else {
            self.run_http(&mut rec).await
        };
        match result {
            Ok((file_path, filename, mime, mut provenance)) => {
                let checksum = sha256_file(&file_path)?;
                let size = std::fs::metadata(&file_path)?.len() as i64;
                let resolved_license = rec.license.clone().filter(|s| !s.trim().is_empty() && s != "unknown").unwrap_or_else(|| "unknown".into());
                let resolved_status = if rec.license.is_some() {
                    rec.license_status.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| if rec.source == "user" { "user_declared".into() } else { "provider_reported".into() })
                } else {
                    "unverified".to_string()
                };
                if let Some(obj) = provenance.as_object_mut() {
                    obj.insert("license".into(), json!(resolved_license));
                    obj.insert("license_status".into(), json!(resolved_status));
                    obj.insert("media_type".into(), json!(media_kind_from_mime(&mime)));
                    obj.insert("size".into(), json!(size));
                    obj.insert("mime".into(), json!(mime));
                    if let Some(md) = rec.metadata.as_object() {
                        for key in ["creator", "publisher", "provider", "provider_source", "attribution", "license_url", "landing_url", "page_url", "title", "query", "discovered_via", "source", "media_type", "original_metadata"] {
                            if let Some(v) = md.get(key).filter(|v| !v.is_null()) {
                                obj.entry(key.to_string()).or_insert_with(|| v.clone());
                            }
                        }
                        obj.insert("source_metadata".into(), rec.metadata.clone());
                    }
                    if !obj.contains_key("attribution") {
                        obj.insert("attribution".into(), json!(format!("{} · license: {} · {}", rec.url, resolved_license, rec.source)));
                    }
                }
                if let Some(existing) = self.db.find_asset_by_checksum(&checksum)? {
                    let _ = std::fs::remove_file(&file_path);
                    // Preserve provider attribution discovered later if the earlier copy had none.
                    let mut existing = existing;
                    let mut changed = false;
                    if existing.license == "unknown" && resolved_license != "unknown" {
                        existing.license = resolved_license.clone();
                        existing.license_status = resolved_status.clone();
                        changed = true;
                    }
                    if let (Some(eo), Some(no)) = (existing.provenance.as_object_mut(), provenance.as_object()) {
                        for key in ["creator", "publisher", "provider_source", "attribution", "license_url", "landing_url", "page_url", "title", "source_metadata"] {
                            if !eo.contains_key(key) {
                                if let Some(v) = no.get(key) {
                                    eo.insert(key.to_string(), v.clone());
                                    changed = true;
                                }
                            }
                        }
                    }
                    if changed {
                        existing.provenance = provenance;
                        let _ = self.db.update_asset(&existing);
                    }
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
                    license: resolved_license,
                    license_status: resolved_status,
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
                let _ = self.db.log_activity(None, None, "info", "asset_downloaded", &format!("Downloaded asset {} ({} bytes)", asset.filename, asset.size), json!({"asset_id": asset.id, "download_id": rec.id, "license": asset.license, "license_status": asset.license_status}));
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
        let mut filename = filename_from_url(&url);
        let part_path = safe_join(&self.paths.downloads_dir, &format!("{}.part", rec.id))?;
        let existing = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(1800))
            .redirect(reqwest::redirect::Policy::limited(8))
            .user_agent("youtube-studio-asset-downloader/1.0")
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
        let content_type = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").split(';').next().unwrap_or("").trim().to_lowercase();
        if is_html_mime(&content_type) || content_type.starts_with("text/") || content_type.contains("json") {
            return Err(StudioError::new("unsupported_content_type", format!("{} returned '{}' instead of a media file", url, if content_type.is_empty() { "unknown" } else { &content_type }))
                .guidance("The URL is a webpage or text resource. Asset discovery extracts image/video links from webpages; use a direct media URL."));
        }
        let mut mime = content_type.clone();
        if mime.is_empty() || mime == "application/octet-stream" {
            let guessed = mime_guess::from_path(&filename).first_or_octet_stream().essence_str().to_string();
            if is_media_mime(&guessed) {
                mime = guessed;
            }
        }
        if !is_media_mime(&mime) {
            return Err(StudioError::new("unsupported_content_type", format!("{} returned unsupported content-type '{}'", url, if mime.is_empty() { "unknown" } else { &mime }))
                .guidance("Only image, video and audio media files can be downloaded as assets."));
        }
        if filename == "download.bin" || filename.ends_with(".bin") {
            let ext = match mime.as_str() {
                "image/jpeg" | "image/jpg" => "jpg", "image/png" => "png", "image/webp" => "webp", "image/gif" => "gif",
                "video/mp4" => "mp4", "video/webm" => "webm", "audio/mpeg" => "mp3", "audio/wav" | "audio/x-wav" => "wav",
                _ => "",
            };
            if !ext.is_empty() {
                filename = format!("{}.{}", rec.id, ext);
            }
        }
        let append = status == reqwest::StatusCode::PARTIAL_CONTENT && existing > 0;
        let total = resp.content_length().map(|n| n as i64 + if append { existing as i64 } else { 0 });
        rec.total_bytes = total;
        let limit = large_limit(&self.db);
        if let Some(t) = total {
            if !rec.confirm_large && t > limit {
                return Err(StudioError::new("asset_confirmation_required", format!("Download is {:.2} GB, larger than the {} GB confirmation threshold", t as f64 / 1_073_741_824.0, limit as f64 / 1_073_741_824.0))
                    .guidance("Confirm the large download in the Asset Library before retrying."));
            }
        }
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
            downloaded += chunk.len() as i64;
            if !rec.confirm_large && downloaded > limit {
                drop(file);
                let _ = std::fs::remove_file(&part_path);
                return Err(StudioError::new("asset_confirmation_required", format!("Download exceeded the {} GB confirmation threshold", limit as f64 / 1_073_741_824.0))
                    .guidance("Confirm the large download explicitly in the Asset Library before retrying."));
            }
            file.write_all(&chunk).await?;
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
        let provenance = json!({
            "source": rec.source,
            "source_url": rec.url,
            "download_id": rec.id,
            "retrieved_at": now_rfc3339(),
            "content_type": mime,
            "media_type": media_kind_from_mime(&mime),
            "license": rec.license.clone().unwrap_or_else(|| "unknown".into()),
            "license_status": rec.license_status.clone().unwrap_or_else(|| "unverified".into()),
            "original_metadata": rec.metadata,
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
        if !is_media_mime(&mime) {
            return Err(StudioError::new("unsupported_content_type", format!("yt-dlp output '{}' is not a recognized media file", filename)));
        }
        let provenance = json!({
            "source": "yt_dlp",
            "source_url": rec.url,
            "download_id": rec.id,
            "retrieved_at": now_rfc3339(),
            "content_type": mime,
            "media_type": media_kind_from_mime(&mime),
            "license": rec.license.clone().unwrap_or_else(|| "unknown".into()),
            "license_status": rec.license_status.clone().unwrap_or_else(|| "unverified".into()),
            "original_metadata": rec.metadata,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_media_and_license_from_html() {
        let html = r#"<html><head><title>Ocean &amp; Reef</title>
            <meta property="og:site_name" content="Example Publisher">
            <meta name="author" content="Ada Creator">
            <meta property="og:image" content="/img/reef.jpg">
            <link rel="license" href="https://creativecommons.org/licenses/by/4.0/">
            </head><body>
            <img src="https://cdn.example.test/a.png" alt="Coral">
            <video src="clip.mp4"><source src="clip.webm" type="video/webm"></video>
            <a href="/files/audio.mp3">audio</a>
            </body></html>"#;
        let base = reqwest::Url::parse("https://example.test/page").unwrap();
        let meta = extract_page_metadata(html);
        assert_eq!(meta.creator.as_deref(), Some("Ada Creator"));
        assert_eq!(meta.publisher.as_deref(), Some("Example Publisher"));
        assert_eq!(meta.license_url.as_deref(), Some("https://creativecommons.org/licenses/by/4.0/"));
        let media = parse_html_media(&base, html, &meta, 20);
        let urls: Vec<String> = media.iter().map(|m| m.url.clone()).collect();
        assert!(urls.contains(&"https://example.test/img/reef.jpg".to_string()));
        assert!(urls.contains(&"https://cdn.example.test/a.png".to_string()));
        assert!(urls.contains(&"https://example.test/clip.mp4".to_string()));
        assert!(urls.contains(&"https://example.test/clip.webm".to_string()));
        assert!(urls.contains(&"https://example.test/files/audio.mp3".to_string()));
        let reef = media.iter().find(|m| m.url.ends_with("reef.jpg")).unwrap();
        assert_eq!(reef.creator.as_deref(), Some("Ada Creator"));
        assert_eq!(reef.publisher.as_deref(), Some("Example Publisher"));
        assert!(reef.license_url.is_some());
        assert!(reef.attribution.contains("Ada Creator"));
    }

    #[test]
    fn mime_validation_rejects_html_and_accepts_media() {
        assert!(is_media_mime("image/png"));
        assert!(is_media_mime("video/mp4; charset=binary"));
        assert!(is_media_mime("audio/wav"));
        assert!(!is_media_mime("text/html"));
        assert!(!is_media_mime("application/json"));
        assert!(is_html_mime("text/html; charset=utf-8"));
    }
}
