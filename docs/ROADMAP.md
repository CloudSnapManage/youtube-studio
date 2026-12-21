# Roadmap

## Delivered (v0.1.0)

- Rust daemon (`studio-daemon`) with axum loopback API, bearer auth, static SPA, CLI (`serve/open/status/stop/token`), logging and graceful shutdown.
- Tauri 2 desktop shell (`youtube-studio`) with daemon discovery/spawn, tray icon, Open Studio / Quit, close-to-tray.
- Persistent SQLite workflow with 24 deterministic stages, strict state machines, checkpoints, immutable artifact versions + SHA-256 hashes, crash recovery, retry/rerun/skip/restart, archive/restore.
- Approval profiles (Balanced/Strict/Autonomous), sensitive escalation, human final publishing gate, version/hash-bound approvals with invalidation on artifact change.
- OpenCode research/script/metadata; source registry and claim statuses.
- Qwen3-TTS VoiceDesign local synthesis, persona CRUD/duplicate/default/sample/narration, structured error handling and OOM guidance.
- Hyperframes primary renderer with real CLI progress parsing, project generation, external-change hashing, manual-edit preservation and re-render.
- FFmpeg media preparation/mixing/verification; Pillow thumbnails.
- Asset library with provenance/license status, checksum dedupe, resumable downloads, >1 GB confirmation, yt-dlp support.
- Hermes outbound notifications and audited inbound command endpoint + optional bridge plugin (not auto-installed).
- YouTube OAuth connect/disconnect, token refresh, resumable upload, thumbnail upload, verification, receipt, default `unlisted`.
- Scheduler with persisted cron/interval, missed-run catch-up once, restart recovery.
- Diagnostics: dependency checks, GPU/resources, backup, cleanup, paths; Settings with validation and secret protection.
- SPA covering dashboard, production workspace, activity, assets, personas, scheduler, settings, diagnostics.
- Tests: unit + workflow integration + failure injection; live verification recorded in `docs/VERIFICATION.md`.
- Docs: README, architecture, technical spec, workflow, integrations, database schema, security, development, installation, troubleshooting, roadmap, changelog, verification, checklist.

## Near-term

- **YouTube OAuth onboarding**: guided client-secret selection UI and token health check (requires user credentials and consent).
- **Hermes inbound plugin**: install/enable flow after explicit user approval; richer command parsing and reply formatting.
- **Voice options**: optional custom voice/clone model downloads with storage/VRAM confirmation; per-scene voice instructions if Qwen API allows.
- **Asset discovery**: richer stock/CC search providers with license metadata, automatic attribution notes, and dedupe hints.
- **Timeline editor integration**: open the Hyperframes project directly from the workspace and re-hash on file-watcher events.
- **Publishing packaging**: chapters in description, playlist selection, scheduled publish time, Shorts (9:16) variants from one job.
- **Observability**: per-stage timing charts, token/cost estimates for OpenCode, render time trends.

## Longer-term

- Multi-channel YouTube accounts and credential rotation.
- Queue concurrency controls (GPU semaphore for Qwen/render) and priority scheduling.
- Local model fallback for research/script (e.g., Ollama) when OpenCode is unavailable, with explicit opt-in.
- Packaged release artifacts (AppImage/tarball) and signed builds.
- Optional cloud sync/backup for projects (opt-in; local-first remains default).
- Richer collaboration: shared review links on LAN (still authenticated) and approval delegation with audit trail.

## Non-goals

- Automatic publishing without explicit human final approval.
- Silent cloud TTS/AI fallbacks or installing Hermes plugins/system packages without user confirmation.
- Multi-user server deployment exposed beyond loopback.
