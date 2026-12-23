# Post-Testing Engineering Audit

Date: 2026-12-22
Project: `youtube-studio` (`main` at `9d91b6d`, clean working tree at audit start)
Mode: read-only inspection plus isolated runtime/API/browser reproduction. No production data was modified.

## 1. Scope and Method

This audit covers six areas reported after the previous test round:

1. Frontend navigation/theme/accessibility consistency.
2. Asset discovery, extraction, validation, downloading and provenance.
3. Voice/narration profile consistency and config persistence.
4. Hermes/WhatsApp inbound command handling and transport-only orchestration.
5. Workflow execution, approvals, checkpoints and test-run isolation.
6. Cross-cutting settings validation, diagnostics and release readiness.

Method:

- Read the Rust daemon/engine/database/integration code, Python TTS worker, frontend JS/CSS, packaged Hermes plugin and docs.
- Inspected the existing user database read-only with `sqlite3 -readonly`.
- Reproduced UI behavior in headless Chromium over the live daemon using a CDP harness (`/tmp/opencode/ui_audit.py`, screenshots `/tmp/opencode/*_before.png`).
- Started an isolated daemon (`STUDIO_DATA_DIR=/tmp/opencode/studio-audit-a`, port `47831`) from the checked-in build and drove REST commands against it; no real jobs/assets/approvals were touched.
- Probed asset discovery provider APIs directly (Openverse API reachable and returns license/creator/provider metadata; Wikimedia Commons search returned `cirrussearch-too-busy-error` during testing).
- Inspected the cached Qwen model signature (`generate_voice_design`) and environment signature/version metadata without starting concurrent GPU workloads.
- Verified Hermes installation/plugin contract from `~/.hermes` read-only (Hermes v0.23.5; bridge plugin not installed; config unchanged).

Constraints honored: no reset/delete of the user's SQLite database or artifacts; no credential exposure; no outbound WhatsApp messages sent; no live AI/OpenCode jobs started.

## 2. Issue Reproduction Evidence

### 2.1 UI / navigation / theme

Headless Chromium results against the running daemon:

- Root computed `color-scheme: normal` (dark palette applied manually, native select/datalist/autofill still render light).
- Focused inputs have `outline-style: none` and no `:focus-visible` rule.
- New Production modal opens with focus outside the modal (`focusInModal: false`); pressing Escape leaves it open (`MODAL after Esc open=True`).
- `body { overflow: hidden; }` and modal height exceeded viewport in the test run (`771px` modal vs `857px` viewport, close but content overflow/no dedicated scroll region).
- Existing router guard (`renderSeq`) prevented the two tested delayed route transitions from displaying stale content, but renderers still write to `#view` and query/bind elements by global ID before the guard check; a stale renderer can throw or overwrite transient DOM before a later re-render.
- No literal `Configuration`/`Tools` routes exist in the SPA; Settings is one long scrolling page with no section navigation, and desktop shell menus only contain Open Studio/Quit.

### 2.2 Assets

- `asset_discovery` only writes `asset_plan.json`; when `asset_urls` is empty it performs no search, no evaluation and no download.
- `asset_acquisition` only iterates explicit `asset_urls`; it does not inspect webpage URLs for media and does not perform automatic discovery.
- Non-video-platform URLs go to `run_http`, which blindly streams bytes into `downloads/<id>.part` and names the asset from URL path/mime guess. An HTML page URL is saved as an HTML asset with no media extraction, no content-type validation and no attribution.
- Provider metadata (Openverse `creator`, `provider`, `license`, `license_url`, `foreign_landing_url`) is not captured anywhere. `Asset.provenance` only has `source`, `source_url`, `download_id`, `retrieved_at`; agents pass `license=None`, producing `unknown`/`unverified`.
- Large (>1 GiB) preflight only happens for direct HTTP `HEAD`/yt-dlp metadata; direct media header/content-type is not validated. Confirmation is persisted, but webpage extraction and Openverse auto-discovery do not exist.
- Workflow reuse only matches exact `source_url`; no project association beyond free-form tags; no attribution metadata is displayed in the UI.

### 2.3 Voice / narration

- `voice_persona_selection` snapshots persona name/language/instruct and writes the global `qwen.model` string, but `voice_sample` and `narration` call `qwen::synthesize_sample`/`synthesize_scenes` using live `ctx.settings` (`qwen.model`, device, dtype) plus the job's persona fields. If settings change between voice stages, narration can run a different model/config than the reviewed sample; no explicit stop/report preflight ties job snapshot to execution.
- Manifest persists only `scenes`/`total_duration`/`voice_persona`/`language`/`sample_rate`; exact per-segment provider, model ID/version/revision, speaker identity, reference/clone config, dialect/accent, speed, seed, supported parameters and reproducibility are absent.
- `VoicePersona` has no provider/model revision/speaker/reference/dialect/speed/seed/approval fields; it cannot serve as a persistent approved voice profile.
- Worker catches load failure and returns `tts_load_failed` with generic guidance; there is no explicit preflight that reports exact missing/unavailable model or unsupported voice profile without silently trying something else.

### 2.4 Hermes / WhatsApp orchestration

Isolated daemon evidence (`/tmp/opencode/studio-audit-a`, Hermes outbound disabled, sender allowlist `whatsapp:Shrijan`):

- `sender_allowed` uses substring matching. `sender="whatsapp:Evil whatsapp:Shrijan x"` and `sender="notShrijan"` were both accepted and returned the job list (`200 OK`). This is sender spoofing.
- `FEEDBACK research: make it clearer`, `feedback <job> research: tighter` and all `FEEDBACK` forms returned the generic command help and did nothing; no `FEEDBACK` parser/plugin support exists.
- Existing `changes`/`approve`/`reject` do not validate current stage against an explicit requested stage. `reject <job> research too vague` accepted an unnormalized stage word, and on a strict job cancelled it.
- Approvals through WhatsApp record actor as `whatsapp:whatsapp:Shrijan` when sender already includes `whatsapp:` (double prefix).
- Duplicate approval text was rejected only because the stage had already left `awaiting_approval`; there is no inbound command history/idempotency table, no message ID handling and no cached duplicate response.
- `hermes_inbound` tries to deliver replies via `hermes send` using `reply_to` fallback to `sender`; plugin passes empty `reply_to` expecting gateway delivery of returned `reply`. This coupling is fragile and can duplicate outbound replies if fallback logic changes.
- Plugin only forwards prefixes for `status/jobs/list/approve/reject/changes`; it does not forward `FEEDBACK`; it shares the loose allowlist risk; it returns None (fail-open to normal Hermes LLM traffic) for unauthorized/malformed command-shaped messages instead of consuming deterministic commands.
- Inbound handler never calls OpenCode, but there is no persisted audit record of command acceptance/rejection/outcome and no explicit stage/artifact-version/approval-requirement validation beyond engine calls.

### 2.5 Workflow / state / isolation

- Simulated jobs run the full pipeline in the same DB and same `artifacts/`, `projects/`, `tmp/` namespaces as live projects (only artifacts carry `simulated: true` metadata). UI labels mode as `simulated` but does not present clear test-run isolation or separate test project data.
- `run_job_loop` loads `self.settings()` fresh for every stage. Only a subset of values is snapshotted at job creation, so live setting changes mid-job silently alter narration/render/metadata behavior and contradict the pinned-config contract. Legacy jobs' snapshot lacks voice/OpenCode details.
- Notification failure text says `"WhatsApp notification failed (workflow continues)"`; the workflow is already paused before async notification, and failure leaves it paused, but the message is misleading and there is no explicit notification status field tied to approval request.
- Approval invalidation/version binding exists and is tested in existing tests, but inbound approvals have no explicit artifact-version check record and no duplicate/idempotency history.
- Checkpoints/restart recovery/retry/skip/rerun paths exist and mostly work; however, no config snapshot pinning prevents carry-over changes, simulated job paths can collide conceptually with real project folders, and live notification delivery is fire-and-forget without a retry/backoff/status lifecycle.

### 2.6 Settings, diagnostics and UI consistency

- `validate_setting` validates many numeric/enum keys but not `qwen.model` (arbitrary strings accepted), `qwen.device`, `qwen.python`, `hermes.allowed_senders` syntax, `hermes.bin`, `hermes.target` format or `sensitive.keywords`.
- Settings API reports `hermes_installed` from `hermes --version` only; no transport-only capability or bridge plugin install state.
- UI does not display asset creator/publisher/license attribution fields or per-segment voice generation config.

## 3. Root Causes

1. **Incomplete feature implementation rather than isolated regressions**: asset stage was a planning stub; voice profiles were simple personas; inbound Hermes commands were a small ad-hoc parser; UI styling was hand-written without token coverage for native controls/modals.
2. **Missing domain schema**: no persistent voice profile fields, no download/asset attribution fields, no inbound command/idempotency table, no explicit test-run namespace.
3. **Configuration reads bypassing job snapshots**: stage settings resolved from global settings each time instead of a job-pinned effective config.
4. **Loose trust boundary**: substring sender matching, plugin fail-open behavior for command-like messages, unchecked arbitrary URL content types.
5. **Async DOM updates without render ownership**: renderers write to shared `#view` and bind by ID; stale async work can race navigation.
6. **No explicit approval-command validation layer**: parser did not tokenize grammar, resolve/validate job+stage+artifact-binding, or record command history.

## 4. Severity and Impact

| Area | Severity | Impact |
|---|---|---|
| Hermes sender spoofing / malformed command handling | Critical | Any message whose sender contains allowlist text can issue approvals/rejections/status; deterministic commands can fall through to Hermes LLM on plugin side; operator loses trust in approvals. |
| Missing FEEDBACK + stage/version/idempotency validation | High | Required WhatsApp workflows fail; malformed stage/reason handling can cancel jobs; duplicate/ambiguous commands not auditable. |
| Live settings drift mid-job | High | A reviewed voice sample / model choice can silently differ from narration/render; violates consistency and reproducibility. |
| Assets webpage blind download / no auto-discovery / no provenance | High | HTML saved as asset, source/license attribution lost, empty asset fields produce no assets, licensing risk. |
| Simulated/live shared project namespace | High | Test runs can pollute project folders and confusion between test and production approvals. |
| UI focus/modal/theme native controls | Medium | Usability/accessibility regressions, modal cannot be dismissed by keyboard, light native popovers in dark UI, stale renderer DOM errors. |
| Settings validation gaps / diagnostics claims | Medium | Invalid voice/Hermes settings saved; diagnostics overstate installed capabilities. |

## 5. Affected Files

- `crates/integrations/src/assets.rs` — asset validation, webpage inspection, Openverse discovery, provenance, content type, large-file handling.
- `crates/workflow/src/executors.rs` — auto asset discovery/acquisition, voice profile pinning, per-segment narration config, simulated isolation.
- `crates/workflow/src/engine.rs` — job config snapshot pinning, effective settings, test-run isolation, notification wording/status, approval validation helpers.
- `crates/workflow/src/approval.rs` — approval binding/validation if helper added.
- `crates/core/src/models.rs`, `crates/core/src/config.rs`, `crates/core/src/util.rs` — voice profile/download/asset metadata fields, test paths, short IDs.
- `crates/db/src/migrations.rs`, `crates/db/src/lib.rs` — migration for voice profile fields, download metadata, Hermes command history, test-run labeling; CRUD.
- `crates/integrations/src/qwen.rs`, `python/qwen_tts_worker.py` — model availability/preflight, model revision, seed/speed config reporting, per-file generation config.
- `crates/integrations/src/hermes.rs` — transport-only contract documentation/helpers if needed.
- `crates/server/src/api.rs` — settings validation, Hermes inbound strict grammar/sender check/idempotency/history/reply delivery, asset/persona/download APIs, diagnostics.
- `crates/integrations/src/system.rs` — diagnostics capability/status details.
- `frontend/index.html`, `frontend/styles.css`, `frontend/app.js` — theme tokens/native controls/focus/modal, render ownership/race safety, test-run label, asset attribution display, voice profile info, settings sections.
- `packaging/hermes-studio-bridge/{__init__.py,plugin.yaml,README.md}` — FEEDBACK support, exact allowlist, message_id forwarding, consume unauthorized/malformed deterministic commands, transport-only docs.
- `crates/integrations/tests/failures.rs`, `crates/workflow/tests/pipeline.rs` and new regression tests — updated/new coverage.
- Docs (`docs/INTEGRATIONS.md`, `docs/SECURITY.md`, `docs/VERIFICATION.md`, etc.) — align with implemented behavior.

## 6. Planned Remediation

1. **Schema/migrations**: additive migration for voice persona profile fields, download metadata fields, Hermes command history table, optional test-run marker; preserve all existing DB rows via defaults.
2. **Assets**: validate URL/content type, inspect HTML pages for media/metadata/license, implement Openverse search + evaluation + download in live empty-URL path, pass full attribution/provenance into assets/downloads, enforce large confirmation before any >threshold download, report failures in artifact/manifest and UI, add tests with local HTTP fixtures and mock Openverse.
3. **Voice**: persist approved voice profile on persona; snapshot full voice profile and all operational settings into job at creation; resolve effective settings from snapshot in engine; worker preflight/availability + model revision; per-segment config persisted in narration manifest and sample metadata; ffmpeg speed only if configured (or explicitly marked unsupported and unchanged); tests with fake worker + one real cached-model smoke and audio probe.
4. **Hermes**: exact normalized sender allowlist; strict command parser supporting `STATUS/JOBS/LIST`, `APPROVE|REJECT|FEEDBACK <stage>` with optional `<job>` and canonical `<job> <stage>`; validate unique workflow, current stage, human approval requirement, bound artifact versions/hashes; record inbound command history/idempotency by message ID; no state changes on unknown/unauthorized/malformed; no outbound fallback unless explicit reply_to; update plugin and docs; tests including spoof/malformed/duplicate/FEEDBACK/no-OpenCode.
5. **Workflow/test isolation**: label simulated jobs as test runs, route simulated paths to `artifacts/test-runs`, `projects/test-runs`, `tmp/jobs/test-runs`; keep approvals job-scoped and mark simulated metadata; pin config snapshots; fix misleading notification text and add deliverability status logging; add regression tests for settings drift, restart reuse, approval invalidation, test isolation.
6. **UI**: add `color-scheme: dark`, shared native control/dropdown/focus/disabled tokens, accessible modal (focus move/trap/Escape/restore), settings section navigation/anchors, render ownership/cancellable mount approach to prevent stale DOM writes, clear test-run banners/badges, asset attribution and voice config display.
7. **Validation**: tighten settings validation, diagnostics capability reporting, docs; add tests for validator and plugin.

## 7. Test Strategy

- `cargo fmt --check`, `cargo check --workspace`, `cargo clippy --workspace --all-targets`, `cargo test --workspace`.
- New integration tests:
  - Asset: direct image content-type validation, HTML page extraction + attribution/license preservation, HTML without media rejected, large-file confirmation threshold with local fixture, Openverse mock discovery/download failure reporting, simulated no-network.
  - Voice: persona profile persistence/migration, job snapshot pins voice config/settings, fake worker receives exact model/language/instruct/seed and returns per-segment config, unavailable model produces stop/report error, manifest records per-segment config.
  - Hermes: exact sender allowlist (spoof rejected), malformed/unknown commands no mutation, FEEDBACK stage/job grammar, approve duplicate/message-id idempotency, wrong stage/wrong job rejected, unauthorized no mutation, reply_to empty does not call `hermes send`, plugin unit test via Python import.
  - Workflow: settings change between stages does not affect pinned job, simulated test namespace isolation, notification failure leaves workflow waiting approval, recovery does not regenerate.
- Isolated daemon smoke on temp data dir for API/Hermes matrix and frontend Chromium checks (focus/modal/Escape/native color scheme/routes/settings anchors).
- Real cached Qwen worker smoke with fresh multi-paragraph scenes, `ffprobe` duration/stream/sample rate validation, plus inspect generated script/manifest config fields.
- Read-only check of user DB migration after build; ensure no existing rows deleted.

## 8. Residual Risks / Manual Verification

- Live WhatsApp round trip still requires user approval to install/enable the Hermes bridge plugin; API and plugin are testable locally without outbound messages.
- Live YouTube OAuth/upload remains unverified without user credentials/consent.
- Real OpenCode research/script quality/latency depends on external service and selected model; no paid model calls will be made without explicit user model choice in settings.
- Openverse availability/rate limits and remote site HTML structure vary; discovery failures will be reported rather than silently fabricating assets. SVG/odd MIME handling and anti-bot pages may need future hardening.
- Cached Qwen model speed/quality is constrained by local RTX 4050 6 GB VRAM; seed reproducibility is best-effort unless deterministic decoding is confirmed.
- Frontend still uses innerHTML with escaping helpers; any new content must be escaped consistently (test XSS strings remain useful).
- Large asset >1 GiB end-to-end download not actually transferred (only confirmation/header behavior tested to avoid bandwidth/storage abuse).
