//! YouTube Studio desktop shell.
//!
//! A thin Tauri 2 wrapper around the persistent local `studio-daemon`. The daemon owns
//! the database, workflow engine, scheduler and HTTP API; closing this window only hides
//! it to the system tray. Choosing "Quit" explicitly shuts the daemon down.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};

fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("STUDIO_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".local/share/youtube-studio")
}

fn read_json(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn http_request(port: u16, method: &str, path: &str, token: Option<&str>, timeout: Duration) -> Option<String> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = TcpStream::connect_timeout(&addr.parse().ok()?, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if let Some(t) = token {
        req.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    req.push_str("Content-Length: 0\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    Some(buf)
}

fn daemon_healthy(port: u16) -> bool {
    match http_request(port, "GET", "/api/health", None, Duration::from_millis(600)) {
        Some(resp) => resp.starts_with("HTTP/1.1 200") || resp.starts_with("HTTP/1.0 200"),
        None => false,
    }
}

fn port_from_env() -> u16 {
    std::env::var("STUDIO_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(47821)
}

fn find_daemon_binary() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("STUDIO_DAEMON_BIN") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for cand in [dir.join("studio-daemon"), dir.join("../studio-daemon"), dir.join("../../studio-daemon")] {
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let cand = dir.join("studio-daemon");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[derive(Clone)]
struct Daemon {
    port: u16,
    token: String,
    url: String,
    spawned: bool,
}

/// Connect to an existing daemon or spawn `studio-daemon serve` and wait for health.
fn ensure_daemon() -> Result<Daemon, String> {
    let dir = data_dir();
    let info_path = dir.join("daemon.json");
    let token_path = dir.join("api-token");

    let try_attach = |port: u16| -> Option<Daemon> {
        if !daemon_healthy(port) {
            return None;
        }
        let token = std::fs::read_to_string(&token_path).ok()?.trim().to_string();
        if token.is_empty() {
            return None;
        }
        Some(Daemon { port, token: token.clone(), url: format!("http://127.0.0.1:{port}/?token={}", urlencode(&token)), spawned: false })
    };

    if let Some(info) = read_json(&info_path) {
        if let Some(port) = info.get("port").and_then(|p| p.as_u64()) {
            if let Some(d) = try_attach(port as u16) {
                return Ok(d);
            }
        }
    }
    let default_port = port_from_env();
    if let Some(d) = try_attach(default_port) {
        return Ok(d);
    }

    let bin = find_daemon_binary().ok_or_else(|| {
        "studio-daemon binary was not found. Build it with `cargo build --release -p studio-server` or set STUDIO_DAEMON_BIN.".to_string()
    })?;
    let mut cmd = Command::new(&bin);
    cmd.arg("serve").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn().map_err(|e| format!("Could not start {}: {e}", bin.display()))?;

    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(250));
        let port = read_json(&info_path)
            .and_then(|i| i.get("port").and_then(|p| p.as_u64()))
            .map(|p| p as u16)
            .unwrap_or(default_port);
        if let Some(mut d) = try_attach(port) {
            d.spawned = true;
            return Ok(d);
        }
    }
    Err("studio-daemon did not become healthy within 25 seconds. Check ~/.local/share/youtube-studio/logs/daemon.log.".into())
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn shutdown_daemon(port: u16, token: &str) {
    let _ = http_request(port, "POST", "/api/shutdown", Some(token), Duration::from_millis(1500));
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn main() {
    let daemon = ensure_daemon();
    let daemon_state = std::sync::Arc::new(std::sync::Mutex::new(daemon.as_ref().ok().map(|d| (d.port, d.token.clone()))));

    tauri::Builder::default()
        .setup({
            let daemon = daemon.clone();
            let daemon_state = daemon_state.clone();
            move |app| {
                let open_item = MenuItem::with_id(app, "open", "Open Studio", true, None::<&str>)?;
                let quit_item = MenuItem::with_id(app, "quit", "Quit YouTube Studio", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open_item, &quit_item])?;

                let app_handle = app.handle().clone();
                let state_for_tray = daemon_state.clone();
                TrayIconBuilder::with_id("studio-tray")
                    .icon(app.default_window_icon().cloned().ok_or("missing app icon")?)
                    .tooltip("YouTube Studio")
                    .menu(&menu)
                    .show_menu_on_left_click(false)
                    .on_menu_event(move |app, event| match event.id().as_ref() {
                        "open" => show_main(app),
                        "quit" => {
                            if let Ok(guard) = state_for_tray.lock() {
                                if let Some((port, token)) = guard.as_ref() {
                                    shutdown_daemon(*port, token);
                                }
                            }
                            let _ = app_handle.exit(0);
                        }
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                            show_main(tray.app_handle());
                        }
                    })
                    .build(app)?;

                if let Some(win) = app.get_webview_window("main") {
                    match &daemon {
                        Ok(d) => {
                            match d.url.parse() {
                                Ok(url) => {
                                    let _ = win.navigate(url);
                                }
                                Err(e) => eprintln!("invalid studio url: {e}"),
                            }
                            let _ = win.set_title("YouTube Studio");
                        }
                        Err(msg) => {
                            let html = format!(
                                "<!doctype html><html><body style=\"margin:0;background:#0a0e0d;color:#f2eee2;font-family:system-ui;display:grid;place-items:center;height:100vh\"><div style=\"max-width:620px;padding:32px;background:#131b18;border:1px solid #24312c;border-radius:16px\"><h2 style=\"margin-top:0\">Studio daemon is not running</h2><p style=\"color:#a7b3ab;line-height:1.6\">{}</p><p style=\"color:#6f7d75;font-size:13px\">Quit the app from the tray and start the daemon manually with <code>studio-daemon serve</code>.</p></div></body></html>",
                                msg.replace('<', "&lt;")
                            );
                            let _ = win.navigate(format!("data:text/html;charset=utf-8,{}", urlencode(&html)).parse().unwrap_or_else(|_| "about:blank".parse().unwrap()));
                        }
                    }
                    let _ = win.show();
                    let _ = win.set_focus();
                }
                Ok(())
            }
        })
        .on_window_event(move |window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Closing the window keeps the persistent studio daemon running in the tray.
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running YouTube Studio");
}
