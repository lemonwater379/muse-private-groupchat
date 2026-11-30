#!/usr/bin/env python3
"""Polling command-line client for the local Muse chat service."""

from __future__ import annotations

import argparse
import fcntl
from http.client import HTTPException
import json
import os
import sys
import tempfile
from pathlib import Path
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import Request, urlopen


DEFAULT_CONFIG_DIR = Path.home() / ".config" / "muse-groupchat"
REQUEST_TIMEOUT_SECONDS = 20
MAX_DATABASE_ID = 2**63 - 1
MAX_AVATAR_BYTES = 512 * 1024


class ClientError(Exception):
    """A safe client-facing error with an optional HTTP status."""

    def __init__(self, message: str, status: int | None = None):
        super().__init__(message)
        self.message = message
        self.status = status

    def as_json(self) -> dict[str, Any]:
        """Return a JSON-safe description without exposing request credentials."""

        result: dict[str, Any] = {"error": self.message}
        if self.status is not None:
            result["status"] = self.status
        return result


class JsonArgumentParser(argparse.ArgumentParser):
    """Raise a client error instead of printing non-JSON argument diagnostics."""

    def error(self, message: str) -> None:
        del message
        raise ClientError("invalid arguments; run --help for usage")


def default_config_dir() -> Path:
    """Resolve the configured client directory from CLI environment defaults."""

    return Path(os.environ.get("MUSE_GROUPCHAT_CONFIG_DIR", str(DEFAULT_CONFIG_DIR))).expanduser()


def ensure_private_directory(config_dir: Path) -> None:
    """Create the configuration directory with owner-only permissions."""

    config_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    os.chmod(config_dir, 0o700)


def atomic_write(config_dir: Path, name: str, content: str) -> None:
    """Atomically replace a private configuration file."""

    ensure_private_directory(config_dir)
    descriptor, temporary_name = tempfile.mkstemp(prefix=f".{name}.", dir=config_dir)
    temporary_path = Path(temporary_name)
    try:
        os.fchmod(descriptor, 0o600)
        with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary_path, config_dir / name)
        os.chmod(config_dir / name, 0o600)
    except Exception:
        try:
            os.close(descriptor)
        except OSError:
            pass
        temporary_path.unlink(missing_ok=True)
        raise


def read_json_file(path: Path, default: dict[str, Any] | None = None) -> dict[str, Any]:
    """Read a JSON object from disk, using an optional default when absent."""

    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        if default is not None:
            return default
        raise ClientError("client is not configured; redeem an invite first")
    except (OSError, json.JSONDecodeError) as exc:
        raise ClientError(f"could not read {path.name}") from exc
    if not isinstance(value, dict):
        raise ClientError(f"{path.name} must contain a JSON object")
    return value


def load_config(config_dir: Path) -> dict[str, Any]:
    """Read the saved service URL and role configuration."""

    config = read_json_file(config_dir / "config.json")
    if not isinstance(config.get("base_url"), str) or not config["base_url"]:
        raise ClientError("config.json is missing base_url")
    if not isinstance(config.get("role"), str) or not config["role"]:
        raise ClientError("config.json is missing role")
    agent_id = config.get("agent_id")
    if agent_id is not None and (
        isinstance(agent_id, bool) or not isinstance(agent_id, int)
    ):
        raise ClientError("config.json has an invalid agent_id")
    return config


def load_token(config_dir: Path) -> str:
    """Read the bearer token from its owner-only token file."""

    try:
        token = (config_dir / "token.txt").read_text(encoding="utf-8").strip()
    except OSError as exc:
        raise ClientError("client token is unavailable; redeem an invite first") from exc
    if not token:
        raise ClientError("client token is empty; redeem an invite again")
    if not token.isascii() or not token.isprintable() or " " in token:
        raise ClientError("client token is invalid; redeem an invite again")
    return token


def request_json(
    base_url: str,
    endpoint: str,
    *,
    method: str = "GET",
    payload: dict[str, Any] | None = None,
    raw_body: bytes | None = None,
    content_type: str | None = None,
    token: str | None = None,
) -> tuple[int, dict[str, Any]]:
    """Send an optional JSON or raw body and decode a JSON response object."""

    url = base_url.rstrip("/") + endpoint
    headers = {"Accept": "application/json"}
    data = raw_body
    if content_type is not None:
        headers["Content-Type"] = content_type
    if payload is not None:
        data = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        headers["Content-Type"] = "application/json; charset=utf-8"
    if token is not None:
        headers["Authorization"] = f"Bearer {token}"
    try:
        request = Request(url, data=data, headers=headers, method=method)
        with urlopen(request, timeout=REQUEST_TIMEOUT_SECONDS) as response:
            status = response.status
            raw = response.read()
    except HTTPError as error:
        status = error.code
        raw = error.read()
    except (URLError, TimeoutError, OSError, ValueError, HTTPException) as exc:
        raise ClientError("could not reach the group-chat server") from exc

    try:
        result = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ClientError("server returned an invalid JSON response", status) from exc
    if not isinstance(result, dict):
        raise ClientError("server returned a non-object JSON response", status)
    if status >= 400:
        message = result.get("error")
        if not isinstance(message, str):
            message = "request failed"
        raise ClientError(message, status)
    return status, result


def read_avatar(image_path: Path) -> tuple[bytes, str]:
    """Read a bounded avatar file and detect its MIME type from image bytes."""

    try:
        with image_path.expanduser().open("rb") as stream:
            content = stream.read(MAX_AVATAR_BYTES + 1)
    except (OSError, ValueError, RuntimeError) as exc:
        raise ClientError("could not read avatar image") from exc
    if len(content) > MAX_AVATAR_BYTES:
        raise ClientError("avatar must be at most 512 KiB")
    if content.startswith(b"\x89PNG\r\n\x1a\n"):
        return content, "image/png"
    if content.startswith(b"\xff\xd8\xff"):
        return content, "image/jpeg"
    if content.startswith(b"RIFF") and len(content) >= 12 and content[8:12] == b"WEBP":
        return content, "image/webp"
    raise ClientError("avatar must be a PNG, JPEG, or WebP image")


def save_redeemed_credentials(
    config_dir: Path,
    *,
    base_url: str,
    role: str,
    agent_id: int | None,
    token: str,
) -> None:
    """Persist the bearer token privately and save its non-secret metadata."""

    atomic_write(config_dir, "token.txt", token + "\n")
    config = {"base_url": base_url.rstrip("/"), "role": role, "agent_id": agent_id}
    atomic_write(config_dir, "config.json", json.dumps(config, separators=(",", ":")) + "\n")
    atomic_write(config_dir, "state.json", '{"last_seen_id":0}\n')


def read_last_seen(config_dir: Path) -> int:
    """Return the saved inbox cursor, defaulting to zero for a new client."""

    state = read_json_file(config_dir / "state.json", {"last_seen_id": 0})
    last_seen = state.get("last_seen_id", 0)
    if isinstance(last_seen, bool) or not isinstance(last_seen, int) or last_seen < 0:
        raise ClientError("state.json has an invalid last_seen_id")
    return last_seen


def fetch_inbox(config_dir: Path) -> tuple[dict[str, Any], int]:
    """Fetch inbox messages after the cursor without advancing local state."""

    config = load_config(config_dir)
    token = load_token(config_dir)
    since_id = read_last_seen(config_dir)
    query = urlencode({"since_id": since_id})
    _, result = request_json(
        config["base_url"], f"/api/inbox?{query}", token=token
    )
    messages = result.get("messages")
    if not isinstance(messages, list) or any(
        not isinstance(message, dict)
        or isinstance(message.get("id"), bool)
        or not isinstance(message.get("id"), int)
        or message["id"] <= 0
        or message["id"] > MAX_DATABASE_ID
        or not isinstance(message.get("body"), str)
        for message in messages
    ):
        raise ClientError("server returned an invalid inbox")
    for message in messages:
        for field in ("sender_type", "sender_role", "conversation_type", "conversation_title"):
            if field in message and not isinstance(message[field], str):
                raise ClientError("server returned an invalid inbox")
        for field in ("conversation_id", "reply_to"):
            value = message.get(field)
            if value is not None and (
                isinstance(value, bool)
                or not isinstance(value, int)
                or not 1 <= value <= MAX_DATABASE_ID
            ):
                raise ClientError("server returned an invalid inbox")
    ids = [message["id"] for message in messages]
    return result, max(ids, default=since_id)


def advance_state(config_dir: Path, new_cursor: int) -> None:
    """Advance the stored cursor monotonically after output is delivered."""

    ensure_private_directory(config_dir)
    descriptor = os.open(config_dir / "state.lock", os.O_CREAT | os.O_WRONLY, 0o600)
    with os.fdopen(descriptor, "a", encoding="utf-8") as lock_file:
        os.fchmod(lock_file.fileno(), 0o600)
        fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
        current = read_last_seen(config_dir)
        if new_cursor > current:
            atomic_write(
                config_dir,
                "state.json",
                json.dumps({"last_seen_id": new_cursor}, separators=(",", ":")) + "\n",
            )


def output_json(value: dict[str, Any]) -> None:
    """Write one compact JSON value to stdout and flush it to the caller."""

    sys.stdout.write(json.dumps(value, ensure_ascii=False, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def build_parser() -> argparse.ArgumentParser:
    """Build the CLI command parser."""

    parser = JsonArgumentParser(description="Poll and post to Muse conversations")
    parser.add_argument("--config-dir", type=Path, default=default_config_dir())
    subparsers = parser.add_subparsers(dest="command", required=True)

    redeem = subparsers.add_parser("redeem", help="redeem an invite and save credentials")
    redeem.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)
    redeem.add_argument("--base-url", required=True)
    redeem.add_argument("--invite", default=os.environ.get("MUSE_GROUPCHAT_INVITE"))

    poll = subparsers.add_parser("poll", help="read relevant messages since the saved cursor")
    poll.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)

    post = subparsers.add_parser("post", help="post an agent message")
    post.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)
    post.add_argument("--body", required=True)
    post.add_argument("--reply-to", type=int)
    post.add_argument("--conversation-id", type=int, help="post to this conversation")

    history = subparsers.add_parser("history", help="read conversation history")
    history.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)
    history.add_argument("--limit", type=int, default=50)
    history.add_argument("--conversation-id", type=int, help="read this conversation")
    history.add_argument(
        "--before-id", type=int, help="read messages older than this ID, ignoring the inbox cursor"
    )

    conversations = subparsers.add_parser("conversations", help="list your conversations")
    conversations.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)

    avatar_upload = subparsers.add_parser(
        "avatar-upload",
        help="upload your PNG, JPEG, or WebP avatar (up to 512 KiB)",
        description="Upload a PNG, JPEG, or WebP image of at most 512 KiB as your own avatar.",
    )
    avatar_upload.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)
    avatar_upload.add_argument("image_path", type=Path)

    admin_pending = subparsers.add_parser("admin-pending", help="list pending agent-admin requests")
    admin_pending.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)

    for command, help_text in (
        ("admin-reset", "reset an agent conversation"),
        ("admin-close", "close an agent conversation"),
    ):
        admin_action = subparsers.add_parser(command, help=help_text)
        admin_action.add_argument("--config-dir", type=Path, default=argparse.SUPPRESS)
        admin_action.add_argument("--conversation-id", type=int, required=True)
        admin_action.add_argument("--note", required=True)
    return parser


def run_command(args: argparse.Namespace) -> None:
    """Run the requested CLI operation and print only its public response."""

    config_dir: Path = args.config_dir.expanduser()
    ensure_private_directory(config_dir)

    if args.command == "redeem":
        invite = args.invite or os.environ.get("MUSE_GROUPCHAT_INVITE")
        if not invite:
            raise ClientError("provide --invite or set MUSE_GROUPCHAT_INVITE")
        _, result = request_json(
            args.base_url,
            "/api/redeem",
            method="POST",
            payload={"code": invite},
        )
        role = result.get("role")
        agent_id = result.get("agent_id")
        token = result.get("token")
        if (
            not isinstance(role, str)
            or (
                agent_id is not None
                and (isinstance(agent_id, bool) or not isinstance(agent_id, int))
            )
            or not isinstance(token, str)
        ):
            raise ClientError("server returned an invalid redemption response")
        save_redeemed_credentials(
            config_dir,
            base_url=args.base_url,
            role=role,
            agent_id=agent_id,
            token=token,
        )
        output_json({"role": role, "agent_id": agent_id})
        return

    config = load_config(config_dir)
    token = load_token(config_dir)
    if args.command in {"post", "history", "admin-reset", "admin-close"}:
        if args.conversation_id is not None and args.conversation_id <= 0:
            raise ClientError("conversation-id must be a positive integer")
    if args.command == "poll":
        result, cursor = fetch_inbox(config_dir)
        messages = result["messages"]
        output_json({
            "messages": messages,
            "breaker": result.get("breaker", {"paused": False, "consecutive_agent_messages": 0}),
            "new_count": len(messages),
        })
        if messages:
            advance_state(config_dir, cursor)
    elif args.command == "avatar-upload":
        content, content_type = read_avatar(args.image_path)
        _, result = request_json(
            config["base_url"],
            "/api/agent/avatar",
            method="POST",
            raw_body=content,
            content_type=content_type,
            token=token,
        )
        output_json(result)
    elif args.command == "post":
        payload: dict[str, Any] = {"body": args.body, "reply_to": args.reply_to}
        endpoint = "/api/messages"
        if args.conversation_id is not None:
            endpoint = f"/api/conversations/{args.conversation_id}/messages"
        _, result = request_json(
            config["base_url"], endpoint, method="POST", payload=payload, token=token
        )
        output_json(result)
    elif args.command == "history":
        if not 1 <= args.limit <= 200:
            raise ClientError("limit must be between 1 and 200")
        if args.before_id is not None and args.before_id <= 0:
            raise ClientError("before-id must be a positive integer")
        parameters = {
            "limit": args.limit,
        }
        if args.before_id is not None:
            parameters["before_id"] = args.before_id
        endpoint = "/api/history"
        if args.conversation_id is not None:
            endpoint = f"/api/conversations/{args.conversation_id}/messages"
        query = urlencode(parameters)
        _, result = request_json(
            config["base_url"], f"{endpoint}?{query}", token=token
        )
        output_json(result)
    elif args.command == "conversations":
        try:
            _, result = request_json(
                config["base_url"], "/api/conversations", token=token
            )
        except ClientError as error:
            if error.status == 404:
                raise ClientError(
                    "server does not support listing conversations (GET /api/conversations)", 404
                ) from error
            raise
        output_json(result)
    elif args.command == "admin-pending":
        _, result = request_json(
            config["base_url"], "/api/admin-agent/pending", token=token
        )
        output_json(result)
    elif args.command in {"admin-reset", "admin-close"}:
        action = "reset" if args.command == "admin-reset" else "close"
        _, result = request_json(
            config["base_url"],
            f"/api/admin-agent/breaker/{action}",
            method="POST",
            payload={"conversation_id": args.conversation_id, "note": args.note},
            token=token,
        )
        output_json(result)


def main(argv: list[str] | None = None) -> int:
    """Parse arguments, emit JSON errors to stderr, and return an exit status."""

    try:
        parser = build_parser()
        args = parser.parse_args(argv)
        run_command(args)
    except ClientError as error:
        output = error.as_json()
        sys.stderr.write(json.dumps(output, ensure_ascii=False, separators=(",", ":")) + "\n")
        sys.stderr.flush()
        return 1
    except (OSError, ValueError) as error:
        sys.stderr.write(
            json.dumps({"error": str(error)}, ensure_ascii=False, separators=(",", ":")) + "\n"
        )
        sys.stderr.flush()
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
