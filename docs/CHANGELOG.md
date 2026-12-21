# Changelog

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
