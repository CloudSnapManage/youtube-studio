use crate::system::run_capture;
use base64::Engine;
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use studio_core::util::extract_json_block;
use studio_core::{StudioError, StudioResult};

#[derive(Clone)]
pub struct OpenCodeClient {
    pub url: String,
    auth_header: String,
    http: Client,
}

fn classify_http_error(status: StatusCode, body: &str) -> StudioError {
    let lower = body.to_lowercase();
    let snippet: String = body.chars().take(400).collect();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return StudioError::new("opencode_auth_failed", "OpenCode rejected the local service credentials")
            .guidance("Run `opencode service status` and restart OpenCode, then retry the stage.");
    }
    if status == StatusCode::TOO_MANY_REQUESTS
        || lower.contains("quota")
        || lower.contains("rate limit")
        || lower.contains("insufficient")
    {
        return StudioError::new("ai_quota_exceeded", format!("OpenCode/model quota or rate limit: {snippet}"))
            .retryable(true)
            .guidance("Wait for the quota window to reset or switch the OpenCode model in Settings, then retry.");
    }
    if status.is_server_error() {
        return StudioError::new("opencode_upstream_error", format!("OpenCode service error ({status}): {snippet}"))
            .retryable(true)
            .guidance("Check that the OpenCode background service is healthy and retry.");
    }
    StudioError::new("opencode_request_failed", format!("OpenCode request failed ({status}): {snippet}"))
}

impl OpenCodeClient {
    pub async fn discover() -> StudioResult<Self> {
        let url = match std::env::var("STUDIO_OPENCODE_URL") {
            Ok(v) if !v.trim().is_empty() => v.trim().trim_end_matches('/').to_string(),
            _ => {
                let (ok, out, err) = run_capture("opencode", &["service", "status"], 10)
                    .await
                    .map_err(|e| StudioError::new("opencode_unavailable", format!("Could not run opencode: {e}")).retryable(true))?;
                if !ok {
                    return Err(StudioError::new("opencode_unavailable", format!("OpenCode service is not running: {}", err.trim()))
                        .retryable(true)
                        .guidance("Start it with `opencode service start`, then retry."));
                }
                out.lines()
                    .find(|l| l.trim().starts_with("http"))
                    .map(|l| l.trim().trim_end_matches('/').to_string())
                    .ok_or_else(|| StudioError::new("opencode_unavailable", "Could not discover the OpenCode service URL"))?
            }
        };
        let password = match std::env::var("STUDIO_OPENCODE_PASSWORD") {
            Ok(v) if !v.is_empty() => v,
            _ => {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
                let path = PathBuf::from(home).join(".config/opencode/service.json");
                let raw = std::fs::read_to_string(&path).map_err(|e| {
                    StudioError::new("opencode_auth_missing", format!("Could not read OpenCode service config: {e}"))
                        .guidance("Make sure the OpenCode background service has been started at least once.")
                })?;
                let v: Value = serde_json::from_str(&raw)?;
                v.get("password").and_then(|p| p.as_str()).map(str::to_string).ok_or_else(|| {
                    StudioError::new("opencode_auth_missing", "OpenCode service config has no password field")
                })?
            }
        };
        let auth_header = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
        );
        let http = Client::builder()
            .timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { url, auth_header, http })
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> StudioResult<Value> {
        let mut req = self
            .http
            .request(method, format!("{}{}", self.url, path))
            .header("Authorization", &self.auth_header)
            .header("Accept", "application/json");
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.map_err(|e| {
            StudioError::new("opencode_unreachable", format!("Could not reach OpenCode at {}: {e}", self.url)).retryable(true)
        })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(classify_http_error(status, &text));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| StudioError::new("opencode_bad_response", format!("Invalid JSON from OpenCode: {e}")))
    }

    pub async fn health(&self) -> StudioResult<Value> {
        self.call(Method::GET, "/api/info", None).await
    }

    pub async fn list_models() -> StudioResult<Vec<String>> {
        let (ok, out, err) = run_capture("opencode", &["models"], 20).await.map_err(|e| StudioError::new("opencode_unavailable", e))?;
        if !ok {
            return Err(StudioError::new("opencode_models_failed", format!("opencode models failed: {}", err.trim())));
        }
        Ok(out
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.contains(' '))
            .collect())
    }

    pub async fn create_session(&self, title: &str, directory: &str, model: Option<&str>) -> StudioResult<String> {
        std::fs::create_dir_all(directory)?;
        let mut body = json!({
            "title": title,
            "location": {"directory": directory}
        });
        if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
            if let Some((provider, id)) = m.split_once('/') {
                body["model"] = json!({"providerID": provider, "id": id});
            }
        }
        let resp = self.call(Method::POST, "/api/session", Some(body)).await?;
        resp.pointer("/data/id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| StudioError::new("opencode_bad_response", "OpenCode session response had no id"))
    }

    pub async fn delete_session(&self, session_id: &str) {
        let _ = self.call(Method::DELETE, &format!("/api/session/{session_id}"), None).await;
    }

    async fn messages(&self, session_id: &str) -> StudioResult<Vec<Value>> {
        let resp = self
            .call(Method::GET, &format!("/api/session/{session_id}/message?order=asc&limit=200"), None)
            .await?;
        Ok(resp.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Send a prompt and poll until the assistant produces a final reply. Returns (reply_text, raw_metadata).
    pub async fn prompt_and_wait(&self, session_id: &str, text: &str, timeout_secs: u64) -> StudioResult<(String, Value)> {
        let prompt_resp = self
            .call(Method::POST, &format!("/api/session/{session_id}/prompt"), Some(json!({"text": text})))
            .await?;
        let user_time = prompt_resp
            .pointer("/data/time/created")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let started = std::time::Instant::now();
        let deadline = Duration::from_secs(timeout_secs);
        loop {
            if started.elapsed() > deadline {
                return Err(StudioError::new("ai_timeout", format!("OpenCode did not finish within {timeout_secs}s"))
                    .retryable(true)
                    .guidance("Retry the stage, choose a faster model in Settings, or raise the OpenCode timeout."));
            }
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let msgs = match self.messages(session_id).await {
                Ok(m) => m,
                Err(e) if e.retryable => continue,
                Err(e) => return Err(e),
            };
            let mut final_reply: Option<(String, Value)> = None;
            let mut idle_outcome: Option<(i64, String)> = None;
            for m in &msgs {
                let mtype = m.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let created = m.pointer("/time/created").and_then(|v| v.as_i64()).unwrap_or(0);
                if created < user_time {
                    continue;
                }
                if mtype == "assistant" {
                    let finish = m.get("finish").and_then(|v| v.as_str()).unwrap_or("");
                    if finish == "length" {
                        return Err(StudioError::new("ai_output_truncated", "OpenCode stopped because the response hit the model output limit")
                            .retryable(true)
                            .guidance("Retry, or ask for a shorter/simpler output."));
                    }
                    if finish == "stop" || finish == "end_turn" || (finish.is_empty() && m.get("time").and_then(|t| t.get("completed")).is_some()) {
                        let mut parts = Vec::new();
                        if let Some(content) = m.get("content").and_then(|c| c.as_array()) {
                            for part in content {
                                if part.get("type").and_then(|v| v.as_str()) == Some("text") {
                                    if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                        parts.push(t.to_string());
                                    }
                                }
                            }
                        }
                        if parts.is_empty() {
                            if let Some(t) = m.get("text").and_then(|v| v.as_str()) {
                                parts.push(t.to_string());
                            }
                        }
                        if !parts.is_empty() {
                            let meta = json!({
                                "message_id": m.get("id"),
                                "model": m.get("model"),
                                "tokens": m.get("tokens"),
                                "cost": m.get("cost"),
                                "finish": finish,
                            });
                            final_reply = Some((parts.join("\n"), meta));
                        }
                    }
                }
                if mtype == "idle" {
                    let outcome = m.get("outcome").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    idle_outcome = Some((created, outcome));
                }
            }
            if let Some((reply, meta)) = final_reply {
                return Ok((reply, meta));
            }
            if let Some((created, outcome)) = idle_outcome {
                if created >= user_time && outcome != "succeeded" {
                    return Err(StudioError::new(
                        "ai_execution_failed",
                        format!("OpenCode execution ended with outcome: {outcome}"),
                    )
                    .retryable(true)
                    .guidance("Retry the stage. If this repeats, inspect the OpenCode service logs."));
                }
            }
        }
    }
}

pub fn parse_json_reply(reply: &str) -> StudioResult<Value> {
    let block = extract_json_block(reply).ok_or_else(|| {
        StudioError::new("ai_invalid_json", "The model reply did not contain a valid JSON object")
            .retryable(true)
            .guidance("Retry the stage; the prompt asks for strict JSON.")
    })?;
    Ok(serde_json::from_str(&block)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_quota_auth_and_upstream_failures() {
        let quota = classify_http_error(StatusCode::TOO_MANY_REQUESTS, "slow down");
        assert_eq!(quota.code, "ai_quota_exceeded");
        assert!(quota.retryable);
        assert!(quota.guidance.unwrap_or_default().contains("quota"));

        let quota_body = classify_http_error(StatusCode::BAD_REQUEST, "{\"error\":\"insufficient quota for this model\"}");
        assert_eq!(quota_body.code, "ai_quota_exceeded");
        assert!(quota_body.retryable);

        let auth = classify_http_error(StatusCode::UNAUTHORIZED, "nope");
        assert_eq!(auth.code, "opencode_auth_failed");
        assert!(!auth.retryable);

        let upstream = classify_http_error(StatusCode::INTERNAL_SERVER_ERROR, "boom");
        assert_eq!(upstream.code, "opencode_upstream_error");
        assert!(upstream.retryable);

        let other = classify_http_error(StatusCode::NOT_FOUND, "missing");
        assert_eq!(other.code, "opencode_request_failed");
    }
}
