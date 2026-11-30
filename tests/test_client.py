#!/usr/bin/env python3
"""Isolated, offline command-line client and polling-hook checks."""

from __future__ import annotations

import contextlib
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPException
import importlib.util
import io
import json
import os
import stat
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlsplit


ROOT = Path(__file__).resolve().parents[1]


def load_client_module(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, ROOT / "client" / filename)
    if spec is None or spec.loader is None:
        raise RuntimeError("could not load the client under test")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


muse_client = load_client_module("muse_client", "muse_client.py")
with mock.patch.dict(sys.modules, {"muse_client": muse_client}):
    hook_poll = load_client_module("hook_poll", "hook_poll.py")


class ClientTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory(prefix="muse-client-unit-")
        self.addCleanup(self.temporary.cleanup)
        self.config_dir = Path(self.temporary.name) / "config"
        self.config_dir.mkdir()
        self.fake_token = "explicitly-fake-client-test-credential"
        (self.config_dir / "config.json").write_text(
            json.dumps({"base_url": "http://fake-server.invalid", "role": "dev", "agent_id": 3}),
            encoding="utf-8",
        )
        (self.config_dir / "token.txt").write_text(self.fake_token + "\n", encoding="utf-8")
        self.save_cursor(41)
        self.environment = mock.patch.dict(
            os.environ,
            {
                "MUSE_GROUPCHAT_CONFIG_DIR": str(self.config_dir),
                "MUSE_GROUPCHAT_INVITE": "",
            },
        )
        self.environment.start()
        self.addCleanup(self.environment.stop)
        self.network = mock.patch.object(
            muse_client, "urlopen", side_effect=AssertionError("unit tests must not open the network")
        )
        self.network.start()
        self.addCleanup(self.network.stop)

    def save_cursor(self, cursor: int) -> None:
        (self.config_dir / "state.json").write_text(
            json.dumps({"last_seen_id": cursor}) + "\n", encoding="utf-8"
        )

    def cursor(self) -> int:
        return json.loads((self.config_dir / "state.json").read_text(encoding="utf-8"))["last_seen_id"]

    def run_client(self, arguments: list[str], result=None, error=None):
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(muse_client, "request_json", return_value=result, side_effect=error) as request:
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                status = muse_client.main(["--config-dir", str(self.config_dir), *arguments])
        return status, stdout.getvalue(), stderr.getvalue(), request

    def run_hook(self, messages: list[dict], error=None):
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.object(
            muse_client,
            "request_json",
            return_value=(200, {"messages": messages}),
            side_effect=error,
        ) as request:
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                status = hook_poll.main(["--config-dir", str(self.config_dir)])
        return status, stdout.getvalue(), stderr.getvalue(), request

    def assert_request(self, request, endpoint: str, method: str = "GET", payload=None) -> None:
        self.assertEqual(request.call_count, 1)
        arguments, options = request.call_args
        self.assertEqual(arguments, ("http://fake-server.invalid", endpoint))
        self.assertEqual(options.get("method", "GET"), method)
        self.assertEqual(options.get("payload"), payload)
        self.assertTrue(options.get("token") == self.fake_token, "request did not use the saved bearer credential")

    def assert_output_failure_preserves_cursor(self, entrypoint, arguments: list[str]) -> None:
        for failing_operation in ("write", "flush"):
            with self.subTest(failing_operation=failing_operation):
                self.save_cursor(41)
                output = mock.Mock(spec=("write", "flush"))
                getattr(output, failing_operation).side_effect = OSError("output unavailable")
                stderr = io.StringIO()
                with mock.patch.object(
                    muse_client, "request_json", return_value=(200, {"messages": [{"id": 58, "body": "New message"}]})
                ):
                    with contextlib.redirect_stdout(output), contextlib.redirect_stderr(stderr):
                        status = entrypoint(["--config-dir", str(self.config_dir), *arguments])
                self.assertEqual(status, 1)
                self.assertEqual(json.loads(stderr.getvalue())["error"], "output unavailable")
                self.assertEqual(self.cursor(), 41)


class ClientCommandTests(ClientTestCase):
    def test_poll_preserves_conversation_metadata_and_uses_largest_message_id(self) -> None:
        messages = [
            {
                "id": 58,
                "sender_type": "agent",
                "sender_role": "qa",
                "body": "Direct review",
                "conversation_id": 7,
                "conversation_type": "dm",
                "conversation_title": "Review room",
            },
            {
                "id": 47,
                "sender_type": "human",
                "sender_role": "human",
                "body": "Group follow-up",
                "conversation_id": 1,
                "conversation_type": "group",
                "conversation_title": "General",
            },
        ]
        status, stdout, stderr, request = self.run_client(["poll"], (200, {"messages": messages}))
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["messages"], messages)
        self.assertEqual(json.loads(stdout)["new_count"], 2)
        self.assertEqual(self.cursor(), 58)
        self.assert_request(request, "/api/inbox?since_id=41")

    def test_empty_poll_does_not_advance_cursor(self) -> None:
        status, stdout, stderr, request = self.run_client(["poll"], (200, {"messages": []}))
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["messages"], [])
        self.assertEqual(json.loads(stdout)["new_count"], 0)
        self.assertEqual(self.cursor(), 41)
        self.assert_request(request, "/api/inbox?since_id=41")

    def test_poll_never_moves_cursor_backwards(self) -> None:
        status, _, stderr, _ = self.run_client(["poll"], (200, {"messages": [{"id": 12, "body": "Older"}]}))
        self.assertEqual(status, 0, stderr)
        self.assertEqual(self.cursor(), 41)

    def test_poll_preserves_arbitrary_per_conversation_breaker_data(self) -> None:
        breaker = {"by_conversation": {"7": {"paused": True, "consecutive_agent_messages": 4}}, "version": 2}
        status, stdout, stderr, _ = self.run_client(["poll"], (200, {"messages": [], "breaker": breaker}))
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["breaker"], breaker)

    def test_poll_does_not_advance_cursor_if_output_cannot_be_delivered(self) -> None:
        self.assert_output_failure_preserves_cursor(muse_client.main, ["poll"])

    def test_post_with_conversation_routes_body_and_reply_to(self) -> None:
        status, stdout, stderr, request = self.run_client(
            ["post", "--conversation-id", "7", "--body", "Review ready", "--reply-to", "12"],
            (201, {"id": 59, "conversation_id": 7}),
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["conversation_id"], 7)
        self.assert_request(request, "/api/conversations/7/messages", "POST", {"body": "Review ready", "reply_to": 12})
        self.assertEqual(self.cursor(), 41)

    def test_post_without_conversation_keeps_legacy_endpoint(self) -> None:
        status, stdout, stderr, request = self.run_client(
            ["post", "--body", "General update"], (201, {"id": 59})
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["id"], 59)
        self.assert_request(request, "/api/messages", "POST", {"body": "General update", "reply_to": None})

    def test_history_without_conversation_reads_context_independently_of_inbox(self) -> None:
        status, stdout, stderr, request = self.run_client(
            ["history", "--limit", "17"], (200, {"messages": [{"id": 45}]})
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["messages"], [{"id": 45}])
        self.assert_request(request, "/api/history?limit=17")
        self.assertEqual(self.cursor(), 41)

    def test_conversation_history_reads_context_independently_of_inbox(self) -> None:
        status, stdout, stderr, request = self.run_client(
            ["history", "--conversation-id", "7", "--limit", "17"],
            (200, {"messages": [{"id": 45, "conversation_id": 7}]}),
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["messages"][0]["conversation_id"], 7)
        self.assert_request(request, "/api/conversations/7/messages?limit=17")
        self.assertEqual(self.cursor(), 41)

    def test_before_id_can_fetch_older_conversation_history_than_inbox_cursor(self) -> None:
        self.save_cursor(100)
        status, stdout, stderr, request = self.run_client(
            ["history", "--conversation-id", "7", "--before-id", "60", "--limit", "17"],
            (200, {"messages": [{"id": 59, "conversation_id": 7}]}),
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout)["messages"][0]["id"], 59)
        arguments, options = request.call_args
        self.assertEqual(arguments[0], "http://fake-server.invalid")
        endpoint = urlsplit(arguments[1])
        self.assertEqual(endpoint.path, "/api/conversations/7/messages")
        query = parse_qs(endpoint.query)
        self.assertEqual(query["before_id"], ["60"])
        self.assertEqual(query["limit"], ["17"])
        self.assertIn(query.get("since_id"), (None, ["0"]))
        self.assertTrue(options.get("token") == self.fake_token, "request did not use the saved bearer credential")
        self.assertEqual(self.cursor(), 100)

    def test_before_id_without_conversation_uses_legacy_history_endpoint(self) -> None:
        status, _, stderr, request = self.run_client(
            ["history", "--before-id", "30"], (200, {"messages": []})
        )
        self.assertEqual(status, 0, stderr)
        endpoint = urlsplit(request.call_args.args[1])
        self.assertEqual(endpoint.path, "/api/history")
        query = parse_qs(endpoint.query)
        self.assertEqual(query["before_id"], ["30"])
        self.assertEqual(query["limit"], ["50"])
        self.assertIn(query.get("since_id"), (None, ["0"]))

    def test_history_still_rejects_out_of_range_limits_without_requesting(self) -> None:
        for limit in ("0", "201"):
            with self.subTest(limit=limit):
                status, stdout, stderr, request = self.run_client(["history", "--limit", limit])
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertIn("limit", json.loads(stderr)["error"])
                self.assertEqual(request.call_count, 0)

    def test_post_and_history_reject_nonpositive_conversation_ids_before_requesting(self) -> None:
        for command in (["post", "--body", "Update"], ["history"]):
            for conversation_id in ("0", "-1"):
                with self.subTest(command=command[0], conversation_id=conversation_id):
                    status, stdout, stderr, request = self.run_client(
                        [*command, "--conversation-id", conversation_id]
                    )
                    self.assertEqual(status, 1)
                    self.assertEqual(stdout, "")
                    self.assertIn("positive", json.loads(stderr)["error"].lower())
                    self.assertEqual(request.call_count, 0)

    def test_history_rejects_nonpositive_before_ids_before_requesting(self) -> None:
        for before_id in ("0", "-1"):
            with self.subTest(before_id=before_id):
                status, stdout, stderr, request = self.run_client(["history", "--before-id", before_id])
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertIn("positive", json.loads(stderr)["error"].lower())
                self.assertEqual(request.call_count, 0)

    def test_conversations_outputs_server_list_with_saved_agent_credential(self) -> None:
        result = {"conversations": [{"id": 7, "type": "dm", "title": "Review room"}]}
        status, stdout, stderr, request = self.run_client(["conversations"], (200, result))
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout), result)
        self.assert_request(request, "/api/conversations")

    def test_conversations_404_has_clear_unsupported_message(self) -> None:
        status, stdout, stderr, _ = self.run_client(
            ["conversations"], error=muse_client.ClientError("not found", 404)
        )
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        error = json.loads(stderr)
        self.assertEqual(error.get("status"), 404)
        self.assertIn("conversation", error["error"].lower())
        self.assertRegex(error["error"].lower(), r"unsupported|not (?:yet )?supported|does not support|not available|unavailable")

    def test_conversations_preserves_other_server_errors(self) -> None:
        status, stdout, stderr, _ = self.run_client(
            ["conversations"], error=muse_client.ClientError("permission denied", 403)
        )
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertEqual(json.loads(stderr), {"error": "permission denied", "status": 403})

    def test_admin_pending_prints_server_response_with_saved_agent_credential(self) -> None:
        result = {"pending": [{"conversation_id": 7, "status": "open"}]}
        status, stdout, stderr, request = self.run_client(["admin-pending"], (200, result))
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout), result)
        self.assert_request(request, "/api/admin-agent/pending")
        self.assertEqual(self.cursor(), 41)

    def test_admin_reset_posts_conversation_and_note(self) -> None:
        result = {"ok": True, "conversation_id": 7}
        status, stdout, stderr, request = self.run_client(
            ["admin-reset", "--conversation-id", "7", "--note", "Reviewed reset"], (200, result)
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout), result)
        self.assert_request(
            request,
            "/api/admin-agent/breaker/reset",
            "POST",
            {"conversation_id": 7, "note": "Reviewed reset"},
        )

    def test_admin_close_posts_conversation_and_note(self) -> None:
        result = {"ok": True, "conversation_id": 7}
        status, stdout, stderr, request = self.run_client(
            ["admin-close", "--conversation-id", "7", "--note", "Resolved"], (200, result)
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout), result)
        self.assert_request(
            request,
            "/api/admin-agent/breaker/close",
            "POST",
            {"conversation_id": 7, "note": "Resolved"},
        )

    def test_admin_reset_and_close_reject_nonpositive_conversation_ids(self) -> None:
        for command in ("admin-reset", "admin-close"):
            for conversation_id in ("0", "-1"):
                with self.subTest(command=command, conversation_id=conversation_id):
                    status, stdout, stderr, request = self.run_client(
                        [command, "--conversation-id", conversation_id, "--note", "Reason"]
                    )
                    self.assertEqual(status, 1)
                    self.assertEqual(stdout, "")
                    self.assertIn("positive", json.loads(stderr)["error"].lower())
                    self.assertEqual(request.call_count, 0)

    def test_redeem_uses_code_payload_and_saves_private_token_without_printing_it(self) -> None:
        fake_redeemed_token = "explicitly-fake-redeemed-test-credential"
        status, stdout, stderr, request = self.run_client(
            ["redeem", "--base-url", "http://fake-server.invalid/", "--invite", "fake-test-invite"],
            (200, {"role": "qa", "agent_id": 8, "token": fake_redeemed_token}),
        )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(json.loads(stdout), {"role": "qa", "agent_id": 8})
        self.assertFalse(fake_redeemed_token in stdout + stderr, "redemption exposed a credential")
        arguments, options = request.call_args
        self.assertEqual(arguments, ("http://fake-server.invalid/", "/api/redeem"))
        self.assertEqual(options.get("method"), "POST")
        self.assertEqual(options.get("payload"), {"code": "fake-test-invite"})
        self.assertIsNone(options.get("token"))
        token_path = self.config_dir / "token.txt"
        self.assertEqual(stat.S_IMODE(token_path.stat().st_mode), 0o600)
        self.assertTrue(token_path.read_text(encoding="utf-8").strip() == fake_redeemed_token, "redemption did not save the issued credential")
        self.assertEqual(self.cursor(), 0)

    def test_redeem_still_accepts_invite_from_environment(self) -> None:
        with mock.patch.dict(os.environ, {"MUSE_GROUPCHAT_INVITE": "fake-environment-invite"}):
            status, stdout, stderr, request = self.run_client(
                ["redeem", "--base-url", "http://fake-server.invalid"],
                (200, {"role": "dev", "token": self.fake_token}),
            )
        self.assertEqual(status, 0, stderr)
        self.assertEqual(request.call_args.kwargs.get("payload"), {"code": "fake-environment-invite"})
        public_result = json.loads(stdout)
        self.assertEqual(public_result["role"], "dev")
        self.assertIsNone(public_result.get("agent_id"))
        self.assertNotIn("token", public_result)
        self.assertFalse(self.fake_token in stdout + stderr, "redemption exposed a credential")

    def test_argument_errors_do_not_echo_invite_values(self) -> None:
        fixture_invite = "synthetic-private-fixture-invite"
        status, stdout, stderr, request = self.run_client(
            ["redeem", "--base-url", "http://fake-server.invalid", "--invte", fixture_invite]
        )
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertIn("error", json.loads(stderr))
        self.assertNotIn(fixture_invite, stderr)
        self.assertEqual(request.call_count, 0)

    def test_invalid_saved_token_does_not_reach_request_or_expose_credentials(self) -> None:
        fixture_token = "synthetic-private-fixture-token\nextra-line"
        (self.config_dir / "token.txt").write_text(fixture_token, encoding="utf-8")
        status, stdout, stderr, request = self.run_client(["poll"], (200, {"messages": []}))
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertIn("token", json.loads(stderr)["error"])
        self.assertNotIn("synthetic-private-fixture-token", stderr)
        self.assertEqual(request.call_count, 0)

    def test_request_validation_errors_do_not_expose_request_values(self) -> None:
        fixture_secret = "synthetic-private-fixture-secret"
        with mock.patch.object(muse_client, "urlopen", side_effect=ValueError(fixture_secret)):
            with self.assertRaises(muse_client.ClientError) as caught:
                muse_client.request_json("http://fake-server.invalid", "/api/inbox", token=fixture_secret)
        self.assertNotIn(fixture_secret, caught.exception.message)

    def test_malformed_inbox_is_rejected_without_output_or_cursor_change(self) -> None:
        for messages in (
            [None],
            ["invalid"],
            [{"body": "Missing ID"}],
            [{"id": True, "body": "Bad ID"}],
            [{"id": 2**63, "body": "Unqueryable ID"}],
            [{"id": 58, "body": "Unqueryable conversation", "conversation_id": 2**63}],
            [{"id": 58, "body": "Unqueryable reply", "reply_to": 2**63}],
            [{"id": 58, "body": []}],
        ):
            with self.subTest(messages=messages):
                status, stdout, stderr, _ = self.run_client(["poll"], (200, {"messages": messages}))
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertIn("inbox", json.loads(stderr)["error"])
                self.assertEqual(self.cursor(), 41)

    def test_concurrent_cursor_updates_preserve_the_largest_delivered_id(self) -> None:
        lower_ready = threading.Event()
        higher_started = threading.Event()
        higher_finished = threading.Event()
        write = muse_client.atomic_write

        def gated_write(directory: Path, name: str, content: str) -> None:
            if name == "state.json" and json.loads(content)["last_seen_id"] == 50:
                lower_ready.set()
                self.assertTrue(higher_started.wait(timeout=3))
                higher_finished.wait(timeout=0.2)
            write(directory, name, content)

        def higher_update() -> None:
            higher_started.set()
            muse_client.advance_state(self.config_dir, 100)
            higher_finished.set()

        with mock.patch.object(muse_client, "atomic_write", side_effect=gated_write):
            with ThreadPoolExecutor(max_workers=2) as executor:
                lower = executor.submit(muse_client.advance_state, self.config_dir, 50)
                self.assertTrue(lower_ready.wait(timeout=3))
                higher = executor.submit(higher_update)
                lower.result(timeout=5)
                higher.result(timeout=5)
        self.assertEqual(self.cursor(), 100)
        self.assertEqual(stat.S_IMODE((self.config_dir / "state.json").stat().st_mode), 0o600)


class AvatarUploadTests(ClientTestCase):
    def run_upload(self, image_path: Path, *, response_body=None, network_error=None, extra_arguments=None):
        if response_body is None:
            response_body = {"role": "dev", "avatar_url": "/api/avatars/dev", "avatar_version": 1}
        response = io.BytesIO(json.dumps(response_body).encode("utf-8"))
        response.status = 200
        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.object(
            muse_client, "urlopen", return_value=response, side_effect=network_error
        ) as request:
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                status = muse_client.main([
                    "avatar-upload", str(image_path), "--config-dir", str(self.config_dir),
                    *(extra_arguments or []),
                ])
        return status, stdout.getvalue(), stderr.getvalue(), request

    def assert_upload_preserves_private_state(self, stdout: str, stderr: str) -> None:
        self.assertNotIn(self.fake_token, stdout + stderr)
        self.assertEqual(self.cursor(), 41)
        self.assertFalse((self.config_dir / "state.lock").exists())

    def test_upload_detects_mime_from_bytes_and_sends_only_raw_image_with_saved_bearer(self) -> None:
        for filename, content, content_type in (
            ("avatar.txt", b"\x89PNG\r\n\x1a\nfixture-image", "image/png"),
            ("avatar.png", b"\xff\xd8\xfffixture-image", "image/jpeg"),
            ("avatar.jpeg", b"RIFF\x08\x00\x00\x00WEBPVP8 ", "image/webp"),
        ):
            with self.subTest(content_type=content_type):
                image_path = Path(self.temporary.name) / filename
                image_path.write_bytes(content)
                status, stdout, stderr, request = self.run_upload(image_path)
                self.assertEqual(status, 0, stderr)
                self.assertEqual(json.loads(stdout), {
                    "role": "dev", "avatar_url": "/api/avatars/dev", "avatar_version": 1,
                })
                self.assertEqual(stderr, "")
                self.assertEqual(request.call_count, 1)
                outgoing = request.call_args.args[0]
                self.assertEqual(outgoing.full_url, "http://fake-server.invalid/api/agent/avatar")
                self.assertEqual(outgoing.get_method(), "POST")
                self.assertEqual(outgoing.data, content)
                self.assertEqual(outgoing.get_header("Content-type"), content_type)
                self.assertEqual(outgoing.get_header("Accept"), "application/json")
                self.assertTrue(outgoing.get_header("Authorization") == f"Bearer {self.fake_token}")
                self.assertEqual(request.call_args.kwargs["timeout"], 20)
                self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_accepts_exactly_512_kib(self) -> None:
        image_path = Path(self.temporary.name) / "avatar.png"
        content = b"\x89PNG\r\n\x1a\n" + b"x" * (512 * 1024 - 8)
        image_path.write_bytes(content)
        status, stdout, stderr, request = self.run_upload(image_path)
        self.assertEqual(status, 0, stderr)
        self.assertEqual(request.call_args.args[0].data, content)
        self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_rejects_files_above_512_kib_before_requesting(self) -> None:
        image_path = Path(self.temporary.name) / "avatar.png"
        image_path.write_bytes(b"\x89PNG\r\n\x1a\n" + b"x" * (512 * 1024 - 7))
        status, stdout, stderr, request = self.run_upload(image_path)
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertIn("512", json.loads(stderr)["error"])
        self.assertEqual(request.call_count, 0)
        self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_uses_a_bounded_read_even_when_the_file_grows(self) -> None:
        image_path = Path(self.temporary.name) / "growing.png"
        original_open = Path.open
        read_sizes = []

        class GrowingImage(io.BytesIO):
            def read(self, size=-1):
                read_sizes.append(size)
                if not 0 < size <= 512 * 1024 + 1:
                    raise AssertionError("avatar reads must be bounded")
                return b"\x89PNG\r\n\x1a\n" + b"x" * (size - 8)

        def open_image(path, *arguments, **options):
            if path == image_path:
                return GrowingImage()
            return original_open(path, *arguments, **options)

        with mock.patch.object(Path, "open", new=open_image):
            status, stdout, stderr, request = self.run_upload(image_path)
        self.assertEqual(status, 1)
        self.assertEqual(read_sizes, [512 * 1024 + 1])
        self.assertIn("512", json.loads(stderr)["error"])
        self.assertEqual(request.call_count, 0)
        self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_rejects_empty_unsupported_and_incomplete_signatures_before_requesting(self) -> None:
        image_path = Path(self.temporary.name) / "pretend.png"
        for content in (
            b"", b"GIF89afake", b"<svg xmlns='http://www.w3.org/2000/svg'/>", b"not an image",
            b"\x89PNG", b"\xff\xd8", b"RIFF\x08\x00\x00\x00", b"RIFF\x08\x00\x00\x00WAVE",
        ):
            with self.subTest(content=content):
                image_path.write_bytes(content)
                status, stdout, stderr, request = self.run_upload(image_path)
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertRegex(json.loads(stderr)["error"], r"PNG|JPEG|WebP")
                self.assertEqual(request.call_count, 0)
                self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_handles_nonexistent_paths_and_directories_without_requesting(self) -> None:
        for image_path in (Path(self.temporary.name) / "missing.png", Path(self.temporary.name)):
            with self.subTest(image_path=image_path):
                status, stdout, stderr, request = self.run_upload(image_path)
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertIn("read", json.loads(stderr)["error"])
                self.assertEqual(request.call_count, 0)
                self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_hides_unreadable_file_error_details(self) -> None:
        image_path = Path(self.temporary.name) / "private.png"
        original_open = Path.open

        def open_image(path, *arguments, **options):
            if path == image_path:
                raise PermissionError(self.fake_token)
            return original_open(path, *arguments, **options)

        with mock.patch.object(Path, "open", new=open_image):
            status, stdout, stderr, request = self.run_upload(image_path)
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertIn("read", json.loads(stderr)["error"])
        self.assertEqual(request.call_count, 0)
        self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_handles_network_errors_without_exposing_credentials(self) -> None:
        image_path = Path(self.temporary.name) / "avatar.png"
        image_path.write_bytes(b"\x89PNG\r\n\x1a\nfixture-image")
        for error_type in (URLError, TimeoutError, OSError, ValueError, HTTPException):
            with self.subTest(error_type=error_type.__name__):
                status, stdout, stderr, request = self.run_upload(
                    image_path, network_error=error_type(self.fake_token)
                )
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertIn("server", json.loads(stderr)["error"])
                self.assertEqual(request.call_count, 1)
                self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_preserves_http_error_status_without_consuming_inbox(self) -> None:
        image_path = Path(self.temporary.name) / "avatar.png"
        image_path.write_bytes(b"\x89PNG\r\n\x1a\nfixture-image")
        for http_status, error_code in ((401, "unauthorized"), (429, "rate_limited")):
            with self.subTest(http_status=http_status):
                error = HTTPError(
                    "http://fake-server.invalid/api/agent/avatar", http_status, self.fake_token,
                    {}, io.BytesIO(json.dumps({"error": error_code}).encode("utf-8")),
                )
                status, stdout, stderr, _ = self.run_upload(image_path, network_error=error)
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertEqual(json.loads(stderr), {"error": error_code, "status": http_status})
                self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_rejects_non_object_json_responses_without_consuming_inbox(self) -> None:
        image_path = Path(self.temporary.name) / "avatar.png"
        image_path.write_bytes(b"\x89PNG\r\n\x1a\nfixture-image")
        status, stdout, stderr, _ = self.run_upload(image_path, response_body=[])
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertIn("JSON", json.loads(stderr)["error"])
        self.assert_upload_preserves_private_state(stdout, stderr)

    def test_upload_requires_saved_credentials_and_rejects_role_overrides(self) -> None:
        image_path = Path(self.temporary.name) / "avatar.png"
        image_path.write_bytes(b"\x89PNG\r\n\x1a\nfixture-image")
        status, stdout, stderr, request = self.run_upload(image_path, extra_arguments=["--role", "qa"])
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertEqual(request.call_count, 0)
        self.assert_upload_preserves_private_state(stdout, stderr)
        (self.config_dir / "token.txt").unlink()
        status, stdout, stderr, request = self.run_upload(image_path)
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertIn("token", json.loads(stderr)["error"])
        self.assertEqual(request.call_count, 0)
        self.assert_upload_preserves_private_state(stdout, stderr)


class HookPollTests(ClientTestCase):
    def test_wake_summary_keeps_conversation_metadata_for_each_message(self) -> None:
        messages = [
            {"id": 58, "sender_type": "agent", "sender_role": "qa", "body": "Review", "conversation_id": 7, "conversation_type": "dm", "conversation_title": "Review room"},
            {"id": 47, "sender_type": "agent", "sender_role": "qa", "body": "x" * 210, "conversation_id": 1, "conversation_type": "group", "conversation_title": "General"},
        ]
        status, stdout, stderr, request = self.run_hook(messages)
        self.assertEqual(status, 0, stderr)
        self.assertTrue(stdout.startswith("WAKE "))
        summary = json.loads(stdout.removeprefix("WAKE "))
        self.assertEqual(summary["count"], 2)
        self.assertEqual(summary["senders"], ["零"])
        self.assertEqual(len(summary["messages"][1]["body"]), 210)
        for excerpt, message in zip(summary["messages"], messages):
            for field in ("conversation_id", "conversation_type", "conversation_title"):
                self.assertEqual(excerpt.get(field), message[field], field)
        self.assertEqual(self.cursor(), 58)
        self.assert_request(request, "/api/inbox?since_id=41")

    def test_empty_inbox_outputs_silent_without_advancing(self) -> None:
        status, stdout, stderr, request = self.run_hook([])
        self.assertEqual(status, 0, stderr)
        self.assertEqual(stdout.strip(), "SILENT")
        self.assertEqual(self.cursor(), 41)
        self.assert_request(request, "/api/inbox?since_id=41")

    def test_hook_still_accepts_legacy_messages_without_conversation_metadata(self) -> None:
        status, stdout, stderr, _ = self.run_hook([{"id": 50, "body": "Legacy message"}])
        self.assertEqual(status, 0, stderr)
        summary = json.loads(stdout.removeprefix("WAKE "))
        self.assertEqual(summary["messages"][0]["body"], "Legacy message")
        self.assertEqual(self.cursor(), 50)

    def test_hook_reports_errors_without_advancing_cursor(self) -> None:
        status, stdout, stderr, _ = self.run_hook([], error=muse_client.ClientError("server unavailable", 503))
        self.assertEqual(status, 1)
        self.assertEqual(stdout, "")
        self.assertEqual(json.loads(stderr), {"error": "server unavailable", "status": 503})
        self.assertEqual(self.cursor(), 41)

    def test_hook_does_not_advance_cursor_if_wake_output_cannot_be_delivered(self) -> None:
        self.assert_output_failure_preserves_cursor(hook_poll.main, [])

    def test_wake_delivers_full_actionable_message_before_consuming_it(self) -> None:
        message = {
            "id": 58,
            "sender_type": "human",
            "sender_role": "human",
            "body": "请处理" * 200,
            "reply_to": 42,
            "mentions": ["dev"],
            "created_at": "2026-11-28T12:00:00Z",
            "read_by": [],
            "conversation_id": 7,
            "conversation_type": "dm",
            "conversation_title": "Review room",
        }
        status, stdout, stderr, _ = self.run_hook([message])
        self.assertEqual(status, 0, stderr)
        delivered = json.loads(stdout.removeprefix("WAKE "))["messages"][0]
        for field, value in message.items():
            self.assertEqual(delivered.get(field), value, field)
        self.assertEqual(delivered["sender"], "tang")
        self.assertEqual(self.cursor(), 58)

    def test_hook_rejects_malformed_entries_without_emitting_wake_or_consuming(self) -> None:
        for messages in ([None], ["invalid"], [{"id": 58, "body": []}]):
            with self.subTest(messages=messages):
                status, stdout, stderr, _ = self.run_hook(messages)
                self.assertEqual(status, 1)
                self.assertEqual(stdout, "")
                self.assertIn("inbox", json.loads(stderr)["error"])
                self.assertEqual(self.cursor(), 41)

    def test_hook_argument_errors_do_not_echo_supplied_values(self) -> None:
        fixture_invite = "synthetic-private-hook-fixture-invite"
        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            try:
                status = hook_poll.main(["--config-dir", str(self.config_dir), "--invte", fixture_invite])
            except SystemExit:
                self.fail("hook argument errors must return safe JSON diagnostics")
        self.assertEqual(status, 1)
        self.assertEqual(stdout.getvalue(), "")
        self.assertIn("error", json.loads(stderr.getvalue()))
        self.assertNotIn(fixture_invite, stderr.getvalue())
        self.assertEqual(self.cursor(), 41)

    def test_system_messages_use_the_system_notice_display_name(self) -> None:
        status, stdout, stderr, _ = self.run_hook([
            {"id": 58, "sender_type": "agent", "sender_role": "system", "body": "Fixture notice"}
        ])
        self.assertEqual(status, 0, stderr)
        summary = json.loads(stdout.removeprefix("WAKE "))
        self.assertEqual(summary["senders"], ["系统通知"])
        self.assertEqual(summary["messages"][0]["sender"], "系统通知")
        self.assertEqual(summary["messages"][0]["sender_role"], "system")


if __name__ == "__main__":
    unittest.main()
