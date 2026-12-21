use serde_json::{json, Value};
use studio_core::models::{Approval, ArtifactVersion};
use studio_core::stages::StageId;
use studio_core::{StudioError, StudioResult};
use studio_db::Database;

/// Collect the exact artifact versions a review/approval stage is bound to.
pub fn collect_bound_items(db: &Database, job_id: &str, stage: StageId) -> StudioResult<Vec<Value>> {
    use StageId::*;
    let mut items: Vec<ArtifactVersion> = Vec::new();
    match stage {
        FinalPublishingApproval | PublishingReview => {
            for (kind, name) in [("video", "render.mp4"), ("metadata", "metadata.json"), ("image", "thumbnail.png")] {
                let v = db.latest_artifact_by_name(job_id, kind, name)?.ok_or_else(|| {
                    StudioError::new(
                        "approval_artifacts_missing",
                        format!("Cannot bind approval: latest {kind}/{name} does not exist"),
                    )
                    .guidance("Finish the render, metadata and thumbnail stages before approval.")
                })?;
                items.push(v);
            }
        }
        _ => {
            let deps = stage.deps();
            let all = db.list_artifact_versions_for_job(job_id)?;
            let mut latest: std::collections::HashMap<String, ArtifactVersion> = std::collections::HashMap::new();
            for v in all {
                latest.entry(v.artifact_id.clone()).or_insert(v);
            }
            for (_, v) in latest {
                if let Some(src) = &v.source_stage_id {
                    if deps.iter().any(|d| d.id() == src) {
                        items.push(v);
                    }
                }
            }
            items.sort_by(|a, b| (a.kind.as_str(), a.name.as_str()).cmp(&(b.kind.as_str(), b.name.as_str())));
        }
    }
    Ok(items
        .into_iter()
        .map(|v| {
            json!({
                "artifact_id": v.artifact_id,
                "kind": v.kind,
                "name": v.name,
                "version_id": v.id,
                "version": v.version,
                "content_hash": v.content_hash,
                "path": v.path,
                "size": v.size,
                "mime": v.mime,
            })
        })
        .collect())
}

pub fn bound_items_are_current(db: &Database, bound_items: &Value) -> bool {
    let Some(arr) = bound_items.as_array() else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    for item in arr {
        let Some(artifact_id) = item.get("artifact_id").and_then(|v| v.as_str()) else {
            return false;
        };
        let Some(version_id) = item.get("version_id").and_then(|v| v.as_str()) else {
            return false;
        };
        let Some(expected_hash) = item.get("content_hash").and_then(|v| v.as_str()) else {
            return false;
        };
        match db.latest_artifact_version(artifact_id) {
            Ok(Some(latest)) => {
                if latest.id != version_id || latest.content_hash != expected_hash {
                    return false;
                }
                if !std::path::Path::new(&latest.path).is_file() {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

pub fn approval_is_current(db: &Database, approval: &Approval) -> bool {
    approval.decision == "approved"
        && approval.invalidated_at.is_none()
        && bound_items_are_current(db, &approval.bound_items)
}

pub fn latest_valid_final_approval(db: &Database, job_id: &str) -> StudioResult<Option<Approval>> {
    let approvals = db.list_approvals(job_id)?;
    let mut found = None;
    for a in approvals.into_iter().rev() {
        if a.stage_id == StageId::FinalPublishingApproval.id() && a.decision == "approved" && a.invalidated_at.is_none() {
            if approval_is_current(db, &a) {
                found = Some(a);
            }
            break;
        }
    }
    Ok(found)
}

/// Invalidate active approvals that are bound to any artifact of the given job whose stage ordinal
/// is at or after `from_ordinal`. Used when a review requests changes or a stage is rerun.
pub fn invalidate_approvals_from(db: &Database, job_id: &str, from_ordinal: i64, reason: &str) -> StudioResult<()> {
    for a in db.list_approvals(job_id)? {
        if a.invalidated_at.is_some() {
            continue;
        }
        let ord = StageId::parse(&a.stage_id).map(|s| s.ordinal()).unwrap_or(i64::MAX);
        if ord >= from_ordinal {
            db.invalidate_approval(&a.id, reason)?;
        }
    }
    Ok(())
}

/// Invalidate active approvals directly bound to an artifact that just changed.
pub fn invalidate_approvals_for_artifact(db: &Database, job_id: &str, artifact_id: &str, reason: &str) -> StudioResult<()> {
    for a in db.list_approvals(job_id)? {
        if a.invalidated_at.is_some() {
            continue;
        }
        let direct = a.artifact_id.as_deref() == Some(artifact_id);
        let bound = a
            .bound_items
            .as_array()
            .map(|arr| arr.iter().any(|it| it.get("artifact_id").and_then(|v| v.as_str()) == Some(artifact_id)))
            .unwrap_or(false);
        if direct || bound {
            db.invalidate_approval(&a.id, reason)?;
        }
    }
    Ok(())
}
