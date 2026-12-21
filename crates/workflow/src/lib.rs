pub mod approval;
pub mod engine;
pub mod executors;
pub mod scheduler;

pub use engine::{CreateJobRequest, Engine};

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct PendingArtifact {
    pub kind: String,
    pub name: String,
    pub path: PathBuf,
    pub mime: String,
    pub metadata: serde_json::Value,
    pub created_by: String,
}
