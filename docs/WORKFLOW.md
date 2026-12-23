# Workflow

## Stages in detail

1. **job_creation** — persists the job, 24 stage rows, settings snapshot, resolved approval profile (sensitive → strict), default persona, and `job_config.json` artifact.
2. **research** — OpenCode produces structured JSON: claims with `status` (`confirmed` / `unverified` / `contradiction`) and `source_refs` pointing only at user-provided source IDs. No sources → claims are `unverified` with an explanatory note. Stored as `research.json` plus a checkpoint with the AI session ref.
3. **research_review** — human approval (Balanced/Strict). Reject or request changes can feed feedback into a rerun.
4. **script** — OpenCode produces a structured scene script (`script.json`): title, description and scenes with narration and visual concepts. No filler; claims remain tied to research.
5. **script_review** — human approval (Balanced/Strict).
6. **voice_persona_selection** — resolves the job's pinned approved voice profile (provider, exact model/revision, speaker identity, language/dialect, instruct, speed, seed, reference/clone config, supported params, reproducibility, approval) from `settings_snapshot["voice_profile"]`; never auto-substitutes a different persona/model silently.
7. **voice_sample** — preflights the pinned local Qwen model + revision and synthesizes a short sample with the profile; optional stage. Missing model/revision stops with a structured error.
8. **sample_review** — Strict-only review of the sample.
9. **narration** — Qwen3-TTS synthesizes every scene to WAV using the **same pinned voice profile** as the sample and narration stage resolves effective settings from the job snapshot; each file records full `generation_config` in `narration_manifest.json`. FFmpeg applies speed via `atempo` when configured and mixes/concatenates into the narration track. Structured `tts_oom` / `tts_import_failed` / `tts_gpu_unavailable` / `tts_model_unavailable` / `tts_model_revision_mismatch` errors; no cloud fallback or silent switching.
10. **narration_review** — Strict-only review.
11. **asset_discovery** — inspects explicit webpage/media `asset_urls` (extracting HTML/OpenGraph media and creator/publisher/license metadata) and, when `asset_urls` is empty, automatically discovers candidates via Openverse using the topic/categories; evaluates relevance/type/license and records candidates and failures in `asset_plan.json`. Unknown licenses remain `unverified`.
12. **asset_review** — Strict-only review.
13. **asset_acquisition** — downloads selected candidates into managed storage with content-type validation, checksum dedupe, provenance (source, creator/publisher, license, attribution, retrieval date) and `license_status=unverified` unless verified/declared. Downloads > 1 GiB require explicit `confirm_large` before transfer; per-asset failures are reported without inventing assets.
14. **media_preparation** — FFmpeg normalizes/prepares assets and audio for the composition.
15. **hyperframe_prepare** — generates the Hyperframes project (HTML/CSS/JS + GSAP + narration audio) under `projects/<job>/v<N>/`, records the project tree hash (`hyperframe_project.json`).
16. **render** — invokes the real Hyperframes CLI with explicit args (`render <dir> --output ... --resolution ... --fps ... --quality ... --format mp4`), parses `@hf-progress` / `@hf-result`, and stores `render.mp4` as a new artifact version. Failures map to `render_failed` / `hyperframe_project_missing` with guidance.
17. **render_review** — human approval (Balanced/Strict).
18. **manual_edit** — job enters `waiting_manual`; the user may edit the Hyperframes project files directly. `complete_manual_edit` hashes the project tree, records `manual_edit.json` with `changed_since_prepare` and prepare/current hashes, and if changed re-renders from the edited project (user edits are never overwritten). Auto-skipped in Autonomous.
19. **metadata** — OpenCode produces YouTube title, description, tags and chapters as `metadata.json`.
20. **thumbnail** — `python/thumbnail.py` renders a 1280×720 `thumbnail.png` with Pillow using the title and optional background.
21. **publishing_review** — Strict-only review of metadata/thumbnail.
22. **final_publishing_approval** — ALWAYS human, never skippable, never system-approvable. Approval binds the current `render.mp4`, `metadata.json` and `thumbnail.png` version IDs + hashes.
23. **upload** — verifies a current final approval (`latest_valid_final_approval`) and that every bound item is still the latest version with matching hash and existing file; otherwise fails with `publishing_approval_invalid`. Live: YouTube resumable upload (progress + verification), thumbnail upload, visibility from settings (default `unlisted`), receipt in `upload_receipt.json`. Simulated: deterministic receipt with `simulated: true`.
24. **publication_confirmation** — verifies the uploaded video (or simulated result), sets `youtube_video_id`, marks the job completed, logs the event and notifies Hermes if enabled.

## Checkpointing and restart recovery

- Every stage attempt persists a checkpoint before/after execution with input/output references, hashes, config snapshot, AI session ref, timing, errors, retry info, approval info and logs.
- Job creation snapshots complete operational settings and the approved `voice_profile`; stage execution resolves `effective_settings()`/`effective_voice_profile()` from that snapshot (no live settings drift, no test-config carry-over).
- Explicit `engine.mode=simulated` test runs are labeled `[TEST RUN]` in API/UI and isolated under `artifacts/test-runs/`, `projects/test-runs/`, `tmp/jobs/test-runs/`; approvals stay job-scoped and can never satisfy a live production. Simulated artifacts/receipts carry `simulated: true`.
- On daemon start, `recover_jobs()` resets stages that were `running` to `pending` (keeping completed checkpoints/artifacts), logs `job_recovered`, and respawns `running` jobs. Stages already completed with matching hashes are not re-executed.
- Failed notifications (`hermes_notify_failed`) leave the job paused at its approval gate; they are logged without advancing workflow state.
- If the app window closes, the daemon continues; if the daemon stops, the next start recovers at the correct stage.
- Tests verify research artifact version/checkpoint stability across restart, recovery from a simulated mid-stage crash at `script_review`, and that the script artifact is not regenerated.

## Retry, rerun, skip, restart

- **Retry** — re-runs a failed stage without invalidating upstream work.
- **Rerun** — re-runs a stage and invalidates all downstream completed stages and approvals (hash-bound).
- **Restart** — resets from a chosen stage through downstream.
- **Skip** — only for optional stages, never while running, never on sensitive-job review stages, never for final approval/upload/confirmation.
- **Request changes / reject** — records feedback and returns the job to the relevant stage for revision; approvals for affected artifacts are invalidated.

## Failure handling

Structured errors carry code, human-readable message, guidance and retryable flag. Examples: `ai_quota_exceeded` (retryable, guidance to check OpenCode quota), `opencode_auth_failed` (non-retryable), `tts_oom` (retryable, guidance to free GPU memory), `tts_python_missing`, `render_failed`, `hyperframe_project_missing`, `download_failed` (resumable `.part` preserved), `publishing_approval_invalid`. Notification failures (`hermes_notify_failed`) are warnings only.

## Scheduler

Persisted schedules are evaluated by `scheduler::tick` on a loop. A schedule due in the past is caught up at most once (`catch_up`), logged as `schedule_missed_run_recovered`, and advanced to its next future run. `run now` creates a job immediately. Schedules survive restarts.
