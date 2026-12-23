"""Hermes inbound bridge for YouTube Studio (NOT installed automatically).

Hermes only invokes this hook after its own gateway admission. The hook forwards deterministic
studio commands to the local Rust daemon's `/api/hermes/inbound` endpoint and consumes the message
with the daemon's reply. Hermes' LLM agent and OpenCode are never invoked for these commands, and no
outbound WhatsApp API is touched here.

Deterministic commands:
  STATUS | JOBS | LIST
  APPROVE [job] <stage>
  REJECT [job] <stage> [reason]
  FEEDBACK [job] <stage>: <feedback>
Stages: research, script, sample, narration, assets, render, publishing, final (or canonical ids).

Security properties:
  * Loopback only: requests go to 127.0.0.1 (default port 47821).
  * Bearer token is read from the studio data dir `api-token` file (0600) and never logged.
  * Every command-shaped WhatsApp message is consumed deterministically (never falls through to
    the Hermes LLM) — authorized or not, valid or malformed.
  * The sender allowlist is exact-match and enforced BOTH here and by the daemon.
"""

from __future__ import annotations

import asyncio
import json
import os
import urllib.error
import urllib.request
from pathlib import Path

COMMAND_HEADS = ("status", "jobs", "list", "approve", "reject", "feedback")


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


def _allowed_entries() -> list[str]:
    raw = os.environ.get("STUDIO_HERMES_ALLOWED_SENDERS", "").strip()
    if not raw:
        cfg = Path.home() / ".config/youtube-studio/hermes-bridge.json"
        try:
            data = json.loads(cfg.read_text())
            raw = ",".join(data.get("allowed_senders", []))
        except Exception:
            raw = ""
    return [s.strip().lower() for s in raw.split(",") if s.strip()]


def _forms(value: str) -> set[str]:
    v = (value or "").strip().lower()
    out: set[str] = set()
    if not v or any(c.isspace() or ord(c) < 32 for c in v):
        return out
    out.add(v)
    if ":" in v:
        prefix, name = v.split(":", 1)
        if prefix and name:
            out.add(name)
    else:
        out.add("whatsapp:" + v)
    return out


def _sender_matches(candidates: list[str], allowed: list[str]) -> bool:
    if not allowed:
        return False
    allowed_forms: set[str] = set()
    for entry in allowed:
        allowed_forms |= _forms(entry)
    for cand in candidates:
        if _forms(cand) & allowed_forms:
            return True
    return False


STAGE_TOKENS = {
    "research", "research_review", "script", "script_review", "sample", "sample_review",
    "voice", "voice_sample", "narration", "narration_review", "audio", "assets", "asset",
    "asset_review", "asset_discovery", "asset_acquisition", "render", "render_review", "video",
    "publishing", "publishing_review", "publish", "metadata", "final", "final_publishing",
    "final_publishing_approval", "final_approval", "upload",
}


def _is_command_shape(text: str) -> bool:
    """True when the message is a studio command (or an explicitly uppercase command-shaped
    message), false for ordinary chat so non-command messages still reach the Hermes agent."""
    stripped = (text or "").strip()
    if not stripped:
        return False
    parts = stripped.split()
    head_raw = parts[0]
    head = head_raw.lower()
    if head not in COMMAND_HEADS:
        return False
    # Canonical grammar is uppercase: always consume (even malformed) so typos never hit the LLM.
    if head_raw == head_raw.upper():
        return True
    if len(parts) == 1:
        return True
    if parts[1].rstrip(":").lower() in STAGE_TOKENS:
        return True
    if len(parts) >= 3 and parts[2].rstrip(":").lower() in STAGE_TOKENS:
        return True
    return False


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


def _error_reply(exc: Exception) -> str:
    if isinstance(exc, urllib.error.HTTPError):
        try:
            body = json.loads(exc.read().decode("utf-8"))
            err = body.get("error", {}) if isinstance(body, dict) else {}
            return f"Studio rejected the command: [{err.get('code', 'error')}] {err.get('message', 'request failed')}"
        except Exception:
            return f"Studio rejected the command (HTTP {exc.code})."
    return "Studio daemon is unavailable; the command was not executed and no workflow was changed."


async def _on_post_admission(session_key=None, platform="", source=None, message_id=None, text="", **kwargs):
    try:
        if platform != "whatsapp":
            return None
        if not _is_command_shape(text or ""):
            return None
        src = source or {}
        user_name = str(src.get("user_name") or "").strip()
        user_id = str(src.get("user_id") or "").strip()
        if not user_name and not user_id:
            return {"action": "handled", "reply": "Studio command ignored: sender identity is missing; no workflow was changed."}
        candidates = [f"whatsapp:{user_name}" if user_name else "", f"whatsapp:{user_id}" if user_id else "", user_name, user_id]
        if not _sender_matches(candidates, _allowed_entries()):
            return {"action": "handled", "reply": "Not authorized: this sender is not on the studio allowlist. No workflow was changed."}
        payload = {
            "sender": f"whatsapp:{user_name or user_id}",
            "message": (text or "").strip(),
            "message_id": str(message_id) if message_id else None,
            # reply_to is intentionally empty: the daemon returns `reply` and does not call
            # `hermes send`, because the gateway delivers the reply returned below.
            "reply_to": "",
        }
        try:
            data = await asyncio.to_thread(_post_inbound, payload)
        except Exception as exc:  # noqa: BLE001 - deterministic commands must never hit the LLM
            return {"action": "handled", "reply": _error_reply(exc)}
        reply = data.get("reply") if isinstance(data, dict) else None
        if isinstance(reply, str) and reply.strip():
            return {"action": "handled", "reply": reply}
        return {"action": "handled", "reply": "Studio returned no reply; no workflow was changed."}
    except Exception:  # noqa: BLE001
        # Command-shaped WhatsApp messages are still consumed deterministically so they never
        # fall through to the Hermes LLM. Non-command traffic is unaffected.
        return {"action": "handled", "reply": "Studio command could not be processed; no workflow was changed."}


def register(ctx):
    ctx.register_hook("post_gateway_admission", _on_post_admission)
