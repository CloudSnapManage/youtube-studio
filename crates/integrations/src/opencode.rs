use crate::system::run_capture;
use base64::Engine;
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use studio_core::util::extract_json_block;
use studio_core::{StudioError, StudioResult};

#[derive(Clone)]
pub struct OpenCodeClient {
    pub url: String,
    auth_header: String,
    http: Client,
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Validate a `provider/model` reference. Model IDs may contain additional slashes
/// (for example `openrouter/anthropic/claude-...` or `cloudflare-workers-ai/@cf/...`).
pub fn validate_model_ref(model: &str) -> StudioResult<()> {
    let m = model.trim();
    if m.is_empty() {
        return Err(StudioError::validation("Model must not be empty"));
    }
    if model.contains(char::is_whitespace) {
        return Err(StudioError::validation("Model must not contain whitespace"));
    }
    let (provider, id) = m
        .split_once('/')
        .ok_or_else(|| StudioError::validation("Model must look like provider/model"))?;
    if provider.is_empty() || id.is_empty() || id.starts_with('/') || id.ends_with('/') || provider.contains('/') {
        return Err(StudioError::validation("Model must look like provider/model"));
    }
    Ok(())
}

/// Split a comma/newline/semicolon separated model list, trimming and de-duplicating entries.
pub fn parse_model_list(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split([',', '\n', ';']) {
        let m = part.trim();
        if !m.is_empty() && !out.iter().any(|x| x == m) {
            out.push(m.to_string());
        }
    }
    out
}

/// Validate and normalize a model list for storage.
pub fn normalize_model_list(raw: &str) -> StudioResult<String> {
    let list = parse_model_list(raw);
    for m in &list {
        validate_model_ref(m).map_err(|e| StudioError::validation(format!("Invalid model '{m}' in allowed models: {}", e.message)))?;
    }
    Ok(list.join(","))
}

fn classify_http_error(status: StatusCode, body: &str) -> StudioError {
    let lower = body.to_lowercase();
    let snippet = truncate_chars(body, 400);
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return StudioError::new("opencode_auth_failed", "OpenCode rejected the local service credentials")
            .guidance("Run `opencode service status` and restart OpenCode, then retry the stage.");
    }
    if status == StatusCode::TOO_MANY_REQUESTS
        || lower.contains("quota")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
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

/// Classify an error embedded in an OpenCode assistant/idle message.
pub fn classify_structured_error(err: &Value, fallback: &str) -> StudioError {
    let msg = err
        .get("message")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback)
        .to_string();
    let body = err.pointer("/response/body").and_then(|v| v.as_str()).unwrap_or("");
    let status = err.get("status").and_then(|v| v.as_u64()).unwrap_or(0) as u16;
    let combined = format!("{msg} {body}");
    let lower = combined.to_lowercase();
    if status == 429
        || lower.contains("quota")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("insufficient")
    {
        return StudioError::new("ai_quota_exceeded", format!("OpenCode/model quota or rate limit: {}", truncate_chars(&combined, 400)))
            .retryable(true)
            .guidance("Wait for the quota window to reset or switch the OpenCode model in Settings, then retry.");
    }
    if status == 401 || status == 403 {
        return StudioError::new("ai_auth_failed", format!("OpenCode/model rejected credentials: {}", truncate_chars(&combined, 400)))
            .guidance("Check provider credentials in OpenCode or choose a different model in Settings.");
    }
    if status >= 500 {
        return StudioError::new("opencode_upstream_error", format!("OpenCode upstream error ({status}): {}", truncate_chars(&combined, 400)))
            .retryable(true)
            .guidance("Retry the stage or switch models in Settings.");
    }
    StudioError::new("ai_execution_failed", format!("OpenCode execution failed: {}", truncate_chars(&combined, 500)))
        .retryable(true)
        .guidance("Retry the stage. If this repeats, choose another model in Settings or inspect the OpenCode logs.")
}

#[derive(Debug, Clone, Copy)]
pub struct PromptBudget {
    pub timeout_secs: u64,
    pub allow_tools: bool,
    pub max_tool_calls: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct PromptProgress {
    pub elapsed_secs: u64,
    pub tool_calls: usize,
}

#[derive(Debug, Clone)]
pub struct PromptReply {
    pub text: String,
    pub meta: Value,
    pub tool_calls: usize,
    pub elapsed_ms: u64,
}

/// Count distinct tool-call parts in assistant messages created at or after `since_created`.
pub fn count_tool_calls(messages: &[Value], since_created: i64) -> usize {
    let mut ids: HashSet<String> = HashSet::new();
    for m in messages {
        let created = m.pointer("/time/created").and_then(|v| v.as_i64()).unwrap_or(0);
        if created < since_created {
            continue;
        }
        if m.get("type").and_then(|v| v.as_str()) != Some("assistant") {
            continue;
        }
        if let Some(content) = m.get("content").and_then(|c| c.as_array()) {
            for (i, part) in content.iter().enumerate() {
                if part.get("type").and_then(|v| v.as_str()) == Some("tool") {
                    let id = part
                        .get("id")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("anon-{created}-{i}"));
                    ids.insert(id);
                }
            }
        }
    }
    ids.len()
}

/// Parse the JSON object from an OpenCode reply, tolerating markdown fences or brief prose.
pub fn parse_json_reply(reply: &str) -> StudioResult<Value> {
    let block = extract_json_block(reply).ok_or_else(|| {
        StudioError::new("ai_invalid_json", "The model reply did not contain a valid JSON object")
            .retryable(true)
            .guidance("Retry the stage; the prompt asks for strict JSON.")
    })?;
    serde_json::from_str(&block).map_err(|e| {
        StudioError::new("ai_invalid_json", format!("The model reply JSON could not be parsed: {e}"))
            .retryable(true)
            .guidance("Retry the stage; the prompt asks for strict JSON.")
    })
}

fn assistant_text(m: &Value) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(content) = m.get("content").and_then(|c| c.as_array()) {
        for part in content {
            if part.get("type").and_then(|v| v.as_str()) == Some("text") {
                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                    if !t.trim().is_empty() {
                        parts.push(t.to_string());
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(t) = m.get("text").and_then(|v| v.as_str()) {
            if !t.trim().is_empty() {
                parts.push(t.to_string());
            }
        }
    }
    parts
}

fn assistant_meta(m: &Value, finish: &str) -> Value {
    json!({
        "message_id": m.get("id"),
        "model": m.get("model"),
        "tokens": m.get("tokens"),
        "cost": m.get("cost"),
        "finish": finish,
    })
}

/// Summarize token usage from OpenCode reply metadata for checkpoint logs.
pub fn summarize_tokens(meta: &Value) -> Option<String> {
    let t = meta.get("tokens")?;
    let input = t.get("input").and_then(|v| v.as_u64());
    let output = t.get("output").and_then(|v| v.as_u64());
    let reasoning = t.get("reasoning").and_then(|v| v.as_u64()).unwrap_or(0);
    let cache_read = t.pointer("/cache/read").and_then(|v| v.as_u64()).unwrap_or(0);
    if input.is_none() && output.is_none() {
        return None;
    }
    let mut parts = Vec::new();
    if let Some(i) = input {
        parts.push(format!("in {i}"));
    }
    if let Some(o) = output {
        parts.push(format!("out {o}"));
    }
    if reasoning > 0 {
        parts.push(format!("reasoning {reasoning}"));
    }
    if cache_read > 0 {
        parts.push(format!("cache read {cache_read}"));
    }
    Some(parts.join(", "))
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
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        for line in out.lines() {
            let m = line.trim();
            if m.is_empty() || m.contains(char::is_whitespace) {
                continue;
            }
            if validate_model_ref(m).is_ok() && seen.insert(m.to_string()) {
                models.push(m.to_string());
            }
        }
        Ok(models)
    }

    /// Create a session bound to an explicit model. When `allow_tools` is false the session
    /// permission ruleset denies every tool (web fetch, shell, file reads) so studio prompts
    /// cannot enter long browsing loops or burn model quota.
    pub async fn create_session(&self, title: &str, directory: &str, model: &str, allow_tools: bool) -> StudioResult<String> {
        validate_model_ref(model)?;
        let (provider, id) = model
            .trim()
            .split_once('/')
            .ok_or_else(|| StudioError::validation("Model must look like provider/model"))?;
        std::fs::create_dir_all(directory)?;
        let mut body = json!({
            "title": title,
            "location": {"directory": directory},
            "model": {"providerID": provider, "id": id}
        });
        if !allow_tools {
            body["permissions"] = json!([{"action": "*", "resource": "*", "effect": "deny"}]);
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

    /// Ask OpenCode to stop the active execution for a session.
    pub async fn interrupt(&self, session_id: &str) -> bool {
        match self.call(Method::POST, &format!("/api/session/{session_id}/interrupt"), Some(json!({}))).await {
            Ok(v) => v.get("interrupted").and_then(|b| b.as_bool()).unwrap_or(true),
            Err(_) => false,
        }
    }

    async fn messages(&self, session_id: &str) -> StudioResult<Vec<Value>> {
        let resp = self
            .call(Method::GET, &format!("/api/session/{session_id}/message?order=asc&limit=200"), None)
            .await?;
        Ok(resp.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default())
    }

    /// Send a prompt and poll until the assistant produces a final reply. Enforces the time
    /// budget and tool-call budget while polling, interrupting the session on violations.
    pub async fn prompt_and_wait(
        &self,
        session_id: &str,
        text: &str,
        budget: PromptBudget,
        on_progress: Option<&(dyn Fn(PromptProgress) + Send + Sync)>,
    ) -> StudioResult<PromptReply> {
        let prompt_resp = self
            .call(Method::POST, &format!("/api/session/{session_id}/prompt"), Some(json!({"text": text})))
            .await?;
        let user_time = prompt_resp
            .pointer("/data/time/created")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let started = Instant::now();
        let deadline = Duration::from_secs(budget.timeout_secs.max(1));
        loop {
            let elapsed = started.elapsed();
            if elapsed > deadline {
                self.interrupt(session_id).await;
                return Err(StudioError::new(
                    "ai_timeout",
                    format!("OpenCode did not finish within {}s", budget.timeout_secs),
                )
                .retryable(true)
                .guidance("Retry the stage, choose a faster model in Settings, or raise the timeout in Settings."));
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
            let msgs = match self.messages(session_id).await {
                Ok(m) => m,
                Err(e) if e.retryable => continue,
                Err(e) => return Err(e),
            };
            let mut final_reply: Option<(String, Value)> = None;
            let mut last_text: Option<(String, Value)> = None;
            let mut idle_outcome: Option<(i64, String, Option<Value>)> = None;
            let mut assistant_error: Option<Value> = None;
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
                            .guidance("Retry, or choose a model with a larger output limit in Settings."));
                    }
                    if finish == "error" {
                        assistant_error = m.get("error").cloned().or_else(|| Some(json!({"message": "model request failed"})));
                    } else if let Some(err) = m.get("error").filter(|e| !e.is_null()) {
                        assistant_error = Some(err.clone());
                    }
                    let parts = assistant_text(m);
                    if !parts.is_empty() {
                        let text_out = parts.join("\n");
                        let meta = assistant_meta(m, finish);
                        if finish == "stop"
                            || finish == "end_turn"
                            || (finish.is_empty() && m.get("time").and_then(|t| t.get("completed")).is_some())
                        {
                            final_reply = Some((text_out.clone(), meta.clone()));
                        }
                        last_text = Some((text_out, meta));
                    }
                }
                if mtype == "idle" {
                    let outcome = m.get("outcome").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let err = m.get("error").filter(|e| !e.is_null()).cloned();
                    idle_outcome = Some((created, outcome, err));
                }
            }

            let tool_calls = count_tool_calls(&msgs, user_time);
            if !budget.allow_tools && tool_calls > 0 {
                self.interrupt(session_id).await;
                return Err(StudioError::new(
                    "ai_tools_disabled",
                    format!("OpenCode attempted {tool_calls} tool call(s) while tools are disabled for studio prompts"),
                )
                .guidance("Keep `opencode.allow_tools` off so models cannot browse the web or run commands, then retry with a model that follows the JSON-only prompt."));
            }
            if tool_calls > budget.max_tool_calls {
                self.interrupt(session_id).await;
                return Err(StudioError::new(
                    "ai_tool_budget_exceeded",
                    format!("OpenCode made {tool_calls} tool calls, exceeding the budget of {}", budget.max_tool_calls),
                )
                .guidance("Lower `opencode.max_tool_calls`, disable `opencode.allow_tools`, or choose a model that answers directly, then retry."));
            }
            if let Some(cb) = on_progress {
                cb(PromptProgress {
                    elapsed_secs: elapsed.as_secs(),
                    tool_calls,
                });
            }
            if let Some((reply, meta)) = final_reply {
                return Ok(PromptReply {
                    text: reply,
                    meta,
                    tool_calls,
                    elapsed_ms: elapsed.as_millis() as u64,
                });
            }
            if let Some((created, outcome, err)) = idle_outcome {
                if created >= user_time {
                    if outcome == "succeeded" {
                        if let Some((reply, meta)) = last_text {
                            return Ok(PromptReply {
                                text: reply,
                                meta,
                                tool_calls,
                                elapsed_ms: elapsed.as_millis() as u64,
                            });
                        }
                        return Err(StudioError::new("ai_empty_reply", "OpenCode finished without producing a text reply")
                            .retryable(true)
                            .guidance("Retry the stage; if this repeats, choose another model in Settings."));
                    }
                    if let Some(err_val) = err {
                        return Err(classify_structured_error(&err_val, &format!("OpenCode execution ended with outcome: {outcome}")));
                    }
                    if let Some(err_val) = assistant_error {
                        return Err(classify_structured_error(&err_val, &format!("OpenCode execution ended with outcome: {outcome}")));
                    }
                    if outcome == "interrupted" {
                        return Err(StudioError::new("ai_interrupted", "OpenCode execution was interrupted")
                            .retryable(true)
                            .guidance("Retry the stage."));
                    }
                    return Err(StudioError::new(
                        "ai_execution_failed",
                        format!("OpenCode execution ended with outcome: {outcome}"),
                    )
                    .retryable(true)
                    .guidance("Retry the stage. If this repeats, inspect the OpenCode service logs or choose another model in Settings."));
                }
            }
        }
    }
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

        let auth = classify_http_error(StatusCode::UNAUTHORIZED, "nope");
        assert_eq!(auth.code, "opencode_auth_failed");

        let upstream = classify_http_error(StatusCode::BAD_GATEWAY, "upstream");
        assert_eq!(upstream.code, "opencode_upstream_error");

        let other = classify_http_error(StatusCode::BAD_REQUEST, "bad request");
        assert_eq!(other.code, "opencode_request_failed");
    }

    #[test]
    fn validates_model_refs_and_lists() {
        assert!(validate_model_ref("provider/model").is_ok());
        assert!(validate_model_ref("openrouter/anthropic/claude-3.5").is_ok());
        assert!(validate_model_ref("cloudflare-workers-ai/@cf/meta/llama").is_ok());
        assert!(validate_model_ref("").is_err());
        assert!(validate_model_ref("no-slash").is_err());
        assert!(validate_model_ref("provider/").is_err());
        assert!(validate_model_ref("/model").is_err());
        assert!(validate_model_ref("provider/model with space").is_err());

        let parsed = parse_model_list(" a/x , b/y\n a/x ; c/z ");
        assert_eq!(parsed, vec!["a/x", "b/y", "c/z"]);
        assert_eq!(normalize_model_list("a/x,b/y,a/x").unwrap(), "a/x,b/y");
        assert!(normalize_model_list("a/x,bad").is_err());
    }

    #[test]
    fn counts_distinct_tool_calls_after_user_time() {
        let msgs = vec![
            json!({"type": "assistant", "time": {"created": 50}, "content": [{"type": "tool", "id": "old"}]}),
            json!({"type": "assistant", "time": {"created": 100}, "content": [
                {"type": "text", "text": "thinking"},
                {"type": "tool", "id": "a"},
                {"type": "tool", "id": "a"}
            ]}),
            json!({"type": "assistant", "time": {"created": 120}, "content": [{"type": "tool", "id": "b"}]}),
            json!({"type": "idle", "time": {"created": 125}, "outcome": "failed"}),
        ];
        assert_eq!(count_tool_calls(&msgs, 100), 2);
        assert_eq!(count_tool_calls(&msgs, 0), 3);
    }

    #[test]
    fn classifies_structured_quota_error() {
        let err = json!({"type": "api", "message": "rate limit exceeded", "status": 429, "response": {"body": "insufficient quota"}});
        let classified = classify_structured_error(&err, "fallback");
        assert_eq!(classified.code, "ai_quota_exceeded");
        assert!(classified.retryable);
        let server = classify_structured_error(&json!({"message": "upstream down", "status": 502}), "fallback");
        assert_eq!(server.code, "opencode_upstream_error");
        let other = classify_structured_error(&json!({"message": "something odd"}), "fallback");
        assert_eq!(other.code, "ai_execution_failed");
    }

    #[test]
    fn summarizes_tokens() {
        let meta = json!({"tokens": {"input": 100, "output": 50, "reasoning": 0, "cache": {"read": 20, "write": 0}}});
        assert_eq!(summarize_tokens(&meta).unwrap(), "in 100, out 50, cache read 20");
    }
}
