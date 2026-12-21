mod api;
mod state;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::Router;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use state::AppState;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use studio_core::util::{now_rfc3339, sha256_str};
use studio_core::{AppPaths, StudioError};
use studio_db::Database;
use studio_workflow::Engine;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Parser)]
#[command(name = "studio-daemon", version, about = "Local-first AI YouTube production studio daemon")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the daemon in the foreground (default)
    Serve,
    /// Open the studio UI in the default browser
    Open,
    /// Show daemon status
    Status,
    /// Ask the running daemon to shut down
    Stop,
    /// Print the local API token (for scripting)
    Token,
}

#[derive(Clone)]
struct LogWriter(Arc<Mutex<std::fs::File>>);
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogWriter {
    type Writer = LogWriter;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}
impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self.0.lock().unwrap();
        let n = guard.write(buf)?;
        let _ = std::io::stderr().write_all(buf);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self.0.lock().unwrap();
        guard.flush()
    }
}

fn init_logging(paths: &AppPaths) {
    let log_path = paths.logs_dir.join("daemon.log");
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&log_path).ok();
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,studio_server=info,studio_workflow=info"));
    if let Some(file) = file {
        let writer = LogWriter(Arc::new(Mutex::new(file)));
        let _ = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(writer).try_init();
    } else {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    }
}

fn daemon_info(paths: &AppPaths, port: u16) -> Value {
    json!({
        "pid": std::process::id(),
        "port": port,
        "url": format!("http://127.0.0.1:{port}"),
        "started_at": now_rfc3339(),
        "version": env!("CARGO_PKG_VERSION"),
        "data_dir": paths.data_dir,
    })
}

fn write_daemon_info(paths: &AppPaths, info: &Value) {
    let path = paths.daemon_info_path.clone();
    let _ = studio_core::util::atomic_write(&path, serde_json::to_string_pretty(info).unwrap_or_default().as_bytes());
    use std::os::unix::fs::PermissionsExt;
    if let Ok(mut perms) = std::fs::metadata(&path).map(|m| m.permissions()) {
        perms.set_mode(0o600);
        let _ = std::fs::set_permissions(&path, perms);
    }
}

fn const_eq(a: &str, b: &str) -> bool {
    sha256_str(a) == sha256_str(b)
}

async fn auth_mw(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let mut provided: Option<String> = None;
    if let Some(v) = headers.get("authorization").and_then(|h| h.to_str().ok()) {
        if let Some(tok) = v.strip_prefix("Bearer ") {
            provided = Some(tok.trim().to_string());
        }
    }
    if provided.is_none() {
        if let Some(v) = headers.get("x-studio-token").and_then(|h| h.to_str().ok()) {
            provided = Some(v.trim().to_string());
        }
    }
    if provided.is_none() {
        if let Some(q) = req.uri().query() {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "token" {
                        provided = Some(urlencoding::decode(v).map(|s| s.to_string()).unwrap_or_default());
                    }
                }
            }
        }
    }
    let ok = provided.map(|t| const_eq(&t, &state.token)).unwrap_or(false);
    if !ok {
        return (StatusCode::UNAUTHORIZED, axum::Json(json!({"error": {"code": "unauthorized", "message": "Missing or invalid studio API token"}}))).into_response();
    }
    next.run(req).await
}

async fn health_noauth(State(state): State<Arc<AppState>>) -> axum::Json<Value> {
    axum::Json(json!({"ok": true, "service": "studio-daemon", "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id(), "port": state.port}))
}

async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let paths = AppPaths::discover()?;
    init_logging(&paths);
    let token = paths.load_or_create_token()?;
    let db = Arc::new(Database::open(&paths.db_path)?);
    let engine = Engine::new(paths.clone(), db.clone());
    let port = paths.port();
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("studio-daemon: could not bind 127.0.0.1:{port}: {e}");
            eprintln!("Another studio-daemon may already be running. Try `studio-daemon status` or `studio-daemon open`.");
            std::process::exit(1);
        }
    };
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let state = Arc::new(AppState {
        paths: paths.clone(),
        db: db.clone(),
        engine: engine.clone(),
        token,
        port,
        started_at: Instant::now(),
        started_at_rfc3339: now_rfc3339(),
        shutdown_tx,
    });
    let info = daemon_info(&paths, port);
    write_daemon_info(&paths, &info);
    let _ = db.log_activity(None, None, "info", "daemon_started", &format!("studio-daemon {} started on 127.0.0.1:{port}", env!("CARGO_PKG_VERSION")), json!({"pid": std::process::id(), "port": port}));
    tracing::info!("studio-daemon listening on http://127.0.0.1:{port} (data dir {})", paths.data_dir.display());

    engine.start().await;

    let protected = api::api_router().layer(middleware::from_fn_with_state(state.clone(), auth_mw));
    let public = Router::new().route("/api/health", axum::routing::get(api::health)).with_state(state.clone());
    let index = paths.frontend_dir.join("index.html");
    let static_service = ServeDir::new(&paths.frontend_dir).fallback(ServeFile::new(&index));
    let app = Router::new()
        .merge(public)
        .merge(protected)
        .fallback_service(static_service)
        .with_state(state.clone());

    let shutdown_state = state.clone();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = shutdown_rx.changed().await;
        tracing::info!("shutdown signal received; stopping workflows");
        shutdown_state.engine.shutdown();
    });
    let result = server.await;

    // Best-effort cleanup.
    let _ = std::fs::remove_file(&paths.daemon_info_path);
    if let Ok(Some(mut job)) = db.get_job("__none__") {
        job.updated_at = now_rfc3339();
    }
    let _ = db.log_activity(None, None, "info", "daemon_stopped", "studio-daemon stopped", json!({}));
    result?;
    Ok(())
}

fn read_daemon_info(paths: &AppPaths) -> Option<Value> {
    let raw = std::fs::read_to_string(&paths.daemon_info_path).ok()?;
    serde_json::from_str(&raw).ok()
}

async fn client_get(url: &str, token: &str) -> Result<Value, String> {
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).build().map_err(|e| e.to_string())?;
    let resp = client.get(url).bearer_auth(token).send().await.map_err(|e| format!("Daemon is not reachable: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("HTTP {status}: {}", text.chars().take(300).collect::<String>()));
    }
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Serve);
    match command {
        Commands::Serve => {
            if let Err(e) = serve().await {
                eprintln!("studio-daemon failed: {e}");
                std::process::exit(1);
            }
        }
        Commands::Token => {
            let paths = AppPaths::discover().expect("data dir");
            match paths.load_or_create_token() {
                Ok(t) => println!("{t}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Commands::Status => {
            let paths = AppPaths::discover().expect("data dir");
            let token = paths.load_or_create_token().expect("token");
            let Some(info) = read_daemon_info(&paths) else {
                println!("studio-daemon is not running (no daemon.json)");
                std::process::exit(2);
            };
            let url = format!("{}/api/health", info.get("url").and_then(|u| u.as_str()).unwrap_or("http://127.0.0.1:47821"));
            match client_get(&url, &token).await {
                Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default()),
                Err(e) => {
                    eprintln!("studio-daemon is not responding: {e}");
                    std::process::exit(2);
                }
            }
        }
        Commands::Stop => {
            let paths = AppPaths::discover().expect("data dir");
            let token = paths.load_or_create_token().expect("token");
            let Some(info) = read_daemon_info(&paths) else {
                println!("studio-daemon is not running");
                return;
            };
            let url = format!("{}/api/shutdown", info.get("url").and_then(|u| u.as_str()).unwrap_or("http://127.0.0.1:47821"));
            let client = reqwest::Client::new();
            match client.post(&url).bearer_auth(&token).send().await {
                Ok(r) if r.status().is_success() => println!("studio-daemon is shutting down"),
                Ok(r) => eprintln!("Shutdown request failed with HTTP {}", r.status()),
                Err(e) => eprintln!("Could not reach studio-daemon: {e}"),
            }
        }
        Commands::Open => {
            let paths = AppPaths::discover().expect("data dir");
            let token = paths.load_or_create_token().expect("token");
            let info = read_daemon_info(&paths);
            let url = info
                .as_ref()
                .and_then(|i| i.get("url").and_then(|u| u.as_str()))
                .unwrap_or("http://127.0.0.1:47821");
            let full = format!("{url}/?token={}", urlencoding::encode(&token));
            let status = std::process::Command::new("xdg-open").arg(&full).status();
            match status {
                Ok(s) if s.success() => println!("Opened {url} in the default browser"),
                _ => println!("Open this URL in a browser:\n{full}"),
            }
        }
    }
}
