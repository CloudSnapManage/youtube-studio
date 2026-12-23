use crate::system::run_capture;
use serde_json::{json, Value};
use std::process::Stdio;
use std::time::Duration;
use studio_core::{StudioError, StudioResult};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub async fn list_targets(hermes_bin: &str) -> StudioResult<Vec<String>> {
    let (ok, out, err) = run_capture(hermes_bin, &["send", "--list", "whatsapp"], 15).await.map_err(|e| StudioError::new("hermes_unavailable", e).retryable(true))?;
    if !ok {
        return Err(StudioError::new("hermes_unavailable", format!("hermes send --list failed: {}", err.trim()))
            .retryable(true)
            .guidance("Check that Hermes is installed and its WhatsApp gateway is configured."));
    }
    let mut targets = Vec::new();
    for line in out.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("whatsapp:") {
            if let Some(first) = trimmed.split_whitespace().next() {
                if first != "whatsapp:" {
                    targets.push(first.to_string());
                }
            }
        }
    }
    targets.sort();
    targets.dedup();
    Ok(targets)
}

/// Transport-only send through `hermes send`. No LLM or agent loop is involved.
pub async fn send_message(hermes_bin: &str, target: &str, message: &str) -> StudioResult<Value> {
    if target.trim().is_empty() {
        return Err(StudioError::new("hermes_target_missing", "No Hermes target is configured")
            .guidance("Choose a WhatsApp target in Settings or via `hermes send --list whatsapp`."));
    }
    let mut child = Command::new(hermes_bin)
        .args(["send", "--to", target, "--json", "--file", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| StudioError::new("hermes_unavailable", format!("Could not start hermes: {e}"))
            .retryable(true)
            .guidance("Verify the hermes.bin setting in Diagnostics."))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(message.as_bytes()).await?;
        drop(stdin);
    }
    let out = tokio::time::timeout(Duration::from_secs(45), child.wait_with_output())
        .await
        .map_err(|_| StudioError::new("hermes_timeout", "hermes send timed out").retryable(true))??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(StudioError::new(
            "hermes_send_failed",
            format!("hermes send failed ({}): {}", out.status, err.chars().take(500).collect::<String>()),
        )
        .retryable(true)
        .guidance("Check the Hermes gateway and WhatsApp bridge; the studio workflow continues even if notification delivery fails."));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(serde_json::from_str(stdout.trim()).unwrap_or_else(|_| json!({"ok": true, "raw": stdout.trim()})))
}


/// Inspect the installed Hermes CLI for the exact transport-only capabilities the studio relies on.
/// Returns a structured report instead of assuming support from `--version` alone.
pub async fn inspect_capabilities(hermes_bin: &str) -> Value {
    let version = match run_capture(hermes_bin, &["--version"], 5).await {
        Ok((true, out, err)) => {
            let text = if !out.trim().is_empty() { out } else { err };
            Some(text.trim().chars().take(200).collect::<String>())
        }
        _ => None,
    };
    let help = run_capture(hermes_bin, &["send", "--help"], 8).await;
    let (help_text, send_flags): (String, Vec<&str>) = match help {
        Ok((ok, out, err)) if ok || !out.is_empty() || !err.is_empty() => {
            let text = format!("{out}\n{err}").to_lowercase();
            let flags = ["--to", "--file", "--json", "--list"]
                .into_iter()
                .filter(|flag| text.contains(flag))
                .collect::<Vec<_>>();
            (text, flags)
        }
        _ => (String::new(), Vec::new()),
    };
    let supports_send = send_flags.contains(&"--to") && send_flags.contains(&"--file") && send_flags.contains(&"--json");
    let supports_list = send_flags.contains(&"--list");
    let home = std::env::var("HOME").unwrap_or_default();
    let plugin_dir = std::path::Path::new(&home).join(".hermes/plugins/studio-whatsapp-bridge");
    let plugin_installed = plugin_dir.join("__init__.py").is_file() && plugin_dir.join("plugin.yaml").is_file();
    let mut notes: Vec<String> = Vec::new();
    if version.is_none() {
        notes.push("Hermes CLI was not found; outbound notifications and inbound commands are unavailable.".into());
    }
    if version.is_some() && !supports_send {
        notes.push("Hermes send transport flags (--to/--file/--json) were not verified from `hermes send --help`; notifications are not assumed to work.".into());
    }
    if !plugin_installed {
        notes.push("Inbound WhatsApp bridge plugin is not installed in ~/.hermes/plugins; inbound commands require user-approved installation and gateway restart.".into());
    }
    json!({
        "bin": hermes_bin,
        "installed": version.is_some(),
        "version": version,
        "send_help_checked": !help_text.is_empty(),
        "send_flags": send_flags,
        "transport_send_supported": supports_send,
        "list_targets_supported": supports_list,
        "inbound_bridge_installed": plugin_installed,
        "inbound_bridge_path": plugin_dir.to_string_lossy(),
        "transport_only": true,
        "notes": notes,
    })
}
