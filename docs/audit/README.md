# Audit notes (self-review)

A lightweight self-audit was performed alongside the verification record. These notes track residual risks and follow-ups; none block local operation.

## Decisions made without user input

- Chose Tauri 2 tray shell + loopback HTTP + token instead of embedding the engine in the GUI process, so the workflow survives window close and can be managed from CLI.
- Used SQLite WAL with a single mutex-guarded connection (simple, durable for single-user local use) and `VACUUM INTO` backups.
- Simulated engine mode mirrors approval/upload semantics for deterministic tests and offline UI evaluation; receipts are marked `simulated: true`.
- Hermes inbound requires a plugin hook because Hermes exposes no local HTTP inbox; the plugin is packaged but not installed.
- Default YouTube visibility is `unlisted` to avoid accidental public publishing.
- Qwen worker imports `qwen_tts` directly after verifying the installed environment (transformers 4.57.3); an earlier compatibility shim targeting a newer transformers API was removed.

## Residual risks / follow-ups

1. **Live YouTube upload** not exercised end-to-end (needs OAuth credentials/consent). Resumable upload code includes chunk retry, progress and verification but should be validated against a real channel once authorized.
2. **Hermes inbound bridge** untested against a live WhatsApp message because the plugin is not installed; endpoint logic is covered by code review and the outbound target listing was verified.
3. **Outbound Hermes message** not sent live to avoid unsolicited messages; CLI invocation format matches `hermes send --to <target> --json --file -` and failure path is tested.
4. **Asset discovery** live behavior depends on network/yt-dlp site support; the live test job's asset plan succeeded, but broad provider coverage is limited.
5. **Concurrency**: single GPU and single engine task per job; multiple simultaneous live jobs could contend for VRAM. Scheduler/queue concurrency controls are on the roadmap.
6. **Warnings**: unused imports/variables and workspace metadata warnings remain; cleanup is cosmetic.
7. **Frontend XSS**: rendering uses DOM helpers/textContent; any future `innerHTML` additions must escape AI/user content.
8. **Settings validation** covers known keys; new settings must be added to both defaults and validation.
9. **Artifact cleanup**: cleanup targets temp/abandoned data; old artifact versions are retained by design (storage growth should be monitored).
10. **Data dir move**: if `STUDIO_DATA_DIR` changes, `qwen.python` default and YouTube client secret path may need updating in Settings.
