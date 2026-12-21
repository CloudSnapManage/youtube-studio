# Workflow

## Stages in detail

1. **job_creation** — persists the job, 24 stage rows, settings snapshot, resolved approval profile (sensitive → strict), default persona, and `job_config.json` artifact.
2. **research** — OpenCode produces structured JSON: claims with `status` (`confirmed` / `unverified` / `contradiction`) and `source_refs` pointing only at user-provided source IDs. No sources → claims are `unverified` with an explanatory note. Stored as `research.json` plus a checkpoint with the AI session ref.
3. **research_review** — human approval (Balanced/Strict). Reject or request changes can feed feedback into a rerun.
4. **script** — OpenCode produces a structured scene script (`script.json`): title, description and scenes with narration and visual concepts. No filler; claims remain tied to research.
5. **script_review** — human approval (Balanced/Strict).
6. **voice_persona_selection** — resolves the job's persona (explicit, default, or built-in Calm Curator) and its language/instruct; never auto-substitutes a different persona silently.
7. **voice_sample** — Qwen3-TTS VoiceDesign synthesizes a short sample with the persona instruct; optional stage.
8. **sample_review** — Strict-only review of the sample.
9. **narration** — Qwen3-TTS synthesizes every scene to WAV using the persona language/instruct, then FFmpeg mixes/concatenates into a narration track. Structured `tts_oom` / `tts_import_failed` / `tts_gpu_unavailable` errors are retryable where appropriate. No cloud fallback.
10. **narration_review** — Strict-only review.
11. **asset_discovery** — collects candidate assets from user URLs and (live) yt-dlp/network discovery; metadata records source and license as unknown/unverified until confirmed.
12. **asset_review** — Strict-only review.
13. **asset_acquisition** — downloads selected assets into managed storage with checksum dedupe, provenance and `license_status=unverified` unless the user supplies a license. Downloads > 1 GB require `confirm_large`.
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
- On daemon start, `recover_jobs()` resets stages that were `running` to `pending` (keeping completed checkpoints/artifacts), logs `job_recovered`, and respawns `running` jobs. Stages already completed with matching hashes are not re-executed.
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
