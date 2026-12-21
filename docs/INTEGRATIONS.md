# Integrations

All integrations are local-first. External calls use explicit subprocess argument arrays or loopback HTTP; no shell interpolation of untrusted input.

## OpenCode (research / script / metadata)

- Discovers the local OpenCode service from `~/.config/opencode/service.json` (URL + Basic auth `opencode:<password>`). Credentials are read at call time and never logged or stored in the DB.
- `OpenCodeClient`: `list_models`, `create_session` (with project directory and optional `opencode.model`), `prompt_and_wait` (polls messages until the assistant reply settles or `opencode.timeout_seconds` expires), `parse_json_reply`.
- Error classification: HTTP 429 or quota bodies → `ai_quota_exceeded` (retryable), 401/403 → `opencode_auth_failed` (non-retryable), 5xx → `opencode_upstream_error` (retryable), other → `opencode_request_failed`. Missing service → `opencode_unavailable` with guidance.
- Diagnostics lists available models (439 in the tested environment) and hides any provider API keys.

## Qwen3-TTS (voice)

- Uses the existing managed environment (`qwen.python`, default `/home/shrijan/qwen3-tts-env/bin/python`). No packages are installed automatically and there is no cloud fallback.
- Only the cached `Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign` model is exposed; the worker calls `generate_voice_design(text, language, instruct)` — the only verified parameter surface.
- `python/qwen_tts_worker.py` reads one JSON request from stdin, emits `@studio-progress` lines, writes WAV files and emits `@studio-result`. OOM (structured or stderr) → `tts_oom` (retryable), import/env failure → `tts_import_failed`, missing interpreter → `tts_python_missing`, no CUDA → `tts_gpu_unavailable`.
- Personas (`voice_personas`): CRUD, duplicate, default flag, sample generation (`samples/<id>.wav`) and playback through the UI. Job snapshots the persona name/instruct/language; the persona is never silently substituted.
- Tested live: sample synthesis on RTX 4050 Laptop (6 GB) in ~18 s for 14 s of audio, bfloat16.

## Hyperframes (primary renderer)

- CLI `hyperframes` (v0.10.51 tested) invoked as `hyperframes render <project_dir> --output <mp4> --resolution <landscape|portrait|square> --fps <n> --quality <draft|looks|delivery> --format mp4`.
- Non-TTY output is parsed for `@hf-progress {json}` and `@hf-result {json}`; progress updates flow into stage progress.
- `hash_project_tree` computes a deterministic hash over project files to detect external edits and version projects. `generate_project` writes the composition (HTML/CSS/JS, local GSAP copy, scene timing, audio).
- Missing project → `hyperframe_project_missing`; render failure → `render_failed` (retryable) with stderr tail in the message and `hyperframes check` guidance.
- Tested live: 12 s 1920×1080 H.264/AAC render in ~4.4 s with hardware GPU capture.

## FFmpeg / FFprobe

Used for audio concatenation/mixing, media normalization, stream probing, duration checks and thumbnail/video validation. Spawned with explicit args; errors include the tail of stderr.

## Assets and downloads

- `assets` table is the managed library: files stored under the data dir, SHA-256 `checksum` unique (dedupe), `provenance` JSON, `license` default `unknown`, `license_status` default `unverified` until the user edits it.
- `DownloadManager`: validates URL scheme/host, stores a `.part` file, supports HTTP Range resume on retry, emits progress to the `downloads` table, enforces confirmation for files > 1 GB (`confirm_large`), verifies final size, and ingests into the asset library.
- yt-dlp is available (`yt-dlp 2026.12.12`) for supported video/audio URLs during asset acquisition.
- Tested: interrupted download preserves partial bytes, retries with `Range: bytes=<cut>-`, verifies SHA-256 and cleans up `.part`.

## Hermes / WhatsApp

- Outbound: `hermes send --to <target> --json --file -` with message on stdin; `MEDIA:<abs path>` lines attach files. Targets discovered via `hermes send --list whatsapp` (tested: `whatsapp:Shrijan`). Enabled with `hermes.enabled=true`; failures are logged (`hermes_notify_failed`) and never block the workflow.
- Inbound: `POST /api/hermes/inbound` accepts `{sender, message, reply_to}`; enforces `hermes.allowed_senders` (fallback to `hermes.target`) and recognizes `status`, `jobs`/`list`, `approve <job> [stage]`, `reject <job> [reason]`, `changes <job> <feedback>`. It audits accepted and rejected messages.
- Hermes has no HTTP inbox for local apps, so `packaging/hermes-studio-bridge/` provides an optional plugin hooking `post_gateway_admission` (after Hermes admission), forwarding allowlisted WhatsApp commands to loopback and returning the daemon reply. It is **not installed automatically**; see `packaging/hermes-studio-bridge/README.md`. Do not poll the Hermes bridge `/messages` endpoint directly (it drains the queue).

## YouTube Data API v3

- OAuth 2.0 installed-app flow with redirect `http://127.0.0.1:47822/oauth2callback`; scopes for upload + thumbnail. Connect flow is exposed in Diagnostics (opens consent URL, captures code on loopback). Tokens stored under the data dir secrets directory with 0600, refresh token used when expired, never logged.
- Resumable upload (`uploadType=resumable`) with progress parsing, chunked/retry handling, and post-upload verification (video metadata/status). Thumbnail upload via `thumbnails.set`. Visibility from `youtube.visibility` (default `unlisted`).
- `upload_receipt.json` records video ID, title, visibility, timestamp, thumbnail status and bound artifact hashes.
- Without a configured client secret / OAuth token, diagnostics reports `setup_required` and live upload fails explicitly; it never claims a live upload succeeded. Simulated mode writes `simulated: true`.

## System diagnostics

`crates/integrations/src/system.rs` checks: ffmpeg, ffprobe, yt-dlp, hyperframes, hermes, opencode, qwen3-tts (Python + package), hermes whatsapp targets, youtube OAuth status, GPU (nvidia-smi) and resource usage. Results are cached in `system_dependencies` and refreshed on demand.
