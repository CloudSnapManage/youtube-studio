use crate::stages::{ApprovalProfile, JobState, StageState};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StageConfig {
    #[serde(default)]
    pub skipped_stages: Vec<String>,
    #[serde(default)]
    pub manual_edit_enabled: Option<bool>,
    #[serde(default)]
    pub extra: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub topic: String,
    pub description: String,
    pub categories: Vec<String>,
    pub source_urls: Vec<String>,
    pub asset_urls: Vec<String>,
    pub approval_profile: String,
    pub sensitive: bool,
    pub engine_mode: String,
    pub resolution: String,
    pub voice_persona_id: Option<String>,
    pub voice_persona_name: String,
    pub voice_instruct: String,
    pub voice_language: String,
    pub status: String,
    pub current_stage: Option<String>,
    pub stage_config: Value,
    pub settings_snapshot: Value,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub archived: bool,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub progress: f64,
    pub youtube_video_id: Option<String>,
    pub title: Option<String>,
}

impl Job {
    pub fn state(&self) -> JobState {
        JobState::parse(&self.status).unwrap_or(JobState::Draft)
    }
    pub fn profile(&self) -> ApprovalProfile {
        ApprovalProfile::parse(&self.approval_profile).unwrap_or(ApprovalProfile::Balanced)
    }
    pub fn skipped_stages(&self) -> Vec<String> {
        self.stage_config
            .get("skipped_stages")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn display_title(&self) -> &str {
        self.title.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.topic)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobStage {
    pub job_id: String,
    pub stage_id: String,
    pub ordinal: i64,
    pub state: String,
    pub attempt: i64,
    pub progress: f64,
    pub input_hash: Option<String>,
    pub output_hash: Option<String>,
    pub config_hash: Option<String>,
    pub current_checkpoint_id: Option<String>,
    pub approval_id: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub guidance: Option<String>,
    pub retryable: bool,
    pub feedback: Option<String>,
    pub force_rerun: bool,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub updated_at: String,
}

impl JobStage {
    pub fn state_enum(&self) -> StageState {
        StageState::parse(&self.state).unwrap_or(StageState::Pending)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub job_id: String,
    pub stage_id: String,
    pub attempt: i64,
    pub status: String,
    pub input_refs: Value,
    pub output_refs: Value,
    pub artifact_version_id: Option<String>,
    pub artifact_hash: Option<String>,
    pub input_hash: Option<String>,
    pub output_hash: Option<String>,
    pub config_snapshot: Value,
    pub ai_session_ref: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub duration_ms: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub retry_count: i64,
    pub retryable: bool,
    pub approval_info: Option<Value>,
    pub logs: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub job_id: String,
    pub kind: String,
    pub name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactVersion {
    pub id: String,
    pub artifact_id: String,
    pub job_id: String,
    pub kind: String,
    pub name: String,
    pub version: i64,
    pub path: String,
    pub content_hash: String,
    pub size: i64,
    pub mime: String,
    pub metadata: Value,
    pub created_by: String,
    pub source_stage_id: Option<String>,
    pub checkpoint_id: Option<String>,
    pub created_at: String,
}

impl ArtifactVersion {
    pub fn filename(&self) -> String {
        std::path::Path::new(&self.path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&self.name)
            .to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    pub job_id: String,
    pub stage_id: String,
    pub decision: String,
    pub artifact_id: Option<String>,
    pub artifact_version_id: Option<String>,
    pub artifact_version: Option<i64>,
    pub artifact_hash: Option<String>,
    pub bound_items: Value,
    pub actor: String,
    pub feedback: Option<String>,
    pub created_at: String,
    pub invalidated_at: Option<String>,
    pub invalidation_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Activity {
    pub id: i64,
    pub job_id: Option<String>,
    pub stage_id: Option<String>,
    pub level: String,
    pub event: String,
    pub message: String,
    pub data: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoicePersona {
    pub id: String,
    pub name: String,
    pub description: String,
    pub language: String,
    pub instruct: String,
    pub tags: Vec<String>,
    pub is_default: bool,
    pub sample_path: Option<String>,
    pub sample_text: Option<String>,
    pub sample_updated_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default = "default_voice_provider")]
    pub provider: String,
    #[serde(default = "default_voice_model")]
    pub model: String,
    #[serde(default)]
    pub model_revision: String,
    #[serde(default)]
    pub speaker_identity: String,
    #[serde(default)]
    pub dialect_accent: String,
    #[serde(default = "default_voice_speed")]
    pub speed: f64,
    #[serde(default)]
    pub seed: Option<i64>,
    #[serde(default)]
    pub reference_audio: Option<String>,
    #[serde(default)]
    pub clone_config: Value,
    #[serde(default = "default_supported_params")]
    pub supported_params: Value,
    #[serde(default)]
    pub approved_at: Option<String>,
    #[serde(default)]
    pub approved_by: Option<String>,
    #[serde(default = "default_reproducibility")]
    pub reproducibility: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceProfile {
    pub persona_id: String,
    pub persona_name: String,
    pub provider: String,
    pub model: String,
    pub model_revision: String,
    pub speaker_identity: String,
    pub language: String,
    pub instruct: String,
    pub dialect_accent: String,
    pub speed: f64,
    pub seed: Option<i64>,
    pub reference_audio: Option<String>,
    pub clone_config: Value,
    pub supported_params: Value,
    pub reproducibility: String,
    pub approved_at: Option<String>,
    pub approved_by: Option<String>,
}

impl VoicePersona {
    pub fn profile(&self) -> VoiceProfile {
        VoiceProfile {
            persona_id: self.id.clone(),
            persona_name: self.name.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            model_revision: self.model_revision.clone(),
            speaker_identity: self.speaker_identity.clone(),
            language: self.language.clone(),
            instruct: self.instruct.clone(),
            dialect_accent: self.dialect_accent.clone(),
            speed: self.speed,
            seed: self.seed,
            reference_audio: self.reference_audio.clone(),
            clone_config: self.clone_config.clone(),
            supported_params: self.supported_params.clone(),
            reproducibility: self.reproducibility.clone(),
            approved_at: self.approved_at.clone(),
            approved_by: self.approved_by.clone(),
        }
    }
}

fn default_voice_provider() -> String { "qwen_tts".into() }
fn default_voice_model() -> String { "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign".into() }
fn default_voice_speed() -> f64 { 1.0 }
fn default_supported_params() -> Value { serde_json::json!(["text", "language", "instruct"]) }
fn default_reproducibility() -> String { "deterministic_greedy".into() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HermesCommandRecord {
    pub id: String,
    pub message_id: Option<String>,
    pub sender: String,
    pub raw_command: String,
    pub command: String,
    pub job_id: Option<String>,
    pub stage_id: Option<String>,
    pub actor: Option<String>,
    pub outcome: String,
    pub reply: String,
    pub artifact_versions: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Asset {
    pub id: String,
    pub filename: String,
    pub path: String,
    pub mime: String,
    pub size: i64,
    pub checksum: String,
    pub source_url: Option<String>,
    pub provenance: Value,
    pub license: String,
    pub license_status: String,
    pub tags: Vec<String>,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: String,
    pub url: String,
    pub asset_id: Option<String>,
    pub status: String,
    pub progress: f64,
    pub bytes_downloaded: i64,
    pub total_bytes: Option<i64>,
    pub file_path: Option<String>,
    pub error: Option<String>,
    pub confirm_large: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default = "default_download_source")]
    pub source: String,
    #[serde(default)]
    pub metadata: Value,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub license_status: Option<String>,
}

fn default_download_source() -> String { "user".into() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub cron_expr: Option<String>,
    pub interval_minutes: Option<i64>,
    pub topic: String,
    pub config: Value,
    pub enabled: bool,
    pub catch_up: bool,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub last_job_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dependency {
    pub name: String,
    pub status: String,
    pub version: Option<String>,
    pub details: Value,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SystemResources {
    pub cpu_load_1m: Option<f64>,
    pub memory_total_mb: Option<u64>,
    pub memory_available_mb: Option<u64>,
    pub disk_free_gb: Option<f64>,
    pub disk_total_gb: Option<f64>,
    pub gpu: Option<GpuInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GpuInfo {
    pub name: String,
    pub vram_total_mb: Option<u64>,
    pub vram_used_mb: Option<u64>,
    pub utilization_pct: Option<u64>,
    pub temperature_c: Option<u64>,
}
