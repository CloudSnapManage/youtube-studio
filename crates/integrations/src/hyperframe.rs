use crate::ffmpeg;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use studio_core::util::{now_rfc3339, sha256_bytes};
use studio_core::{StudioError, StudioResult};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositionScene {
    pub id: String,
    pub narration: String,
    #[serde(default)]
    pub visual_concept: String,
    #[serde(default)]
    pub on_screen_text: String,
    pub duration_secs: f64,
    #[serde(default)]
    pub image: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompositionSpec {
    pub title: String,
    pub scenes: Vec<CompositionScene>,
    pub narration_path: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub accent_index: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderResult {
    pub output: String,
    pub duration_secs: f64,
    pub result: Value,
    pub logs: String,
    pub project_hash: String,
}

pub fn resolution_dims(resolution: &str) -> (&'static str, u32, u32) {
    match resolution {
        "portrait" | "9:16" | "vertical" => ("portrait", 1080, 1920),
        "square" | "1:1" => ("square", 1080, 1080),
        _ => ("landscape", 1920, 1080),
    }
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn js_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ").replace('\r', " ")
}

const PALETTES: [(&str, &str, &str, &str); 4] = [
    ("#0c1110", "#c8f560", "#f4efe2", "#18211d"),
    ("#101013", "#ff7a59", "#f8f2e7", "#1d1a1c"),
    ("#0a1018", "#7dd3fc", "#f1f5f9", "#131e2b"),
    ("#120f0a", "#f5b942", "#fbf4e4", "#241c12"),
];

/// Create a brand-new versioned project directory. Existing directories are never overwritten.
pub fn next_project_dir(projects_root: &Path, job_id: &str) -> StudioResult<PathBuf> {
    let base = projects_root.join(job_id);
    std::fs::create_dir_all(&base)?;
    let mut max = 0u32;
    if let Ok(entries) = std::fs::read_dir(&base) {
        for e in entries.flatten() {
            if let Some(name) = e.file_name().to_str() {
                if let Some(rest) = name.strip_prefix("v") {
                    if let Ok(n) = rest.parse::<u32>() {
                        max = max.max(n);
                    }
                }
            }
        }
    }
    Ok(base.join(format!("v{}", max + 1)))
}

pub fn generate_project(
    project_dir: &Path,
    spec: &CompositionSpec,
    gsap_source: &Path,
    image_sources: &[Option<PathBuf>],
) -> StudioResult<Value> {
    if project_dir.join("index.html").exists() {
        return Err(StudioError::new("project_exists", "Refusing to overwrite an existing Hyperframe project")
            .guidance("Create a new project version instead; manual edits are never overwritten."));
    }
    std::fs::create_dir_all(project_dir.join("assets"))?;
    std::fs::create_dir_all(project_dir.join("lib"))?;
    if gsap_source.exists() {
        std::fs::copy(gsap_source, project_dir.join("lib/gsap.min.js"))?;
    } else {
        return Err(StudioError::new(
            "hyperframe_asset_missing",
            format!("Local GSAP runtime not found at {}", gsap_source.display()),
        )
        .guidance("Reinstall the studio package with its assets directory."));
    }
    if let Some(narr) = &spec.narration_path {
        let src = Path::new(narr);
        if src.exists() {
            std::fs::copy(src, project_dir.join("assets/narration.wav"))?;
        }
    }
    let total: f64 = spec.scenes.iter().map(|s| s.duration_secs.max(0.5)).sum::<f64>().max(1.0);
    let mut scene_html = String::new();
    let mut timeline_js = String::new();
    let mut start = 0.0f64;
    for (idx, scene) in spec.scenes.iter().enumerate() {
        let dur = scene.duration_secs.max(0.5);
        let (bg, accent, ink, panel) = PALETTES[(idx as u32 + spec.accent_index) as usize % PALETTES.len()];
        let n = idx + 1;
        let mut img_html = String::new();
        if let Some(Some(img)) = image_sources.get(idx) {
            if img.exists() {
                let ext = img.extension().and_then(|e| e.to_str()).unwrap_or("png");
                let filename = format!("assets/scene-{n:02}.{ext}");
                std::fs::copy(img, project_dir.join(&filename))?;
                img_html = format!("<img class=\"scene-image\" src=\"./{filename}\" alt=\"\" />");
            }
        }
        let text = if scene.on_screen_text.trim().is_empty() {
            scene.id.clone()
        } else {
            scene.on_screen_text.clone()
        };
        let concept = if scene.visual_concept.trim().is_empty() {
            String::new()
        } else {
            format!("<p class=\"concept\">{}</p>", html_escape(&scene.visual_concept))
        };
        let font_scale = if text.chars().count() > 70 { "0.72" } else if text.chars().count() > 40 { "0.86" } else { "1" };
        scene_html.push_str(&format!(
            r#"<section class="clip scene" id="scene-{n}" data-start="{start:.3}" data-duration="{dur:.3}" data-track-index="1" style="--bg:{bg};--accent:{accent};--ink:{ink};--panel:{panel};">
  <div class="scene-inner" style="--font-scale:{font_scale};">
    {img_html}
    <div class="scene-shade"></div>
    <div class="scene-content">
      <div class="kicker"><span class="kicker-dot"></span>SCENE {n:02} <span class="kicker-sep">/</span> {total_count:02}</div>
      <h1 class="headline">{headline}</h1>
      {concept}
      <div class="scene-footer"><span>{title}</span><span class="progress-label">{n:02} / {total_count:02}</span></div>
    </div>
    <div class="decor decor-a"></div>
    <div class="decor decor-b"></div>
  </div>
</section>
"#,
            start = start,
            dur = dur,
            total_count = spec.scenes.len(),
            headline = html_escape(&text),
            concept = concept,
            title = html_escape(&spec.title),
        ));
        timeline_js.push_str(&format!(
            r##"tl.fromTo("#scene-{n} .scene-inner", {{opacity:0, y:48, scale:1.02}}, {{opacity:1, y:0, scale:1, duration:0.55, ease:"power3.out"}}, {start:.3});
tl.fromTo("#scene-{n} .headline", {{opacity:0, y:28}}, {{opacity:1, y:0, duration:0.6, ease:"power3.out"}}, {start_h:.3});
tl.fromTo("#scene-{n} .decor-a", {{scale:0.6, opacity:0}}, {{scale:1, opacity:1, duration:0.9, ease:"power2.out"}}, {start:.3});
"##,
            n = n,
            start = start,
            start_h = start + 0.12
        ));
        if dur > 1.2 {
            timeline_js.push_str(&format!(
                "tl.to(\"#scene-{n} .scene-content\", {{opacity:0.0, y:-22, duration:0.35, ease:\"power2.in\"}}, {out:.3});\n",
                n = n,
                out = start + dur - 0.35
            ));
        }
        start += dur;
    }
    let audio_html = if spec.narration_path.is_some() {
        format!(
            "<audio id=\"narration\" src=\"./assets/narration.wav\" data-start=\"0\" data-duration=\"{total:.3}\" data-track-index=\"0\" data-volume=\"1\"></audio>"
        )
    } else {
        String::new()
    };
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="UTF-8" />
<meta name="viewport" content="width={w}, height={h}" />
<title>{title}</title>
<script src="./lib/gsap.min.js"></script>
<style>
  :root {{ --display: "DejaVu Serif", "Liberation Serif", Georgia, serif; --sans: "DejaVu Sans", "Liberation Sans", system-ui, sans-serif; }}
  * {{ margin: 0; padding: 0; box-sizing: border-box; }}
  html, body {{ width: {w}px; height: {h}px; overflow: hidden; background: #0b0f0e; font-family: var(--sans); }}
  #root {{ position: relative; width: {w}px; height: {h}px; overflow: hidden; isolation: isolate; }}
  .scene {{ position: absolute; inset: 0; width: {w}px; height: {h}px; overflow: hidden; background: var(--bg); color: var(--ink); }}
  .scene-inner {{ position: absolute; inset: 0; width: 100%; height: 100%; overflow: hidden; background: radial-gradient(1200px 800px at 82% 12%, color-mix(in srgb, var(--accent) 24%, transparent), transparent 60%), linear-gradient(135deg, var(--bg) 0%, var(--panel) 100%); }}
  .scene-image {{ position: absolute; inset: 0; width: 100%; height: 100%; object-fit: cover; opacity: 0.46; filter: saturate(0.85) contrast(1.05); }}
  .scene-shade {{ position: absolute; inset: 0; background: linear-gradient(90deg, color-mix(in srgb, var(--bg) 92%, transparent) 0%, color-mix(in srgb, var(--bg) 64%, transparent) 48%, transparent 100%); }}
  .scene-content {{ position: absolute; left: {pad}px; right: {pad}px; top: 50%; transform: translateY(-50%); max-width: {content_w}px; z-index: 3; }}
  .kicker {{ display: flex; align-items: center; gap: 16px; font-size: {kicker}px; letter-spacing: 0.2em; text-transform: uppercase; font-weight: 700; color: var(--accent); margin-bottom: {gap}px; }}
  .kicker-dot {{ width: 14px; height: 14px; border-radius: 50%; background: var(--accent); display: inline-block; }}
  .kicker-sep {{ opacity: 0.45; }}
  .headline {{ font-family: var(--display); font-weight: 700; font-size: calc({h1}px * var(--font-scale)); line-height: 1.04; letter-spacing: -0.025em; color: var(--ink); text-wrap: balance; text-shadow: 0 8px 40px rgba(0,0,0,0.35); }}
  .concept {{ margin-top: {gap}px; font-size: {concept}px; line-height: 1.45; color: color-mix(in srgb, var(--ink) 76%, transparent); max-width: {concept_w}px; font-weight: 400; }}
  .scene-footer {{ position: absolute; left: {pad}px; right: {pad}px; bottom: {pad}px; display: flex; justify-content: space-between; align-items: center; font-size: {footer}px; letter-spacing: 0.12em; text-transform: uppercase; color: color-mix(in srgb, var(--ink) 58%, transparent); z-index: 4; font-weight: 600; }}
  .progress-label {{ color: var(--accent); }}
  .decor {{ position: absolute; border-radius: 50%; pointer-events: none; z-index: 1; }}
  .decor-a {{ width: {decor}px; height: {decor}px; right: -{decor_off}px; top: -{decor_off}px; border: 2px solid color-mix(in srgb, var(--accent) 55%, transparent); box-shadow: 0 0 0 {ring}px color-mix(in srgb, var(--accent) 10%, transparent), inset 0 0 120px color-mix(in srgb, var(--accent) 12%, transparent); }}
  .decor-b {{ width: {decor2}px; height: {decor2}px; right: {pad}px; bottom: -{decor2_off}px; background: color-mix(in srgb, var(--accent) 14%, transparent); filter: blur(2px); }}
</style>
</head>
<body>
<div id="root" data-composition-id="main" data-start="0" data-duration="{total:.3}" data-width="{w}" data-height="{h}">
{scene_html}
{audio_html}
</div>
<script>
  window.__timelines = window.__timelines || {{}};
  const tl = gsap.timeline({{ paused: true }});
  {timeline_js}
  tl.to({{}}, {{ duration: {total:.3} }}, 0);
  window.__timelines["main"] = tl;
  tl.seek(0);
</script>
</body>
</html>
"#,
        w = spec.width,
        h = spec.height,
        title = html_escape(&spec.title),
        scene_html = scene_html,
        audio_html = audio_html,
        timeline_js = timeline_js,
        total = total,
        pad = (spec.width as f64 * 0.07).round() as u32,
        content_w = (spec.width as f64 * 0.80).round() as u32,
        concept_w = (spec.width as f64 * 0.62).round() as u32,
        kicker = (spec.width as f64 * 0.017).round().max(18.0) as u32,
        gap = (spec.height as f64 * 0.032).round().max(20.0) as u32,
        h1 = (spec.width as f64 * 0.072).round().max(52.0) as u32,
        concept = (spec.width as f64 * 0.021).round().max(22.0) as u32,
        footer = (spec.width as f64 * 0.013).round().max(16.0) as u32,
        decor = (spec.width as f64 * 0.46).round() as u32,
        decor_off = (spec.width as f64 * 0.17).round() as u32,
        ring = (spec.width as f64 * 0.035).round() as u32,
        decor2 = (spec.width as f64 * 0.30).round() as u32,
        decor2_off = (spec.width as f64 * 0.12).round() as u32,
    );
    std::fs::write(project_dir.join("index.html"), html)?;
    let hyperframes_json = json!({
        "$schema": "https://hyperframes.heygen.com/schema/hyperframes.json",
        "paths": {"blocks": "compositions", "components": "compositions/components", "assets": "assets"},
        "media": {"autoProxy": true}
    });
    std::fs::write(project_dir.join("hyperframes.json"), serde_json::to_string_pretty(&hyperframes_json)?)?;
    let package_json = json!({"name": format!("studio-{}", spec.title.chars().filter(|c| c.is_ascii_alphanumeric()).take(24).collect::<String>().to_lowercase()), "private": true, "version": "1.0.0"});
    std::fs::write(project_dir.join("package.json"), serde_json::to_string_pretty(&package_json)?)?;
    let meta = json!({
        "title": spec.title,
        "generated_by": "youtube-studio",
        "generated_at": now_rfc3339(),
        "scenes": spec.scenes.len(),
        "width": spec.width,
        "height": spec.height,
        "fps": spec.fps,
        "duration_secs": total,
    });
    std::fs::write(project_dir.join("meta.json"), serde_json::to_string_pretty(&meta)?)?;
    std::fs::write(project_dir.join("studio-project.json"), serde_json::to_string_pretty(&meta)?)?;
    Ok(json!({
        "project_dir": project_dir.to_string_lossy(),
        "width": spec.width,
        "height": spec.height,
        "fps": spec.fps,
        "duration_secs": total,
        "scenes": spec.scenes.len(),
        "generated_by": "youtube-studio"
    }))
}

pub fn hash_project_tree(dir: &Path) -> StudioResult<(String, usize)> {
    fn walk(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> StudioResult<()> {
        if !dir.exists() {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() == "node_modules" || entry.file_name() == "renders" || entry.file_name() == ".git" {
                    continue;
                }
                walk(root, &path, files)?;
            } else if path.is_file() {
                files.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(dir, dir, &mut files)?;
    files.sort();
    let mut hasher = Sha256::new();
    for rel in &files {
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update([0u8]);
        let data = std::fs::read(dir.join(rel))?;
        hasher.update(sha256_bytes(&data).as_bytes());
    }
    Ok((hex::encode(hasher.finalize()), files.len()))
}

pub async fn render_project(
    hyperframes_bin: &str,
    project_dir: &Path,
    output: &Path,
    resolution_flag: &str,
    fps: u32,
    quality: &str,
    timeout_secs: u64,
    progress: &(dyn Fn(u8, String) + Send + Sync),
) -> StudioResult<RenderResult> {
    if !project_dir.join("index.html").exists() {
        return Err(StudioError::new(
            "hyperframe_project_missing",
            format!("No Hyperframe project at {}", project_dir.display()),
        )
        .guidance("Rerun Hyperframe prepare before rendering."));
    }
    let (project_hash, _) = hash_project_tree(project_dir)?;
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut cmd = Command::new(hyperframes_bin);
    cmd.current_dir(project_dir)
        .arg("render")
        .arg("--output")
        .arg(output)
        .arg("--resolution")
        .arg(resolution_flag)
        .arg("--fps")
        .arg(fps.to_string())
        .arg("--quality")
        .arg(quality)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| {
        StudioError::new("hyperframe_missing", format!("Could not start Hyperframes CLI ({hyperframes_bin}): {e}"))
            .guidance("Install Hyperframes and verify the hyperframes.bin setting in Diagnostics.")
    })?;
    let stdout = child.stdout.take().ok_or_else(|| StudioError::internal("hyperframes stdout unavailable"))?;
    let stderr = child.stderr.take().ok_or_else(|| StudioError::internal("hyperframes stderr unavailable"))?;
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        let mut text = String::new();
        while let Ok(Some(line)) = reader.next_line().await {
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    let work = async {
        let mut lines = BufReader::new(stdout).lines();
        let mut logs = String::new();
        let mut result_json = Value::Null;
        while let Some(line) = lines.next_line().await? {
            let trimmed = line.trim();
            logs.push_str(&line);
            logs.push('\n');
            if logs.len() > 60_000 {
                logs = logs.chars().rev().take(50_000).collect::<String>().chars().rev().collect();
            }
            if let Some(rest) = trimmed.strip_prefix("@hf-progress") {
                if let Ok(v) = serde_json::from_str::<Value>(rest.trim()) {
                    let pct = v.get("pct").and_then(|p| p.as_f64()).unwrap_or(0.0).clamp(0.0, 100.0) as u8;
                    let msg = v
                        .get("code")
                        .and_then(|c| c.as_str())
                        .map(|c| format!("Hyperframes: {c}"))
                        .unwrap_or_else(|| "Rendering".into());
                    progress(pct, msg);
                }
            } else if let Some(rest) = trimmed.strip_prefix("@hf-result") {
                result_json = serde_json::from_str::<Value>(rest.trim()).unwrap_or(Value::Null);
            }
        }
        let status = child.wait().await?;
        let stderr_text = stderr_task.await.unwrap_or_default();
        Ok::<_, StudioError>((status, logs, stderr_text, result_json))
    };
    let (status, logs, stderr_text, result_json) = tokio::time::timeout(Duration::from_secs(timeout_secs), work)
        .await
        .map_err(|_| {
            StudioError::new("render_timeout", format!("Hyperframes render exceeded {timeout_secs}s"))
                .retryable(true)
                .guidance("Simplify the composition, lower quality, or raise render.timeout_seconds.")
        })??;
    if !status.success() {
        let tail: String = format!("{}\n{}", logs, stderr_text).chars().rev().take(2000).collect::<String>().chars().rev().collect();
        return Err(StudioError::new("render_failed", format!("Hyperframes render failed ({status}): {}", tail.trim()))
            .retryable(true)
            .guidance("Open the project and run `hyperframes check`; fix composition errors, then retry render."));
    }
    if !output.exists() || std::fs::metadata(output)?.len() < 1024 {
        return Err(StudioError::new("render_missing_output", "Hyperframes reported success but no video file was produced")
            .retryable(true));
    }
    let duration_secs = ffmpeg::probe_duration(output).await.unwrap_or(0.0);
    Ok(RenderResult {
        output: output.to_string_lossy().to_string(),
        duration_secs,
        result: result_json,
        logs,
        project_hash,
    })
}
