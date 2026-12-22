# Verification Record

Date: 2026-12-22. Environment: Linux (Wayland), Rust 1.100.1, ffmpeg n9.1, yt-dlp 2026.12.12, hyperframes 0.10.51, hermes 0.23.5, opencode 2.5.1, Qwen3-TTS env Python 3.12.14 (`qwen-tts` 0.1.1, torch 2.16.0, transformers 4.57.3), NVIDIA RTX 4050 Laptop GPU 6 GB.

## Automated tests

Command: `cargo test --workspace` — **all 32 tests pass** (0 failed). (Earlier session: 24 tests; this patch adds 4 OpenCode unit tests, 3 OpenCode HTTP budget tests, and 1 workflow model-selection test.)

| Suite | Tests | Covers |
| --- | --- | --- |
| `studio-core` | 11 | 24-stage list, final approval always human, sensitive → strict, cron next-run (interval, hour skip, daily_at_time, weekday, invalid expr), filename sanitization/path traversal, JSON extraction |
| `studio-db` | 3 | migrations + defaults + seeded persona, settings roundtrip, persistence across reopen (WAL) and `VACUUM INTO` backup restore |
| `studio-integrations` unit | 5 | OpenCode error classification (429/quota, 401/403, 5xx, 404, structured quota errors), `provider/model` validation (including nested IDs like `openrouter/vendor/model` and `cloudflare-workers-ai/@cf/...`), allowlist list parsing/normalization, distinct tool-call counting after the user message timestamp, token summarization |
| `studio-integrations` failure injection | 3 | TTS OOM via structured result and stderr, missing interpreter guidance; Hyperframes render failure with `@hf-progress` parsing and missing project; interrupted download resume via HTTP Range with checksum verification |
| `studio-integrations` OpenCode HTTP budget | 3 | Fake OpenCode server: session created with explicit `model: {providerID, id}` and all-deny permissions; reply parsing + token metadata; tool call with tools disabled → `ai_tools_disabled` + interrupt; 2 tool calls vs budget 1 → `ai_tool_budget_exceeded` + interrupt; silent model → `ai_timeout` within ~1 s + interrupt |
| `studio-workflow` pipeline | 7 | Live job creation rejects empty model (`opencode_model_required`) and non-allowlisted model (`opencode_model_not_allowed`) without persisting a job; simulated job snapshots the configured model; full simulated pipeline → final human gate → approve → completed (receipt `unlisted`), system actor rejected; restart recovery without regenerating completed artifacts (research stable across restart, crash at script_review recovered, script checkpoint count 1, `job_recovered` audited); approval invalidation on new bound artifact version; manual edit preserved + `changed_since_prepare` + hash change; Hermes down completes workflow + `hermes_notify_failed`; sensitive escalation + review skip blocked + final approval/upload not skippable + scheduler missed-run caught up once with no backlog storm |

## Live verification (real daemon, default port/data dir)

Daemon: `./target/debug/studio-daemon serve` on `127.0.0.1:47821`, data dir `~/.local/share/youtube-studio`.

| Check | Result |
| --- | --- |
| `/api/health` | `ok: true`, version `0.1.0`, loopback port 47821 |
| Diagnostics refresh | ffmpeg ok, ffprobe ok, yt-dlp ok, hyperframes ok (0.10.51), hermes ok (0.23.5), opencode ok (2.5.1), qwen3-tts ok (Python 3.12.14), hermes_whatsapp ok (`whatsapp:Shrijan`), gpu ok (RTX 4050 Laptop), youtube `setup_required` (no OAuth configured yet) |
| OpenCode models | 439 models listed via local service; secrets sanitized |
| Qwen3-TTS sample | `POST /api/personas/persona_calm_curator/sample` → WAV generated locally in 17.9 s (14.4 s audio), sample path saved |
| Hyperframes direct render | `hyperframes render <smoke project> --output /tmp/opencode/hf-live.mp4 --resolution landscape --fps 30 --quality draft --format mp4` → 1920×1080 H.264/AAC, 12.0 s, 1.3 MB in 4.4 s; `@hf-progress`/`@hf-result` emitted |
| Live end-to-end job | Job `job_c8d9810e51134667aa3fa784f6284844` ("Why leaves change color in autumn", Balanced, live, landscape) created via API. Research completed live via OpenCode (claims marked `unverified` with no sources), approved; script produced 6 scenes via OpenCode, approved; voice sample + 6-scene narration synthesized locally (narration.wav 12.4 MB); assets planned/acquired; media prepared; Hyperframes project generated; render produced 64.7 s 1920×1080 H.264/AAC `render.mp4` (11.2 MB); render approved; manual edit completed with no changes (hash unchanged); metadata generated via OpenCode; thumbnail generated (Pillow PNG 66 KB); job stopped at `final_publishing_approval` (`waiting_approval`) awaiting explicit human approval. Final approval was then granted in the desktop UI (`local-user`), at which point `upload` started and failed explicitly with `youtube_auth_required` ("YouTube is not connected yet") and actionable OAuth guidance — it did not claim success. The job was subsequently cancelled from the UI with checkpoints/artifacts preserved. |
| Simulated full pipeline | Earlier smoke job on isolated port 47900 (`job_653a75da65c84a698294caf5b7acbc46`, Autonomous, simulated): ran all stages, stopped at final gate, approving ran upload + confirmation → job completed with `youtube_video_id` `SIMULATED-...`; 22 artifacts, 8 approvals recorded. |
| Headless UI | Chromium screenshots of dashboard and job workspace verified rendering (`/tmp/opencode/ui-dashboard.png`, `/tmp/opencode/ui-job.png`). |
| Desktop app (Tauri) | `youtube-studio` launched on Wayland/Hyprland, attached to the running daemon, rendered the current UI (Dashboard and Production Workspace), and appears in `hyprctl clients` as `youtube-studio` with tray support (libayatana-appindicator loaded). |

## Not verified live (requires user action)

- **YouTube OAuth consent + real upload**: blocked on user choosing the Google OAuth client secret and granting consent. The upload stage fails explicitly without a valid token; no live upload has been claimed.
- **WhatsApp inbound round-trip**: blocked on user approval to install the Hermes bridge plugin (`packaging/hermes-studio-bridge/`). Outbound Hermes transport is present and diagnostics/targets work; the live job ran with `hermes.enabled=false`.
- **Qwen custom voice/clone**: only VoiceDesign is cached and exposed; no additional model downloads performed.

## Known non-blocking warnings

- Cargo unused dependency/field warnings (`thiserror` in studio-core workspace, unused `license`/`authors` metadata, a few unused imports/variables in engine/executors/integrations). No compile errors.
- `hermes send` outbound was not exercised live against WhatsApp to avoid sending unsolicited messages; transport and target listing verified.

## Patch verification — OpenCode model selection & research budgets (2026-12-22, later session)

Environment: daemon `./target/debug/studio-daemon serve` on `127.0.0.1:47821`, OpenCode 2.5.1 at local service; temporary verification settings were used and then reset to empty (`opencode.model=""`, `opencode.allowed_models=""`).

| Check | Result |
| --- | --- |
| `cargo test --workspace` | **32 passed, 0 failed** (see table above) |
| OpenCode model payload (live) | `POST /api/session` with `model: {"providerID":"groq","id":"openai/gpt-oss-20b"}` and all-deny permissions echoed `model: {id: "openai/gpt-oss-20b", providerID: "groq", variant: "default"}`; tiny JSON prompt returned `{"ok":true,"studio":"smoke"}` in ~5 s, 0 tools |
| Settings validation via API | Mismatched active model vs allowlist → HTTP 400; invalid allowlist entry → HTTP 400; `research.timeout_seconds=2` → HTTP 400; valid save normalized allowlist to `groq/openai/gpt-oss-20b,openrouter/vendor/model-b`; invalid requests changed no settings |
| Live research with budgets | Job `job_679f3d73350747639f15831f8577e815` ("Why the ocean is salty", strict, live) with temporary allowlist `groq/openai/gpt-oss-20b` → snapshot pinned model; Wikipedia source fetched (S1); research completed in **21.8 s**, **0 tool calls**, 8 claims, tokens in 2902 / out 725 / reasoning 918; checkpoint log: `Research generated via OpenCode with 8 claims (model groq/openai/gpt-oss-20b · 21.8s · 0 tool call(s) · tokens: in 2902, out 725, reasoning 918)`; job stopped at `research_review`; progress went 10 → 30 → 31…40% during the call |
| Live script with pinned model | After approving research_review, script completed in **2.1 s**, 0 tool calls, 5 scenes (all 12 s), tokens in 3647 / out 766 / reasoning 829; checkpoint log: `Script generated via OpenCode with 5 scenes (model groq/openai/gpt-oss-20b · 2.1s · 0 tool call(s) · tokens: ...)`; job stopped at `script_review`, then cancelled preserving artifacts/checkpoints |
| Timeout budget smoke | Second job with `research.timeout_seconds=5` completed research in 1.4 s under budget (real timeout/interrupt path covered by the fake-server test); job cancelled; `opencode.model` set by this run was `groq/openai/gpt-oss-20b` (session list confirmed) |
| Settings reset | `opencode.model=""`, `opencode.allowed_models=""`, `research.timeout_seconds=120` restored; no studio model chosen (awaiting user's choice in Settings) |
| UI (headless Chromium + CDP) | Settings → OpenCode shows 447 models in provider groups, search `gpt-oss-20b` → 3 matches; pressing **Use** on `groq/openai/gpt-oss-20b` set allowlist + active select + ok banner; Save persisted `opencode.model=groq/openai/gpt-oss-20b`, `opencode.allowed_models=groq/openai/gpt-oss-20b`, toast "Saved 31 settings"; reset via API afterwards. New Production modal: without model → warn banner and submit blocked with toast; with model → ok banner "Live AI stages use groq/openai/gpt-oss-20b"; simulated note switches correctly. Production Workspace header shows `AI GROQ/OPENAI/GPT-OSS-20B` chip; dashboard/finished/activity/diagnostics screenshots captured and inspected |
| Overview / resources fixes | `/api/overview` now reports active 0 / total 3 / `cancelled: 3` (matches UI); resources include GPU `NVIDIA GeForce RTX 4050 Laptop GPU` with VRAM/utilization after restart |
| Docs | README, INSTALLATION, INTEGRATIONS, TECHNICAL_SPECIFICATION, TROUBLESHOOTING, CHANGELOG, VERIFICATION, CHECKLIST, CONTINUATION updated |
