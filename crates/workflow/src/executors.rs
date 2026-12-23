use crate::approval::latest_valid_final_approval;
use crate::PendingArtifact;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use studio_core::models::{DownloadRecord, Job, JobStage, VoicePersona, VoiceProfile};
use studio_core::stages::StageId;
use studio_core::util::{new_id, now_rfc3339, sha256_str};
use studio_core::{AppPaths, StudioError, StudioResult};
use studio_db::Database;
use studio_integrations::{assets::{DownloadManager, MediaCandidate}, ffmpeg, hyperframe, opencode, qwen, youtube};

pub struct ExecContext<'a> {
    pub paths: &'a AppPaths,
    pub db: &'a Arc<Database>,
    pub settings: &'a HashMap<String, String>,
    pub job: &'a Job,
    pub stage: &'a JobStage,
    pub attempt: i64,
    pub temp_dir: PathBuf,
    pub feedback: Option<String>,
    pub progress: &'a (dyn Fn(u8, String) + Send + Sync),
}

impl ExecContext<'_> {
    fn progress(&self, pct: u8, msg: String) {
        (self.progress)(pct, msg);
    }
}

pub struct StageExecution {
    pub artifacts: Vec<PendingArtifact>,
    pub ai_session_ref: Option<String>,
    pub logs: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptScene {
    pub id: String,
    pub narration: String,
    #[serde(default)]
    pub visual_concept: String,
    #[serde(default)]
    pub asset_requirements: Vec<String>,
    pub duration_seconds: f64,
    #[serde(default)]
    pub source_refs: Vec<String>,
    #[serde(default)]
    pub on_screen_text: String,
    #[serde(default)]
    pub audio_instructions: String,
    #[serde(default)]
    pub transition_instructions: String,
}

fn setting<'a>(s: &'a HashMap<String, String>, key: &str, default: &'a str) -> &'a str {
    s.get(key).map(|v| v.as_str()).filter(|v| !v.trim().is_empty()).unwrap_or(default)
}

fn mode(job: &Job) -> &str {
    if job.engine_mode == "simulated" { "simulated" } else { "live" }
}

/// Resolve the OpenCode model for a job. New jobs pin the model in `settings_snapshot`;
/// legacy jobs without a snapshot fall back to the current studio setting. An empty
/// value is never a valid model — the OpenCode default is never used silently.
pub fn effective_opencode_model(job: &Job, settings: &HashMap<String, String>) -> Option<String> {
    job.settings_snapshot
        .get("opencode.model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            settings
                .get("opencode.model")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

pub fn allowed_opencode_models(settings: &HashMap<String, String>) -> Vec<String> {
    settings
        .get("opencode.allowed_models")
        .map(|raw| opencode::parse_model_list(raw))
        .unwrap_or_default()
}

/// Validate an explicitly selected model against the allowed-models allowlist (empty allowlist
/// means any valid provider/model is accepted). An empty selection is never valid.
pub fn validate_selected_opencode_model(selected: Option<&str>, settings: &HashMap<String, String>) -> StudioResult<String> {
    let model = selected
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            StudioError::new("opencode_model_required", "No OpenCode studio model is configured for this production")
                .guidance("Open Settings → OpenCode, choose an allowed studio model, then rerun this stage or create a new live production.")
        })?;
    opencode::validate_model_ref(&model).map_err(|e| {
        StudioError::new("opencode_model_invalid", format!("Invalid OpenCode model '{model}': {}", e.message))
            .guidance("Choose a valid provider/model in Settings → OpenCode.")
    })?;
    let allowed = allowed_opencode_models(settings);
    if !allowed.is_empty() && !allowed.iter().any(|m| m == &model) {
        return Err(StudioError::new(
            "opencode_model_not_allowed",
            format!("Model '{model}' is not in the allowed studio models list"),
        )
        .guidance("Open Settings → OpenCode and select an allowed model or add this model to the allowed list, then retry."));
    }
    Ok(model)
}

/// Validate and return the model that must be used for this job's OpenCode calls.
pub fn validate_effective_opencode_model(job: &Job, settings: &HashMap<String, String>) -> StudioResult<String> {
    let from_job = job
        .settings_snapshot
        .get("opencode.model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let selected = from_job.map(str::to_string).or_else(|| effective_opencode_model(job, settings));
    validate_selected_opencode_model(selected.as_deref(), settings)
}

fn ai_log_suffix(model: &str, elapsed_ms: u64, tool_calls: usize, meta: &Value) -> String {
    let mut parts = vec![
        format!("model {model}"),
        format!("{:.1}s", elapsed_ms as f64 / 1000.0),
        format!("{tool_calls} tool call(s)"),
    ];
    if let Some(t) = opencode::summarize_tokens(meta) {
        parts.push(format!("tokens: {t}"));
    }
    parts.join(" · ")
}

fn write_json(dir: &Path, filename: &str, value: &Value) -> StudioResult<PathBuf> {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(value)?)?;
    Ok(path)
}

fn artifact(kind: &str, name: &str, path: PathBuf, mime: &str, metadata: Value) -> PendingArtifact {
    PendingArtifact {
        kind: kind.to_string(),
        name: name.to_string(),
        path,
        mime: mime.to_string(),
        metadata,
        created_by: "studio-engine".to_string(),
    }
}

fn read_latest_json(db: &Database, job_id: &str, kind: &str, name: &str) -> StudioResult<Value> {
    let v = db.latest_artifact_by_name(job_id, kind, name)?.ok_or_else(|| {
        StudioError::new("missing_artifact", format!("Required artifact {kind}/{name} is missing"))
            .guidance("Rerun the earlier stage that produces this artifact.")
    })?;
    let raw = std::fs::read_to_string(&v.path).map_err(|e| {
        StudioError::new("missing_artifact", format!("Artifact file for {kind}/{name} cannot be read: {e}"))
    })?;
    Ok(serde_json::from_str(&raw)?)
}

fn latest_path(db: &Database, job_id: &str, kind: &str, name: &str) -> StudioResult<PathBuf> {
    let v = db.latest_artifact_by_name(job_id, kind, name)?.ok_or_else(|| {
        StudioError::new("missing_artifact", format!("Required artifact {kind}/{name} is missing"))
            .guidance("Rerun the earlier stage that produces this artifact.")
    })?;
    let p = PathBuf::from(&v.path);
    if !p.is_file() {
        return Err(StudioError::new("missing_artifact", format!("Artifact file {kind}/{name} is missing on disk"))
            .guidance("Rerun the stage that produces this artifact."));
    }
    Ok(p)
}

pub fn parse_script_scenes(script: &Value) -> StudioResult<Vec<ScriptScene>> {
    let scenes = script
        .get("scenes")
        .and_then(|s| s.as_array())
        .ok_or_else(|| StudioError::new("invalid_script", "Script JSON has no scenes array"))?;
    let mut out = Vec::new();
    for (i, sc) in scenes.iter().enumerate() {
        let mut scene: ScriptScene = serde_json::from_value(sc.clone()).map_err(|e| {
            StudioError::new("invalid_script", format!("Scene {} is invalid: {e}", i + 1))
        })?;
        if scene.id.trim().is_empty() {
            scene.id = format!("scene-{}", i + 1);
        }
        if scene.duration_seconds <= 0.0 {
            let words = scene.narration.split_whitespace().count() as f64;
            scene.duration_seconds = (words / 2.6).clamp(2.0, 30.0);
        }
        scene.duration_seconds = scene.duration_seconds.clamp(1.0, 45.0);
        if scene.on_screen_text.trim().is_empty() {
            scene.on_screen_text = scene.id.clone();
        }
        out.push(scene);
    }
    if out.is_empty() {
        return Err(StudioError::new("invalid_script", "Script contains no scenes"));
    }
    Ok(out)
}

fn strip_html(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut lower = html.to_lowercase();
    // Drop script/style blocks with a simple scan.
    loop {
        let mut removed = false;
        for tag in ["script", "style", "noscript"] {
            let open = format!("<{tag}");
            let close = format!("</{tag}>");
            if let Some(start) = lower.find(&open) {
                if let Some(end_rel) = lower[start..].find(&close) {
                    let end = start + end_rel + close.len();
                    lower.replace_range(start..end, " ");
                    removed = true;
                    break;
                }
            }
        }
        if !removed {
            break;
        }
    }
    for ch in lower.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let mut collapsed = String::new();
    let mut last_space = false;
    for ch in decoded.chars() {
        if ch.is_whitespace() {
            if !last_space {
                collapsed.push(' ');
                last_space = true;
            }
        } else {
            collapsed.push(ch);
            last_space = false;
        }
    }
    collapsed.trim().chars().take(9000).collect()
}

const SOURCE_EXCERPT_CHARS: usize = 6000;

async fn fetch_one_source(client: &reqwest::Client, id: String, url: String) -> Value {
    let mut entry = json!({"id": id, "url": url, "status": "unfetched", "title": "", "excerpt": ""});
    match client.get(&url).send().await {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                let ct = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let text = resp.text().await.unwrap_or_default();
                if ct.contains("html") || text.trim_start().starts_with('<') {
                    let title = text
                        .split("<title")
                        .nth(1)
                        .and_then(|s| s.split('>').nth(1))
                        .and_then(|s| s.split("</title>").next())
                        .map(|s| s.trim().chars().take(160).collect::<String>())
                        .unwrap_or_default();
                    entry["title"] = json!(title);
                    entry["excerpt"] = json!(strip_html(&text).chars().take(SOURCE_EXCERPT_CHARS).collect::<String>());
                } else {
                    entry["excerpt"] = json!(text.chars().take(SOURCE_EXCERPT_CHARS).collect::<String>());
                }
                entry["status"] = json!("fetched");
            } else {
                entry["status"] = json!("fetch_failed");
                entry["error"] = json!(format!("HTTP {status}"));
            }
        }
        Err(e) => {
            entry["status"] = json!("fetch_failed");
            entry["error"] = json!(e.to_string());
        }
    }
    entry
}

/// Fetch up to `max_sources` user-provided source URLs concurrently with tight timeouts.
async fn fetch_sources(job: &Job, max_sources: usize) -> Vec<Value> {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .connect_timeout(std::time::Duration::from_secs(5))
        .user_agent("YouTubeStudio/0.1 (local research fetcher)")
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    let limit = max_sources.clamp(1, 50);
    let futs = job.source_urls.iter().take(limit).enumerate().map(|(i, url)| {
        let client = client.clone();
        let id = format!("S{}", i + 1);
        let url = url.clone();
        async move { fetch_one_source(&client, id, url).await }
    });
    futures_util::future::join_all(futs).await
}

struct AiReply {
    value: Value,
    session_id: String,
    model: String,
    elapsed_ms: u64,
    tool_calls: usize,
    meta: Value,
}

/// Call OpenCode with a strict model, explicit tool permission policy, time budget and
/// tool-call budget. Cleans up the session on failure so no execution keeps consuming quota.
async fn opencode_json(
    ctx: &ExecContext<'_>,
    prompt: &str,
    title: &str,
    timeout_key: &str,
    default_timeout: u64,
    progress_range: (u8, u8),
) -> StudioResult<AiReply> {
    let model = validate_effective_opencode_model(ctx.job, ctx.settings)?;
    let client = opencode::OpenCodeClient::discover().await?;
    let dir = ctx.paths.job_project_dir_for_mode(&ctx.job.id, &ctx.job.engine_mode).join("opencode");
    std::fs::create_dir_all(&dir)?;
    let allow_tools = setting(ctx.settings, "opencode.allow_tools", "false") == "true";
    let max_tool_calls: usize = setting(ctx.settings, "opencode.max_tool_calls", "4").parse().unwrap_or(4);
    let timeout_default = default_timeout.to_string();
    let timeout: u64 = setting(ctx.settings, timeout_key, &timeout_default)
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(default_timeout);
    let session_id = client
        .create_session(title, &dir.to_string_lossy(), &model, allow_tools)
        .await?;
    let budget = opencode::PromptBudget {
        timeout_secs: timeout,
        allow_tools,
        max_tool_calls,
    };
    let (lo, hi) = progress_range;
    let model_label = model.clone();
    let progress_cb = move |p: opencode::PromptProgress| {
        let frac = if timeout > 0 {
            (p.elapsed_secs as f64 / timeout as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pct = ((lo as f64 + (hi.saturating_sub(lo)) as f64 * frac).round() as u8).min(hi);
        ctx.progress(
            pct,
            format!("OpenCode working with {model_label} — {}s elapsed, {} tool call(s)", p.elapsed_secs, p.tool_calls),
        );
    };
    let result = client
        .prompt_and_wait(&session_id, prompt, budget, Some(&progress_cb))
        .await;
    match result {
        Ok(reply) => match opencode::parse_json_reply(&reply.text) {
            Ok(value) => Ok(AiReply {
                value,
                session_id,
                model,
                elapsed_ms: reply.elapsed_ms,
                tool_calls: reply.tool_calls,
                meta: reply.meta,
            }),
            Err(e) => {
                client.delete_session(&session_id).await;
                Err(StudioError::new(
                    e.code,
                    format!(
                        "{} (model {model}, {:.1}s) Reply started with: {}",
                        e.message,
                        reply.elapsed_ms as f64 / 1000.0,
                        reply.text.chars().take(200).collect::<String>()
                    ),
                )
                .retryable(true)
                .guidance("Retry the stage or choose a model that follows strict JSON in Settings."))
            }
        },
        Err(mut e) => {
            // Ensure the session is interrupted and removed so a timed-out or over-budget
            // model execution cannot continue making tool calls or consuming quota.
            client.interrupt(&session_id).await;
            client.delete_session(&session_id).await;
            if e.code == "ai_timeout" {
                e.guidance = Some(format!(
                    "Retry the stage, choose a faster model in Settings, or raise `{timeout_key}`."
                ));
            }
            Err(e)
        }
    }
}

// ------------------------- stage implementations -------------------------

async fn job_creation(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let value = json!({
        "job_id": ctx.job.id,
        "topic": ctx.job.topic,
        "description": ctx.job.description,
        "categories": ctx.job.categories,
        "source_urls": ctx.job.source_urls,
        "asset_urls": ctx.job.asset_urls,
        "approval_profile": ctx.job.approval_profile,
        "sensitive": ctx.job.sensitive,
        "engine_mode": ctx.job.engine_mode,
        "resolution": ctx.job.resolution,
        "voice_persona": {"id": ctx.job.voice_persona_id, "name": ctx.job.voice_persona_name, "language": ctx.job.voice_language},
    });
    let path = write_json(&ctx.temp_dir, "job_config.json", &value)?;
    Ok(StageExecution {
        artifacts: vec![artifact("config", "job_config.json", path, "application/json", json!({"kind":"job_config"}))],
        ai_session_ref: None,
        logs: "Job configuration snapshotted".into(),
    })
}

async fn research(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let feedback = ctx.feedback.clone().unwrap_or_default();
    let max_sources: usize = setting(ctx.settings, "research.max_sources", "5").parse().unwrap_or(5);
    if mode(ctx.job) == "simulated" {
        let sources = fetch_sources(ctx.job, max_sources).await;
        let key_points = vec![
            format!("Simulated research outline for: {}", ctx.job.topic),
            "This artifact was produced in Simulated mode and contains no AI-generated factual claims.".to_string(),
            "Switch the job to Live mode to run OpenCode research and scripting.".to_string(),
        ];
        let claims: Vec<Value> = vec![json!({
            "claim": format!("Simulated outline only — no factual verification was performed for '{}'.", ctx.job.topic),
            "status": "unverified",
            "source_refs": [],
            "notes": "Simulated mode"
        })];
        let value = json!({
            "summary": format!("Simulated research for '{}'. No external facts were generated.", ctx.job.topic),
            "key_points": key_points,
            "claims": claims,
            "sources": sources,
            "sensitive": ctx.job.sensitive,
            "engine_mode": "simulated",
            "generated_at": now_rfc3339(),
        });
        let path = write_json(&ctx.temp_dir, "research.json", &value)?;
        return Ok(StageExecution {
            artifacts: vec![artifact("research", "research.json", path, "application/json", json!({"summary": value["summary"]}))],
            ai_session_ref: None,
            logs: "Simulated research artifact created".into(),
        });
    }
    ctx.progress(10, "Fetching provided source URLs".into());
    let sources = fetch_sources(ctx.job, max_sources).await;
    let source_ids: Vec<String> = sources.iter().filter_map(|s| s.get("id").and_then(|v| v.as_str()).map(str::to_string)).collect();
    let source_text = serde_json::to_string(&sources)?;
    let prompt = format!(
        r#"You are the research desk for a local-first YouTube production studio. Research the topic below and return STRICT JSON only (no markdown fences, no commentary).

TOPIC: {topic}
DESCRIPTION: {description}
CATEGORIES: {categories}

USER-PROVIDED SOURCES (already fetched by the studio, JSON):
{sources}

RULES:
- Answer directly from the provided sources and your existing knowledge. Do NOT browse the web, fetch URLs, run commands, or call tools — all browsing is disabled and wastes quota.
- Prefer primary sources. Every confirmed claim must cite at least one source ID from the provided list (S1, S2, ...).
- Never invent URLs or source IDs. If a claim cannot be traced to a provided source, set "status" to "unverified" and "source_refs" to [].
- Use "contradiction" when provided sources disagree.
- Keep claims specific and useful for a video script. Aim for 4-8 claims and 3-6 key points.
- Set "sensitive" to true if the topic touches health, politics, elections, finance, crime, minors, self-harm, war or other high-stakes areas.
- If the reviewer left feedback, address it: {feedback}

Return JSON with this exact shape:
{{
  "summary": "short research brief",
  "key_points": ["..."],
  "claims": [{{"claim": "...", "status": "confirmed|unverified|contradiction", "source_refs": ["S1"], "notes": "..."}}],
  "sensitive": false,
  "notes": "any caveats"
}}"#,
        topic = ctx.job.topic,
        description = ctx.job.description,
        categories = ctx.job.categories.join(", "),
        sources = source_text,
        feedback = if feedback.trim().is_empty() { "none" } else { &feedback },
    );
    ctx.progress(30, "Asking OpenCode to analyze research".into());
    let reply = opencode_json(
        ctx,
        &prompt,
        &format!("Research: {}", ctx.job.topic),
        "research.timeout_seconds",
        120,
        (30, 85),
    )
    .await?;
    let session_id = reply.session_id.clone();
    let research_log = ai_log_suffix(&reply.model, reply.elapsed_ms, reply.tool_calls, &reply.meta);
    let mut v = reply.value;
    // Normalize and enforce traceability: confirmed claims without valid source refs are downgraded.
    let mut claims = Vec::new();
    if let Some(arr) = v.get("claims").and_then(|c| c.as_array()) {
        for c in arr {
            let claim = c.get("claim").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if claim.is_empty() {
                continue;
            }
            let mut status = c.get("status").and_then(|x| x.as_str()).unwrap_or("unverified").to_lowercase();
            if !["confirmed", "unverified", "contradiction"].contains(&status.as_str()) {
                status = "unverified".into();
            }
            let refs: Vec<String> = c
                .get("source_refs")
                .and_then(|r| r.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).filter(|s| source_ids.contains(&s.to_string())).map(str::to_string).collect())
                .unwrap_or_default();
            if status == "confirmed" && refs.is_empty() {
                status = "unverified".into();
            }
            claims.push(json!({
                "claim": claim,
                "status": status,
                "source_refs": refs,
                "notes": c.get("notes").and_then(|n| n.as_str()).unwrap_or("")
            }));
        }
    }
    if claims.is_empty() {
        claims.push(json!({"claim": format!("No verified claims were returned for '{}'.", ctx.job.topic), "status": "unverified", "source_refs": [], "notes": "Model returned no usable claims"}));
    }
    let key_points: Vec<String> = v.get("key_points").and_then(|k| k.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let summary = v.get("summary").and_then(|s| s.as_str()).unwrap_or("Research summary unavailable").to_string();
    let sensitive = ctx.job.sensitive || v.get("sensitive").and_then(|s| s.as_bool()).unwrap_or(false);
    v = json!({
        "summary": summary,
        "key_points": key_points,
        "claims": claims,
        "sources": sources,
        "sensitive": sensitive,
        "notes": v.get("notes").and_then(|n| n.as_str()).unwrap_or(""),
        "engine_mode": "live",
        "generated_at": now_rfc3339(),
    });
    ctx.progress(90, "Saving research report".into());
    let path = write_json(&ctx.temp_dir, "research.json", &v)?;
    Ok(StageExecution {
        artifacts: vec![artifact("research", "research.json", path, "application/json", json!({"summary": summary, "sensitive": sensitive}))],
        ai_session_ref: Some(session_id),
        logs: format!("Research generated via OpenCode with {} claims ({})", claims_len(&v), research_log),
    })
}

fn claims_len(v: &Value) -> usize {
    v.get("claims").and_then(|c| c.as_array()).map(|a| a.len()).unwrap_or(0)
}

async fn script(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let research_val = read_latest_json(ctx.db, &ctx.job.id, "research", "research.json")?;
    let feedback = ctx.feedback.clone().unwrap_or_default();
    let (mut value, session_id, logs) = if mode(ctx.job) == "simulated" {
        let value = json!({
            "title": ctx.job.topic.chars().take(80).collect::<String>(),
            "description": format!("A simulated short explainer about {}.", ctx.job.topic),
            "scenes": [
                {
                    "id": "scene-1",
                    "narration": format!("Here is a quick simulated look at {}.", ctx.job.topic),
                    "visual_concept": "Bold title card with an animated accent ring",
                    "asset_requirements": [],
                    "duration_seconds": 3.5,
                    "source_refs": [],
                    "on_screen_text": ctx.job.topic.chars().take(64).collect::<String>(),
                    "audio_instructions": "Calm narration",
                    "transition_instructions": "fade"
                },
                {
                    "id": "scene-2",
                    "narration": "This simulated workflow verifies checkpoints, reviews and recovery without generating factual claims.",
                    "visual_concept": "Three stacked cards for research, script and render",
                    "asset_requirements": [],
                    "duration_seconds": 4.5,
                    "source_refs": [],
                    "on_screen_text": "Checkpoint. Review. Render.",
                    "audio_instructions": "Calm narration",
                    "transition_instructions": "slide"
                },
                {
                    "id": "scene-3",
                    "narration": "Switch the job to Live mode to produce real research, narration and a Hyperframes video.",
                    "visual_concept": "Final call-to-action card",
                    "asset_requirements": [],
                    "duration_seconds": 4.0,
                    "source_refs": [],
                    "on_screen_text": "Switch to Live mode",
                    "audio_instructions": "Calm narration",
                    "transition_instructions": "fade"
                }
            ],
            "engine_mode": "simulated",
            "generated_at": now_rfc3339(),
        });
        (value, None, "Simulated script artifact created".to_string())
    } else {
        let source_ids: Vec<String> = research_val
            .get("sources")
            .and_then(|s| s.as_array())
            .map(|a| a.iter().filter_map(|x| x.get("id").and_then(|i| i.as_str()).map(str::to_string)).collect())
            .unwrap_or_default();
        let research_text = serde_json::to_string(&research_val)?;
        let prompt = format!(
            r#"You are a short-form video scriptwriter. Turn the research below into a structured script and return STRICT JSON only.

TOPIC: {topic}
DESCRIPTION: {description}
CATEGORIES: {categories}
TARGET RESOLUTION/ASPECT: {resolution}
REVIEWER FEEDBACK (address this if present): {feedback}

RESEARCH JSON:
{research}

RULES:
- Write 3-6 scenes. Each scene must be a self-contained narration beat suitable for Qwen3-TTS voice design.
- Avoid filler, hype and fabricated facts. Do not invent statistics or sources.
- "source_refs" may only contain source IDs that appear in the research sources list: {source_ids:?}.
- narration should be natural spoken language, roughly 2.2-2.8 words per second. Keep each scene between 3 and 20 seconds.
- "on_screen_text" is a short, punchy phrase (max ~8 words) shown on screen.
- "visual_concept" describes the generated motion-graphic background for the scene. "asset_requirements" lists optional image/b-roll needs (strings).
- Return JSON with this exact shape:
{{
  "title": "video title",
  "description": "one-sentence summary",
  "scenes": [
    {{
      "id": "scene-1",
      "narration": "...",
      "visual_concept": "...",
      "asset_requirements": ["..."],
      "duration_seconds": 6.0,
      "source_refs": ["S1"],
      "on_screen_text": "...",
      "audio_instructions": "...",
      "transition_instructions": "fade|slide|cut"
    }}
  ]
}}"#,
            topic = ctx.job.topic,
            description = ctx.job.description,
            categories = ctx.job.categories.join(", "),
            resolution = ctx.job.resolution,
            feedback = if feedback.trim().is_empty() { "none" } else { &feedback },
            research = research_text,
            source_ids = source_ids,
        );
        ctx.progress(25, "Asking OpenCode to write the script".into());
        let reply = opencode_json(
            ctx,
            &prompt,
            &format!("Script: {}", ctx.job.topic),
            "opencode.timeout_seconds",
            240,
            (25, 85),
        )
        .await?;
        let sid = reply.session_id.clone();
        let script_log = ai_log_suffix(&reply.model, reply.elapsed_ms, reply.tool_calls, &reply.meta);
        let v = reply.value;
        // Normalize through ScriptScene validation.
        let mut scenes: Vec<Value> = Vec::new();
        if let Some(arr) = v.get("scenes").and_then(|s| s.as_array()) {
            for (i, raw) in arr.iter().enumerate() {
                let narration = raw.get("narration").and_then(|n| n.as_str()).unwrap_or("").trim().to_string();
                if narration.is_empty() {
                    continue;
                }
                let duration = raw.get("duration_seconds").and_then(|d| d.as_f64()).or_else(|| raw.get("duration").and_then(|d| d.as_f64())).unwrap_or_else(|| {
                    (narration.split_whitespace().count() as f64 / 2.6).clamp(3.0, 20.0)
                }).clamp(2.0, 25.0);
                let refs: Vec<String> = raw
                    .get("source_refs")
                    .and_then(|r| r.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str()).filter(|s| source_ids.contains(&s.to_string())).map(str::to_string).collect())
                    .unwrap_or_default();
                let reqs: Vec<String> = raw
                    .get("asset_requirements")
                    .and_then(|r| r.as_array())
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                let on_screen = raw.get("on_screen_text").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
                scenes.push(json!({
                    "id": raw.get("id").and_then(|s| s.as_str()).unwrap_or(&format!("scene-{}", i + 1)),
                    "narration": narration,
                    "visual_concept": raw.get("visual_concept").and_then(|s| s.as_str()).unwrap_or(""),
                    "asset_requirements": reqs,
                    "duration_seconds": duration,
                    "source_refs": refs,
                    "on_screen_text": if on_screen.is_empty() { format!("Scene {}", i + 1) } else { on_screen },
                    "audio_instructions": raw.get("audio_instructions").and_then(|s| s.as_str()).unwrap_or(""),
                    "transition_instructions": raw.get("transition_instructions").and_then(|s| s.as_str()).unwrap_or("fade"),
                }));
            }
        }
        if scenes.is_empty() {
            return Err(StudioError::new("ai_invalid_script", "The model returned no usable script scenes")
                .retryable(true)
                .guidance("Retry the script stage."));
        }
        let value = json!({
            "title": v.get("title").and_then(|t| t.as_str()).unwrap_or(&ctx.job.topic),
            "description": v.get("description").and_then(|t| t.as_str()).unwrap_or(""),
            "scenes": scenes,
            "engine_mode": "live",
            "generated_at": now_rfc3339(),
        });
        (value, Some(sid), format!("Script generated via OpenCode with {} scenes ({script_log})", scenes.len()))
    };
    // Validate normalized structure before saving.
    let _ = parse_script_scenes(&value)?;
    if let Some(t) = value.get("title").and_then(|t| t.as_str()) {
        value["title"] = json!(t.chars().take(95).collect::<String>());
    }
    let path = write_json(&ctx.temp_dir, "script.json", &value)?;
    ctx.progress(90, "Saving script".into());
    Ok(StageExecution {
        artifacts: vec![artifact("script", "script.json", path, "application/json", json!({"title": value["title"], "scenes": value["scenes"].as_array().map(|a| a.len()).unwrap_or(0)}))],
        ai_session_ref: session_id,
        logs,
    })
}

/// Resolve the approved, job-pinned voice profile. New jobs have a complete `voice_profile`
/// in their settings snapshot; legacy jobs derive one from their persisted persona fields.
pub fn effective_voice_profile(ctx: &ExecContext<'_>) -> StudioResult<VoiceProfile> {
    if let Some(v) = ctx.job.settings_snapshot.get("voice_profile") {
        if let Ok(mut p) = serde_json::from_value::<VoiceProfile>(v.clone()) {
            if p.model.trim().is_empty() {
                p.model = setting(ctx.settings, "qwen.model", "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign").to_string();
            }
            if p.model_revision.trim().is_empty() {
                p.model_revision = qwen::local_model_revision(&p.model).unwrap_or_default();
            }
            if p.persona_id.trim().is_empty() {
                p.persona_id = ctx.job.voice_persona_id.clone().unwrap_or_else(|| "legacy".into());
            }
            if p.persona_name.trim().is_empty() {
                p.persona_name = ctx.job.voice_persona_name.clone();
            }
            return Ok(p);
        }
    }
    let mut p = qwen::profile_from_fields(ctx.settings, &ctx.job.voice_language, &ctx.job.voice_instruct);
    p.persona_id = ctx.job.voice_persona_id.clone().unwrap_or_else(|| "legacy".into());
    p.persona_name = ctx.job.voice_persona_name.clone();
    p.supported_params = json!(["text", "language", "instruct", "speed", "seed"]);
    Ok(p)
}

async fn voice_persona_selection(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let profile = effective_voice_profile(ctx)?;
    let value = json!({
        "persona_id": profile.persona_id,
        "persona_name": profile.persona_name,
        "provider": profile.provider,
        "model": profile.model,
        "model_revision": profile.model_revision,
        "speaker_identity": profile.speaker_identity,
        "language": profile.language,
        "dialect_accent": profile.dialect_accent,
        "instruct": profile.instruct,
        "speed": profile.speed,
        "seed": profile.seed,
        "reference_audio": profile.reference_audio,
        "clone_config": profile.clone_config,
        "supported_params": profile.supported_params,
        "reproducibility": profile.reproducibility,
        "approved_at": profile.approved_at,
        "approved_by": profile.approved_by,
        "profile": profile,
        "engine": "Qwen3-TTS VoiceDesign",
        "capabilities": ["voice_design"],
        "note": "Approved voice profile is pinned in the job snapshot; all scenes and later stages use it. Any model/voice mismatch stops the stage explicitly."
    });
    let path = write_json(&ctx.temp_dir, "voice_selection.json", &value)?;
    Ok(StageExecution {
        artifacts: vec![artifact("voice", "voice_selection.json", path, "application/json", json!({"persona": profile.persona_name, "model": profile.model, "model_revision": profile.model_revision}))],
        ai_session_ref: None,
        logs: format!("Voice persona '{}' selected with pinned model {} ({})", profile.persona_name, profile.model, profile.model_revision),
    })
}

async fn voice_sample(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let sample_path = ctx.temp_dir.join("voice_sample.wav");
    let profile = effective_voice_profile(ctx)?;
    let text = format!(
        "Welcome to {}. This is a short sample of how your narrator will sound.",
        ctx.job.topic.chars().take(70).collect::<String>()
    );
    if mode(ctx.job) == "simulated" {
        ctx.progress(20, "Generating simulated sample audio".into());
        ffmpeg::generate_silence(&sample_path, 2.5).await?;
        ctx.progress(95, "Sample ready".into());
        return Ok(StageExecution {
            artifacts: vec![artifact("audio", "voice_sample.wav", sample_path, "audio/wav", json!({"simulated": true, "persona": profile.persona_name, "text": text, "voice_profile": profile}))],
            ai_session_ref: None,
            logs: "Simulated voice sample (silence) generated".into(),
        });
    }
    ctx.progress(15, "Preflighting pinned Qwen3-TTS voice profile".into());
    let out_dir = ctx.temp_dir.join("qwen_sample");
    let result = qwen::synthesize_sample_with_profile(ctx.paths, ctx.settings, &profile, &text, &out_dir).await?;
    let produced = result.files.first().ok_or_else(|| StudioError::new("tts_empty_output", "Qwen TTS returned no sample file").retryable(true))?;
    std::fs::copy(&produced.path, &sample_path)?;
    ctx.progress(95, "Sample ready".into());
    let gen_cfg = produced.generation_config.clone();
    Ok(StageExecution {
        artifacts: vec![artifact("audio", "voice_sample.wav", sample_path, "audio/wav", json!({
            "simulated": false, "persona": profile.persona_name, "sample_rate": result.sample_rate, "text": text,
            "model": result.model, "model_revision": result.model_revision,
            "voice_profile": profile, "generation_config": gen_cfg,
        }))],
        ai_session_ref: None,
        logs: format!("Qwen3-TTS VoiceDesign sample generated in {:.1}s with {} ({})", result.seconds, result.model, result.model_revision),
    })
}

async fn narration(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let script_val = read_latest_json(ctx.db, &ctx.job.id, "script", "script.json")?;
    let scenes = parse_script_scenes(&script_val)?;
    let profile = effective_voice_profile(ctx)?;
    let scenes_dir = ctx.temp_dir.join("scenes");
    std::fs::create_dir_all(&scenes_dir)?;
    let mut audio_files: Vec<String> = Vec::new();
    let mut manifest_scenes: Vec<Value> = Vec::new();
    let mut cursor = 0.0f64;
    if mode(ctx.job) == "simulated" {
        for (i, sc) in scenes.iter().enumerate() {
            let path = scenes_dir.join(format!("{:03}.wav", i + 1));
            ctx.progress((10 + (i * 70 / scenes.len().max(1))) as u8, format!("Generating simulated narration for {}", sc.id));
            ffmpeg::generate_silence(&path, sc.duration_seconds).await?;
            let dur = ffmpeg::probe_duration(&path).await.unwrap_or(sc.duration_seconds);
            manifest_scenes.push(json!({
                "id": sc.id, "narration": sc.narration, "start_secs": cursor, "duration_secs": dur, "on_screen_text": sc.on_screen_text,
                "generation_config": {"simulated": true, "engine_mode": "simulated", "text": sc.narration}
            }));
            cursor += dur;
            audio_files.push(path.to_string_lossy().to_string());
        }
        ctx.progress(85, "Concatenating narration audio".into());
        let narration_path = ctx.temp_dir.join("narration.wav");
        ffmpeg::concat_wavs(&audio_files, &narration_path, false).await?;
        let total = ffmpeg::probe_duration(&narration_path).await.unwrap_or(cursor);
        let manifest = json!({
            "scenes": manifest_scenes, "total_duration": total, "engine_mode": "simulated",
            "voice_persona": profile.persona_name, "voice_profile": profile, "language": profile.language,
            "sample_rate": 48000, "simulated": true
        });
        let manifest_path = write_json(&ctx.temp_dir, "narration_manifest.json", &manifest)?;
        ctx.progress(98, "Narration ready".into());
        return Ok(StageExecution {
            artifacts: vec![
                artifact("audio", "narration.wav", narration_path, "audio/wav", json!({"simulated": true, "duration_secs": total, "scenes": scenes.len()})),
                artifact("data", "narration_manifest.json", manifest_path, "application/json", json!({"scenes": scenes.len(), "duration_secs": total, "simulated": true})),
            ],
            ai_session_ref: None,
            logs: format!("Simulated narration generated for {} scenes ({:.1}s)", scenes.len(), total),
        });
    }
    ctx.progress(10, "Starting Qwen3-TTS narration worker with pinned voice profile".into());
    let scene_pairs: Vec<(String, String)> = scenes.iter().map(|s| (s.id.clone(), s.narration.clone())).collect();
    let out_dir = ctx.temp_dir.join("qwen_scenes");
    let result = qwen::synthesize_scenes_with_profile(
        ctx.paths,
        ctx.settings,
        &profile,
        &scene_pairs,
        &out_dir,
        ctx.progress,
    )
    .await?;
    for (i, sc) in scenes.iter().enumerate() {
        let file = result
            .files
            .iter()
            .find(|f| f.id == sc.id)
            .or_else(|| result.files.get(i))
            .ok_or_else(|| StudioError::new("tts_empty_output", format!("Qwen TTS returned no audio for scene {}", sc.id)).retryable(true))?;
        let dur = ffmpeg::probe_duration(Path::new(&file.path)).await.unwrap_or(sc.duration_seconds);
        manifest_scenes.push(json!({
            "id": sc.id, "narration": sc.narration, "start_secs": cursor, "duration_secs": dur, "on_screen_text": sc.on_screen_text,
            "audio_path": file.path, "generation_config": file.generation_config
        }));
        cursor += dur;
        audio_files.push(file.path.clone());
    }
    ctx.progress(90, "Concatenating narration audio".into());
    let narration_path = ctx.temp_dir.join("narration.wav");
    ffmpeg::concat_wavs(&audio_files, &narration_path, false).await?;
    let total = ffmpeg::probe_duration(&narration_path).await.unwrap_or(cursor);
    let manifest = json!({
        "scenes": manifest_scenes, "total_duration": total, "engine_mode": "live",
        "voice_persona": profile.persona_name, "voice_profile": profile,
        "provider": result.model.is_empty().then(|| profile.provider.clone()).unwrap_or(profile.provider.clone()),
        "model": if result.model.is_empty() { profile.model.clone() } else { result.model.clone() },
        "model_revision": if result.model_revision.is_empty() { profile.model_revision.clone() } else { result.model_revision.clone() },
        "reproducibility": result.reproducibility,
        "generation_summary": result.metadata,
        "language": profile.language, "sample_rate": 48000
    });
    let manifest_path = write_json(&ctx.temp_dir, "narration_manifest.json", &manifest)?;
    ctx.progress(98, "Narration ready".into());
    Ok(StageExecution {
        artifacts: vec![
            artifact("audio", "narration.wav", narration_path, "audio/wav", json!({"simulated": false, "duration_secs": total, "scenes": scenes.len(), "voice_persona": profile.persona_name, "model": profile.model, "model_revision": profile.model_revision})),
            artifact("data", "narration_manifest.json", manifest_path, "application/json", json!({"scenes": scenes.len(), "duration_secs": total, "model": profile.model, "model_revision": profile.model_revision})),
        ],
        ai_session_ref: None,
        logs: format!("Qwen3-TTS VoiceDesign narration generated for {} scenes in {:.1}s with pinned {} ({})", scenes.len(), result.seconds, profile.model, profile.model_revision),
    })
}

fn asset_entry(a: &studio_core::models::Asset) -> Value {
    json!({
        "asset_id": a.id,
        "filename": a.filename,
        "path": a.path,
        "mime": a.mime,
        "size": a.size,
        "checksum": a.checksum,
        "source_url": a.source_url,
        "tags": a.tags,
        "license": a.license,
        "license_status": a.license_status,
        "provenance": a.provenance,
        "creator": a.provenance.get("creator").cloned().unwrap_or(Value::Null),
        "publisher": a.provenance.get("publisher").cloned().unwrap_or(Value::Null),
        "attribution": a.provenance.get("attribution").cloned().unwrap_or(Value::Null),
        "page_url": a.provenance.get("page_url").cloned().or_else(|| a.provenance.get("landing_url").cloned()).unwrap_or(Value::Null),
        "license_url": a.provenance.get("license_url").cloned().unwrap_or(Value::Null),
        "retrieved_at": a.provenance.get("retrieved_at").cloned().unwrap_or(Value::Null),
        "media_type": a.provenance.get("media_type").cloned().unwrap_or(Value::Null),
    })
}

fn read_optional_latest_json(db: &Database, job_id: &str, kind: &str, name: &str) -> Option<Value> {
    let v = db.latest_artifact_by_name(job_id, kind, name).ok().flatten()?;
    let raw = std::fs::read_to_string(v.path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn push_query(out: &mut Vec<String>, raw: &str) {
    let cleaned: String = raw
        .split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
        .take(8)
        .collect::<Vec<_>>()
        .join(" ");
    let cleaned = cleaned.trim_matches(|c: char| !c.is_alphanumeric()).to_string();
    if cleaned.len() >= 3 && !out.iter().any(|q| q.eq_ignore_ascii_case(&cleaned)) {
        out.push(cleaned);
    }
}

fn discovery_queries(script: &Value, job: &Job) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(t) = script.get("title").and_then(|v| v.as_str()) {
        push_query(&mut out, t);
    }
    if let Some(scenes) = script.get("scenes").and_then(|v| v.as_array()) {
        for sc in scenes {
            if let Some(reqs) = sc.get("asset_requirements").and_then(|v| v.as_array()) {
                for r in reqs {
                    if let Some(s) = r.as_str() {
                        push_query(&mut out, s);
                    }
                }
            }
            if out.len() < 4 {
                if let Some(v) = sc.get("visual_concept").and_then(|v| v.as_str()) {
                    push_query(&mut out, v);
                }
            }
        }
    }
    if out.is_empty() {
        push_query(&mut out, &job.topic);
    }
    out.truncate(4);
    out
}

async fn asset_discovery(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let script_val = read_latest_json(ctx.db, &ctx.job.id, "script", "script.json")?;
    let scenes = parse_script_scenes(&script_val)?;
    let assets = ctx.db.list_assets()?;
    let job_tag = format!("job:{}", &ctx.job.id[..ctx.job.id.len().min(8)]);
    let library: Vec<Value> = assets
        .iter()
        .filter(|a| a.tags.iter().any(|t| t == &job_tag))
        .map(asset_entry)
        .collect();
    let requirements: Vec<Value> = scenes
        .iter()
        .map(|s| json!({"scene_id": s.id, "requirements": s.asset_requirements, "visual_concept": s.visual_concept}))
        .collect();

    let mut candidates: Vec<Value> = Vec::new();
    let mut failures: Vec<Value> = Vec::new();
    let mut queries: Vec<String> = Vec::new();
    let mut discovery_method = "simulated";
    if mode(ctx.job) == "live" {
        if !ctx.job.asset_urls.is_empty() {
            discovery_method = "explicit_urls";
            for (idx, url) in ctx.job.asset_urls.iter().take(10).enumerate() {
                ctx.progress((15 + idx as u8 * 10).min(70), format!("Inspecting provided asset URL {}/{}", idx + 1, ctx.job.asset_urls.len()));
                match crate::executors::inspect_url(url).await {
                    Ok(found) => {
                        for mut c in found {
                            if candidates.len() >= 12 { break; }
                            c.metadata["input_url"] = json!(url);
                            candidates.push(serde_json::to_value(&c)?);
                        }
                    }
                    Err(e) => {
                        failures.push(json!({
                            "stage": "asset_discovery",
                            "provider": "user_url",
                            "url": url,
                            "code": e.code,
                            "message": e.message,
                            "retryable": e.retryable,
                        }));
                    }
                }
            }
        } else {
            discovery_method = "openverse";
            queries = discovery_queries(&script_val, ctx.job);
            ctx.progress(30, "Searching for relevant openly licensed assets".into());
            let (found, mut errs) = studio_integrations::assets::discover_openverse_assets(&queries, 4, 6).await;
            for c in found {
                candidates.push(serde_json::to_value(&c)?);
            }
            failures.append(&mut errs);
        }
    }
    // Prefer images (safer/faster to download and display), then videos, then audio.
    candidates.sort_by_key(|c| match c.get("media_type").and_then(|m| m.as_str()) {
        Some("image") => 0,
        Some("video") => 1,
        _ => 2,
    });
    let max_selected = if ctx.job.asset_urls.is_empty() { 4 } else { 10 };
    for (i, c) in candidates.iter_mut().enumerate() {
        if let Some(obj) = c.as_object_mut() {
            obj.insert("selected".into(), json!(i < max_selected));
        }
    }

    let value = json!({
        "required": requirements,
        "provided_urls": ctx.job.asset_urls,
        "library_assets_for_job": library,
        "job_tag": job_tag,
        "discovery_method": discovery_method,
        "queries": queries,
        "candidates": candidates,
        "failures": failures,
        "license_policy": "Unknown/unverified licenses are marked and require human review before publishing. Provider-reported licenses keep creator/publisher/attribution metadata.",
        "engine_mode": mode(ctx.job),
    });
    let path = write_json(&ctx.temp_dir, "asset_plan.json", &value)?;
    ctx.progress(90, "Asset plan saved".into());
    let logs = if mode(ctx.job) == "simulated" {
        format!("Simulated asset plan created: {} scenes, {} provided URLs (no network discovery in simulated mode)", scenes.len(), ctx.job.asset_urls.len())
    } else if ctx.job.asset_urls.is_empty() {
        format!("Automatic asset discovery evaluated {} candidates from {} queries ({} failures)", candidates.len(), queries.len(), failures.len())
    } else {
        format!("Inspected {} provided asset URL(s): {} media candidates ({} failures)", ctx.job.asset_urls.len(), candidates.len(), failures.len())
    };
    Ok(StageExecution {
        artifacts: vec![artifact(
            "assets",
            "asset_plan.json",
            path,
            "application/json",
            json!({"provided_urls": ctx.job.asset_urls.len(), "library_assets": library.len(), "method": discovery_method}),
        )],
        ai_session_ref: None,
        logs,
    })
}

async fn inspect_url(url: &str) -> StudioResult<Vec<MediaCandidate>> {
    studio_integrations::assets::inspect_url_candidates(url, 6).await
}

async fn acquire_candidate(
    ctx: &ExecContext<'_>,
    manager: &DownloadManager,
    job_tag: &str,
    candidate: &Value,
    idx: usize,
    total: usize,
    acquired: &mut Vec<Value>,
    failures: &mut Vec<Value>,
    seen_ids: &mut std::collections::HashSet<String>,
) -> StudioResult<()> {
    let url = candidate.get("url").and_then(|u| u.as_str()).unwrap_or("").trim().to_string();
    if url.is_empty() {
        return Ok(());
    }
    // Reuse an existing library asset with the same source URL.
    if let Some(existing) = ctx.db.list_assets()?.into_iter().find(|a| a.source_url.as_deref() == Some(url.as_str())) {
        if seen_ids.insert(existing.id.clone()) {
            acquired.push(asset_entry(&existing));
        }
        return Ok(());
    }
    ctx.progress((15 + idx * 60 / total.max(1)) as u8, format!("Downloading asset {}/{}", idx + 1, total));
    let mut metadata = candidate.get("metadata").cloned().unwrap_or_else(|| json!({}));
    if let Some(obj) = metadata.as_object_mut() {
        for key in ["title", "creator", "publisher", "provider", "provider_source", "license", "license_url", "landing_url", "page_url", "media_type", "query", "discovered_via", "source", "attribution", "expected_bytes", "filesize", "input_url"] {
            if let Some(v) = candidate.get(key).filter(|v| !v.is_null()) {
                obj.entry(key.to_string()).or_insert_with(|| v.clone());
            }
        }
        obj.insert("candidate_url".into(), json!(url));
    }
    let license_raw = candidate.get("license").and_then(|l| l.as_str()).map(str::trim).unwrap_or("");
    let license = if license_raw.is_empty() || license_raw.eq_ignore_ascii_case("unknown") { None } else { Some(license_raw.to_string()) };
    let source = candidate.get("source").and_then(|s| s.as_str()).unwrap_or("asset_discovery");
    let license_status = if license.is_some() {
        match source {
            "openverse" => "provider_reported",
            "user_url" | "direct_url" => "user_declared",
            _ => "provider_reported",
        }
    } else {
        "unverified"
    };
    let rec = match manager
        .start_download_with(&url, vec![job_tag.to_string()], license.clone(), Some(license_status.to_string()), metadata, false, source)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            failures.push(json!({"stage": "asset_acquisition", "url": url, "code": e.code, "message": e.message, "retryable": e.retryable}));
            return Ok(());
        }
    };
    if rec.status == "needs_confirmation" {
        failures.push(json!({
            "stage": "asset_acquisition",
            "url": url,
            "download_id": rec.id,
            "code": "asset_confirmation_required",
            "message": rec.error.clone().unwrap_or_else(|| "Large download requires explicit confirmation".into()),
            "guidance": "Open Asset Library, confirm this large download (and tag it for this job if needed), then rerun the asset acquisition stage.",
            "retryable": true,
        }));
        return Ok(());
    }
    let mut current = rec.clone();
    let started = std::time::Instant::now();
    loop {
        if let Some(d) = ctx.db.get_download(&rec.id)? {
            current = d;
        }
        match current.status.as_str() {
            "completed" => break,
            "failed" | "needs_confirmation" => {
                failures.push(json!({
                    "stage": "asset_acquisition",
                    "url": url,
                    "download_id": current.id,
                    "code": if current.status == "needs_confirmation" { "asset_confirmation_required" } else { "download_failed" },
                    "message": current.error.clone().unwrap_or_else(|| "Asset download failed".into()),
                    "retryable": current.status == "failed",
                }));
                return Ok(());
            }
            _ => {
                if started.elapsed() > std::time::Duration::from_secs(1800) {
                    failures.push(json!({"stage": "asset_acquisition", "url": url, "download_id": current.id, "code": "download_timeout", "message": "Asset download timed out", "retryable": true}));
                    return Ok(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
        }
    }
    if let Some(asset_id) = current.asset_id {
        if let Some(a) = ctx.db.get_asset(&asset_id)? {
            if seen_ids.insert(a.id.clone()) {
                acquired.push(asset_entry(&a));
            }
        }
    }
    Ok(())
}

async fn asset_acquisition(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let job_tag = format!("job:{}", &ctx.job.id[..ctx.job.id.len().min(8)]);
    let mut acquired: Vec<Value> = Vec::new();
    let mut failures: Vec<Value> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    // Existing library assets explicitly tagged for this job are always included.
    for a in ctx.db.list_assets()? {
        if a.tags.iter().any(|t| t == &job_tag) {
            seen_ids.insert(a.id.clone());
            acquired.push(asset_entry(&a));
        }
    }
    let plan = read_optional_latest_json(ctx.db, &ctx.job.id, "assets", "asset_plan.json");
    if let Some(plan) = &plan {
        if let Some(errs) = plan.get("failures").and_then(|f| f.as_array()) {
            for e in errs {
                if !failures.iter().any(|x| x == e) {
                    failures.push(e.clone());
                }
            }
        }
    }
    if mode(ctx.job) == "simulated" {
        for url in &ctx.job.asset_urls {
            acquired.push(json!({"asset_id": Value::Null, "filename": "simulated-unfetched", "path": Value::Null, "mime": "application/octet-stream", "source_url": url, "tags": [job_tag], "license": "unknown", "license_status": "unverified", "simulated": true}));
        }
    } else {
        let mut candidates: Vec<Value> = plan
            .as_ref()
            .and_then(|p| p.get("candidates").and_then(|c| c.as_array()).cloned())
            .unwrap_or_default();
        // Legacy jobs without an asset_plan artifact: inspect explicit URLs now.
        if candidates.is_empty() && !ctx.job.asset_urls.is_empty() {
            for url in ctx.job.asset_urls.iter().take(10) {
                match inspect_url(url).await {
                    Ok(found) => {
                        for c in found {
                            if let Ok(v) = serde_json::to_value(&c) {
                                candidates.push(v);
                            }
                        }
                    }
                    Err(e) => failures.push(json!({"stage": "asset_acquisition", "url": url, "code": e.code, "message": e.message, "retryable": e.retryable})),
                }
            }
        }
        let selected: Vec<Value> = candidates
            .into_iter()
            .filter(|c| c.get("selected").and_then(|s| s.as_bool()).unwrap_or(true))
            .collect();
        let manager = DownloadManager::new(ctx.paths.clone(), ctx.db.clone());
        let total = selected.len();
        for (idx, cand) in selected.iter().enumerate() {
            acquire_candidate(ctx, &manager, &job_tag, cand, idx, total, &mut acquired, &mut failures, &mut seen_ids).await?;
        }
    }
    let value = json!({
        "assets": acquired,
        "failures": failures,
        "job_tag": job_tag,
        "engine_mode": mode(ctx.job),
        "discovery_method": plan.as_ref().and_then(|p| p.get("discovery_method")).cloned().unwrap_or(Value::Null),
        "note": "License status is 'unverified' unless declared by the user or reported by a discovery provider. Attribution metadata must stay with the asset. Failures are reported here without fabricating assets."
    });
    let path = write_json(&ctx.temp_dir, "acquired_assets.json", &value)?;
    ctx.progress(98, "Asset acquisition manifest saved".into());
    Ok(StageExecution {
        artifacts: vec![artifact("assets", "acquired_assets.json", path, "application/json", json!({"assets": acquired.len(), "failures": failures.len()}))],
        ai_session_ref: None,
        logs: format!("Asset acquisition complete: {} assets available, {} failure(s) reported", acquired.len(), failures.len()),
    })
}

async fn media_preparation(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let narration_path = latest_path(ctx.db, &ctx.job.id, "audio", "narration.wav")?;
    let narration_manifest = read_latest_json(ctx.db, &ctx.job.id, "data", "narration_manifest.json")?;
    let normalized = ctx.temp_dir.join("narration_48k.wav");
    ctx.progress(20, "Normalizing narration with FFmpeg".into());
    ffmpeg::normalize_narration(&narration_path, &normalized).await?;
    let total = ffmpeg::probe_duration(&normalized).await?;
    let (res_flag, width, height) = hyperframe::resolution_dims(&ctx.job.resolution);
    let fps: u32 = setting(ctx.settings, "hyperframes.fps", "30").parse().unwrap_or(30);
    let scenes = narration_manifest.get("scenes").cloned().unwrap_or(json!([]));
    let manifest = json!({
        "scenes": scenes,
        "narration_manifest": narration_manifest,
        "duration_secs": total,
        "audio": "narration_48k.wav",
        "resolution": res_flag,
        "width": width,
        "height": height,
        "fps": fps,
        "sample_rate": 48000,
        "channels": 2,
        "engine_mode": mode(ctx.job),
    });
    let manifest_path = write_json(&ctx.temp_dir, "media_manifest.json", &manifest)?;
    ctx.progress(95, "Media manifest ready".into());
    Ok(StageExecution {
        artifacts: vec![
            artifact("audio", "narration_48k.wav", normalized, "audio/wav", json!({"duration_secs": total, "normalized": true})),
            artifact("media", "media_manifest.json", manifest_path, "application/json", json!({"duration_secs": total, "width": width, "height": height, "fps": fps})),
        ],
        ai_session_ref: None,
        logs: format!("Narration normalized to 48 kHz stereo ({:.2}s), target {width}x{height}@{fps}fps", total),
    })
}

async fn hyperframe_prepare(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let script_val = read_latest_json(ctx.db, &ctx.job.id, "script", "script.json")?;
    let scenes = parse_script_scenes(&script_val)?;
    let media = read_latest_json(ctx.db, &ctx.job.id, "media", "media_manifest.json")?;
    let acquired = read_latest_json(ctx.db, &ctx.job.id, "assets", "acquired_assets.json")?;
    let audio_path = latest_path(ctx.db, &ctx.job.id, "audio", "narration_48k.wav")?;
    let (res_flag, width, height) = hyperframe::resolution_dims(&ctx.job.resolution);
    let fps: u32 = setting(ctx.settings, "hyperframes.fps", "30").parse().unwrap_or(30);
    let media_scenes = media.get("scenes").and_then(|s| s.as_array()).cloned().unwrap_or_default();
    let images: Vec<PathBuf> = acquired
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|a| a.get("mime").and_then(|m| m.as_str()).map(|m| m.starts_with("image/")).unwrap_or(false))
                .filter_map(|a| a.get("path").and_then(|p| p.as_str()).map(PathBuf::from))
                .filter(|p| p.is_file())
                .collect()
        })
        .unwrap_or_default();
    let mut comp_scenes = Vec::new();
    let mut image_sources: Vec<Option<PathBuf>> = Vec::new();
    for (i, sc) in scenes.iter().enumerate() {
        let dur = media_scenes
            .get(i)
            .and_then(|m| m.get("duration_secs"))
            .and_then(|d| d.as_f64())
            .unwrap_or(sc.duration_seconds)
            .max(0.5);
        let on_screen = if sc.on_screen_text.trim().is_empty() { format!("Scene {}", i + 1) } else { sc.on_screen_text.clone() };
        let concept: String = sc.visual_concept.chars().take(150).collect();
        comp_scenes.push(hyperframe::CompositionScene {
            id: sc.id.clone(),
            narration: sc.narration.clone(),
            visual_concept: concept,
            on_screen_text: on_screen,
            duration_secs: dur,
            image: None,
        });
        image_sources.push(if images.is_empty() { None } else { Some(images[i % images.len()].clone()) });
    }
    let title = script_val.get("title").and_then(|t| t.as_str()).unwrap_or(&ctx.job.topic).to_string();
    let spec = hyperframe::CompositionSpec {
        title: title.clone(),
        scenes: comp_scenes,
        narration_path: Some(audio_path.to_string_lossy().to_string()),
        width,
        height,
        fps,
        accent_index: (sha256_str(&ctx.job.id).as_bytes()[0] as u32) % 4,
    };
    ctx.progress(15, "Generating versioned Hyperframes project".into());
    let project_root = if mode(ctx.job) == "simulated" {
        ctx.paths.projects_dir.join("test-runs")
    } else {
        ctx.paths.projects_dir.clone()
    };
    let project_dir = hyperframe::next_project_dir(&project_root, &ctx.job.id)?;
    let info = hyperframe::generate_project(&project_dir, &spec, &ctx.paths.gsap_js, &image_sources)?;
    let (project_hash, file_count) = hyperframe::hash_project_tree(&project_dir)?;
    let manifest = json!({
        "project_dir": project_dir.to_string_lossy(),
        "project_hash": project_hash,
        "file_count": file_count,
        "title": title,
        "width": width,
        "height": height,
        "fps": fps,
        "resolution": res_flag,
        "duration_secs": media.get("duration_secs"),
        "scene_count": scenes.len(),
        "images_used": image_sources.iter().filter(|i| i.is_some()).count(),
        "generated_at": now_rfc3339(),
        "info": info,
    });
    let path = write_json(&ctx.temp_dir, "hyperframe_project.json", &manifest)?;
    ctx.progress(95, "Hyperframes project ready".into());
    Ok(StageExecution {
        artifacts: vec![artifact("project", "hyperframe_project.json", path, "application/json", json!({"project_dir": project_dir, "project_hash": project_hash, "version_dir": project_dir.file_name().and_then(|s| s.to_str()).unwrap_or("v1")}))],
        ai_session_ref: None,
        logs: format!("Hyperframes project created at {} ({} files, hash {})", project_dir.display(), file_count, &project_hash[..12]),
    })
}

async fn render(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let project = read_latest_json(ctx.db, &ctx.job.id, "project", "hyperframe_project.json")?;
    let project_dir = PathBuf::from(project.get("project_dir").and_then(|p| p.as_str()).ok_or_else(|| StudioError::new("invalid_project", "Project manifest has no project_dir"))?);
    if !project_dir.exists() {
        return Err(StudioError::new("hyperframe_project_missing", "Hyperframes project directory is missing")
            .guidance("Rerun Hyperframe prepare to create a new project version."));
    }
    let previous_hash = project.get("project_hash").and_then(|h| h.as_str()).unwrap_or("").to_string();
    let (current_hash, _) = hyperframe::hash_project_tree(&project_dir)?;
    let external_changes = current_hash != previous_hash;
    let media = read_latest_json(ctx.db, &ctx.job.id, "media", "media_manifest.json")?;
    let res_flag = media.get("resolution").and_then(|r| r.as_str()).unwrap_or("landscape").to_string();
    let width = media.get("width").and_then(|w| w.as_u64()).unwrap_or(1920) as u32;
    let height = media.get("height").and_then(|h| h.as_u64()).unwrap_or(1080) as u32;
    let fps: u32 = setting(ctx.settings, "hyperframes.fps", "30").parse().unwrap_or(30);
    let output = ctx.temp_dir.join("render.mp4");
    let mut logs = String::new();
    if mode(ctx.job) == "simulated" {
        ctx.progress(20, "Generating simulated render with FFmpeg".into());
        ffmpeg::generate_test_video(&output, width, height).await?;
        ctx.progress(95, "Simulated render ready".into());
        logs = "Simulated render generated with FFmpeg (not Hyperframes)".into();
    } else {
        let bin = setting(ctx.settings, "hyperframes.bin", "hyperframes");
        let quality = setting(ctx.settings, "hyperframes.quality", "looks");
        let timeout: u64 = setting(ctx.settings, "render.timeout_seconds", "900").parse().unwrap_or(900);
        ctx.progress(5, "Starting Hyperframes render".into());
        let result = hyperframe::render_project(bin, &project_dir, &output, &res_flag, fps, quality, timeout, ctx.progress).await?;
        logs = result.logs;
        ctx.progress(98, "Render complete".into());
    }
    let duration = ffmpeg::probe_duration(&output).await.unwrap_or(0.0);
    let metadata = json!({
        "simulated": mode(ctx.job) == "simulated",
        "project_dir": project_dir,
        "project_hash": current_hash,
        "prepare_project_hash": previous_hash,
        "external_project_changes": external_changes,
        "duration_secs": duration,
        "width": width,
        "height": height,
        "fps": fps,
        "resolution": res_flag,
        "quality": setting(ctx.settings, "hyperframes.quality", "looks"),
        "rendered_at": now_rfc3339(),
    });
    let logs_out = if external_changes {
        format!("{logs}\nExternal changes detected in Hyperframes project (hash {} -> {}). Render used the edited project without overwriting it.", &previous_hash[..previous_hash.len().min(12)], &current_hash[..current_hash.len().min(12)])
    } else {
        logs
    };
    Ok(StageExecution {
        artifacts: vec![artifact("video", "render.mp4", output, "video/mp4", metadata)],
        ai_session_ref: None,
        logs: logs_out,
    })
}

async fn metadata(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let script_val = read_latest_json(ctx.db, &ctx.job.id, "script", "script.json")?;
    let research_val = read_latest_json(ctx.db, &ctx.job.id, "research", "research.json").ok();
    let feedback = ctx.feedback.clone().unwrap_or_default();
    let visibility = setting(ctx.settings, "youtube.visibility", "unlisted");
    let category_id = setting(ctx.settings, "youtube.category_id", "28");
    let scenes = parse_script_scenes(&script_val)?;
    let (mut value, session_id, logs) = if mode(ctx.job) == "simulated" {
        let mut chapters = Vec::new();
        let mut cursor = 0.0;
        for (i, sc) in scenes.iter().enumerate() {
            chapters.push(json!({"time": format_time(cursor), "title": if sc.on_screen_text.trim().is_empty() { format!("Scene {}", i + 1) } else { sc.on_screen_text.clone() }}));
            cursor += sc.duration_seconds;
        }
        let title = script_val.get("title").and_then(|t| t.as_str()).unwrap_or(&ctx.job.topic).chars().take(95).collect::<String>();
        let value = json!({
            "title": title,
            "description": format!("{}\n\nSimulated metadata generated locally. No video was uploaded.", script_val.get("description").and_then(|d| d.as_str()).unwrap_or("")),
            "tags": ["simulated", "youtube studio"],
            "chapters": chapters,
            "category_id": category_id,
            "visibility": visibility,
            "simulated": true,
        });
        (value, None, "Simulated metadata generated".to_string())
    } else {
        let research_text = research_val.as_ref().map(|r| serde_json::to_string(r).unwrap_or_default()).unwrap_or_default();
        let script_text = serde_json::to_string(&script_val)?;
        let prompt = format!(
            r#"You are the publishing metadata editor for a YouTube video. Return STRICT JSON only.

TOPIC: {topic}
RESOLUTION: {resolution}
REVIEWER FEEDBACK (address if present): {feedback}
RESEARCH BRIEF: {research}
SCRIPT JSON: {script}

RULES:
- Title: accurate, compelling, under 90 characters, no clickbait or fabricated claims.
- Description: 2-4 short paragraphs, then a "Chapters:" section with timestamps (0:00, ...) matching the scene order and durations.
- Tags: 6-12 relevant tags.
- Do not claim anything the script does not support.
- Return JSON: {{"title":"...","description":"...","tags":["..."],"chapters":[{{"time":"0:00","title":"..."}}]}}"#,
            topic = ctx.job.topic,
            resolution = ctx.job.resolution,
            feedback = if feedback.trim().is_empty() { "none" } else { &feedback },
            research = research_text,
            script = script_text,
        );
        ctx.progress(25, "Asking OpenCode for publishing metadata".into());
        let reply = opencode_json(
            ctx,
            &prompt,
            &format!("Metadata: {}", ctx.job.topic),
            "opencode.timeout_seconds",
            240,
            (25, 85),
        )
        .await?;
        let sid = reply.session_id.clone();
        let meta_log = ai_log_suffix(&reply.model, reply.elapsed_ms, reply.tool_calls, &reply.meta);
        let v = reply.value;
        let title = v.get("title").and_then(|t| t.as_str()).unwrap_or(&ctx.job.topic).chars().take(95).collect::<String>();
        let description = v.get("description").and_then(|t| t.as_str()).unwrap_or("").to_string();
        let tags: Vec<String> = v.get("tags").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).take(15).collect()).unwrap_or_default();
        let chapters = v.get("chapters").cloned().unwrap_or(json!([]));
        let value = json!({"title": title, "description": description, "tags": tags, "chapters": chapters, "category_id": category_id, "visibility": visibility, "simulated": false});
        (value, Some(sid), format!("Publishing metadata generated via OpenCode ({meta_log})"))
    };
    let title = value.get("title").and_then(|t| t.as_str()).unwrap_or(&ctx.job.topic).to_string();
    let path = write_json(&ctx.temp_dir, "metadata.json", &value)?;
    ctx.progress(90, "Metadata ready".into());
    Ok(StageExecution {
        artifacts: vec![artifact("metadata", "metadata.json", path, "application/json", json!({"title": title, "visibility": visibility}))],
        ai_session_ref: session_id,
        logs,
    })
}

fn format_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

async fn thumbnail(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let metadata = read_latest_json(ctx.db, &ctx.job.id, "metadata", "metadata.json")?;
    let script_val = read_latest_json(ctx.db, &ctx.job.id, "script", "script.json")?;
    let title = metadata.get("title").and_then(|t| t.as_str()).unwrap_or(&ctx.job.topic).to_string();
    let subtitle = script_val.get("description").and_then(|d| d.as_str()).unwrap_or("").chars().take(90).collect::<String>();
    let output = ctx.temp_dir.join("thumbnail.png");
    let script_path = ctx.paths.python_worker.parent().map(|p| p.join("thumbnail.py")).unwrap_or_else(|| PathBuf::from("thumbnail.py"));
    if !script_path.exists() {
        return Err(StudioError::new("thumbnail_script_missing", format!("Thumbnail generator not found at {}", script_path.display())));
    }
    // Use an image asset as the background if one is available.
    let mut bg: Option<String> = None;
    if let Ok(acquired) = read_latest_json(ctx.db, &ctx.job.id, "assets", "acquired_assets.json") {
        if let Some(arr) = acquired.get("assets").and_then(|a| a.as_array()) {
            for a in arr {
                let is_image = a.get("mime").and_then(|m| m.as_str()).map(|m| m.starts_with("image/")).unwrap_or(false);
                if is_image {
                    if let Some(p) = a.get("path").and_then(|p| p.as_str()) {
                        if Path::new(p).is_file() {
                            bg = Some(p.to_string());
                            break;
                        }
                    }
                }
            }
        }
    }
    let mut cmd = tokio::process::Command::new("python3");
    cmd.arg(&script_path)
        .arg("--title").arg(&title)
        .arg("--subtitle").arg(&subtitle)
        .arg("--output").arg(&output)
        .arg("--width").arg("1280")
        .arg("--height").arg("720");
    if let Some(b) = &bg {
        cmd.arg("--background").arg(b);
    }
    let out = cmd.kill_on_drop(true).output().await.map_err(|e| {
        StudioError::new("thumbnail_failed", format!("Could not start python3 thumbnail generator: {e}"))
            .guidance("Make sure python3 with Pillow is available.")
    })?;
    if !out.status.success() {
        return Err(StudioError::new("thumbnail_failed", format!("Thumbnail generator failed: {}", String::from_utf8_lossy(&out.stderr).chars().take(500).collect::<String>())).retryable(true));
    }
    ctx.progress(95, "Thumbnail generated".into());
    Ok(StageExecution {
        artifacts: vec![artifact("image", "thumbnail.png", output, "image/png", json!({"width": 1280, "height": 720, "title": title, "background_asset": bg}))],
        ai_session_ref: None,
        logs: "Thumbnail rendered with Pillow".into(),
    })
}

async fn upload(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    // Hard gate: a current explicit human approval bound to the exact render/metadata/thumbnail is mandatory.
    let approval = latest_valid_final_approval(ctx.db, &ctx.job.id)?.ok_or_else(|| {
        StudioError::new("publishing_approval_invalid", "Final publishing approval is missing, stale, or invalidated")
            .guidance("Approve the final publishing review again after the render, metadata or thumbnail changes.")
    })?;
    let video_path = latest_path(ctx.db, &ctx.job.id, "video", "render.mp4")?;
    let thumb_path = latest_path(ctx.db, &ctx.job.id, "image", "thumbnail.png")?;
    let metadata = read_latest_json(ctx.db, &ctx.job.id, "metadata", "metadata.json")?;
    let title = metadata.get("title").and_then(|t| t.as_str()).unwrap_or(&ctx.job.topic).to_string();
    let description = metadata.get("description").and_then(|d| d.as_str()).unwrap_or("").to_string();
    let tags: Vec<String> = metadata.get("tags").and_then(|t| t.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let category_id = metadata.get("category_id").and_then(|c| c.as_str()).unwrap_or("28").to_string();
    let visibility = metadata.get("visibility").and_then(|v| v.as_str()).unwrap_or("unlisted").to_string();
    let approval_id = approval.id.clone();
    if mode(ctx.job) == "simulated" {
        let receipt = json!({
            "simulated": true,
            "video_id": format!("SIMULATED-{}", &ctx.job.id[..ctx.job.id.len().min(8)]),
            "url": "",
            "visibility": visibility,
            "title": title,
            "uploaded_at": now_rfc3339(),
            "video_path": video_path.to_string_lossy(),
            "thumbnail_uploaded": true,
            "approval_id": approval_id,
            "note": "SIMULATED upload: no request was sent to YouTube."
        });
        let path = write_json(&ctx.temp_dir, "upload_receipt.json", &receipt)?;
        ctx.progress(95, "Simulated upload receipt created".into());
        return Ok(StageExecution {
            artifacts: vec![artifact("publish", "upload_receipt.json", path, "application/json", json!({"simulated": true, "video_id": receipt["video_id"], "visibility": visibility}))],
            ai_session_ref: None,
            logs: "Simulated upload receipt created (no YouTube request)".into(),
        });
    }
    let client_secret = ctx.settings.get("youtube.client_secret_path").map(|s| s.as_str()).unwrap_or("");
    let timeout: u64 = setting(ctx.settings, "youtube.timeout_seconds", "1800").parse().unwrap_or(1800);
    ctx.progress(5, "Starting YouTube resumable upload".into());
    let receipt = youtube::upload_video(
        ctx.paths,
        client_secret,
        &video_path,
        Some(&thumb_path),
        &title,
        &description,
        &tags,
        &category_id,
        &visibility,
        timeout,
        ctx.progress,
    )
    .await?;
    let mut receipt = receipt;
    receipt["approval_id"] = json!(approval_id);
    let path = write_json(&ctx.temp_dir, "upload_receipt.json", &receipt)?;
    let video_id = receipt.get("video_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    Ok(StageExecution {
        artifacts: vec![artifact("publish", "upload_receipt.json", path, "application/json", json!({"simulated": false, "video_id": video_id, "visibility": visibility, "url": receipt.get("url")}))],
        ai_session_ref: None,
        logs: format!("Uploaded to YouTube as video {video_id} ({visibility}) with thumbnail_uploaded={}", receipt.get("thumbnail_uploaded").and_then(|v| v.as_bool()).unwrap_or(false)),
    })
}

async fn publication_confirmation(ctx: &ExecContext<'_>) -> StudioResult<StageExecution> {
    let receipt = read_latest_json(ctx.db, &ctx.job.id, "publish", "upload_receipt.json")?;
    let video_id = receipt.get("video_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let simulated = receipt.get("simulated").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut confirmation = if simulated {
        json!({
            "confirmed": true,
            "simulated": true,
            "video_id": video_id,
            "url": receipt.get("url"),
            "visibility": receipt.get("visibility"),
            "confirmed_at": now_rfc3339(),
            "note": "Simulated publication confirmation. No YouTube video exists.",
        })
    } else {
        let client_secret = ctx.settings.get("youtube.client_secret_path").map(|s| s.as_str()).unwrap_or("");
        ctx.progress(40, "Verifying uploaded video with YouTube Data API".into());
        let verification = youtube::verify_video(ctx.paths, client_secret, &video_id).await?;
        let found = verification.get("found").and_then(|v| v.as_bool()).unwrap_or(false);
        if !found {
            return Err(StudioError::new("publication_not_confirmed", format!("YouTube did not return video {video_id} during verification"))
                .retryable(true)
                .guidance("The video may still be processing. Retry this stage in a minute."));
        }
        json!({
            "confirmed": true,
            "simulated": false,
            "video_id": video_id,
            "url": format!("https://www.youtube.com/watch?v={video_id}"),
            "visibility": receipt.get("visibility"),
            "confirmed_at": now_rfc3339(),
            "verification": verification,
        })
    };
    if let Some(obj) = confirmation.as_object_mut() {
        obj.insert("title".into(), receipt.get("title").cloned().unwrap_or(Value::Null));
        obj.insert("approval_id".into(), receipt.get("approval_id").cloned().unwrap_or(Value::Null));
    }
    let path = write_json(&ctx.temp_dir, "publication.json", &confirmation)?;
    Ok(StageExecution {
        artifacts: vec![artifact("publish", "publication.json", path, "application/json", json!({"simulated": simulated, "video_id": video_id, "confirmed": true}))],
        ai_session_ref: None,
        logs: if simulated { "Simulated publication confirmed".into() } else { format!("Publication confirmed for YouTube video {video_id}") },
    })
}

pub async fn execute_automatic(ctx: ExecContext<'_>) -> StudioResult<StageExecution> {
    match StageId::parse(&ctx.stage.stage_id).ok_or_else(|| StudioError::internal("Unknown stage"))? {
        StageId::JobCreation => job_creation(&ctx).await,
        StageId::Research => research(&ctx).await,
        StageId::Script => script(&ctx).await,
        StageId::VoicePersonaSelection => voice_persona_selection(&ctx).await,
        StageId::VoiceSample => voice_sample(&ctx).await,
        StageId::Narration => narration(&ctx).await,
        StageId::AssetDiscovery => asset_discovery(&ctx).await,
        StageId::AssetAcquisition => asset_acquisition(&ctx).await,
        StageId::MediaPreparation => media_preparation(&ctx).await,
        StageId::HyperframePrepare => hyperframe_prepare(&ctx).await,
        StageId::Render => render(&ctx).await,
        StageId::Metadata => metadata(&ctx).await,
        StageId::Thumbnail => thumbnail(&ctx).await,
        StageId::Upload => upload(&ctx).await,
        StageId::PublicationConfirmation => publication_confirmation(&ctx).await,
        other => Err(StudioError::internal(format!("Stage {} is not an automatic stage", other.id()))),
    }
}

/// Look up a persona for sample generation; kept here to centralize persona access.
pub fn persona_for_job(db: &Database, job: &Job) -> StudioResult<Option<VoicePersona>> {
    if let Some(id) = &job.voice_persona_id {
        if let Some(p) = db.get_persona(id)? {
            return Ok(Some(p));
        }
    }
    Ok(db.list_personas()?.into_iter().find(|p| p.is_default))
}

/// Placeholder to keep unused imports intentional if features evolve.
#[allow(dead_code)]
fn _touch(_: DownloadRecord, _: &dyn Fn(u8, String)) {}
