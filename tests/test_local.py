#!/usr/bin/env python3
"""Run local Rust API, Python client, and UI checks without listening sockets."""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]


def run_checks() -> int:
    """Run independent checks and preserve any nonzero exit status."""

    checks = (
        (
            "Rust API and persistence regressions (in process)",
            ["cargo", "test", "--offline", "--manifest-path", str(ROOT / "server-rust/Cargo.toml")],
        ),
        (
            "Python client and checker regressions (offline fixtures)",
            [sys.executable, "-m", "unittest", "discover", "-s", str(ROOT / "tests"), "-p", "test_*.py"],
        ),
        (
            "Embedded UI source security",
            [sys.executable, str(ROOT / "tests/ui_static_check.py")],
        ),
        (
            "HTML consistency and JavaScript syntax",
            [sys.executable, str(ROOT / "tests/test_ui.py")],
        ),
        (
            "UI state and navigation regressions (offline JavaScript)",
            ["node", str(ROOT / "tests/test_ui_logic.mjs")],
        ),
        (
            "UI read receipt regressions (offline JavaScript)",
            ["node", str(ROOT / "tests/test_ui_receipts.mjs")],
        ),
        (
            "UI pinned message regressions (offline JavaScript)",
            ["node", str(ROOT / "tests/test_ui_pins.mjs")],
        ),
        (
            "UI avatar upload and rendering regressions (offline JavaScript)",
            ["node", str(ROOT / "tests/test_ui_avatars.mjs")],
        ),
        (
            "UI behavior regressions (offline JavaScript)",
            ["node", str(ROOT / "tests/test_ui_regressions.mjs")],
        ),
        (
            "UI usability regressions (offline JavaScript)",
            ["node", str(ROOT / "tests/test_ui_ux.mjs")],
        ),
        (
            "UI mobile viewport and focus regressions (offline JavaScript)",
            ["node", str(ROOT / "tests/test_ui_mobile.mjs")],
        ),
    )
    environment = os.environ.copy()
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    failed = 0
    for label, command in checks:
        print(f"RUN - {label}", flush=True)
        try:
            result = subprocess.run(command, cwd=ROOT, env=environment, check=False)
        except OSError as error:
            failed += 1
            print(f"FAIL - {label}: could not start check ({type(error).__name__})", flush=True)
            continue
        if result.returncode:
            failed += 1
            print(f"FAIL - {label}: exit {result.returncode}", flush=True)
        else:
            print(f"PASS - {label}", flush=True)
    print(f"SUMMARY - {len(checks) - failed} passed, {failed} failed", flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(run_checks())
