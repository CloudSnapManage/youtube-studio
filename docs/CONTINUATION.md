# Continuation Notes — Next Session

Saved: 2026-12-22 (end of session). User is done for today and will provide the topic + details tomorrow for a full live run and review of the app's output.

## Tomorrow's goal

User will give a **topic + details**. Use the app itself (live mode) to produce the video end-to-end, then review the full process and output together (research → script → voice → narration → assets → Hyperframes render → metadata/thumbnail → final approval → upload if OAuth is ready).

## User feedback / issues to fix first

### 1. Model selection (priority)
- **Problem:** In a live run the app used **DeepSeek V4.1 Flash** (`AgentRouter-openai-gateway`, shown in the OpenCode pane in the user's screenshot) because `opencode.model` was empty, so OpenCode fell back to its default. The user does **not** want that model used to make videos; they want to choose which OpenCode models are allowed for studio/non-coding production work.
- **Requirement:** In Settings, let the user choose the model(s) from the models available in their OpenCode instance so unwanted / non-coding models cannot be used for video production.
- **Current state:** `GET /api/opencode/models` returns the available models (439 in the tested env; secrets sanitized). Settings has a free-text/datalist field for `opencode.model`; empty means OpenCode default. Job snapshot includes `opencode.model`, and `executors::opencode_json` passes it to `OpenCodeClient::create_session` when non-empty.
- **Implementation ideas:**
  - Replace/augment Settings field with a searchable dropdown populated from `/api/opencode/models` (refresh button), showing the currently selected model clearly.
  - Add an explicit allowlist/selection for studio models; optionally a blocklist for non-coding models; persist in settings (e.g., `opencode.model` + `opencode.allowed_models`).
  - Require an explicit model for live jobs (or warn/block if empty) so the OpenCode default is never silently used.
  - Show the model used in the job workspace/checkpoint; snapshot it per job; validate before each OpenCode call.
  - Consider per-stage model selection (research vs script vs metadata) if useful, but at minimum one studio model selection enforced everywhere.

### 2. Research is too slow / burns quota
- **Problem:** Research ran a long time with many web fetches/tool calls; the user's usage limit hit around 30% before research finished (screenshot showed Research running, attempt 5, OpenCode session at 52.7K tokens / 28%, repeated web fetches to omarchy.org / github / archlinux wiki).
- **Requirements/notes:** Research time budget is too long. Need to bound research time/tool usage and avoid burning quota on retries/loops.
- **Implementation ideas:**
  - Tighten research prompt: limit web fetches/tool calls, prefer user-provided source URLs, cap number of sources, stop early when enough claims are gathered, return JSON promptly.
  - Add research-specific budget settings (e.g., `research.timeout_seconds`, `research.max_sources` / `research.max_tool_calls`) and enforce abort/timeout so a stage doesn't run indefinitely or retry into the same loop.
  - Choose a faster/cheaper user-approved model for research (ties into #1).
  - Review why OpenCode retried (attempt 5) and whether the `opencode.timeout_seconds` (240 s) is actually bounding tool-loop time; check session cleanup/abort so failed attempts don't keep consuming quota.
  - Show elapsed time/token context in the workspace so long runs are visible.

## Current app state at end of session

- Daemon running on `127.0.0.1:47821` (data dir `~/.local/share/youtube-studio`); desktop app launched.
- `opencode.model` setting is empty (root cause of model fallback).
- Jobs:
  - `job_b3ea6cd97030478d9d5201754db4a51c` — "I Replaced My Entire Desktop Workflow With Omarchy Linux", **strict, live, landscape**, currently `waiting_approval` at `asset_review` (research/script/narration/assets progressed; review screenshot showed research attempt 5 with DeepSeek V4.1 Flash). Do not assume its output quality; re-run or review with the model fix.
  - `job_c8d9810e51134667aa3fa784f6284844` — "Why leaves change color in autumn", balanced/live, cancelled at upload after explicit `youtube_auth_required` failure (OAuth not connected). Artifacts preserved.
- Frontend fix committed (`78b253b`): Production Workspace polling no longer reloads/rebuilds DOM during media playback or while typing feedback; cache-busting added to `app.js`/`styles.css`.
- Tests: `cargo test --workspace` → 24 passed.
- Docs/verification committed; `.gitignore` present; git on `main` with commits `4e26cd5`, `4fe8ef5`, `78b253b`.

## Still blocked / pending user decisions

- **YouTube OAuth:** user must choose which Google OAuth client secret is for the channel and complete consent (redirect `http://127.0.0.1:47822/oauth2callback`). Live upload currently fails explicitly with `youtube_auth_required`.
- **Hermes inbound bridge plugin:** requires user approval to install/enable in `~/.hermes/plugins/`; outbound notifications work without it.
- **Qwen custom voice/clone:** not enabled; only cached VoiceDesign model exposed.

## Suggested order tomorrow

1. Implement model selection UI + enforcement (and make empty model unacceptable for live jobs).
2. Add research budget/time limits and tighten the research prompt to prevent long web-browsing loops/quota burn.
3. Ask user for topic + details, create live job with their chosen model, run the full process, review output with them, and fix issues found.


---

# Update — 2026-12-22 (later session: model selection + research budgets implemented)

## Done

- **Model selection (issue #1) — fixed.** Settings → OpenCode now has a searchable, provider-grouped list of all models from `/api/opencode/models` (447). Ticking models builds `opencode.allowed_models`; pressing **Use** (or choosing in the active dropdown) sets `opencode.model`. Live job creation requires an explicit valid model that is in a non-empty allowlist (`opencode_model_required` / `opencode_model_invalid` / `opencode_model_not_allowed`), never silently using OpenCode's default. New jobs pin the model in `settings_snapshot`; all AI stages validate and use it, log `model · elapsed · tool calls · tokens`, and the workspace/job list show it. Saving a selected model outside a non-empty allowlist is rejected, and validation happens before any setting write. Settings save now submits only changed keys.
- **Research time/quota budgets (issue #2) — fixed.** New settings `research.timeout_seconds` (default 120, 5–3600) and `research.max_sources` (default 5, 1–50). Prompt tightened (use fetched sources/existing knowledge; do not browse; strict JSON). Source fetch is concurrent with 15 s timeout and 6000-char excerpts. Sessions default to all-deny permissions (`opencode.allow_tools=false`); any tool call aborts (`ai_tools_disabled`); `opencode.max_tool_calls` bounds tools when enabled (`ai_tool_budget_exceeded`); timeouts yield `ai_timeout`. On violation/timeout the session is interrupted and deleted. Live progress (model, elapsed, tool calls) is written to the running checkpoint and shown in the workspace; checkpoint history is newest-first and the UI uses the latest checkpoint.
- **Other fixes:** Dashboard active-production count now excludes completed/cancelled jobs; resources include GPU via `read_resources_with_gpu`; job cards show pinned model; docs updated (README, INSTALLATION, INTEGRATIONS, TECHNICAL_SPECIFICATION, TROUBLESHOOTING, CHANGELOG, VERIFICATION, CHECKLIST).

## Verified

- `cargo test --workspace`: **32 passed, 0 failed** (added 4 OpenCode unit tests, 3 fake-server HTTP budget tests, 1 workflow model-selection test).
- Live via daemon with a *temporary* allowlist/model `groq/openai/gpt-oss-20b`: research completed in 21.8 s, 0 tool calls, 8 claims, tokens in 2902/out 725/reasoning 918; after approving research, script completed in 2.1 s, 5 scenes; job stopped at research_review/script_review and was cancelled preserving artifacts. Timeout smoke with `research.timeout_seconds=5` finished in 1.4 s.
- Headless Chromium/CDP test of Settings: model search, Use, allowlist, save, New Production modal warnings/blocking; Production Workspace header shows model chip.
- Settings were reset afterwards: `opencode.model=""`, `opencode.allowed_models=""`, `research.timeout_seconds=120`. **No studio model is selected yet.**

## Current state

- Daemon running on `127.0.0.1:47821`; data dir `~/.local/share/youtube-studio`. Debug binaries rebuilt (`target/debug/studio-daemon`, `target/debug/youtube-studio`). Headless Chromium CDP process on port 9333 was used for UI tests (not part of the app).
- Smoke jobs created today are cancelled: `job_679f3d73350747639f15831f8577e815` ("Why the ocean is salty") and `job_6df1ad69626944f0b52e6f5f0cb33819` ("Timeout smoke test for research budget"). They are test data; archive/delete if desired.
- `opencode.model` and `opencode.allowed_models` are empty, so live job creation is blocked until the user picks models in Settings → OpenCode. This is intentional (no silent model choice for the user).
- `research.timeout_seconds=120`, `research.max_sources=5`, `opencode.allow_tools=false`, `opencode.max_tool_calls=4`, `research.timeout=120`. `hermes.enabled` is true with target `whatsapp:Shrijan` from earlier setup.
- Frontend cache-busting is `?v=20261222c`.

## Remaining / next steps

1. User should open **Settings → OpenCode**, search and tick allowed models (press **Use** on the desired active model), and save. Live productions cannot start until then. Consider a fast/cheap model for research/script/metadata.
2. User provides topic + details; run a fresh live production with the chosen model (ideally with source URLs for traceable research), review output together.
3. Still blocked on user action: YouTube OAuth client-secret choice + consent; Hermes inbound bridge plugin installation approval (plugin remains uninstalled).
4. Qwen custom voice/clone still not enabled (only cached VoiceDesign model).
