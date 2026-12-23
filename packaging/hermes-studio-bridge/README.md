# Hermes inbound bridge (optional, requires your approval)

Outbound studio notifications work **without** this plugin: the daemon calls the
transport-only `hermes send --to <target> --json --file -`.

Inbound deterministic commands need a small Hermes plugin because Hermes does not expose an
HTTP inbox to local apps. This directory contains that plugin. **It is not installed
automatically and nothing outside this project has been modified.**

## Supported deterministic commands

- `STATUS`, `JOBS`, `LIST`
- `APPROVE [job-short-id] <stage>`
- `REJECT [job-short-id] <stage> [reason]`
- `FEEDBACK [job-short-id] <stage>: <feedback>`
- Stages: `research`, `script`, `sample`, `narration`, `assets`, `render`, `publishing`, `final`
  (or canonical stage ids).

Commands are validated by the Rust daemon/engine against the sender allowlist, current workflow
stage, human-approval requirement and exact artifact versions/hashes. Unknown, unauthorized,
malformed, wrong-stage and duplicate commands never mutate workflows. Hermes' LLM and OpenCode are
never invoked for these commands.

## What it does

- Hooks `post_gateway_admission` (fires after Hermes has admitted a WhatsApp message).
- Consumes every command-shaped WhatsApp message deterministically (valid, malformed or
  unauthorized) — it never falls through to the Hermes LLM.
- Checks an exact-match local sender allowlist (`STUDIO_HERMES_ALLOWED_SENDERS` or
  `~/.config/youtube-studio/hermes-bridge.json` with `{"allowed_senders": ["whatsapp:Shrijan"]}`).
- Forwards `{sender, message, message_id, reply_to: ""}` to
  `http://127.0.0.1:47821/api/hermes/inbound` with the studio bearer token read from
  `~/.local/share/youtube-studio/api-token` (never logged).
- Returns the daemon reply as a handled message so the Hermes agent does not also answer.

The daemon re-checks `hermes.allowed_senders` (and `hermes.target`), records every inbound attempt
in the `hermes_commands` audit table and approval history, and returns recorded replies for duplicate
`message_id` values. Failed outbound notifications leave the workflow paused at its approval gate.

## To install (only after you approve)

```bash
mkdir -p ~/.hermes/plugins/studio-whatsapp-bridge
cp packaging/hermes-studio-bridge/plugin.yaml packaging/hermes-studio-bridge/__init__.py \
   ~/.hermes/plugins/studio-whatsapp-bridge/
hermes plugins enable studio-whatsapp-bridge
# restart the Hermes gateway, then from your allowlisted WhatsApp chat send: STATUS
```

Set `STUDIO_HERMES_ALLOWED_SENDERS=whatsapp:Shrijan` in the Hermes gateway environment (or create
`~/.config/youtube-studio/hermes-bridge.json`) before enabling.

To remove: `hermes plugins disable studio-whatsapp-bridge` (or delete the directory).
