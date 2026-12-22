# Requirements Checklist

Status legend: ✅ implemented and verified, ⚠️ implemented but live verification needs user action/credentials, 📄 documented only (not installed by design).

## Core architecture
- ✅ Rust primary language; local-first; daemon owns DB/jobs/scheduler/workflow.
- ✅ Persistent daemon survives UI close; tray icon; explicit Quit; `.desktop` launcher; systemd user unit provided.
- ✅ Desktop app (Tauri 2) discovers/spawns daemon, opens tokenized UI, tray menu.
- ✅ Web UI (SPA) served by daemon: Dashboard, Production Workspace, Activity, Asset Library, Voice Personas, Scheduler, Settings, Diagnostics.
- ✅ Structured errors with code/message/guidance/retryable; retries and failure injection tests.
- ✅ Optional lightweight resource/GPU monitoring in diagnostics.

## Workflow & persistence
- ✅ 24 deterministic stages with configurable/skippable optional stages; final approval never bypassable.
- ✅ Persistent checkpoints per stage attempt: job/stage IDs, input/output refs, artifact version, hashes, config snapshot, AI session ref, timings, errors, retry info, approval info, logs.
- ✅ Crash/restart recovery; completed artifacts not regenerated; test verifies research/script stability and mid-stage crash recovery.
- ✅ Job controls: pause, resume, cancel, retry, rerun, skip, restart stage, view logs/artifacts/versions, archive/restore; strict job/stage state machines.
- ✅ Rerun invalidates downstream stages/approvals via hashes.
- ✅ Persisted scheduler with missed-run recovery (once, no backlog storm), run-now, restart persistence.

## Approvals
- ✅ Balanced/Strict/Autonomous profiles; sensitive topics escalate to Strict.
- ✅ Approve / reject / request changes with natural-language feedback.
- ✅ Approvals bound to exact artifact version IDs + hashes; changed artifact invalidates approval; tests cover this.
- ✅ Final YouTube publishing always explicit human approval; system actors rejected; upload hard-gates on current approval.
- ✅ Manual edit step with external change detection and preservation.

## Research & script
- ✅ Sources registry (source URLs stored with job; claims traceable to source IDs when provided).
- ✅ Claim statuses confirmed/unverified/contradiction; no sources → `unverified` (no fabricated citations).
- ✅ Structured scene JSON script; no filler prompts.
- ✅ OpenCode model selection: searchable Settings picker from `/api/opencode/models` (447 models), allowlist checkboxes + Use, active model status/warnings; live jobs require an explicit allowlisted `opencode.model` (no silent OpenCode default); model pinned in job snapshot and logged with elapsed/tool calls/tokens in checkpoints; shown in New Production modal, job list, and workspace header/stage details.
- ✅ Research budgets: `research.timeout_seconds` (default 120), `research.max_sources` (default 5, concurrent fetch with 15 s cap and 6000-char excerpts), tightened prompt (answer from sources/existing knowledge, no browsing); `opencode.allow_tools=false` all-deny session permissions; tool-call count budget; timeout/tool-budget violations interrupt + delete the OpenCode session (`ai_timeout`, `ai_tools_disabled`, `ai_tool_budget_exceeded`); live progress messages shown in running checkpoint.
- ✅ Live-verified model pinning and tool-disabled research/script on a temporary `groq/openai/gpt-oss-20b` allowlist, then reset to empty awaiting the user's choice.

## Assets
- ✅ Managed storage under data dir; provenance JSON; license default `unknown`, status `unverified` until user confirms/verifies.
- ✅ Checksum dedupe (unique checksum), atomic writes.
- ✅ Download manager with progress, retry/resume (HTTP Range tested), failure audit, `.part` preservation.
- ✅ yt-dlp available and used for supported URLs; >1 GB requires explicit confirmation.

## Voice
- ✅ Qwen3-TTS only via existing managed env; no packages installed; no cloud fallback.
- ✅ Only verified VoiceDesign parameters exposed (`text`, `language`, `instruct`); cached model only.
- ✅ Persona CRUD/test/duplicate/delete/default; sample review; full/scene narration; persona never auto-substituted.
- ✅ OOM/import/missing-python structured errors with guidance.

## Hyperframes / FFmpeg
- ✅ Hyperframes primary renderer; real CLI invocation; `@hf-progress`/`@hf-result` parsing; failure guidance.
- ✅ Manual editing never overwritten; external project changes detected via tree hash; project versions recorded (`manual_edit.json`).
- ✅ FFmpeg/FFprobe supporting operations (audio concat/mix, normalization, probing, verification).

## WhatsApp / Hermes
- ✅ Outbound notifications/reports via `hermes send` (non-blocking, failure audited).
- ✅ Inbound endpoint with sender allowlist, unified state, audit logging; commands status/jobs/approve/reject/changes.
- 📄 Hermes inbound plugin provided in `packaging/hermes-studio-bridge/`; requires user approval to install/enable (not installed silently).
- ⚠️ Live WhatsApp inbound round-trip pending plugin approval.

## YouTube
- ✅ OAuth connect/disconnect flow, token refresh, resumable upload, progress, post-upload verification, thumbnail upload, receipt, default `unlisted` configurable.
- ✅ Final approval bound to video + metadata + thumbnail versions; stale approval blocks upload.
- ✅ Without OAuth: explicit `setup_required` status and upload failure; never claims live success.
- ⚠️ Live OAuth/upload pending user choosing client secret and completing consent.

## Storage / DB / security
- ✅ SQLite migrations, FKs, indexes, WAL, transactions, backup (`VACUUM INTO`) and restore test.
- ✅ Secrets not in ordinary DB/logs; API redaction; token file 0600; secrets dir 0600.
- ✅ Atomic artifact operations (temp + rename); immutable artifact versions.
- ✅ Credential storage, path boundaries (`require_inside`, sanitize_filename), allowlist, approval verification, no shell interpolation, explicit subprocess args, loopback-only server, path traversal protection, audit logs.

## Documentation & testing
- ✅ README, ARCHITECTURE, TECHNICAL_SPECIFICATION, INTEGRATIONS, DATABASE_SCHEMA, WORKFLOW, SECURITY, DEVELOPMENT, INSTALLATION, TROUBLESHOOTING, ROADMAP, CHANGELOG.
- ✅ Verification record and this checklist; audit notes in `docs/audit/`.
- ✅ 32 automated tests pass: start job → research → checkpoint → script → checkpoint → close/restart → recover at correct stage → completed artifacts not regenerated; failure injection for quota, Hermes down, TTS OOM, Hyperframe fail, interrupted download, DB recovery, external Hyperframe edits; model-required/allowlist enforcement; OpenCode model payload, tool-disabled/tool-budget/timeout interrupt behavior against a fake OpenCode server.
- ⚠️ Interrupted upload resume path is implemented in YouTube client but live resume not exercised without OAuth; unit-level upload code paths are covered by compilation and simulated flow.
