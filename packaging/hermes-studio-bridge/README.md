# Hermes inbound bridge (optional, requires your approval)

Outbound studio notifications work **without** this plugin: the daemon calls the
transport-only `hermes send --to <target> --json --file -`.

Inbound commands (`status`, `approve <job> [stage]`, `reject <job> [reason]`,
`changes <job> <feedback>`) need a small Hermes plugin because Hermes does not
expose an HTTP inbox to local apps. This directory contains that plugin. **It is not
installed automatically and nothing outside this project has been modified.**

## What it does

- Hooks `post_gateway_admission` (fires after Hermes has admitted a WhatsApp message).
- Only acts on WhatsApp messages that begin with a studio command.
- Checks a local sender allowlist (`STUDIO_HERMES_ALLOWED_SENDERS` or
  `~/.config/youtube-studio/hermes-bridge.json` with `{"allowed_senders": ["Shrijan"]}`).
- Forwards `{sender, message, reply_to: ""}` to `http://127.0.0.1:47821/api/hermes/inbound`
  with the studio bearer token read from `~/.local/share/youtube-studio/api-token`.
- Returns the daemon reply as a handled message so the Hermes agent does not also answer.
- Fails open (ignores errors) so ordinary Hermes usage is never blocked.

The daemon re-checks `hermes.allowed_senders` (falling back to `hermes.target`) and
records every accepted/rejected inbound message in the activity log.

## To install (only after you approve)

```bash
mkdir -p ~/.hermes/plugins/studio-whatsapp-bridge
cp packaging/hermes-studio-bridge/plugin.yaml packaging/hermes-studio-bridge/__init__.py \
   ~/.hermes/plugins/studio-whatsapp-bridge/
hermes plugins enable studio-whatsapp-bridge
# restart the Hermes gateway, then from your allowlisted WhatsApp chat send: status
```

Set `STUDIO_HERMES_ALLOWED_SENDERS=Shrijan` in the Hermes gateway environment (or create
`~/.config/youtube-studio/hermes-bridge.json`) before enabling.

To remove: `hermes plugins disable studio-whatsapp-bridge` (or delete the directory).
