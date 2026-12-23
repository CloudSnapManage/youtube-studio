# Post-Testing Engineering Report

Date: 2026-12-22
Project: `youtube-studio` (`main` base `9d91b6d`, auditing/remediation changes uncommitted)
Issue inventory and root causes: `docs/POST_TESTING_ENGINEERING_AUDIT.md`
Status vocabulary: **FIXED AND VERIFIED**, **FIXED BUT NOT FULLY VERIFIED**, **NOT REPRODUCED**, **PARTIALLY RESOLVED**, **UNRESOLVED**

## 1. Executive Summary

The post-testing audit reproduced substantive defects across all six requested areas: native controls and modal/focus behavior in the UI, missing asset auto-discovery and unsafe webpage downloads, drift between reviewed voice samples and narration, spoofable/loose Hermes inbound commands, live-settings drift and test-run/production namespace collision, and validation/diagnostics gaps.

All identified code defects were remediated in place with additive schema migrations and regression tests. Verification executed against an isolated daemon (port `47841`), headless Chromium, a copy of the live database, and the real cached Qwen3-TTS model produced:

- `cargo test --workspace`: **43 passed, 0 failed**.
- Hermes bridge plugin tests: **8/8 passed**.
- Isolated daemon/API Hermes security + workflow smoke: **45/45 checks passed**.
- Headless Chromium UI checks: **all 24 checks passed** (theme/native controls, focus, settings deep links, route aliases, render races, modal focus trap/Escape/restore, voice profile display, asset attribution/license display, test-run labels).
- Real Qwen3-TTS smoke: 3 fresh paragraphs synthesized with the pinned cached model/revision, non-silent 24 kHz mono WAVs, exact per-segment `generation_config`; uncached model returned `tts_model_unavailable` without fallback.
- Existing live DB copy migrated cleanly (`0002`, `0003`) with all rows preserved; live user data was not mutated.

Three external-action items remain blocked on explicit user authorization and are reported as `UNRESOLVED`, not claimed: installing/enabling the Hermes inbound plugin for a live WhatsApp round-trip, YouTube OAuth consent/live upload, and optional Qwen custom-voice/clone model downloads. The app is ready for an explicit user-selected OpenCode model and live production run.

## 2. Scope, Constraints and Data Preservation

Scope:
1. UI/navigation/theme/accessibility consistency.
2. Asset discovery, validation, downloading, provenance/licensing and failure reporting.
3. Persistent approved voice/narration consistency and per-segment generation config.
4. Hermes/WhatsApp + OpenCode orchestration and deterministic command safety.
5. Workflow state, checkpoints, settings snapshotting and test/live isolation.
6. Settings validation, diagnostics and release readiness.

Constraints honored:
- No destructive reset/deletion/overwrite of `~/.local/share/youtube-studio` data or artifacts.
- No credential/secret logging or exposure; tokens/API keys were never printed.
- No outbound live WhatsApp messages or unsolicited notifications sent.
- No Hermes config/plugin mutation without approval; packaged plugin left uninstalled.
- No unapproved large (>1 GiB) asset transfers or Qwen custom-voice downloads.
- No live OpenCode model calls made without an explicit user-selected allowed model in final settings; isolated simulated mode used for API/UI verification.
- Live data remained on the old running daemon; all new-code runtime checks used temporary data directories and loopback ports.

## 3. Baseline and Reproduction Evidence

Baseline at `9d91b6d`:
- Root `color-scheme: normal`; focused inputs had no visible outline; New Production modal opened with focus outside it and Escape did not close it; renderers wrote directly into shared `#view` before stale-response guards.
- `asset_discovery` only wrote `asset_plan.json`; empty `asset_urls` produced no search/download; webpage URLs were saved as raw HTML assets; Openverse metadata/license/creator/provenance was absent; HTML `Content-Type` was not validated before writing.
- Voice stages read live `qwen.*` settings rather than job-pinned config; `VoicePersona` lacked provider/model revision/speaker/reference/dialect/speed/seed/approval/reproducibility; narration manifest lacked per-segment generation config; worker lacked pinned model/revision preflight.
- Hermes sender allowlist used substring matching (`whatsapp:Evil whatsapp:Shrijan x` and `notShrijan` accepted); `FEEDBACK` was unsupported; stage/job validation was loose; duplicate commands had no message-ID/idempotency history; actors were double-prefixed (`whatsapp:whatsapp:Shrijan`); bridge plugin did not consume all command-shaped messages.
- Simulated runs used the same artifact/project/tmp namespaces as live jobs; stage settings read live values; notifications could be described as continuing while the job was paused.
- Settings validation omitted several voice/Hermes/sensitive keys; diagnostics did not report installed Hermes transport capabilities or inbound plugin state.

Detailed reproduction output is retained in `docs/POST_TESTING_ENGINEERING_AUDIT.md`.

## 4. Root Cause Summary

1. **Incomplete implementation, not isolated regressions:** asset stage was a planning stub; voice personas were simple descriptive records; inbound commands were a small ad-hoc parser; modal/native control styling was not tokenized.
2. **Missing persistent schema:** no voice profile fields, download/asset provenance/license fields, inbound command/idempotency table, or explicit test-run paths.
3. **Live-settings reads bypassed the job snapshot:** stages changed behavior if settings changed mid-job.
4. **Trust and validation gaps:** substring sender allowlist, fail-open plugin handling of malformed commands, no HTTP content-type validation for downloads, partial settings validation.
5. **Shared mutable DOM during async rendering:** renderers bound/queried global IDs before destination ownership was checked.
6. **No approval-command validation layer:** parser did not enforce canonical grammar plus job/stage/human-gate/artifact-binding/idempotency before state mutation.

## 5. Remediation Summary

- **Schema/domain (`crates/core`, `crates/db`):** added `VoiceProfile`/persona profile fields, `HermesCommandRecord`, download `source`/`metadata`/`license`/`license_status`; additive migrations `0002_voice_profiles_hermes_commands` and `0003_download_metadata`; mode-aware path helpers (`artifacts/test-runs`, `projects/test-runs`, `tmp/jobs/test-runs`).
- **Assets (`crates/integrations/src/assets.rs`, workflow executors):** strict URL/content-type validation, HTML/OpenGraph media+metadata extraction and relative URL resolution, empty-page rejection, Openverse search when `asset_urls` empty, candidate/license/provenance evaluation, failure recording in `asset_plan.json`, checksum dedupe, HTTP `Content-Length`/yt-dlp preflight for >1 GiB confirmation, provenance/license/attribution propagation into downloads and assets, and failure reporting without fabricated assets.
- **Voice (`crates/integrations/src/qwen.rs`, `python/qwen_tts_worker.py`, executors):** persistent approved profile with pinned model revision, job snapshot `voice_profile`, `effective_voice_profile()`/`effective_settings()` resolution, worker preflight (no silent download/fallback; explicit mismatch/unavailable errors), FFmpeg `atempo` speed application, per-file `generation_config` and manifest persistence, simulated narration metadata.
- **Hermes (`crates/server/src/api.rs`, `crates/server/src/state.rs`, integrations/bridge):** exact normalized sender allowlist with HTTP 403 for unauthorized, strict canonical parser (`STATUS`/`JOBS`/`LIST`, `APPROVE [job] <stage>`, `REJECT [job] <stage> [reason]`, `FEEDBACK [job] <stage>: <text>`), job/stage/current-gate/artifact-version checks, `hermes_commands` persisted history and `message_id` duplicate replay, proper actor normalization, approval history on decisions, `REJECT` cancellation (`review_rejected`), `FEEDBACK` regeneration to same gate, explicit-only `reply_to` outbound delivery, diagnostics capability inspection, bridge plugin command consumption and 8 unit tests.
- **Workflow/state (`crates/workflow`):** full settings + voice profile pinned at creation, settings drift immunity, simulated job isolation/labeling, failed notification leaves gate paused with corrected messaging, legacy persona auto-approval/pinning support, tests for isolation/snapshot/notification behavior.
- **UI (`frontend`):** dark `color-scheme`, shared select/option/input/autofill/disabled/focus-visible tokens, modal `role=dialog`/`aria-modal`/initial focus/focus trap/Escape/restore-focus/scroll containment, detached view-pane render ownership, `#/configuration` and `#/tools` aliases, settings section nav + `#/settings/<anchor>` scrolling after mount, test-run banner/chips, asset license/attribution/source display, full voice profile display/approve/edit/sample modal, Hermes capability lines in diagnostics, new-job asset hints.

## 6. UI, Navigation and Theme

Evidence:
- Headless Chromium computed styles: `color-scheme: dark`; background/input/select dark tokens; option non-white; zero detected white-on-white text pairs in Settings; keyboard focus visible outline (`outline-style`/width non-zero).
- `#/settings` exposes 7 section links; `#/settings/qwen` activates the `qwen` nav item and scrolls `#set-qwen` into view after pane mount (fix verified after moving scroll to post-mount `requestAnimationFrame`).
- `#/configuration` renders Settings (`#st-save` present); `#/tools` renders Diagnostics with active `diagnostics` nav and Hermes capability lines.
- Render races: delayed settings→assets and activity→settings transitions keep destination content and active nav.
- Modal: `role=dialog`, `aria-modal=true`, initial focus inside; 25 Tab presses stay inside; Escape closes and restores focus to `#new-job-btn`.
- Test-run job workspace/API show `TEST RUN (simulated)` / `[TEST RUN]` banner and chip; assets view shows downloaded fixture's license, attribution and source in both asset card and downloads table.
- `node --check frontend/app.js` passes; cache-bust version updated in `frontend/index.html` (`20261222g`).

Status nuance: hover/selected/disabled styling and narrow/mobile breakpoints were not exercised across every view; core theme/native controls/focus/modal/routes/render ownership were executed.

## 7. Asset Discovery, Validation and Acquisition

Evidence:
- `crates/integrations/tests/assets_discovery.rs` (3 tests passing):
  - HTML/OpenGraph extraction captures title/creator/license/attribution and rejects HTML pages containing no relevant media.
  - HTTP download validates MIME (rejects HTML/unsupported types), preserves provenance/license/attribution, and enforces >1 GiB confirmation from declared size without transferring bytes.
  - Mock Openverse (via `STUDIO_OPENVERSE_API_URL`) discovery captures license/creator/provider metadata and reports provider/search failures.
- Workflow asset stages inspect explicit URLs, trigger automatic Openverse discovery on empty `asset_urls`, evaluate/download candidates, reuse library assets, and record candidate/failure details in `asset_plan.json`; unknown licenses remain `unverified`.
- Headless UI appended a local fixture image with user-supplied `CC BY 4.0`; asset card and downloads row displayed license, attribution and source URL.
- Real provider probe confirmed Openverse API reachable and returns metadata; live web download/discovery was not run end-to-end to avoid uncontrolled network/storage.

Limitations reported honestly: no actual >1 GiB transfer was executed (confirmation/header logic tested); live remote Openverse relevance/rate limits and arbitrary website HTML structures vary and were exercised through controlled mock/fixture, not a broad live crawl.

## 8. Voice and Narration Consistency

Evidence:
- `VoiceProfile` is pinned into `settings_snapshot["voice_profile"]` at job creation; `settings_snapshot` + voice profile drift-immunity and legacy persona pinning/approval covered by `studio-workflow` pipeline tests. Every voice stage resolves `effective_voice_profile()` and profile-based Qwen synthesis; `voice_selection` and narration manifest persist the profile.
- Real cached-model smoke (`python/qwen_tts_worker.py`, `/tmp/opencode/tts-smoke`): 3 fresh paragraphs synthesized in 43.2 s (load ~7 s), all `pcm_s16le`, 24 kHz, mono, durations 16.55 s / 10.61 s / 8.62 s, mean volume −22.2/−23.5/−20.6 dB (non-silent). Every file's `generation_config` matched provider `qwen_tts`, model `Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign`, cached revision `5ecdb67327fd37bb2e042aab12ff7391903235d3`, segment text/id, language, instruct, speed 1.05 + `speed_applied: true`, seed 42, greedy decoding, approved_by, supported params and reproducibility.
- Revision mismatch test initially returned structured `tts_model_revision_mismatch` before synthesis (catching a stale trailing character in the pinned revision as designed). Unavailable model smoke returned structured `tts_model_unavailable` without download/fallback.
- Voice Personas UI displays model/provider/approved profile/reproducibility/model revision and supports approve/edit/sample actions.
- Full live daemon voice stages (GPU sample + narration through engine) were not re-run concurrently/end-to-end during remediation; worker, integration, workflow snapshot and API profile layers were verified separately.

## 9. Hermes/WhatsApp Orchestration

Evidence:
- Hermes remains transport-only (`hermes send` outbound; optional inbound bridge); deterministic commands are parsed/authorized/executed by Rust daemon; no OpenCode call occurs in inbound command path.
- **45/45 isolated smoke checks** on port `47841` with simulated job:
  - Spoofed sender (`whatsapp:Evil whatsapp:Shrijan x`) → HTTP 403, no mutation; bad bearer → 401; sender allowlist exact (unit tests too).
  - Malformed/unknown commands rejected with no workflow mutation; commands on cancelled job rejected.
  - `STATUS`/`JOBS`/`LIST` return job state with `[TEST RUN]` labeling.
  - Wrong stage and unknown job rejected.
  - `APPROVE` advances only the current gate; duplicate `message_id` replay returns recorded reply without approving the next gate.
  - `FEEDBACK` regenerates producing stage (script v2) and returns to same review gate.
  - `REJECT` records approval history and cancels job with `review_rejected`.
  - Persisted `hermes_commands` history includes unauthorized/malformed/approved outcomes; actors normalized (`whatsapp:Shrijan`, not doubled); no `${sender}` outbound fallback unless explicit `reply_to`.
  - Diagnostics exposes `hermes_capabilities`; sessions isolated.
- Failed notification test proves workflow remains paused at approval gate (`hermes_notify_failed`); notifications never act as approvals.
- Bridge plugin `python3 packaging/hermes-studio-bridge/test_bridge.py -v`: 8/8 pass, verifying command-shape consumption, plain-chat passthrough, exact sender matching, bearer loopback transport, empty `reply_to`, and daemon error never falling through to Hermes LLM.
- Diagnostics capability inspection verified against installed Hermes v0.23.5: CLI/version and send transport flags detected; bridge plugin correctly reported not installed (no user config mutated).

Status nuance: live WhatsApp inbound round-trip remains blocked because the plugin is not installed in `~/.hermes/plugins`; package/API/orchestration are verified locally without sending live messages.

## 10. Workflow State, Test Isolation and Approvals

Evidence:
- `crates/workflow/tests/pipeline.rs` now 10 passing tests, adding:
  - simulated jobs isolated under test-run namespaces and labeled;
  - job settings snapshot pins operational config and full voice profile, immune to live settings changes;
  - failed notification leaves approval gate paused.
- Existing tests still pass: live jobs require explicit allowed OpenCode model; full simulated pipeline stops at final human gate and completes with simulated receipt; system actor rejected; restart recovery reuses completed research/script without regeneration; approval invalidation when bound artifact changes; manual edit detection/preservation; Hermes down completes + audited; sensitive→Strict escalation and final gate non-skippable; scheduler missed-run caught up once.
- Engine authoritative over API/UI/WhatsApp; simulated and live jobs have separate artifact/project/tmp namespaces and job-scoped approvals; final publishing approval remains always human and version/hash-bound.
- Reject/request-changes/feedback semantics verified via engine tests and inbound smoke.

## 11. Settings, Diagnostics and Security

- Settings validation extended for `qwen.model` syntax, `qwen.device` (including `cuda:N`), `qwen.python` existing file, `qwen.dtype`, `hermes.bin`, `hermes.target`, `hermes.allowed_senders` token syntax, `sensitive.keywords`, `assets.confirm_large_bytes`, and existing OpenCode allowlist/model/research budget checks; validation runs before writes.
- Diagnostics/status expose structured `hermes_capabilities` (`installed`, version, verified `send --help` flags, transport/list support, inbound bridge plugin install state, notes); UI Diagnostics displays Hermes/WhatsApp capability lines.
- Security controls preserved: loopback bearer auth, 0600 token, no secret logging, path-bound artifact/asset serving, explicit argv subprocess execution, content-type validation for downloads, unknown-license preservation, exact sender matching, no silent model/voice fallback, large-download confirmation.
- No real secret/token values appear in logs, docs, or this report.

## 12. Automated Test Evidence

| Suite | Result | Coverage added/confirmed |
| --- | --- | --- |
| `studio-core` unit | 11 passed | stages, approval policy, sensitive escalation, cron, paths/sanitization, JSON extraction |
| `studio-db` unit | 3 passed | migrations/defaults/seeded persona, settings roundtrip, reopen/backup persistence |
| `studio-integrations` unit | 7 passed | OpenCode errors/model refs/allowlists/tool counting, plus integration helpers |
| `studio-integrations` `assets_discovery` | 3 passed | HTML metadata/license & empty-page rejection; MIME/provenance/>1 GiB confirmation; mock Openverse metadata/failure reporting |
| `studio-integrations` `failures` | 3 passed | TTS OOM, Hyperframes failure/missing project, HTTP Range resume + checksum |
| `studio-integrations` `opencode_budget` | 3 passed | explicit model/all-deny, tools disabled/budget abort, timeout interrupt |
| `studio-server` unit | 3 passed | Hermes parser grammar + exact sender allowlist |
| `studio-workflow` pipeline | 10 passed | isolation/labeling, snapshot/voice-profile drift immunity, failed notification pause + 7 existing workflow/approval/recovery tests |
| `youtube-studio` desktop / doc-tests | 0 | compile/check only |
| **Total `cargo test --workspace`** | **43 passed, 0 failed** | |
| Bridge plugin unittest | **8 passed** | deterministic bridge security/transport |
| `cargo check --workspace` | exit 0 | warnings only, no errors |
| `cargo clippy --workspace --all-targets` | exit 0 | warnings only (existing imports/workspace metadata plus minor style lints) |
| Python `py_compile`, JS `node --check` | pass | worker/bridge/frontend syntax |

`cargo fmt --check` still reports workspace formatting diffs (including pre-existing files); global auto-format was intentionally avoided to keep the diff scoped. No tests were claimed passed without execution.

## 13. Browser, API and Real Runtime Verification

- **Headless Chromium CDP** against isolated daemon `127.0.0.1:47841` with cache disabled: all 24 scripted checks passed (theme, native select/option/input tokens, no white-on-white, focus-visible outline, settings nav/sections, anchor deep-link, route aliases, diagnostics capabilities, two render races, modal role/aria/focus trap/Escape/restore, persona profile fields, asset fixture download attribution/license/source + downloads table, job test-run banner/chip).
- **Isolated daemon smoke** `/tmp/opencode/smoke_hermes.py`: 45/45 checks passed as summarized in §9.
- **Real cached Qwen TTS smoke**: passed with audio stream/duration/volume and per-segment config inspection (§8).
- **Live DB migration copy**: passed with existing row counts preserved (§15).
- Live daemon at `127.0.0.1:47821` and user data were left untouched; isolated test daemons/fixtures were temporary under `/tmp/opencode`.

## 14. Per-Issue Status Matrix

| # | Issue | Status | Evidence / Qualification |
| --- | --- | --- | --- |
| 1 | Settings/Configuration/Tools route inconsistency & missing section nav | **FIXED AND VERIFIED** | Chromium alias routes + 7-section settings nav + `#/settings/qwen` deep link scroll/active |
| 2 | Dark theme native select/option/input/white-on-white text | **FIXED AND VERIFIED** | Computed `color-scheme: dark`, dark control tokens, zero white-on-white pairs, screenshot |
| 3 | Focus-visible/hover/selected/disabled state coverage | **FIXED BUT NOT FULLY VERIFIED** | Keyboard focus-visible outline verified; hover/selected/disabled CSS tokens code-reviewed, not individually browser-exercised across every control |
| 4 | Modal focus trap/Escape/restore-focus/scroll containment | **FIXED AND VERIFIED** | 25-tab trap, Escape closes, focus restored, role/aria verified; scroll containment CSS |
| 5 | Stale async renderer races/navigation glitches | **FIXED AND VERIFIED** | Detached pane ownership; two delayed route-race checks kept correct content/nav |
| 6 | Responsive/narrow viewport route behavior | **FIXED BUT NOT FULLY VERIFIED** | CSS responsive rules and route/render fixes verified at 1440×1000; not exhaustively tested across mobile/tablet widths |
| 7 | Distinguish source URLs vs asset URLs; inspect webpages for relevant media | **FIXED AND VERIFIED** | HTML extraction/relative URL/empty-page rejection tests; workflow path uses inspect candidates |
| 8 | Empty `asset_urls` triggers automatic discovery/evaluation/download + reports failures | **FIXED AND VERIFIED** | Mock Openverse discovery + failure manifest tests; workflow asset stage wired; real provider metadata probe; live broad crawl not run |
| 9 | Direct download MIME validation, provenance/license/attribution, size confirmation >1 GiB | **FIXED AND VERIFIED** | Fixture/mock tests + UI asset/download display; no >1 GiB bytes transferred by design |
| 10 | Unknown licensing never invented/assumed free | **FIXED AND VERIFIED** | Unknown→`unverified`, metadata merge tests, UI shows unverified/license source |
| 11 | Persistent approved voice profile pinned for all segments (provider/model/revision/speaker/language/dialect/speed/seed/reference/reproducibility) | **FIXED AND VERIFIED** | Schema/profile APIs/UI + workflow snapshot drift-immunity tests + real worker pinned config |
| 12 | Persist actual per-segment generation config and inspect fresh multi-paragraph audio | **FIXED AND VERIFIED** | Real 3-paragraph Qwen smoke: 3 WAVs probed non-silent 24 kHz mono, per-file `generation_config`, manifest persistence tests |
| 13 | Stop/report if model/voice unavailable instead of silent switch | **FIXED AND VERIFIED** | Pinned revision mismatch and uncached model returned structured errors with no fallback/download |
| 14 | Hermes transport-only; deterministic commands never invoke Hermes LLM/OpenCode | **FIXED AND VERIFIED** | Rust command path has no OpenCode call; bridge tests prove command consumption/no fallthrough; 45-check matrix |
| 15 | Exact sender validation; unknown/unauthorized/malformed commands no mutation | **FIXED AND VERIFIED** | Spoofed sender HTTP 403 + no mutation, bad bearer 401, malformed/unknown rejected, unit allowlist tests |
| 16 | Stage/job/approval/artifact validation, duplicate prevention/idempotency, command audit/history | **FIXED AND VERIFIED** | 45-check matrix: wrong stage/job rejected, duplicate message-ID replay, persisted `hermes_commands`, approval history |
| 17 | WhatsApp/desktop synchronization and notifications ≠ approvals; failed notification leaves paused | **FIXED AND VERIFIED** | Shared daemon DB/engine; failed-notification pipeline test keeps gate paused; approval history/status API verified |
| 18 | Live WhatsApp inbound plugin installed + live round-trip | **UNRESOLVED** | Blocked on explicit user approval to install/enable in `~/.hermes/plugins`; no config mutation or outbound message sent; plugin/API tested locally |
| 19 | Workflow engine authoritative, explicit test/live labels, isolated test-run data, no test contamination | **FIXED AND VERIFIED** | Test-run namespace/label pipeline test + smoke `[TEST RUN]` + isolated paths/UI banner; job-scoped approvals |
| 20 | Settings/voice snapshot prevents mid-job drift/test-config carry-over | **FIXED AND VERIFIED** | Settings snapshot + voice-profile drift-immunity workflow test; `effective_settings()`/`effective_voice_profile()` |
| 21 | Checkpoints, recovery, retries, dependencies, timeouts, resumable stages without needless regeneration | **FIXED AND VERIFIED** | Restart recovery test (script not regenerated), timeout/budget tests, existing checkpoint/retry tests pass |
| 22 | Settings validation gaps / diagnostics Hermes capabilities | **FIXED BUT NOT FULLY VERIFIED** | Validator code + UI Settings save + diagnostics capability lines verified in smoke/Chromium; not every invalid-key branch has an individual new automated test |
| 23 | Existing user data preserved; additive migrations safe on live DB copy | **FIXED AND VERIFIED** | Copy migrated `0001`→`0003`, all row counts retained, API reads succeeded; live data untouched |
| 24 | Live OpenCode production with user-selected model | **UNRESOLVED** | Explicitly awaiting user model choice in Settings; no paid/live model call made in final verification (existing guard/allowlist tests pass) |
| 25 | YouTube OAuth consent + real upload | **UNRESOLVED** | Requires user OAuth client-secret choice/consent/API enablement; upload remains explicit `youtube_auth_required`, no false success |
| 26 | Qwen custom voice/clone support | **UNRESOLVED** | Requires additional model download/storage approval; only cached VoiceDesign model enabled |

## 15. Migration and Data Preservation

- Copied live `studio.db` to `/tmp/opencode/migrate-copy/studio.db` (backup kept next to it) and ran the new daemon on port `47842` with `STUDIO_DATA_DIR=/tmp/opencode/migrate-copy`.
- `schema_migrations` applied `0001_initial`, `0002_voice_profiles_hermes_commands`, `0003_download_metadata` in one startup.
- Preserved counts: raw `jobs=4` (3 non-archived via API), `approvals=19`, `artifacts=51`, `checkpoints=55`, `voice_personas=1`; settings keys remained (31); migrated persona row reads through API with profile defaults; `downloads` has new `source`/`metadata`/`license`/`license_status`; `hermes_commands` created empty.
- No live DB/artifacts/approvals changed; live daemon remained on its original binary/data directory. New binary rebuild/tests occurred in the repo target directory only.

## 16. Residual Risks and Manual Verification Steps

1. **Hermes inbound live round-trip:** user must review and approve copying/enabling `packaging/hermes-studio-bridge/` under `~/.hermes/plugins/studio-whatsapp-bridge`, set `STUDIO_HERMES_ALLOWED_SENDERS`/`hermes-bridge.json` and daemon `hermes.allowed_senders`/`hermes.target`, restart gateway, then send `STATUS` and a controlled approval/reject/feedback test. Do not send unsolicited messages.
2. **YouTube live upload:** user must choose the correct Google OAuth client secret, allow redirect `http://127.0.0.1:47822/oauth2callback`, verify YouTube Data API v3, complete consent, then test upload with default `unlisted`. Without OAuth upload fails explicitly.
3. **Live OpenCode model:** user must open Settings → OpenCode, search/tick allowed models, choose active model and save. Live jobs remain blocked with no model selected (intentional).
4. **Live asset discovery/network coverage:** Openverse availability/rate limits and arbitrary page markup vary; review `asset_plan.json` candidates/failures and license status/attribution before publishing. >1 GiB transfer not actually exercised.
5. **Frontend breadth:** mobile/narrow layouts and every hover/disabled combination were not exhaustively browser-tested; manual visual pass recommended before heavy desktop use.
6. **Qwen voice/clone:** only cached VoiceDesign model smoke-tested on RTX 4050 6 GB; custom voice requires explicit storage approval and a new evaluated profile. Full engine GPU narration stage was not run concurrently with worker smoke.
7. **Formatting/lint warnings:** `cargo fmt --check` fails on workspace-wide pre-existing diffs; clippy/check warnings remain (unused imports/style lints/workspace metadata). No compile/test failures.
8. **Git state:** all audit/remediation/docs changes remain uncommitted on `main` at base `9d91b6d` as requested; review `git diff` before committing.

## 17. Final Disposition and Sign-off

The engineering audit and code remediation are complete for all locally actionable defects. Core runtime, security, asset, voice, workflow and UI requirements were implemented and verified with the executed automated, isolated API/browser, real TTS, and DB-copy migration evidence above.

Final disposition:
- **43/43 Rust tests passed**, **8/8 bridge plugin tests passed**, **45/45 isolated daemon checks passed**, **all 24 headless UI checks passed**, **real Qwen TTS multi-paragraph smoke passed**, **DB-copy migration preserved all live rows**.
- Remaining `UNRESOLVED` items are external, approval-gated actions (live WhatsApp plugin install/round-trip, YouTube OAuth/upload, live OpenCode user model selection, Qwen custom-voice downloads) and are not claimed as fixed/verified.
- No destructive operations, credential exposure, secret logging, unapproved large downloads, unsolicited messages, or unvalidated AI commands were performed.

Changes are left uncommitted in the working tree for user review.
