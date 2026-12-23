pub const MIGRATIONS: &[(&str, &str)] = &[(
    "0001_initial",
    r#"
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    topic TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    categories TEXT NOT NULL DEFAULT '[]',
    source_urls TEXT NOT NULL DEFAULT '[]',
    asset_urls TEXT NOT NULL DEFAULT '[]',
    approval_profile TEXT NOT NULL DEFAULT 'balanced',
    sensitive INTEGER NOT NULL DEFAULT 0,
    engine_mode TEXT NOT NULL DEFAULT 'live',
    resolution TEXT NOT NULL DEFAULT 'landscape',
    voice_persona_id TEXT,
    voice_persona_name TEXT NOT NULL DEFAULT '',
    voice_instruct TEXT NOT NULL DEFAULT '',
    voice_language TEXT NOT NULL DEFAULT 'English',
    status TEXT NOT NULL DEFAULT 'draft',
    current_stage TEXT,
    stage_config TEXT NOT NULL DEFAULT '{}',
    settings_snapshot TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    started_at TEXT,
    completed_at TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    error_code TEXT,
    error_message TEXT,
    progress REAL NOT NULL DEFAULT 0,
    youtube_video_id TEXT,
    title TEXT
);
CREATE INDEX IF NOT EXISTS idx_jobs_status ON jobs(status);
CREATE INDEX IF NOT EXISTS idx_jobs_created ON jobs(created_at);

CREATE TABLE IF NOT EXISTS job_stages (
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    stage_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    attempt INTEGER NOT NULL DEFAULT 0,
    progress REAL NOT NULL DEFAULT 0,
    input_hash TEXT,
    output_hash TEXT,
    config_hash TEXT,
    current_checkpoint_id TEXT,
    approval_id TEXT,
    error_code TEXT,
    error_message TEXT,
    guidance TEXT,
    retryable INTEGER NOT NULL DEFAULT 0,
    feedback TEXT,
    force_rerun INTEGER NOT NULL DEFAULT 0,
    started_at TEXT,
    completed_at TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (job_id, stage_id)
);
CREATE INDEX IF NOT EXISTS idx_job_stages_job ON job_stages(job_id, ordinal);

CREATE TABLE IF NOT EXISTS checkpoints (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    stage_id TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    status TEXT NOT NULL,
    input_refs TEXT NOT NULL DEFAULT '[]',
    output_refs TEXT NOT NULL DEFAULT '[]',
    artifact_version_id TEXT,
    artifact_hash TEXT,
    input_hash TEXT,
    output_hash TEXT,
    config_snapshot TEXT NOT NULL DEFAULT '{}',
    ai_session_ref TEXT,
    started_at TEXT,
    finished_at TEXT,
    duration_ms INTEGER,
    error_code TEXT,
    error_message TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    retryable INTEGER NOT NULL DEFAULT 0,
    approval_info TEXT,
    logs TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_checkpoints_job ON checkpoints(job_id, created_at);
CREATE INDEX IF NOT EXISTS idx_checkpoints_stage ON checkpoints(job_id, stage_id);

CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(job_id, kind, name)
);

CREATE TABLE IF NOT EXISTS artifact_versions (
    id TEXT PRIMARY KEY,
    artifact_id TEXT NOT NULL REFERENCES artifacts(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    size INTEGER NOT NULL,
    mime TEXT NOT NULL,
    metadata TEXT NOT NULL DEFAULT '{}',
    created_by TEXT NOT NULL,
    source_stage_id TEXT,
    checkpoint_id TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(artifact_id, version)
);
CREATE INDEX IF NOT EXISTS idx_artifact_versions_artifact ON artifact_versions(artifact_id, version DESC);

CREATE TABLE IF NOT EXISTS approvals (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    stage_id TEXT NOT NULL,
    decision TEXT NOT NULL,
    artifact_id TEXT,
    artifact_version_id TEXT,
    artifact_version INTEGER,
    artifact_hash TEXT,
    bound_items TEXT NOT NULL DEFAULT '[]',
    actor TEXT NOT NULL,
    feedback TEXT,
    created_at TEXT NOT NULL,
    invalidated_at TEXT,
    invalidation_reason TEXT
);
CREATE INDEX IF NOT EXISTS idx_approvals_job ON approvals(job_id, created_at);

CREATE TABLE IF NOT EXISTS activity_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT,
    stage_id TEXT,
    level TEXT NOT NULL,
    event TEXT NOT NULL,
    message TEXT NOT NULL,
    data TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_activity_job ON activity_logs(job_id, id DESC);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS voice_personas (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    language TEXT NOT NULL DEFAULT 'English',
    instruct TEXT NOT NULL,
    tags TEXT NOT NULL DEFAULT '[]',
    is_default INTEGER NOT NULL DEFAULT 0,
    sample_path TEXT,
    sample_text TEXT,
    sample_updated_at TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS assets (
    id TEXT PRIMARY KEY,
    filename TEXT NOT NULL,
    path TEXT NOT NULL,
    mime TEXT NOT NULL,
    size INTEGER NOT NULL,
    checksum TEXT NOT NULL UNIQUE,
    source_url TEXT,
    provenance TEXT NOT NULL DEFAULT '{}',
    license TEXT NOT NULL DEFAULT 'unknown',
    license_status TEXT NOT NULL DEFAULT 'unverified',
    tags TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'ready',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS downloads (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    asset_id TEXT,
    status TEXT NOT NULL,
    progress REAL NOT NULL DEFAULT 0,
    bytes_downloaded INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER,
    file_path TEXT,
    error TEXT,
    confirm_large INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    cron_expr TEXT,
    interval_minutes INTEGER,
    topic TEXT NOT NULL,
    config TEXT NOT NULL DEFAULT '{}',
    enabled INTEGER NOT NULL DEFAULT 1,
    catch_up INTEGER NOT NULL DEFAULT 1,
    next_run_at TEXT,
    last_run_at TEXT,
    last_job_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS system_dependencies (
    name TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    version TEXT,
    details TEXT NOT NULL DEFAULT '{}',
    checked_at TEXT NOT NULL
);
"#,
),
(
    "0002_voice_profiles_hermes_commands",
    r#"
ALTER TABLE voice_personas ADD COLUMN provider TEXT NOT NULL DEFAULT 'qwen_tts';
ALTER TABLE voice_personas ADD COLUMN model TEXT NOT NULL DEFAULT 'Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign';
ALTER TABLE voice_personas ADD COLUMN model_revision TEXT NOT NULL DEFAULT '';
ALTER TABLE voice_personas ADD COLUMN speaker_identity TEXT NOT NULL DEFAULT '';
ALTER TABLE voice_personas ADD COLUMN dialect_accent TEXT NOT NULL DEFAULT '';
ALTER TABLE voice_personas ADD COLUMN speed REAL NOT NULL DEFAULT 1.0;
ALTER TABLE voice_personas ADD COLUMN seed INTEGER;
ALTER TABLE voice_personas ADD COLUMN reference_audio TEXT;
ALTER TABLE voice_personas ADD COLUMN clone_config TEXT NOT NULL DEFAULT '{}';
ALTER TABLE voice_personas ADD COLUMN supported_params TEXT NOT NULL DEFAULT '["text","language","instruct"]';
ALTER TABLE voice_personas ADD COLUMN approved_at TEXT;
ALTER TABLE voice_personas ADD COLUMN approved_by TEXT;
ALTER TABLE voice_personas ADD COLUMN reproducibility TEXT NOT NULL DEFAULT 'deterministic_greedy';

CREATE TABLE IF NOT EXISTS hermes_commands (
    id TEXT PRIMARY KEY,
    message_id TEXT UNIQUE,
    sender TEXT NOT NULL,
    raw_command TEXT NOT NULL,
    command TEXT NOT NULL,
    job_id TEXT,
    stage_id TEXT,
    actor TEXT,
    outcome TEXT NOT NULL,
    reply TEXT NOT NULL,
    artifact_versions TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hermes_commands_created ON hermes_commands(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_hermes_commands_job ON hermes_commands(job_id, created_at DESC);
"#,
),
(
    "0003_download_metadata",
    r#"
ALTER TABLE downloads ADD COLUMN source TEXT NOT NULL DEFAULT 'user';
ALTER TABLE downloads ADD COLUMN metadata TEXT NOT NULL DEFAULT '{}';
ALTER TABLE downloads ADD COLUMN license TEXT;
ALTER TABLE downloads ADD COLUMN license_status TEXT;
"#,
)];

pub const DEFAULT_SETTINGS: &[(&str, &str)] = &[
    ("engine.mode", "live"),
    ("opencode.model", ""),
    ("opencode.allowed_models", ""),
    ("opencode.allow_tools", "false"),
    ("opencode.max_tool_calls", "4"),
    ("opencode.timeout_seconds", "240"),
    ("research.timeout_seconds", "120"),
    ("research.max_sources", "5"),
    ("qwen.python", "/home/shrijan/qwen3-tts-env/bin/python"),
    ("qwen.model", "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign"),
    ("qwen.device", "cuda:0"),
    ("qwen.dtype", "bfloat16"),
    ("qwen.timeout_seconds", "600"),
    ("hyperframes.bin", "hyperframes"),
    ("hyperframes.quality", "looks"),
    ("hyperframes.fps", "30"),
    ("render.timeout_seconds", "900"),
    ("hermes.enabled", "false"),
    ("hermes.bin", "hermes"),
    ("hermes.target", ""),
    ("youtube.visibility", "unlisted"),
    ("youtube.client_secret_path", ""),
    ("youtube.category_id", "28"),
    ("youtube.timeout_seconds", "1800"),
    ("approval.default_profile", "balanced"),
    ("approval.asset_review_human", "false"),
    ("approval.manual_edit_enabled", "true"),
    ("sensitive.keywords", "war,election,health,medical,vaccine,suicide,terrorism,crime,minor,financial advice,crypto,stock,overdose,self-harm"),
    ("scheduler.poll_seconds", "15"),
    ("assets.confirm_large_bytes", "1073741824"),
];
