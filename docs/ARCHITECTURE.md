# Architecture

## Process model

```
┌──────────────────────────┐        loopback HTTP (127.0.0.1:47821)        ┌───────────────────────────────┐
│  youtube-studio (Tauri)  │  ───────────────────────────────────────────▶ │  studio-daemon (Rust/axum)    │
│  tray + native window    │  ◀─────────────────────────────────────────── │  bearer token from api-token  │
└──────────────────────────┘                                               │                               │
        │ opens (or attaches to) daemon                                    │  Engine (workflow)            │
        │ spawns `studio-daemon serve` if none running                     │  ├─ job orchestration         │
        ▼                                                                  │  ├─ scheduler loop            │
┌──────────────────────────┐        serves static SPA                       │  ├─ recovery on startup       │
│  Chromium/WebKit window  │  ◀─────────────────────────────────────────── │  └─ notifications (Hermes)    │
│  frontend/ (HTML/CSS/JS) │                                               └───────────────┬───────────────┘
└──────────────────────────┘                                                               │
                                                                                           ▼
                                                          SQLite (WAL) + artifacts/ + projects/ + downloads/ + logs/
                                                                                           │
                          ┌────────────────────────────────────────────────────────────────┼────────────────────┐
                          ▼                            ▼                       ▼           ▼                    ▼
                   OpenCode (local HTTP)         Qwen3-TTS (Python)        Hyperframes   FFmpeg/yt-dlp       Hermes CLI
                   research/script/metadata      VoiceDesign TTS           render CLI    media/downloads     notifications
                                                                                           │
                                                                                           ▼
                                                                               YouTube Data API v3 (OAuth, resumable upload)
```

The **daemon owns all state and work**. Closing the desktop window hides it to the tray; the daemon keeps running. Quit sends `POST /api/shutdown` and waits for the daemon to exit. A separate daemon can also be managed with `studio-daemon serve|status|stop|open|token`.

## Workspace crates

| Crate | Responsibility |
| --- | --- |
| `crates/core` | Shared models, stage definitions and approval policy, config/paths, cron parsing, error type with structured code/message/guidance/retryable, utility helpers (IDs, hashing, filenames, time). |
| `crates/db` | SQLite access layer (`Mutex<Connection>`), schema migrations, defaults, CRUD for jobs/stages/checkpoints/artifacts/approvals/activity/settings/personas/assets/downloads/schedules/dependencies, backup via `VACUUM INTO`. |
| `crates/integrations` | Subprocess/HTTP integrations: OpenCode, Qwen3-TTS worker, Hyperframes CLI, FFmpeg, download manager/yt-dlp, Hermes, YouTube OAuth/upload, system dependency/resource diagnostics. |
| `crates/workflow` | Deterministic engine: job creation, stage runner, executors (live + simulated), approvals/invalidation, manual-edit handling, scheduler, recovery, notifications. |
| `crates/server` | `studio-daemon` binary: axum router, auth middleware, REST API, static frontend serving, CLI, logging, daemon.json, graceful shutdown. |
| `crates/desktop` | `youtube-studio` Tauri 2 tray shell: daemon discovery/spawn, window navigation with token, tray menu (Open Studio / Quit), close-to-tray. |
| `frontend/` | Dependency-free SPA served by the daemon (dashboard, production workspace, activity, assets, personas, scheduler, settings, diagnostics). |
| `python/` | Local helper scripts: `qwen_tts_worker.py` (stdin JSON → WAV files, structured errors) and `thumbnail.py` (Pillow thumbnail generator). |
| `packaging/` | Desktop entry, optional systemd user unit, local installer, optional Hermes inbound bridge plugin (not installed automatically). |

## Persistence layout

Under the data directory (`~/.local/share/youtube-studio` by default):

- `studio.db` (+ WAL/SHM) — all persistent state.
- `api-token` — 0600 bearer token.
- `daemon.json` — port/pid/token path for the desktop shell (0600).
- `artifacts/<job-id>/<artifact-id>/v<version>/<name>` — immutable artifact versions.
- `projects/<job-id>/v<version>/` — Hyperframes project copies (editable by the user).
- `downloads/` — in-progress `.part` files and completed downloads before ingestion.
- `samples/` — persona sample WAVs.
- `backups/` — DB backups.
- `logs/daemon.log` — daemon log.
- `secrets/` — YouTube OAuth token storage (not exposed via API).

## Execution flow

1. `POST /api/jobs` validates the request, resolves approval profile (sensitive → Strict), snapshots relevant settings, inserts the job and 24 `job_stages`, logs `job_created`, and spawns the job runner.
2. The engine walks stages in order. Each stage transitions `pending → running → completed` (or `skipped`, `failed`, `awaiting_approval`, `awaiting_manual`).
3. Before running a stage, the engine checks whether the stage is already completed with matching input/config hashes and no `force_rerun`; if so it is skipped (no regeneration). Otherwise it runs the executor.
4. Every stage writes a checkpoint (attempt, input/output refs, hashes, config snapshot, AI session ref, timing, logs, errors). Artifacts are written atomically and stored as immutable versions with SHA-256 hashes.
5. Review stages stop the job in `waiting_approval`. Approval records bind to the exact artifact versions/hashes. Request-changes/reject invalidates downstream state; reruns invalidate downstream completed stages and approvals.
6. `upload` requires a valid, current `final_publishing_approval` bound to current render/metadata/thumbnail versions; `publication_confirmation` verifies the upload and records a receipt.
7. On startup `Engine::start()` calls `recover_jobs()`: jobs left `running` have interrupted stages reset to `pending` (checkpoints/artifacts preserved) and are respawned; scheduler starts its polling loop and catches up missed runs once.

## Failure model

All errors are structured `StudioError { code, message, guidance, retryable }`. Failures are persisted on the stage (`error_code`, `error_message`, `guidance`, `retryable`) and job; retry re-runs the failed stage, rerun invalidates downstream work. Notification failures (e.g. Hermes down) are logged as warnings and never block the workflow. Integration failures (quota, TTS OOM, render failure, interrupted download/upload, missing deps) map to specific codes and actionable guidance.

## Security boundaries

- The HTTP server binds loopback only and every `/api/*` route except `/api/health` requires the bearer token (header, `x-studio-token`, or `?token=` for initial UI load). Static assets are public but contain no secrets.
- Untrusted URLs are validated (scheme/host), filenames sanitized, artifact paths stay under the data directory, and all subprocesses are spawned with explicit argument arrays (no shell interpolation).
- Secrets are not stored in ordinary settings tables or logs; the API strips/redacts secret values.
- Final publishing approval is always a human decision and is cryptographically bound to artifact versions/hashes.
