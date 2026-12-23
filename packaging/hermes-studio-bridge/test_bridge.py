"""Unit tests for the Hermes studio bridge (run: python3 -m unittest packaging/hermes-studio-bridge/test_bridge.py).

The bridge must be deterministic and transport-only: command-shaped WhatsApp messages are always
consumed here and forwarded to the local Rust daemon; the Hermes LLM agent is never invoked.
"""
from __future__ import annotations

import asyncio
import importlib.util
import json
import os
import threading
import tempfile
import unittest
from unittest import mock
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("hermes_studio_bridge", ROOT / "__init__.py")
bridge = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(bridge)


class BridgeTests(unittest.TestCase):
    def test_command_shape_detection(self):
        for text in ("STATUS", "jobs", "LIST", "APPROVE research", "reject script bad", "FEEDBACK research: hi", "  status  "):
            self.assertTrue(bridge._is_command_shape(text), text)
        for text in ("", "hello", "please status", "status update coming soon", "I approve of this"):
            self.assertFalse(bridge._is_command_shape(text), text)

    def test_sender_matching_is_exact_not_substring(self):
        allowed = ["whatsapp:Shrijan"]
        self.assertTrue(bridge._sender_matches(["whatsapp:Shrijan", "Shrijan"], allowed))
        self.assertFalse(bridge._sender_matches(["whatsapp:Evil whatsapp:Shrijan", "Evil"], allowed))
        self.assertFalse(bridge._sender_matches(["whatsapp:Shrijan2"], allowed))
        self.assertFalse(bridge._sender_matches(["Shrijan"], []))
        self.assertTrue(bridge._sender_matches(["whatsapp:shrijan"], ["Shrijan"]))

    def _run(self, coro):
        return asyncio.run(coro)

    def test_non_whatsapp_and_plain_chat_are_not_consumed(self):
        self.assertIsNone(self._run(bridge._on_post_admission(platform="telegram", source={"user_name": "Shrijan"}, text="STATUS", message_id="m1")))
        self.assertIsNone(self._run(bridge._on_post_admission(platform="whatsapp", source={"user_name": "Shrijan"}, text="hey what's up", message_id="m2")))

    def test_unauthorized_sender_is_consumed_without_http(self):
        with mock.patch.object(bridge, "_allowed_entries", return_value=["whatsapp:Shrijan"]), \
             mock.patch.object(bridge, "_post_inbound", side_effect=AssertionError("must not call daemon")):
            res = self._run(bridge._on_post_admission(platform="whatsapp", source={"user_name": "Mallory"}, text="APPROVE research", message_id="m3"))
        self.assertEqual(res["action"], "handled")
        self.assertIn("Not authorized", res["reply"])

    def test_missing_sender_identity_is_consumed_safely(self):
        res = self._run(bridge._on_post_admission(platform="whatsapp", source={}, text="STATUS", message_id="m4"))
        self.assertEqual(res["action"], "handled")
        self.assertIn("missing", res["reply"].lower())

    def test_authorized_command_forwards_to_daemon_without_reply_to_and_consumes_reply(self):
        captured = {}

        def fake_post(payload):
            captured.update(payload)
            return {"ok": True, "reply": "Studio jobs: none", "outcome": "ok"}

        with mock.patch.dict(os.environ, {"STUDIO_HERMES_ALLOWED_SENDERS": "whatsapp:Shrijan"}), \
             mock.patch.object(bridge, "_post_inbound", side_effect=fake_post):
            res = self._run(bridge._on_post_admission(platform="whatsapp", source={"user_name": "Shrijan", "user_id": "123"}, text="STATUS", message_id="msg-1"))
        self.assertEqual(res, {"action": "handled", "reply": "Studio jobs: none"})
        self.assertEqual(captured["sender"], "whatsapp:Shrijan")
        self.assertEqual(captured["message"], "STATUS")
        self.assertEqual(captured["message_id"], "msg-1")
        self.assertEqual(captured["reply_to"], "")

    def test_daemon_error_never_falls_through_to_llm(self):
        with mock.patch.dict(os.environ, {"STUDIO_HERMES_ALLOWED_SENDERS": "whatsapp:Shrijan"}), \
             mock.patch.object(bridge, "_post_inbound", side_effect=RuntimeError("down")):
            res = self._run(bridge._on_post_admission(platform="whatsapp", source={"user_name": "Shrijan"}, text="APPROVE research", message_id="msg-2"))
        self.assertEqual(res["action"], "handled")
        self.assertIn("unavailable", res["reply"].lower())

    def test_http_transport_uses_bearer_and_loopback(self):
        received = {}

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                received["path"] = self.path
                received["auth"] = self.headers.get("Authorization")
                received["body"] = json.loads(self.rfile.read(length).decode())
                body = json.dumps({"ok": True, "reply": "ok reply", "outcome": "ok"}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory() as td:
                Path(td, "api-token").write_text("secret-token\n")
                with mock.patch.dict(os.environ, {"STUDIO_DATA_DIR": td, "STUDIO_PORT": str(server.server_port)}):
                    data = bridge._post_inbound({"sender": "whatsapp:Shrijan", "message": "STATUS", "message_id": "m9", "reply_to": ""})
            self.assertEqual(data["reply"], "ok reply")
            self.assertEqual(received["path"], "/api/hermes/inbound")
            self.assertEqual(received["auth"], "Bearer secret-token")
            self.assertEqual(received["body"]["reply_to"], "")
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    unittest.main()
