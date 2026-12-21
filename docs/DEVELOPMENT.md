# Development

## Prerequisites

- Linux with Rust (stable; tested with 1.100.1) and Cargo.
- System libraries required by Tauri 2 (WebKitGTK, GTK 3, libsoup3, ayatana appindicator or StatusNotifier support) for building `youtube-studio`.
- `ffmpeg`/`ffprobe`, `yt-dlp`, `hyperframes` (`~/.local/bin/hyperframes`), `opencode` (with local service configured), Python 3.12 + Pillow for thumbnails, and the Qwen3-TTS Python environment (`/home/shrijan/qwen3-tts-env`) with the cached VoiceDesign model.
- Optional: `hermes` CLI for notifications.

## Build and run

```bash
cargo build                      # debug build of workspace
cargo build --release -p studio-server -p youtube-studio
cargo test --workspace           # unit + integration tests

# run daemon on an isolated data dir/port for development
STUDIO_DATA_DIR=/tmp/studio-dev STUDIO_PORT=47900 cargo run -p studio-server -- serve
cargo run -p studio-server -- open      # opens tokenized URL
cargo run -p studio-server -- status
cargo run -p studio-server -- token
cargo run -p studio-server -- stop
```

The frontend is plain HTML/CSS/JS served from `frontend/` by the daemon — edit and reload, no build step. The SPA uses the token from `?token=`, stores it in `localStorage`, and polls the job workspace every 2.5 s.

## Workspace layout

```
crates/core          models, stages, approval policy, config, cron, errors, util
crates/db            migrations, Database CRUD
crates/integrations  opencode, qwen, hyperframe, ffmpeg, assets, hermes, youtube, system
crates/workflow      engine, executors, approval, scheduler (+ tests/pipeline.rs)
crates/server        axum API, auth middleware, CLI binary studio-daemon
crates/desktop       Tauri 2 tray shell binary youtube-studio
frontend/            SPA
python/              qwen_tts_worker.py, thumbnail.py
packaging/           desktop entry, systemd unit, installer, Hermes bridge
docs/                documentation and verification records
```

## Testing strategy

- **Unit tests**: `studio-core` (cron next-run including hour skip and daily_at_time, filename sanitization), `studio-db` (migrations/defaults, settings roundtrip, reopen persistence + backup), `studio-integrations` (OpenCode HTTP error classification).
- **Workflow integration tests** (`crates/workflow/tests/pipeline.rs`, simulated mode):
  1. Full autonomous pipeline stops at final human gate; system actor rejected; approve completes upload + confirmation; receipt visibility `unlisted`; manual_edit auto-skipped.
  2. Restart recovery (Balanced): research artifact/checkpoint stable across restart; approval advances without rerunning research; simulated crash mid `script_review` recovers to `waiting_approval` without regenerating script; `job_recovered` audited.
  3. Final approval binding/invalidation when a bound artifact gets a new version; explicit invalidation audit.
  4. Manual edit: project file edit preserved, `manual_edit.json` records `changed_since_prepare=true` and different project hash; render still produced.
  5. Hermes down (`hermes.bin` nonexistent): workflow completes; `hermes_notify_failed` logged with "workflow continues".
  6. Sensitive escalation to strict; review stages not skippable; final approval/upload never skippable; scheduler missed-run caught up exactly once (no backlog storm).
- **Failure injection tests** (`crates/integrations/tests/failures.rs`):
  - TTS OOM via fake worker result and via stderr classification; missing interpreter guidance.
  - Hyperframes failing renderer emits structured result + progress; missing project error.
  - Interrupted HTTP download preserves `.part`, resumes with Range, verifies checksum, cleans `.part`.
- **Live verification** (manual, recorded in `docs/VERIFICATION.md`): real daemon on default port/data dir; diagnostics refresh; Qwen sample; full live job through final approval gate; real Hyperframes render; headless UI screenshots.

Run tests with `cargo test --workspace`. Integration tests use isolated temp data directories and simulated mode; they do not touch the real data dir or network.

## Conventions

- Errors: `StudioError::new(code, message).with_guidance(...).retryable(...)`; never return bare strings to the UI.
- IDs: `new_id("job")` etc. Timestamps RFC3339 UTC. Hashes SHA-256 hex.
- Artifact writes: write temp then rename; always register an `artifact_versions` row with content hash.
- Stage executors live in `crates/workflow/src/executors.rs`; simulated and live branches are selected by `mode(job)`. Simulated must mirror approval/state semantics of live.
- New settings must be added to defaults (`migrations.rs`) and validation (`api.rs::put_settings`); secret-like keys are rejected.
- Frontend: no external dependencies; all rendering uses `textContent`/escaping helpers to avoid XSS from AI/user content.
- Avoid shelling out with a shell; always pass explicit args. Validate any user-supplied URL.

## Adding or changing stages

Stages are defined in `crates/core/src/stages.rs` (`ALL_STAGES`, `human_requirement`, `skippable`, `never_skippable`) and executed in `crates/workflow/src/executors.rs`. Changing the stage list requires updating DB stage creation, tests that assert 24 stages, docs, and frontend labels. Approval policy is centralized in `human_requirement`.

## Desktop shell

`crates/desktop/src/main.rs` discovers a running daemon via `<data-dir>/daemon.json` + `/api/health`; otherwise it spawns `studio-daemon serve` (search order: `STUDIO_DAEMON_BIN`, sibling of the app binary, `PATH`) and waits up to 25 s. It opens `http://127.0.0.1:<port>/?token=<token>`, creates a tray icon with Open Studio / Quit, hides on close request, and sends `POST /api/shutdown` on Quit. Icons are in `crates/desktop/icons/`.

## Database changes

Append forward-only migrations in `crates/db/src/migrations.rs` and update `docs/DATABASE_SCHEMA.md`. Keep secrets out of the DB. Use transactions for multi-row invariants.
