//! Live HTTP-level tests for OpenCode session model pinning and prompt budgets.
//! Uses a tiny in-process fake OpenCode HTTP server, so no network or real model is needed.

use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// `discover()` reads process-wide env vars, so tests in this file must not overlap.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone)]
struct FakeState {
    mode: &'static str,
    interrupted: Arc<AtomicBool>,
    deleted: Arc<AtomicBool>,
    session_body: Arc<std::sync::Mutex<Value>>,
    tool_polls: Arc<AtomicUsize>,
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> (String, String, String) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let mut lines = head.lines();
            let first = lines.next().unwrap_or("").to_string();
            let mut content_len = 0usize;
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let body_start = pos + 4;
            while buf.len() < body_start + content_len {
                let n = stream.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = String::from_utf8_lossy(&buf[body_start..(body_start + content_len).min(buf.len())]).to_string();
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            return (method, path, body);
        }
    }
    (String::new(), String::new(), String::new())
}

async fn fake_opencode(state: FakeState) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let state = state.clone();
            tokio::spawn(async move {
                let (method, path, body) = read_request(&mut stream).await;
                let (status, payload): (&str, Option<Value>) = match (method.as_str(), path.split('?').next().unwrap_or("")) {
                    ("POST", "/api/session") => {
                        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                        *state.session_body.lock().unwrap() = v;
                        ("200 OK", Some(json!({"data": {"id": "ses_fake"}})))
                    }
                    ("POST", "/api/session/ses_fake/prompt") => {
                        ("200 OK", Some(json!({"data": {"id": "msg_user", "type": "user", "time": {"created": 1000}}})))
                    }
                    ("POST", "/api/session/ses_fake/interrupt") => {
                        state.interrupted.store(true, Ordering::SeqCst);
                        ("200 OK", Some(json!({"interrupted": true})))
                    }
                    ("DELETE", "/api/session/ses_fake") => {
                        state.deleted.store(true, Ordering::SeqCst);
                        ("204 No Content", None)
                    }
                    ("GET", "/api/session/ses_fake/message") => {
                        state.tool_polls.fetch_add(1, Ordering::SeqCst);
                        let msgs = match state.mode {
                            "tools" => vec![
                                json!({"type": "user", "time": {"created": 1000}, "content": []}),
                                json!({
                                    "type": "assistant",
                                    "time": {"created": 1100},
                                    "model": {"providerID": "test", "id": "model"},
                                    "content": [
                                        {"type": "text", "text": "checking"},
                                        {"type": "tool", "id": "t1"},
                                        {"type": "tool", "id": "t2"}
                                    ]
                                }),
                            ],
                            "reply" => vec![
                                json!({"type": "user", "time": {"created": 1000}, "content": []}),
                                json!({
                                    "type": "assistant",
                                    "finish": "stop",
                                    "time": {"created": 1100, "completed": 1200},
                                    "model": {"providerID": "test", "id": "model"},
                                    "tokens": {"input": 10, "output": 5, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                                    "content": [{"type": "text", "text": "{\"ok\":true}"}]
                                }),
                                json!({"type": "idle", "time": {"created": 1250}, "outcome": "succeeded"}),
                            ],
                            // "silent": only the user message; the model never replies.
                            _ => vec![json!({"type": "user", "time": {"created": 1000}, "content": []})],
                        };
                        ("200 OK", Some(json!({"data": msgs})))
                    }
                    _ => ("404 Not Found", Some(json!({"error": {"message": "not found"}}))),
                };
                let body_text = payload.map(|p| p.to_string()).unwrap_or_default();
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_text.len(),
                    body_text
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
            });
        }
    });
    format!("http://{addr}")
}

fn state(mode: &'static str) -> FakeState {
    FakeState {
        mode,
        interrupted: Arc::new(AtomicBool::new(false)),
        deleted: Arc::new(AtomicBool::new(false)),
        session_body: Arc::new(std::sync::Mutex::new(Value::Null)),
        tool_polls: Arc::new(AtomicUsize::new(0)),
    }
}

async fn client_for(url: &str) -> studio_integrations::opencode::OpenCodeClient {
    std::env::set_var("STUDIO_OPENCODE_URL", url);
    std::env::set_var("STUDIO_OPENCODE_PASSWORD", "test-password");
    studio_integrations::opencode::OpenCodeClient::discover().await.unwrap()
}

#[tokio::test]
async fn session_is_created_with_explicit_model_and_tool_denial() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let st = state("reply");
    let url = fake_opencode(st.clone()).await;
    let client = client_for(&url).await;
    let dir = std::env::temp_dir().join(format!("studio-oc-test-reply-{}", std::process::id()));
    let sid = client
        .create_session("title", &dir.to_string_lossy(), "groq/openai/gpt-oss-20b", false)
        .await
        .unwrap();
    assert_eq!(sid, "ses_fake");
    let body = st.session_body.lock().unwrap().clone();
    assert_eq!(body["model"]["providerID"], "groq");
    assert_eq!(body["model"]["id"], "openai/gpt-oss-20b");
    assert_eq!(body["permissions"][0]["effect"], "deny");
    assert_eq!(body["permissions"][0]["action"], "*");

    let reply = client
        .prompt_and_wait(
            &sid,
            "hi",
            studio_integrations::opencode::PromptBudget { timeout_secs: 5, allow_tools: false, max_tool_calls: 0 },
            None,
        )
        .await
        .unwrap();
    assert_eq!(reply.text, "{\"ok\":true}");
    assert_eq!(reply.tool_calls, 0);
    assert!(reply.meta.get("tokens").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn tool_calls_abort_when_tools_disabled_or_budget_exceeded() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Tools disabled: a single tool call aborts and interrupts the session.
    let st = state("tools");
    let url = fake_opencode(st.clone()).await;
    let client = client_for(&url).await;
    let dir = std::env::temp_dir().join(format!("studio-oc-test-tools-{}", std::process::id()));
    let sid = client
        .create_session("title", &dir.to_string_lossy(), "test/model", false)
        .await
        .unwrap();
    let err = client
        .prompt_and_wait(
            &sid,
            "hi",
            studio_integrations::opencode::PromptBudget { timeout_secs: 5, allow_tools: false, max_tool_calls: 4 },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "ai_tools_disabled");
    assert!(st.interrupted.load(Ordering::SeqCst), "session must be interrupted");

    // Tools allowed with a budget of 1: two tool calls exceed it and abort.
    let st = state("tools");
    let url = fake_opencode(st.clone()).await;
    let client = client_for(&url).await;
    let sid = client
        .create_session("title", &dir.to_string_lossy(), "test/model", true)
        .await
        .unwrap();
    let body = st.session_body.lock().unwrap().clone();
    assert!(body.get("permissions").is_none(), "tools allowed must not send deny rules");
    let err = client
        .prompt_and_wait(
            &sid,
            "hi",
            studio_integrations::opencode::PromptBudget { timeout_secs: 5, allow_tools: true, max_tool_calls: 1 },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "ai_tool_budget_exceeded");
    assert!(st.interrupted.load(Ordering::SeqCst), "session must be interrupted");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn timeout_interrupts_runaway_session_and_reports_ai_timeout() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let st = state("silent");
    let url = fake_opencode(st.clone()).await;
    let client = client_for(&url).await;
    let dir = std::env::temp_dir().join(format!("studio-oc-test-timeout-{}", std::process::id()));
    let sid = client
        .create_session("title", &dir.to_string_lossy(), "test/model", false)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let err = client
        .prompt_and_wait(
            &sid,
            "hi",
            studio_integrations::opencode::PromptBudget { timeout_secs: 1, allow_tools: true, max_tool_calls: 4 },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "ai_timeout");
    assert!(err.retryable);
    assert!(st.interrupted.load(Ordering::SeqCst), "runaway session must be interrupted");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let _ = std::fs::remove_dir_all(&dir);
}
