# Changelog

## 0.1.0 — 2026-12-22 (model selection + research budget patch)

### Added

- **OpenCode model selection & allowlist** (`opencode.model`, `opencode.allowed_models`, `opencode.allow_tools`, `opencode.max_tool_calls`):
  - Settings → OpenCode now has a searchable, provider-grouped model manager populated from `GET /api/opencode/models` (447 models in the tested environment), with per-model **Use** buttons, allowlist checkboxes, active-model status banner, and clear-allowlist control.
  - Live productions require an explicit, valid `opencode.model`; the OpenCode default model is never used silently. Empty selection fails job creation with `opencode_model_required`; malformed values with `opencode_model_invalid`; models outside a non-empty allowlist with `opencode_model_not_allowed`.
  - `PUT /api/settings` validates all values before writing, normalizes the allowlist (trim/dedupe/comma list), and rejects a selected model that is not in a non-empty allowlist.
  - New jobs pin the model in `settings_snapshot["opencode.model"]`; every live AI stage (research, script, metadata) validates and uses the pinned model, and OpenCode sessions are created with `model: {providerID, id}`. Legacy jobs without a pinned model fall back to the current setting, never to OpenCode's default.
  - Production Workspace header and AI stage details show the pinned model; job list/dashboard cards show it; checkpoint logs record `model · elapsed · tool-call count · token usage`.
- **Research time / quota budgets**:
  - New settings `research.timeout_seconds` (default 120, 5–3600) and `research.max_sources` (default 5, 1–50).
  - Research prompt tightened: answer from fetched source excerpts and existing knowledge, no browsing/tools, prompt strict JSON; source fetching is concurrent with a 15 s per-request cap and 6000-character excerpts, capped by `research.max_sources`.
  - OpenCode sessions default to an all-deny permission ruleset (`opencode.allow_tools=false`); any observed tool call aborts with `ai_tools_disabled`, and `opencode.max_tool_calls` bounds tool use when enabled (`ai_tool_budget_exceeded`). Timeouts yield `ai_timeout`. Violations/timeouts call `POST /api/session/{id}/interrupt` and delete the session so runaway work cannot keep consuming quota.
  - Live progress messages (model, elapsed seconds, tool calls) are written to the running checkpoint and shown in the workspace; `prompt_and_wait` reports elapsed time, tool calls and token usage.
- **OpenCode HTTP-level budget tests** (`crates/integrations/tests/opencode_budget.rs`): fake OpenCode server verifies model/permission payload, tool-disabled abort, tool-budget abort, timeout interrupt, and metadata parsing without live model calls.

### Changed / fixed

- Settings saves now send only changed keys (diff against loaded settings), reducing audit-log noise.
- Production Workspace now displays the **latest** checkpoint (not the first attempt) per stage, and checkpoint history is newest-first; approval-bound items use the latest bound checkpoint.
- Dashboard "Active productions" stat now excludes completed/cancelled jobs and matches the in-flight list; overview also reports total non-archived jobs.
- Resources panel now includes a best-effort GPU probe (`read_resources_with_gpu`) instead of always showing "not detected".
- Frontend settings validation/mismatch fixes; assets cache-busting bumped to `?v=20261222c`.
- Added `--` release-free debug verification; docs updated (README, INSTALLATION, INTEGRATIONS, TECHNICAL_SPECIFICATION, TROUBLESHOOTING, VERIFICATION, CHECKLIST, CONTINUATION).

### Tests

- `cargo test --workspace`: **32 passed, 0 failed** (core 11, db 3, integrations unit 5, failure injection 3, OpenCode HTTP budget 3, workflow pipeline 7).

### Live verification (new in this patch)

- Explicit-model session smoke: OpenCode session created with `groq/openai/gpt-oss-20b` (model echoed by `GET /api/session/{id}`), tools denied, answer in ~5 s.
- Live research via daemon: job `job_679f3d73350747639f15831f8577e815` pinned `groq/openai/gpt-oss-20b` (research 21.8 s, 0 tool calls, 8 claims; script 2.1 s, 5 scenes); job cancelled after verification and settings reset to empty.
- Headless Chromium/CDP UI test: searched models, pressed Use, verified allowlist/active model/save, verified New Production modal warning/blocking without a model and success banner with one.
- Research timeout smoke completed in 1.4 s under the 5 s budget (timeout/interrupt path covered by fake-server test).

### Known limitations (unchanged)

- Live YouTube upload requires user-supplied OAuth client secret and consent.
- WhatsApp inbound commands require user approval to install the Hermes bridge plugin.
- Only the cached Qwen3-TTS VoiceDesign model is exposed; voice cloning/custom models require additional downloads.

## 0.1.0 — 2026-12-22

Initial local-first YouTube production studio.

### Added

- **Daemon** (`studio-daemon`): axum loopback API with bearer-token auth (file `api-token` 0600), static SPA serving, CLI (`serve`, `open`, `status`, `stop`, `token`), structured logging, graceful shutdown, `daemon.json`.
- **Desktop shell** (`youtube-studio`, Tauri 2): attaches to or spawns the daemon, opens tokenized UI, tray icon with Open Studio / Quit, close-to-tray, explicit daemon shutdown.
- **Workflow engine**: 24 deterministic stages, strict job/stage states, persistent checkpoints, immutable artifact versions with SHA-256, crash/restart recovery, retry/rerun/restart/skip, archive/restore, structured errors with guidance/retryable.
- **Approvals**: Balanced/Strict/Autonomous profiles, sensitive-topic escalation to Strict, approve/reject/request-changes with feedback, version+hash-bound approvals, automatic invalidation on artifact change, always-human final publishing approval, system actors rejected.
- **OpenCode integration**: research/script/metadata with JSON validation, session refs, quota/auth/upstream error classification, model listing with secret sanitization.
- **Qwen3-TTS integration**: local VoiceDesign worker (stdin JSON, `@studio-progress`/`@studio-result`), persona CRUD/duplicate/default/sample/playback/narration, OOM/import/missing-python structured errors, no cloud fallback.
- **Hyperframes integration**: project generation, real CLI render with progress parsing, project tree hashing, external edit detection, manual-edit preservation and re-render.
- **FFmpeg/FFprobe integration**: media preparation, audio concatenation/mixing, probing/verification.
- **Assets**: managed library with provenance/license defaults (`unknown`/`unverified`), checksum dedupe, resumable downloads via Range, >1 GB confirmation, yt-dlp support.
- **Thumbnails**: Pillow generator (`python/thumbnail.py`, 1280×720).
- **Hermes**: outbound `hermes send` notifications (non-blocking, failure-audited), target discovery, inbound command endpoint with allowlist/audit, optional bridge plugin in `packaging/hermes-studio-bridge/` (not auto-installed).
- **YouTube**: OAuth connect/disconnect flow, token refresh, resumable upload with progress, thumbnail upload, verification, receipt, configurable visibility (default `unlisted`), explicit failure when not connected.
- **Scheduler**: persisted cron/interval schedules, run-now, missed-run catch-up exactly once, recovery after restart.
- **Diagnostics & settings**: dependency checks, GPU/resources, backup (`VACUUM INTO`), cleanup, paths; validated non-secret settings; secret keys rejected.
- **Frontend SPA**: Dashboard, Production Workspace (pipeline, review controls, checkpoints, artifacts/versions, approvals, manual edit, project status), Activity, Asset Library, Voice Personas, Scheduler, Settings, Diagnostics.
- **Packaging**: `.desktop` entry, optional systemd user unit, local installer, Hermes bridge plugin.
- **Tests**: core/db/integrations unit tests, workflow integration suite (full pipeline, restart recovery, approval invalidation, manual edit, Hermes down, sensitive escalation, scheduler catch-up), failure-injection tests (TTS OOM, render failure, download resume, OpenCode classification).
- **Docs**: README, architecture, technical specification, workflow, integrations, database schema, security, development, installation, troubleshooting, roadmap, changelog, verification record and checklist.

### Fixed during development

- Cron next-run computation double-advanced when skipping hours; `daily_at_time` now returns the correct next day.
- Filename sanitization test aligned with actual output (no path traversal or separators).
- Qwen worker now imports `qwen_tts` directly; removed an incompatible compatibility shim that assumed a newer `transformers` API (verified against transformers 4.57.3).
- Production Workspace polling no longer rebuilds the DOM every 2.5 s (which restarted video/audio playback and wiped unsaved review feedback). Polling now skips unchanged data, pauses repainting while media is playing or a form field is focused, and preserves media position/playback and feedback across explicit refreshes. Added cache-busting query strings to frontend assets.

### Known limitations

- Live YouTube upload requires user-supplied OAuth client secret and consent.
- WhatsApp inbound commands require user approval to install the Hermes bridge plugin.
- Only the cached Qwen3-TTS VoiceDesign model is exposed; voice cloning/custom models require additional downloads.
