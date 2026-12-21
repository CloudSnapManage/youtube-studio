# Security

## Threat model

The studio runs as a single local user on a workstation. Untrusted inputs include URLs/topics provided to jobs, downloaded media, AI-generated content, external edits to Hyperframes projects, and WhatsApp messages arriving through Hermes. The security goals are: no unintended publishing, no credential leakage, no arbitrary code execution from untrusted input, and no cross-job/out-of-root file access.

## Controls

### Loopback-only API and authentication
- The HTTP server binds `127.0.0.1` only (configurable port via `STUDIO_PORT`).
- A random 256-bit bearer token is generated at first start and stored in `<data-dir>/api-token` with mode `0600` (directory `0700`). The desktop shell reads it to build the tokenized URL.
- Every `/api/*` route except `GET /api/health` requires `Authorization: Bearer <token>` (or `x-studio-token` or `?token=` for the initial SPA load). Tokens are compared in constant time where applicable.
- The token is removed from the browser URL after being stored in `localStorage`.

### Secrets
- YouTube OAuth tokens are stored in `<data-dir>/secrets/` (0600) and never returned by the API or written to logs. Settings only hold non-secret configuration (`youtube.client_secret_path` is a path, not secret content).
- OpenCode credentials are read from `~/.config/opencode/service.json` at call time; provider API keys present in OpenCode model listings are stripped/sanitized.
- Hermes tokens and files under `~/.hermes/` are never read or logged by the studio.
- The Settings API rejects secret-like keys in the ordinary `settings` table; structured errors avoid embedding credentials.

### Path boundaries
- Job/artifact IDs are server-generated. File names pass through `sanitize_filename` (no `/`, `\`, `..`, control chars; bounded length).
- Artifact serving resolves the version row by ID and streams only the stored path; asset files are looked up by ID. No user-supplied path is joined to the data root.
- Hyperframes project directories are resolved under `projects/<job>/v<N>/`; external-change hashing only walks that directory tree.
- Download `.part` and final files are named by server-generated download IDs.

### Approval integrity
- `final_publishing_approval` is always human: `system:*` actors are rejected, the stage cannot be skipped, and Autonomous mode still stops there.
- Approvals bind artifact IDs, version IDs, version numbers and SHA-256 hashes for render, metadata and thumbnail. `latest_valid_final_approval` recomputes bound-item currency before upload; any new version, hash change or missing file invalidates the approval.
- Changing a bound artifact or rerunning an upstream stage invalidates affected approvals (`invalidate_approvals_*`) with a recorded reason. Request-changes/reject invalidate downstream approvals.
- Sensitive topics escalate to Strict and cannot skip review stages.

### Subprocess execution
- All external tools are spawned with explicit argv arrays via `tokio::process::Command`/`std::process::Command`; no shell (`sh -c`) interpolation of user text. URLs passed to yt-dlp are validated and passed as separate args.
- Timeouts are enforced for OpenCode, Qwen, Hyperframes, FFmpeg and YouTube calls; child processes are killed on timeout.
- Downloaded media is treated as data; it is never executed.

### Downloads and assets
- URL validation restricts schemes to `http`/`https`, rejects credentials in URLs and non-public/loopback targets where appropriate, and limits redirects.
- License defaults to `unknown` / `unverified`; provenance is recorded; checksum dedupe prevents duplicate storage.
- Files over 1 GB require explicit confirmation (`confirm_large`) before download.

### Messaging (Hermes)
- Outbound uses the transport-only `hermes send` CLI with explicit target; messages contain summaries/paths, not secrets.
- Inbound `POST /api/hermes/inbound` requires the bearer token and enforces a sender allowlist (`hermes.allowed_senders`, fallback `hermes.target`). Unauthorized senders are audited and ignored.
- The optional inbound bridge plugin runs only after Hermes admission, checks its own allowlist, forwards only recognized commands to loopback, and fails open (ignores errors) so it cannot block normal Hermes traffic. It is not installed automatically.

### Auditability
- `activity_logs` records job creation, stage starts/completions/failures, approvals/invalidations, recovery events, scheduler catch-up, Hermes notification failures, inbound accept/reject, backup/cleanup and shutdown.
- Stage checkpoints retain logs and error details; secrets are redacted before logging.

### Resource and failure safety
- GPU/CPU/memory usage is monitored lightly for diagnostics; OOM errors from Qwen are classified and retryable with guidance.
- SQLite WAL plus `VACUUM INTO` backups protect against DB corruption; artifact writes are atomic (temp + rename).
- Uploads are verified after completion; without valid OAuth the studio never claims a live upload.

## Operational recommendations

- Keep the data directory (0700) and `api-token` (0600) private; do not expose port 47821 beyond loopback.
- Review `hermes.allowed_senders` before enabling inbound commands.
- Use `unlisted` or `private` visibility until you are confident in outputs.
- Back up `studio.db` and the `artifacts/` directory before maintenance; cleanup only removes expired/abandoned temp data.
