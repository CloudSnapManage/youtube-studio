# Database Schema

SQLite in WAL mode (`journal_mode=WAL`, `foreign_keys=ON`, `busy_timeout`, `synchronous=NORMAL`) accessed through a single `Mutex<Connection>` in `crates/db/src/lib.rs`. Schema is created/migrated in `crates/db/src/migrations.rs` with `CREATE TABLE IF NOT EXISTS`; default settings are seeded on migration.

## Tables

### `jobs`
| Column | Type | Notes |
| --- | --- | --- |
| id | TEXT PK | `job_<32 hex>` |
| topic, description | TEXT | user input |
| categories, source_urls, asset_urls | TEXT JSON | arrays |
| approval_profile | TEXT | `balanced`/`strict`/`autonomous` (escalated to strict when sensitive) |
| sensitive | INTEGER | 0/1 |
| engine_mode | TEXT | `live`/`simulated` |
| resolution | TEXT | `landscape`/`portrait`/`square` |
| voice_persona_id, voice_persona_name, voice_instruct, voice_language | TEXT | snapshot at creation |
| status | TEXT | draft/queued/running/waiting_approval/waiting_manual/paused/completed/failed/cancelled |
| current_stage | TEXT | stage ID |
| stage_config, settings_snapshot | TEXT JSON | per-job config |
| error_code, error_message | TEXT | last job-level failure |
| archived | INTEGER | archive flag |
| youtube_video_id | TEXT | set by upload/confirmation |
| progress | REAL | 0..1 |
| created_at, updated_at, started_at, completed_at | TEXT RFC3339 | timestamps |

Indexes: `idx_jobs_status`, `idx_jobs_created`.

### `job_stages`
PK `(job_id, stage_id)`; FK `job_id → jobs(id) ON DELETE CASCADE`. Columns: `ordinal`, `state`, `attempt`, `progress`, `input_hash`, `output_hash`, `config_hash`, `current_checkpoint_id`, `approval_id`, `error_code`, `error_message`, `guidance`, `retryable`, `feedback`, `force_rerun`, `started_at`, `completed_at`, `updated_at`. Index `idx_job_stages_job(job_id, ordinal)`.

### `checkpoints`
PK `id`; FK `job_id → jobs(id) ON DELETE CASCADE`. Columns: `stage_id`, `attempt`, `status`, `input_refs` JSON, `output_refs` JSON, `artifact_version_id`, `artifact_hash`, `input_hash`, `output_hash`, `config_snapshot` JSON, `ai_session_ref`, `started_at`, `finished_at`, `duration_ms`, `error_code`, `error_message`, `retry_count`, `retryable`, `approval_info` JSON, `logs`. Indexes on `(job_id, created_at)` and `(job_id, stage_id)`.

### `artifacts`
PK `id`; FK `job_id → jobs(id) ON DELETE CASCADE`. Columns: `kind`, `name`, `created_at`. Logical artifact; versions live in `artifact_versions`.

### `artifact_versions`
PK `id`; FK `artifact_id → artifacts(id) ON DELETE CASCADE`, `job_id`. Columns: `version` (monotonic per artifact), `path`, `content_hash` (SHA-256), `size`, `mime`, `metadata` JSON, `created_by`, `source_stage_id`, `checkpoint_id`, `created_at`. Index `idx_artifact_versions_artifact(artifact_id, version DESC)`. Versions are immutable; files live under `artifacts/<job>/<artifact>/v<N>/`.

### `approvals`
PK `id`; FK `job_id → jobs(id) ON DELETE CASCADE`. Columns: `stage_id`, `decision` (`approved`/`rejected`/`changes_requested`), `artifact_id`, `artifact_version_id`, `artifact_version`, `artifact_hash`, `bound_items` JSON array, `actor`, `feedback`, `created_at`, `invalidated_at`, `invalidation_reason`. Index `idx_approvals_job`.

### `activity_logs`
PK `id` AUTOINCREMENT; optional `job_id`, `stage_id`; `level`, `event`, `message`, `data` JSON, `created_at`. Index `idx_activity_job(job_id, id DESC)`.

### `settings`
`key` TEXT PK, `value` TEXT, `updated_at`. Non-secret configuration only.

### `voice_personas`
PK `id`; `name`, `description`, `language`, `instruct`, `tags` JSON, `is_default`, `sample_path`, `sample_text`, `sample_updated_at`, `created_at`, `updated_at`; profile fields added by migration `0002`: `provider` (default `qwen_tts`), `model` (default cached VoiceDesign), `model_revision`, `speaker_identity`, `dialect_accent`, `speed` (default 1.0), `seed`, `reference_audio`, `clone_config` JSON, `supported_params` JSON, `approved_at`, `approved_by`, `reproducibility` (default `deterministic_greedy`). Seed: `persona_calm_curator`.

### `assets`
PK `id`; `filename`, `path`, `mime`, `size`, `checksum` UNIQUE (SHA-256 dedupe), `source_url`, `provenance` JSON (source, creator/publisher, license, attribution, retrieved_at, candidate metadata), `license` (default `unknown`), `license_status` (default `unverified`), `tags` JSON, `status`, `created_at`.

### `downloads`
PK `id`; `url`, `asset_id`, `status` (queued/downloading/completed/failed/cancelled/needs_confirmation), `progress`, `bytes_downloaded`, `total_bytes`, `file_path`, `error`, `confirm_large`, `created_at`, `updated_at`; metadata fields added by migration `0003`: `source` (default `user`, e.g. `user`/`asset_discovery`/`openverse`), `metadata` JSON, `license`, `license_status`.

### `hermes_commands`
Added by migration `0002`. PK `id`; `message_id` UNIQUE (inbound idempotency), `sender`, `raw_command`, `command`, `job_id`, `stage_id`, `actor`, `outcome`, `reply`, `artifact_versions` JSON, `created_at`. Indexes on `created_at DESC` and `(job_id, created_at DESC)`. Persists every authorized, unauthorized and malformed inbound attempt for audit and duplicate replay.

### `schedules`
PK `id`; `name`, `cron_expr`, `interval_minutes`, `topic`, `config` JSON, `enabled`, `catch_up`, `next_run_at`, `last_run_at`, `last_job_id`, `created_at`, `updated_at`.

### `system_dependencies`
`name` TEXT PK, `status`, `version`, `details` JSON, `checked_at`. Cache of diagnostics.

## Transactions and backup

- Multi-row operations (job + stages creation, stage updates + checkpoint + artifact version, approval invalidation) are executed in transactions where consistency matters; single statements are autocommit.
- `Database::backup_database(target)` runs `VACUUM INTO '<target>'` for a consistent online snapshot; the Diagnostics UI exposes backup creation.
- Tests verify settings survive reopening the DB and that a backup captures a consistent earlier state.
- Migration is forward-only: future schema changes should append idempotent `ALTER TABLE`/`CREATE TABLE` statements guarded by `PRAGMA user_version` or existence checks. Applied migrations are tracked in `schema_migrations`; `0002_voice_profiles_hermes_commands` and `0003_download_metadata` are additive with defaults and were verified against a copy of the existing user DB (all rows preserved).
