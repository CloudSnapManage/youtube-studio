use crate::error::{StudioError, StudioResult};
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn new_id(prefix: &str) -> String {
    format!("{}_{}", prefix, uuid::Uuid::new_v4().simple())
}

pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub fn sha256_file(path: &Path) -> StudioResult<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

pub fn sha256_str(value: &str) -> String {
    sha256_bytes(value.as_bytes())
}

/// Atomically write bytes to a file inside an allowed directory.
pub fn atomic_write(path: &Path, data: &[u8]) -> StudioResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp-{}",
        path.extension().and_then(|s| s.to_str()).unwrap_or("file"),
        new_id("w")
    ));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn sanitize_filename(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while out.contains("..") {
        out = out.replace("..", "_");
    }
    let trimmed = out.trim_matches('.').to_string();
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// Resolve a relative path and refuse traversal outside `root`.
pub fn safe_join(root: &Path, relative: &str) -> StudioResult<PathBuf> {
    let rel = Path::new(relative);
    if rel.is_absolute() {
        return Err(StudioError::validation("absolute paths are not allowed"));
    }
    for c in rel.components() {
        match c {
            Component::Normal(_) => {}
            _ => return Err(StudioError::validation("path traversal is not allowed")),
        }
    }
    let joined = root.join(rel);
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if let Ok(canon) = joined.canonicalize() {
        if !canon.starts_with(&canon_root) {
            return Err(StudioError::validation("path escapes allowed directory"));
        }
    }
    Ok(joined)
}

pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn json_pretty<T: serde::Serialize>(value: &T) -> StudioResult<String> {
    Ok(serde_json::to_string_pretty(value)?)
}

/// Extract the first balanced JSON object or array from a model reply that may be fenced or chatty.
pub fn extract_json_block(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return Some(v.to_string());
    }
    // Prefer fenced blocks.
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
        let after = &after[body_start..];
        if let Some(end) = after.find("```") {
            let candidate = after[..end].trim();
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(candidate) {
                return Some(v.to_string());
            }
        }
        rest = &after[after.len().min(3)..];
    }
    // Scan for the first { or [ and find its balanced end.
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' || bytes[i] == b'[' {
            let open = bytes[i];
            let close = if open == b'{' { b'}' } else { b']' };
            let mut depth = 0i32;
            let mut in_string = false;
            let mut escape = false;
            for (j, &b) in bytes.iter().enumerate().skip(i) {
                if in_string {
                    if escape {
                        escape = false;
                    } else if b == b'\\' {
                        escape = true;
                    } else if b == b'"' {
                        in_string = false;
                    }
                    continue;
                }
                if b == b'"' {
                    in_string = true;
                } else if b == open {
                    depth += 1;
                } else if b == close {
                    depth -= 1;
                    if depth == 0 {
                        let candidate = &text[i..=j];
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(candidate) {
                            return Some(v.to_string());
                        }
                        break;
                    }
                }
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_fenced_json() {
        let text = "Here you go:\n```json\n{\"a\": 1, \"b\": [2,3]}\n```\nThanks";
        let out = extract_json_block(text).unwrap();
        assert_eq!(out, "{\"a\":1,\"b\":[2,3]}");
    }

    #[test]
    fn extracts_chatty_json() {
        let text = "Sure! {\"summary\":\"x\",\"items\":[{\"a\":\"}\"}]} hope that helps";
        let out = extract_json_block(text).unwrap();
        assert!(out.contains("summary"));
    }

    #[test]
    fn blocks_traversal() {
        assert!(safe_join(Path::new("/tmp/root"), "../etc/passwd").is_err());
        assert!(safe_join(Path::new("/tmp/root"), "a/b.txt").is_ok());
    }

    #[test]
    fn sanitizes_names() {
        let cleaned = sanitize_filename("../../a b?.png");
        assert!(!cleaned.contains("..") && !cleaned.contains('/'));
        assert!(cleaned.ends_with("a_b_.png"));
    }
}
