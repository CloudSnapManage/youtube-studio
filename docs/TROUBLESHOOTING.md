# Troubleshooting

## Daemon and UI

- **`studio-daemon` says address already in use** — another daemon is running on port 47821. Check `studio-daemon status`, or run on another port: `STUDIO_PORT=47900 STUDIO_DATA_DIR=/tmp/studio-test studio-daemon serve`.
- **UI shows 401/unauthorized** — the page needs the current bearer token. Run `studio-daemon open` or open `http://127.0.0.1:47821/?token=$(studio-daemon token)`. Tokens rotate only if you delete `<data-dir>/api-token` while the daemon is stopped.
- **Desktop app shows "Studio daemon is not running"** — ensure `studio-daemon` is in `PATH`, next to the app binary, or set `STUDIO_DAEMON_BIN`. Check `~/.local/share/youtube-studio/logs/daemon.log`.
- **Quit doesn't stop the daemon** — Quit posts `/api/shutdown`; if the daemon was started by systemd, systemd restarts it. Use `systemctl --user stop studio-daemon` or disable the unit.
- **Data directory** — default `~/.local/share/youtube-studio`; override with `STUDIO_DATA_DIR`. The token is in `api-token`, logs in `logs/daemon.log`.

## OpenCode (research / script / metadata)

- **`opencode_unavailable`** — no local OpenCode service found. Start OpenCode so `~/.config/opencode/service.json` exists and its URL responds.
- **`opencode_auth_failed`** — the service password in `~/.config/opencode/service.json` is stale; restart OpenCode.
- **`opencode_model_required`** — no studio model is selected. Open **Settings → OpenCode**, press **Use** on a trusted model (or search and tick models to build the allowlist, then pick one), and save. Live productions are blocked until a model is chosen; OpenCode's default is never used silently.
- **`opencode_model_not_allowed`** — the job's pinned model is not in the current `opencode.allowed_models` allowlist. Tick that model in Settings, choose a different allowed model for a new job, or clear the allowlist. Existing jobs keep the model pinned in their settings snapshot.
- **`ai_quota_exceeded`** — your OpenCode provider quota/rate limit was hit. Wait or switch `opencode.model` in Settings to a model with available quota. The stage is retryable.
- **`ai_timeout`** — the prompt exceeded its budget (`research.timeout_seconds` default 120 for research, `opencode.timeout_seconds` default 240 for script/metadata). The OpenCode session was interrupted and deleted. Retry, choose a faster model, or raise the timeout.
- **`ai_tools_disabled` / `ai_tool_budget_exceeded`** — the model attempted a tool call while `opencode.allow_tools=false` (default), or exceeded `opencode.max_tool_calls` when tools are enabled. Keep tools off and choose a model that follows the JSON-only prompt, or raise the tool budget deliberately. The session is interrupted.
- **A model call seems stuck / usage burning** — check the running checkpoint log in the Production Workspace: it shows the pinned model, elapsed seconds and tool-call count, and writes updates live. Sessions are aborted and deleted on timeout/tool-budget violations. Research now uses only the fetched source excerpts (capped by `research.max_sources`) and is told not to browse or call tools.
- **`opencode_upstream_error`** — transient provider/OpenCode error; retry the stage.
- **AI output not valid JSON** — the stage fails with a parse error and logs the reply; retry or adjust the OpenCode model. The prompts require strict JSON; no partial JSON is accepted.
- **Research shows claims as `unverified`** — no source URLs were supplied on job creation. Add sources and rerun research to get traceable claims; the studio does not fabricate citations.

## Qwen3-TTS / voice

- **`tts_python_missing`** — `qwen.python` points to a missing interpreter. Set it in Settings to `/home/shrijan/qwen3-tts-env/bin/python`.
- **`tts_import_failed`** — the Python environment is missing packages or has an incompatible version. Check with `/home/shrijan/qwen3-tts-env/bin/python -c "from qwen_tts import Qwen3TTSModel"`. The studio does not install packages or fall back to cloud TTS.
- **`tts_oom`** — GPU VRAM exhausted (the cached 1.7B VoiceDesign model needs roughly 4–5 GB; a 6 GB laptop GPU shared with desktop apps can run tight). Close other GPU apps (browser video, games, other ML) and retry. You can switch `qwen.device` to `cpu` (much slower) or `qwen.dtype` to `float16`.
- **`tts_gpu_unavailable`** — CUDA not visible to the environment; verify `nvidia-smi` and that torch sees CUDA.
- **Sample generation slow** — first load takes ~8 s and generation roughly real-time; 6 scenes can take 1–2 minutes. Stage progress and the worker timeout (`qwen.timeout_seconds`, default 600) apply.
- **Persona changed but narration used the old voice** — jobs snapshot the persona instruct/language at creation. Create a new job or rerun narration after updating the persona if you need the new settings.

## Hyperframes / render

- **`hyperframe_project_missing`** — the project directory under `projects/<job>/v<N>/` was deleted; rerun `hyperframe_prepare` (or restart from that stage).
- **`render_failed`** — the Hyperframes CLI exited non-zero. The error message includes the stderr tail. Run `hyperframes check <project-dir>` manually; common causes are missing media files, invalid composition timing, or browser capture issues. Retry is available.
- **Slow or GPU-contended render** — Hyperframes launches headless Chromium workers; reduce quality (`hyperframes.quality=draft`) or close other browser windows. `render.timeout_seconds` defaults to 900.
- **Manual edits overwritten?** — They should never be. Manual edits are made directly in `projects/<job>/v<N>/`; `complete_manual_edit` hashes the tree, records `manual_edit.json` (`changed_since_prepare`, prepare/current hashes) and re-renders from the edited project. If a rerun from `hyperframe_prepare` is explicitly requested, a new project version is generated (that is a new version, not an overwrite of the edited one).
- **External changes not detected** — the hash covers files in the project directory; ensure you edit the current version's project path shown in the workspace.

## Assets / downloads

- **Download failed** — the `.part` file is kept; click Retry to resume via HTTP Range. Servers without Range support restart from zero. The structured error includes the cause.
- **Download needs confirmation** — files over 1 GB require explicit `confirm_large` confirmation in the UI/API.
- **License unknown/unverified** — expected for discovered assets. Edit the asset in the Asset Library to declare a license (sets `user_declared`) or mark verified; attribution/source are shown from provenance. Unknown licenses are never assumed free.
- **Webpage URL downloaded as HTML** — prevented by validation: pages are inspected for media/metadata and rejected if they contain no relevant media; raw downloads reject non-media `Content-Type`. Use the extracted candidate media URL or let auto-discovery run with `asset_urls` empty.
- **Automatic discovery found nothing** — inspect `asset_plan.json` failures/candidates (Openverse availability, topic relevance, no media in provided pages). Failures are reported rather than fabricating assets.
- **Voice narration differs from reviewed sample / stops with model error** — the job pins the approved voice profile and exact model revision at creation; changing settings mid-job cannot alter it. If the cached model/revision is missing, the worker reports `tts_model_unavailable`/`tts_model_revision_mismatch` instead of downloading or switching. Create a new approved profile/job after restoring the model.
- **yt-dlp errors** — site changes or network restrictions; update yt-dlp. Only http/https URLs are accepted.

## Hermes / WhatsApp

- **Notifications not arriving** — set `hermes.enabled=true`, `hermes.target=whatsapp:<Name>` (list targets with `hermes send --list whatsapp`), and use **Diagnostics → Hermes test**. Diagnostics shows verified transport flags and bridge plugin state. Failures are logged as `hermes_notify_failed` and leave the workflow paused at its gate; they never advance approvals. Check the Hermes gateway is running.
- **Inbound commands ignored/rejected** — the optional bridge plugin must be installed and enabled (see `packaging/hermes-studio-bridge/README.md`), the sender must exactly match `STUDIO_HERMES_ALLOWED_SENDERS`/`hermes-bridge.json` and the daemon's `hermes.allowed_senders` (or fallback `hermes.target`). Canonical commands are `STATUS`/`JOBS`/`LIST`, `APPROVE [job] <stage>`, `REJECT [job] <stage> [reason]`, `FEEDBACK [job] <stage>: <text>`; stage/job must match the current pending human gate. Unauthorized/malformed/wrong-stage/duplicate commands are rejected without mutation and recorded in command history (`GET /api/hermes/commands`). Do not poll the Hermes bridge `/messages` endpoint directly; it drains the queue.
- **Plugin installation** — the studio never installs it silently; it requires your approval.

## YouTube

- **Dependency shows `setup_required`** — no OAuth client secret / token yet. Choose the Google Cloud project with YouTube Data API v3 enabled, download the installed-app client secret JSON, store it privately (0600), set `youtube.client_secret_path`, and use **Connect YouTube**. The redirect URI `http://127.0.0.1:47822/oauth2callback` must be allowed for the client.
- **Upload fails with `publishing_approval_invalid`** — there is no current final approval, or a bound artifact (render/metadata/thumbnail) changed after approval. Review and approve the final publishing gate again.
- **`upload`/`publication_confirmation` never claim live success without OAuth** — simulated mode receipts include `"simulated": true`; live uploads are verified after upload and saved in `upload_receipt.json`.
- **Quota exceeded** — YouTube Data API daily quota; wait until reset or use another project.

## Database / recovery

- **Daemon crashed mid-job** — restart it. On startup interrupted running stages reset to pending, completed checkpoints/artifacts are preserved, and the job resumes; the event `job_recovered` is logged.
- **DB corrupt / restore backup** — stop the daemon, replace `<data-dir>/studio.db` (and remove `-wal`/`-shm`) with a backup from `backups/` created via Diagnostics → Backup. Restart.
- **Cleanup** — Diagnostics → Cleanup removes abandoned temp/download data; it does not delete job artifacts or completed checkpoints.
- **Scheduler missed runs** — a persisted schedule whose `next_run_at` is in the past is caught up once on daemon start (`catch_up`), logged as `schedule_missed_run_recovered`, and advanced to the next future occurrence; repeated ticks do not create a backlog.

## Diagnostics checklist

Open **Diagnostics** and press **Refresh**: ffmpeg, ffprobe, yt-dlp, hyperframes, hermes, opencode, qwen3-tts, hermes_whatsapp, youtube, gpu. Check **Resources** for memory/GPU usage and the daemon log path for details.
