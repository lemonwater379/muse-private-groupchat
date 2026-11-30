#!/usr/bin/env python3
"""Polling hook that emits SILENT or WAKE for an agent runtime."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

from muse_client import ClientError, JsonArgumentParser, advance_state, default_config_dir, fetch_inbox


DISPLAY_NAMES = {
    "human": "tang",
    "pm": "Muse",
    "dev": "小怪兽",
    "qa": "零",
    "ops": "守岸人",
    "system": "系统通知",
}


def wake_summary(messages: list[dict[str, Any]]) -> dict[str, Any]:
    """Deliver complete actionable messages before their inbox cursor is consumed."""

    senders = list(
        dict.fromkeys(
            DISPLAY_NAMES.get(message.get("sender_role"), "未知发送者")
            for message in messages
        )
    )
    excerpts = [
        {
            **message,
            "sender": DISPLAY_NAMES.get(message.get("sender_role"), "未知发送者"),
        }
        for message in messages
    ]
    return {"count": len(messages), "senders": senders, "messages": excerpts}


def build_parser() -> argparse.ArgumentParser:
    """Build hook options."""

    parser = JsonArgumentParser(description="Check the Muse group-chat inbox")
    parser.add_argument("--config-dir", type=Path, default=default_config_dir())
    return parser


def main(argv: list[str] | None = None) -> int:
    """Fetch relevant messages, print a wake signal, then commit its cursor."""

    try:
        args = build_parser().parse_args(argv)
        config_dir = args.config_dir.expanduser()
        result, cursor = fetch_inbox(config_dir)
        messages = result["messages"]
        if not messages:
            sys.stdout.write("SILENT\n")
            sys.stdout.flush()
            return 0

        summary = wake_summary(messages)
        sys.stdout.write(
            "WAKE " + json.dumps(summary, ensure_ascii=False, separators=(",", ":")) + "\n"
        )
        sys.stdout.flush()
        advance_state(config_dir, cursor)
        return 0
    except ClientError as error:
        sys.stderr.write(json.dumps(error.as_json(), separators=(",", ":")) + "\n")
        sys.stderr.flush()
        return 1
    except (OSError, ValueError) as error:
        sys.stderr.write(json.dumps({"error": str(error)}, separators=(",", ":")) + "\n")
        sys.stderr.flush()
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
