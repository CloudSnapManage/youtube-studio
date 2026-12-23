# YouTube Studio

A **local-first AI YouTube production studio**: a persistent Rust daemon owns a deterministic 24-stage workflow (research → script → voice → narration → assets → Hyperframes render → metadata/thumbnail → explicit human publishing approval → YouTube upload), with a desktop shell (Tauri tray app), a loopback-only web UI, SQLite checkpoints, and optional WhatsApp notifications/approvals through Hermes.

Nothing is uploaded or published without an explicit human approval bound to the exact render, metadata and thumbnail versions.

## Features

- **Persistent daemon** (`studio-daemon`) that survives UI close, runs in the tray, and is stopped only by explicit Quit or `studio-daemon stop`.
- **Deterministic 24-stage workflow** with strict job/stage state machines, immutable artifact versions, content hashes, and checkpoints for every attempt.
- **Crash/restart recovery**: interrupted stages resume from persisted state; completed artifacts are reused, never regenerated unnecessarily.
- **Approvals**: Balanced (default), Strict and Autonomous profiles; sensitive topics automatically escalate to Strict. Approve / reject / request changes with feedback. Approvals are bound to artifact version IDs + content hashes and invalidated when a bound artifact changes.
- **Research & script** via the local OpenCode service, with source registry and claim traceability (`unverified` when no source is provided; no fabricated citations).
- **Voice** with Qwen3-TTS VoiceDesign only (local GPU), persistent approved voice profiles pinned per job (provider, exact model/revision, speaker identity, language/dialect, speed, seed, reference/clone config, reproducibility), sample review and scene narration with per-segment generation config; no silent cloud fallback or model switching.
- **Assets**: managed library, provenance/license/attribution tracking (`unverified` until confirmed), checksum dedupe, webpage media/metadata inspection, automatic Openverse discovery when `asset_urls` is empty, content-type validation, resumable downloads, yt-dlp support, confirmation for files over 1 GiB; unknown licenses are never assumed free.
- **Video**: Hyperframes is the primary renderer (real CLI with `@hf-progress` / `@hf-result` parsing); FFmpeg handles media preparation, audio mixing and verification. Manual edits to the Hyperframes project are detected and preserved.
- **Publishing**: YouTube Data API v3 OAuth with token refresh, resumable upload with progress and post-upload verification, thumbnail upload, default visibility `unlisted`, saved upload receipt. Without OAuth the upload stage fails clearly; it never claims a live upload.
- **Notifications**: transport-only Hermes outbound notifications (`hermes send`) plus an optional inbound bridge plugin (not installed automatically). Deterministic commands (`STATUS`/`JOBS`/`LIST`, `APPROVE`, `REJECT`, `FEEDBACK`) are authorized/validated/executed by the Rust daemon with exact sender allowlist, stage/artifact-version checks, message-ID idempotency and command history; Hermes never invokes its LLM for these and OpenCode is never used.
- **Workflow state**: engine is authoritative with explicit live vs simulated test-run mode, job-pinned settings/voice snapshot, isolated test-run namespaces, persistent checkpoints/recovery/retries/dependencies/timeouts, and resumable stages.
- **Scheduler**: persisted cron/interval schedules with missed-run catch-up (exactly once) and recovery after restart.
- **Diagnostics**: dependency versions, GPU check, resources, backup/cleanup, paths, logs.

## Quick start (from this repository)

Requirements: Linux (Wayland/X11), Rust 1.85+, Python 3.12 with Pillow, `ffmpeg`/`ffprobe`, `yt-dlp`, `hyperframes`, `opencode` with a configured local service, Qwen3-TTS environment with the cached VoiceDesign model, and optionally `hermes`.

```bash
# Build
cargo build --release -p studio-server -p youtube-studio

# Run the daemon on the default loopback port 47821
./target/release/studio-daemon serve

# In another terminal: open the UI (prints a tokenized URL) or run the desktop app
./target/release/studio-daemon open
./target/release/youtube-studio
```

Default data directory: `~/.local/share/youtube-studio` (override with `STUDIO_DATA_DIR`). Default port: `47821` (override with `STUDIO_PORT`). The API token is stored at `<data-dir>/api-token` with mode `0600`.

For a per-user install (binaries in `~/.local/bin`, resources in `~/.local/share/youtube-studio/app`, desktop entry):

```bash
./packaging/install-local.sh
```

## Configuration

Settings are edited in **Settings** in the UI (or `PUT /api/settings`). Key groups:

| Key | Default | Purpose |
| --- | --- | --- |
| `engine.mode` | `live` | Default execution mode for new jobs (`live` or `simulated`). Jobs can override. |
| `approval.default_profile` | `balanced` | Default approval profile. |
| `opencode.model` | *(empty — live jobs blocked)* | Explicit studio model (`provider/model`). Required for live jobs; the OpenCode default is never used silently. Choose it in Settings → OpenCode. |
| `opencode.allowed_models` | *(empty = all valid models selectable)* | Comma-separated allowlist of models permitted for studio productions. The Settings picker only offers allowlisted models and saving a selected model outside the list is rejected. |
| `opencode.allow_tools` | `false` | When off, OpenCode sessions deny all tools (no web fetch, file reads or shell) and any tool call aborts the stage. |
| `opencode.max_tool_calls` | `4` | Maximum tool calls per AI stage when tools are enabled. |
| `opencode.timeout_seconds` | `240` | Timeout for script/metadata prompts. |
| `research.timeout_seconds` | `120` | Hard time budget for the research prompt (5–3600); on expiry the OpenCode session is interrupted and deleted. |
| `research.max_sources` | `5` | Maximum user-provided source URLs fetched for research (1–50, concurrent, 15 s cap each). |
| `qwen.python` | `/home/shrijan/qwen3-tts-env/bin/python` | Qwen3-TTS environment interpreter. |
| `qwen.model` | `Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign` | Cached Qwen3-TTS model. |
| `qwen.device` / `qwen.dtype` | `cuda:0` / `bfloat16` | Inference device/dtype. |
| `hyperframes.fps` / `hyperframes.quality` | `30` / `looks` | Render defaults. |
| `hermes.enabled` | `false` | Enable outbound notifications. |
| `hermes.bin` / `hermes.target` | `hermes` / *(empty)* | Hermes binary and default target (`whatsapp:Name`). |
| `hermes.allowed_senders` | *(empty)* | Allowlist for inbound commands. |
| `youtube.visibility` | `unlisted` | Default upload visibility (`private`, `unlisted`, `public`). |
| `youtube.client_secret_path` | *(empty)* | Path to Google OAuth client secret JSON (stored outside the DB). |

Secrets (OAuth tokens, client secret path) are never returned by the API or written to logs.

## Documentation

- [Architecture](docs/ARCHITECTURE.md)
- [Technical specification](docs/TECHNICAL_SPECIFICATION.md)
- [Workflow](docs/WORKFLOW.md)
- [Integrations](docs/INTEGRATIONS.md)
- [Database schema](docs/DATABASE_SCHEMA.md)
- [Security](docs/SECURITY.md)
- [Development](docs/DEVELOPMENT.md)
- [Installation](docs/INSTALLATION.md)
- [Troubleshooting](docs/TROUBLESHOOTING.md)
- [Roadmap](docs/ROADMAP.md)
- [Changelog](docs/CHANGELOG.md)
- [Verification record](docs/VERIFICATION.md) and [checklist](docs/CHECKLIST.md)

## Tests

```bash
cargo test --workspace
```

The suite covers cron scheduling, filename sanitization, DB persistence/backup, the full simulated pipeline, restart recovery without artifact regeneration, approval invalidation when a bound artifact changes, manual edit detection/preservation, Hermes-down resilience, sensitive-topic escalation, missed-run scheduler catch-up, download resume via HTTP Range, Qwen OOM classification, Hyperframes render failure parsing, and OpenCode error classification.

## Current limitations

- **YouTube live upload** requires you to choose the Google OAuth client secret for the channel and complete OAuth consent. Until then the YouTube dependency shows `setup_required` and the upload stage will not claim success.
- **WhatsApp inbound commands** require explicit approval to install the small Hermes plugin in `packaging/hermes-studio-bridge/` (outbound notifications work without it).
- **Qwen3-TTS**: only the cached `VoiceDesign` model is used. Voice cloning / custom voice models require additional model downloads and are not enabled.
- The asset discovery stage uses webpage metadata extraction and Openverse discovery when live; availability and relevance depend on the network and source sites. Failures are reported in `asset_plan.json`; licenses remain `unverified` until reviewed.
