# Technical Specification

## 1. Stage model

The workflow is the ordered list `ALL_STAGES` in `crates/core/src/stages.rs` (24 stages):

| # | Stage ID | Type | Human requirement (Balanced) | Skippable |
| --- | --- | --- | --- | --- |
| 1 | `job_creation` | system | no | no |
| 2 | `research` | AI (OpenCode) | no | no |
| 3 | `research_review` | review | **yes** | yes (not on sensitive jobs) |
| 4 | `script` | AI (OpenCode) | no | no |
| 5 | `script_review` | review | **yes** | yes (not on sensitive jobs) |
| 6 | `voice_persona_selection` | system | no | no |
| 7 | `voice_sample` | TTS (Qwen3-TTS) | no | yes |
| 8 | `sample_review` | review | Strict only | yes (not on sensitive jobs) |
| 9 | `narration` | TTS (Qwen3-TTS) | no | no |
| 10 | `narration_review` | review | Strict only | yes (not on sensitive jobs) |
| 11 | `asset_discovery` | assets | no | yes |
| 12 | `asset_review` | review | Strict only | yes (not on sensitive jobs) |
| 13 | `asset_acquisition` | assets | no | yes |
| 14 | `media_preparation` | FFmpeg | no | yes |
| 15 | `hyperframe_prepare` | Hyperframes | no | no |
| 16 | `render` | Hyperframes | no | no |
| 17 | `render_review` | review | **yes** | yes (not on sensitive jobs) |
| 18 | `manual_edit` | human | **yes** (waiting_manual) | yes (auto-skipped in Autonomous) |
| 19 | `metadata` | AI (OpenCode) | no | no |
| 20 | `thumbnail` | Pillow | no | yes |
| 21 | `publishing_review` | review | Strict only | yes (not on sensitive jobs) |
| 22 | `final_publishing_approval` | review | **always human** | **never** |
| 23 | `upload` | YouTube/simulated | no | **never** |
| 24 | `publication_confirmation` | verification | no | **never** |

Stage configuration (`stage_config.skipped_stages`) can mark optional stages skipped; the final approval, upload, publication confirmation and core production stages can never be skipped. Sensitive jobs escalate to Strict and cannot skip any review stage.

## 2. Approval profiles

- **Balanced** (default): human reviews at `research_review`, `script_review`, `render_review`; `manual_edit` is a human step; final publishing approval always required.
- **Strict**: additionally requires human review at `sample_review`, `narration_review`, `asset_review`, `publishing_review`; all review stages are non-skippable.
- **Autonomous**: only `final_publishing_approval` requires a human; `manual_edit` is auto-skipped; other reviews are auto-approved by the engine (recorded as system approvals, never for final publishing).
- **Sensitive topics** always escalate to Strict regardless of requested profile.

Approvals are stored in `approvals` with `bound_items` (artifact ID, version ID, version number, content hash, file path). `approval_is_current` / `latest_valid_final_approval` recompute validity: every bound item must still be the latest version, have the same hash, and exist on disk. A new version of a bound artifact invalidates the approval. `invalidate_approvals_from` / `invalidate_approvals_for_artifact` mark records invalid with a reason. System actors (`system:*`) are rejected for human-required stages.

## 3. Job and stage state machines

Job statuses: `draft`, `queued`, `running`, `waiting_approval`, `waiting_manual`, `paused`, `completed`, `failed`, `cancelled`.

Stage states: `pending`, `running`, `awaiting_approval`, `awaiting_manual`, `completed`, `failed`, `skipped`, `cancelled`.

Allowed controls: start (create), pause, resume, cancel, retry (failed stage), rerun (completed/failed stage, invalidates downstream), skip (optional non-running stage), restart stage (from this stage), approve, reject, request changes, manual edit complete, archive/restore job.

## 4. Checkpoints and artifacts

Each stage attempt writes a `checkpoints` row: stage, attempt, status, input/output refs, artifact version ID + hash, input/output/config hashes, config snapshot, AI session ref, timings, error fields, retry info, approval info, logs.

Artifacts are immutable versions under `artifacts/<job>/<artifact>/v<N>/`; each `artifact_versions` row stores path, SHA-256 content hash, size, mime, metadata, creator and source stage. Writes use temp files + rename. Duplicate content versions are avoided where the executor detects unchanged hashes. `artifact_versions` is append-only; the latest version is the highest `version`.

## 5. HTTP API (loopback, bearer auth)

`GET /api/health` is public. All others require `Authorization: Bearer <token>` (or `x-studio-token` / `?token=`).

- Jobs: `GET/POST /api/jobs`, `GET /api/jobs/{id}` (includes job, stages, artifacts, approvals, checkpoints, project info, `final_approval_valid_id`), `POST /api/jobs/{id}/{pause|resume|cancel|archive|restore}`, `POST /api/jobs/{id}/stages/{stage}/{action}` where action ∈ `approve`, `reject`, `request_changes`, `retry`, `rerun`, `skip`, `restart`, `complete_manual_edit`, `update_manual_notes` (as supported).
- Artifacts: `GET /api/jobs/{id}/artifacts/{artifact_id}/versions`, `GET /api/artifact-versions/{version_id}`, `GET /api/artifact-versions/{version_id}/file` (supports HTTP Range).
- Overview/activity: `GET /api/overview`, `GET /api/activity`.
- Assets: `GET /api/assets`, `PATCH/DELETE /api/assets/{id}`, `GET /api/assets/{id}/file`, `GET/POST /api/downloads`, `POST /api/downloads/{id}/confirm`.
- Personas: `GET/POST /api/personas`, `PUT/DELETE /api/personas/{id}`, `POST /api/personas/{id}/duplicate`, `POST /api/personas/{id}/approve`, `POST /api/personas/{id}/sample`, `GET /api/personas/{id}/sample.wav`.
- Schedules: `GET/POST /api/schedules`, `PUT/DELETE /api/schedules/{id}`, `POST /api/schedules/{id}/run`.
- Settings/diagnostics: `GET/PUT /api/settings`, `GET /api/diagnostics`, `POST /api/diagnostics/refresh`, `POST /api/diagnostics/youtube/connect`, `POST /api/diagnostics/youtube/disconnect`.
- Hermes: `GET /api/hermes/targets`, `POST /api/hermes/test`, `POST /api/hermes/inbound` (strict deterministic commands), `GET /api/hermes/commands` (persisted inbound command/audit history).
- Misc: `GET /api/opencode/models`, `POST /api/backup`, `POST /api/maintenance/cleanup`, `POST /api/shutdown`.

Errors use `{"error":{"code","message","guidance","retryable"}}`.

## 6. Settings validation

`PUT /api/settings` validates known keys: enum values (`engine.mode`, `youtube.visibility`, `qwen.device` including `cuda:N`, `qwen.dtype`, approval default), booleans (`opencode.allow_tools`, `hermes.enabled`, approval flags), integer ranges for timeouts/ports (`research.timeout_seconds` 5–3600, `research.max_sources` 1–50, `opencode.max_tool_calls` 0–50, `assets.confirm_large_bytes`), `provider/model` syntax and allowlist consistency for `opencode.model`/`opencode.allowed_models` (normalized de-duplicated comma list; selected model must be in a non-empty allowlist), Hugging Face model-id syntax for `qwen.model` (exact cached availability/revision is enforced later by the TTS worker preflight), valid interpreter path (`qwen.python`), Hermes binary/target/binary-safe sender allowlist syntax (`hermes.allowed_senders`), path/URL checks, `sensitive.keywords` sanity, and refuses secret keys in the ordinary settings table. Unknown keys are rejected. All payload values are validated before any write, so a rejected request changes nothing.

OpenCode model rules: live job creation requires an explicit allowlisted `opencode.model` (or a job snapshot model); no code path falls back to OpenCode's own default. Stage config snapshots include model, tool policy, and research budget keys so changing settings invalidates downstream AI stages as expected. Prompt budgets (`ai_timeout`, `ai_tools_disabled`, `ai_tool_budget_exceeded`) interrupt and delete the OpenCode session.

## 7. Scheduler

Schedules store `cron_expr` or `interval_minutes`, `topic`, `config`, `enabled`, `catch_up`, `next_run_at`, `last_run_at`, `last_job_id`. `tick()` finds enabled schedules with `next_run_at <= now`; if `catch_up` it creates at most one job for the missed window and logs `schedule_missed_run_recovered`, then advances `next_run_at` to the next future occurrence. Repeated ticks do not create a backlog storm. The scheduler loop polls at `scheduler.poll_seconds`.

## 8. Modes

- `live`: real OpenCode, Qwen3-TTS, yt-dlp/network assets, Hyperframes, FFmpeg, Pillow, YouTube.
- `simulated`: deterministic local test-run mode for every stage (including a simulated upload receipt with `simulated: true`), used by tests and offline UI evaluation. Job creation snapshots all settings and the voice profile; test runs are labeled `[TEST RUN]` and isolated under `artifacts/test-runs/`, `projects/test-runs/`, `tmp/jobs/test-runs/`. The upload gate and approval semantics are identical to live mode; simulated approvals are job-scoped and cannot satisfy live productions.
