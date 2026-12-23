//! Asset discovery/acquisition regression tests using a local HTTP fixture and a mock Openverse API.

use std::sync::Arc;
use std::time::Duration;
use studio_core::util::new_id;
use studio_core::AppPaths;
use studio_db::Database;
use studio_integrations::assets::{self, DownloadManager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn temp_paths(tag: &str) -> AppPaths {
    let dir = std::env::temp_dir().join(format!("studio-assets-{}-{}", tag, new_id("t")));
    let _ = std::fs::remove_dir_all(&dir);
    AppPaths::for_data_dir(dir).expect("paths")
}

async fn spawn_fixture_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let png = png.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let line = req.lines().next().unwrap_or("");
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let (status, content_type, body, extra_len): (&str, &str, Vec<u8>, Option<u64>) = match path {
                    "/page.html" => {
                        let html = r#"<html><head><title>Reef Page</title>
                            <meta name="author" content="Ada Creator">
                            <meta property="og:site_name" content="Example Publisher">
                            <meta property="og:image" content="/image.png">
                            <link rel="license" href="https://creativecommons.org/licenses/by/4.0/">
                            </head><body><img src="/image.png" alt="Coral reef"></body></html>"#;
                        ("200 OK", "text/html; charset=utf-8", html.as_bytes().to_vec(), None)
                    }
                    "/no-media.html" => ("200 OK", "text/html; charset=utf-8", b"<html><body><p>No media here.</p></body></html>".to_vec(), None),
                    "/page-absolute.html" => {
                        let html = format!(
                            r#"<html><head><title>Absolute</title><meta property="og:image" content="http://127.0.0.1:{port}/image.png"></head><body></body></html>"#
                        );
                        ("200 OK", "text/html", html.into_bytes(), None)
                    }
                    "/image.png" => ("200 OK", "image/png", png, None),
                    "/huge.mp4" => ("200 OK", "video/mp4", Vec::new(), Some(2_000_000_000)),
                    "/bad-content" => ("200 OK", "text/html", b"<html>not media</html>".to_vec(), None),
                    _ => ("404 Not Found", "text/plain", b"not found".to_vec(), None),
                };
                let len = extra_len.unwrap_or(body.len() as u64);
                let head = format!("HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).await;
                if method != "HEAD" {
                    let _ = stream.write_all(&body).await;
                }
                let _ = stream.flush().await;
            });
        }
    });
    (port, handle)
}

async fn wait_completed(db: &Arc<Database>, id: &str) -> studio_core::models::DownloadRecord {
    for _ in 0..200 {
        if let Some(d) = db.get_download(id).unwrap() {
            if matches!(d.status.as_str(), "completed" | "failed" | "needs_confirmation") {
                return d;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("download {id} did not settle");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn html_page_inspection_extracts_media_with_metadata_and_rejects_empty_pages() {
    let (port, server) = spawn_fixture_server().await;
    let base = format!("http://127.0.0.1:{port}");
    let candidates = assets::inspect_url_candidates(&format!("{base}/page.html"), 10).await.unwrap();
    assert!(!candidates.is_empty());
    let image = candidates.iter().find(|c| c.url.ends_with("/image.png")).expect("og/image candidate");
    assert_eq!(image.media_type, "image");
    assert_eq!(image.title.as_deref(), Some("Reef Page"));
    assert_eq!(image.creator.as_deref(), Some("Ada Creator"));
    assert_eq!(image.publisher.as_deref(), Some("Example Publisher"));
    assert!(image.license_url.as_deref().unwrap_or("").contains("creativecommons.org"));
    assert!(image.attribution.contains("Ada Creator"));

    let err = assets::inspect_url_candidates(&format!("{base}/no-media.html"), 10).await.expect_err("empty page must not yield an asset");
    assert_eq!(err.code, "no_media_found");

    let err = assets::inspect_url_candidates(&format!("{base}/bad-content"), 10).await;
    // text/html without media is also rejected as no media found
    assert!(matches!(err, Err(e) if e.code == "no_media_found"));

    // Direct media returns a candidate with content-type.
    let direct = assets::inspect_url_candidates(&format!("{base}/image.png"), 5).await.unwrap();
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0].media_type, "image");
    assert_eq!(direct[0].metadata["content_type"], "image/png");

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn downloads_validate_content_type_preserve_provenance_and_confirm_large_files() {
    let (port, server) = spawn_fixture_server().await;
    let base = format!("http://127.0.0.1:{port}");
    let paths = temp_paths("dl");
    let db = Arc::new(Database::open(&paths.db_path).unwrap());
    let manager = DownloadManager::new(paths.clone(), db.clone());

    // HTML page URLs are not downloaded blindly as assets.
    let err = manager
        .start_download_with(&format!("{base}/page.html"), vec!["job:test1234".into()], None, None, serde_json::json!({}), false, "user_url")
        .await
        .expect_err("HTML page must not be downloaded as media");
    assert_eq!(err.code, "webpage_not_media");

    // Page-derived candidate keeps creator/publisher/license/attribution in the asset.
    let candidates = assets::inspect_url_candidates(&format!("{base}/page.html"), 5).await.unwrap();
    let image = candidates.iter().find(|c| c.url.ends_with("/image.png")).unwrap().clone();
    let rec = manager
        .start_download_with(&image.url, vec!["job:test1234".into()], Some(image.license.clone()), Some("provider_reported".into()), image.metadata.clone(), false, "webpage")
        .await
        .unwrap();
    let done = wait_completed(&db, &rec.id).await;
    assert_eq!(done.status, "completed", "{:?}", done.error);
    let asset = db.get_asset(done.asset_id.as_deref().unwrap()).unwrap().unwrap();
    assert_eq!(asset.mime, "image/png");
    assert_eq!(asset.license_status, "provider_reported");
    assert!(asset.license.contains("CC BY") || asset.license.contains("creativecommons") || asset.license != "unknown");
    assert_eq!(asset.provenance["creator"], "Ada Creator");
    assert_eq!(asset.provenance["publisher"], "Example Publisher");
    assert_eq!(asset.provenance["page_url"], format!("{base}/page.html"));
    assert!(asset.provenance["attribution"].as_str().unwrap_or("").contains("Ada Creator"));
    assert!(asset.provenance["retrieved_at"].is_string());

    // >1 GiB preflight returns needs_confirmation without transferring bytes.
    let large = manager
        .start_download_with(&format!("{base}/huge.mp4"), vec!["job:test1234".into()], None, None, serde_json::json!({"source": "test"}), false, "user_url")
        .await
        .unwrap();
    assert_eq!(large.status, "needs_confirmation");
    assert!(large.error.as_deref().unwrap_or("").contains("larger than"));
    assert_eq!(db.list_assets().unwrap().len(), 1, "confirmation-gated download must not create an asset");
    let stored = db.get_download(&large.id).unwrap().unwrap();
    assert_eq!(stored.status, "needs_confirmation");

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openverse_discovery_preserves_provider_metadata_and_reports_failures() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let body = r#"{"results":[{"id":"abc","title":"Coral reef","creator":"Ada Creator","provider":"Flickr","source":"flickr","license":"cc-by","license_version":"4.0","license_url":"https://creativecommons.org/licenses/by/4.0/","foreign_landing_url":"https://flickr.example/photo/1","url":"http://127.0.0.1:9/image.jpg","filesize":12345,"width":1200,"height":800}]}"#;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });
    let prev = std::env::var("STUDIO_OPENVERSE_API_URL").ok();
    std::env::set_var("STUDIO_OPENVERSE_API_URL", format!("http://127.0.0.1:{port}/v1/images/"));
    let found = assets::search_openverse("coral reef", 4).await.unwrap();
    let c = found.first().expect("provider result");
    assert_eq!(c.creator.as_deref(), Some("Ada Creator"));
    assert_eq!(c.publisher.as_deref(), Some("Flickr"));
    assert!(c.license.contains("cc-by"));
    assert_eq!(c.metadata["landing_url"], "https://flickr.example/photo/1");
    assert_eq!(c.metadata["license_url"], "https://creativecommons.org/licenses/by/4.0/");
    assert_eq!(c.metadata["filesize"], 12345);
    assert!(c.attribution.contains("Ada Creator"));
    assert!(c.attribution.contains("Openverse"));

    // Failed provider query is reported as a failure record, not a fabricated asset.
    std::env::set_var("STUDIO_OPENVERSE_API_URL", "http://127.0.0.1:1/v1/images/");
    let (none, failures) = assets::discover_openverse_assets(&["coral reef".into()], 3, 5).await;
    assert!(none.is_empty());
    assert!(!failures.is_empty());
    assert_eq!(failures[0]["stage"], "asset_discovery");
    match prev {
        Some(v) => std::env::set_var("STUDIO_OPENVERSE_API_URL", v),
        None => std::env::remove_var("STUDIO_OPENVERSE_API_URL"),
    }
    server.abort();
}
