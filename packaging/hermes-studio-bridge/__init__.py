"""Hermes inbound bridge for YouTube Studio (NOT installed automatically).

Hermes only invokes this hook after its own gateway admission. The hook forwards a
small set of allowlisted commands to the local studio daemon's `/api/hermes/inbound`
endpoint and consumes the message with the daemon's reply, so the LLM agent never
runs for these commands and no outbound WhatsApp API is touched here.

Security properties:
  * Loopback only: requests go to 127.0.0.1 (default port 47821).
  * Bearer token is read from the studio data dir `api-token` file (0600) and is
    never logged.
  * Only messages starting with a known studio command are forwarded.
  * The sender allowlist is enforced BOTH here and by the daemon.
  * Any error fails open (returns None) so normal Hermes traffic is unaffected.
"""

from __future__ import annotations

import asyncio
import json
import os
import urllib.request
from pathlib import Path

COMMANDS = ("status", "jobs", "list", "approve ", "reject ", "changes ")


def _data_dir() -> Path:
    env = os.environ.get("STUDIO_DATA_DIR", "").strip()
    if env:
        return Path(env)
    return Path.home() / ".local/share/youtube-studio"


def _port() -> int:
    try:
        return int(os.environ.get("STUDIO_PORT", "47821"))
    except ValueError:
        return 47821


def _allowed_senders() -> list[str]:
    raw = os.environ.get("STUDIO_HERMES_ALLOWED_SENDERS", "").strip()
    if not raw:
        cfg = Path.home() / ".config/youtube-studio/hermes-bridge.json"
        try:
            data = json.loads(cfg.read_text())
            raw = ",".join(data.get("allowed_senders", []))
        except Exception:
            raw = ""
    return [s.strip().lower() for s in raw.split(",") if s.strip()]


def _sender_matches(candidates: list[str], allowed: list[str]) -> bool:
    if not allowed:
        return False
    for cand in candidates:
        c = (cand or "").strip().lower()
        if not c:
            continue
        for entry in allowed:
            if c == entry or c.endswith(":" + entry) or c.split("@")[0] == entry:
                return True
    return False


def _is_command(text: str) -> bool:
    lower = text.strip().lower()
    return lower in ("status", "jobs", "list") or lower.startswith(("approve ", "reject ", "changes "))


def _post_inbound(payload: dict) -> dict:
    token_path = _data_dir() / "api-token"
    token = token_path.read_text().strip()
    url = f"http://127.0.0.1:{_port()}/api/hermes/inbound"
    req = urllib.request.Request(
        url,
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json", "Authorization": f"Bearer {token}"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=25) as resp:
        return json.loads(resp.read().decode("utf-8"))


async def _on_post_admission(session_key=None, platform="", source=None, message_id=None, text="", **kwargs):
    try:
        if platform != "whatsapp":
            return None
        if not _is_command(text or ""):
            return None
        src = source or {}
        user_name = str(src.get("user_name") or "")
        user_id = str(src.get("user_id") or "")
        chat_id = str(src.get("chat_id") or "")
        candidates = [f"whatsapp:{user_name}" if user_name else "", f"whatsapp:{user_id}" if user_id else "", user_name, user_id]
        if not _sender_matches(candidates, _allowed_senders()):
            return None
        # reply_to is intentionally empty: the daemon does not send via `hermes send` here,
        # because the gateway delivers the `reply` returned below.
        payload = {
            "sender": f"whatsapp:{user_name or user_id}",
            "message": (text or "").strip(),
            "reply_to": "",
        }
        data = await asyncio.to_thread(_post_inbound, payload)
        reply = data.get("reply") if isinstance(data, dict) else None
        if isinstance(reply, str) and reply.strip():
            return {"action": "handled", "reply": reply}
    except Exception:
        # Fail open: never block normal Hermes traffic because the studio is down.
        return None
    return None


def register(ctx):
    ctx.register_hook("post_gateway_admission", _on_post_admission)
