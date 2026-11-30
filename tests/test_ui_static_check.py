#!/usr/bin/env python3
"""Standard-library tests for the self-contained UI security checker."""

from __future__ import annotations

import contextlib
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import ui_static_check


SAFE_HTML = """<!doctype html>
<html><head><style nonce="__CSP_NONCE__">body { color: black; }</style></head>
<body><a href="#messages">Messages</a><ol id="messages"></ol>
<script nonce="__CSP_NONCE__">"use strict";</script></body></html>
"""


class StaticCheckTests(unittest.TestCase):
    def check(self, html: str) -> list[str]:
        return ui_static_check.check_html(html.encode("utf-8"))

    def test_accepts_self_contained_html_with_request_nonces(self) -> None:
        self.assertEqual(self.check(SAFE_HTML), [])

    def test_checks_every_script_and_style(self) -> None:
        for tag in ("script", "style"):
            with self.subTest(tag=tag):
                errors = self.check(SAFE_HTML + f"<{tag}></{tag}>")
                self.assertTrue(any("nonce" in error for error in errors))

    def test_rejects_empty_hardcoded_or_duplicate_nonce(self) -> None:
        for nonce in ("nonce", 'nonce=""', 'nonce="fixed"',
                      'nonce="__CSP_NONCE__" nonce="__CSP_NONCE__"'):
            with self.subTest(nonce=nonce):
                self.assertTrue(self.check(f"<script {nonce}></script>"))

    def test_accepts_case_insensitive_html_attributes(self) -> None:
        self.assertEqual(self.check('<SCRIPT NONCE="__CSP_NONCE__"></SCRIPT>'), [])

    def test_rejects_unterminated_or_self_closing_script_and_style(self) -> None:
        for tag in ("script", "style"):
            for ending in ("/>", ">"):
                with self.subTest(tag=tag, ending=ending):
                    self.assertTrue(self.check(f'<{tag} nonce="__CSP_NONCE__"{ending}'))

    def test_rejects_event_handlers_and_style_attributes_even_if_empty(self) -> None:
        for attribute in ('onclick="send()"', 'ONLOAD=""', 'onfocus', 'style=""'):
            with self.subTest(attribute=attribute):
                self.assertTrue(self.check(f"<div {attribute}></div>"))

    def test_rejects_off_document_html_references(self) -> None:
        for html in (
            '<script nonce="__CSP_NONCE__" src="/app.js"></script>',
            '<link rel="stylesheet" href="https://assets.invalid/ui.css">',
            '<img src="//assets.invalid/image.png">',
            '<img srcset="/small.png 1x, /large.png 2x">',
            '<video poster="/poster.png"></video>',
            '<object data="/document.svg"></object>',
            '<svg><use xlink:href="/icons.svg#send"></use></svg>',
            '<form action="https://submit.invalid/"></form>',
            '<a href="javascript:send()">Send</a>',
            '<img src="">',
            '<a href="&#104;ttps://assets.invalid/">Link</a>',
        ):
            with self.subTest(html=html):
                self.assertTrue(self.check(html))

    def test_accepts_only_fixed_avatar_image_endpoints(self) -> None:
        for role in ("pm", "dev", "qa", "ops", "human"):
            for prefix in ("", "/"):
                for version in ("", "?v=0", "?v=17"):
                    with self.subTest(role=role, prefix=prefix, version=version):
                        self.assertEqual(
                            self.check(f'<img src="{prefix}api/avatars/{role}{version}" alt="">'),
                            [],
                        )

    def test_avatar_exception_applies_only_to_img_src(self) -> None:
        for html in (
            '<script nonce="__CSP_NONCE__" src="api/avatars/dev"></script>',
            '<iframe src="api/avatars/dev"></iframe>',
            '<input type="image" src="api/avatars/dev">',
            '<video src="api/avatars/dev"></video>',
            '<video poster="api/avatars/dev"></video>',
            '<object data="api/avatars/dev"></object>',
            '<link rel="preload" href="api/avatars/dev">',
            '<a href="api/avatars/dev">Avatar</a>',
            '<svg><image href="api/avatars/dev" /></svg>',
            '<img srcset="api/avatars/dev 1x">',
            '<img src="api/avatars/dev" srcset="api/avatars/qa 2x">',
            '<img src="api/avatars/dev" onerror="alert(1)">',
            '<img src="api/avatars/dev" style="width:36px">',
        ):
            with self.subTest(html=html):
                self.assertTrue(self.check(html))

    def test_rejects_noncanonical_or_untrusted_avatar_sources(self) -> None:
        for source in (
            "https://muse.invalid/api/avatars/dev",
            "//muse.invalid/api/avatars/dev",
            "https://assets.invalid/api/avatars/dev",
            "http:api/avatars/dev",
            "data:image/png;base64,AAAA",
            "data:image/svg+xml,&lt;svg&gt;&lt;/svg&gt;",
            "blob:https://muse.invalid/fixture",
            "api/avatars/dev.svg",
            "api/avatars/system",
            "api/avatars/DEV",
            "api/avatars/",
            "api/avatars/dev/",
            "api/avatars/dev/../qa",
            "api/avatars/../dev",
            "api/avatars/%64ev",
            "api/avatars/dev%3fv=1",
            "api/avatars/dev?",
            "api/avatars/dev?v=",
            "api/avatars/dev?v=-1",
            "api/avatars/dev?v=1.0",
            "api/avatars/dev?v=1e2",
            "api/avatars/dev?v=+1",
            "api/avatars/dev?v=%31",
            "api/avatars/dev?v=１",
            "api/avatars/dev?v=1&amp;other=2",
            "api/avatars/dev?v=1&amp;v=2",
            "api/avatars/dev?other=1",
            "api/avatars/dev#image",
            "api/avatars/dev?v=1#image",
            "./api/avatars/dev",
            "../api/avatars/dev",
            "api//avatars/dev",
            r"api\avatars\dev",
            "/api/avatars/dev ",
            " /api/avatars/dev",
            "api/avatars/de&#10;v",
        ):
            with self.subTest(source=source):
                self.assertTrue(self.check(f'<img src="{source}">'))

    def test_rejects_base_refresh_and_embedded_html(self) -> None:
        for html in (
            '<base href="#messages">',
            '<meta http-equiv="ReFrEsH" content="0;url=/other">',
            '<iframe srcdoc="&lt;script&gt;send()&lt;/script&gt;"></iframe>',
        ):
            with self.subTest(html=html):
                self.assertTrue(self.check(html))

    def test_rejects_css_resource_loading_and_obfuscated_identifiers(self) -> None:
        for css in (
            '@import "https://assets.invalid/ui.css";',
            '@IMPORT url(/ui.css);',
            'body { background: URL("//assets.invalid/image.png"); }',
            'body { background: url(data:image/png;base64,AAAA); }',
            'body { background: image-set("/small.png" 1x); }',
            'body { background: -webkit-image-set("/small.png" 1x); }',
            r'@im\70 ort "/ui.css";',
            r'body { background: u\72 l("/image.png"); }',
            'body { background: u/**/rl("/image.png"); }',
        ):
            with self.subTest(css=css):
                self.assertTrue(self.check(f'<style nonce="__CSP_NONCE__">{css}</style>'))

    def test_rejects_resource_loading_in_svg_presentation_attributes(self) -> None:
        for attribute in ("fill", "stroke", "filter", "clip-path", "mask", "marker", "marker-start", "marker-mid", "marker-end", "cursor"):
            for reference in ('url(/paint.svg#paint)', r'u\72 l("/paint.svg#paint")'):
                with self.subTest(attribute=attribute, reference=reference):
                    self.assertTrue(self.check(f"<svg><rect {attribute}='{reference}' /></svg>"))

    def test_accepts_svg_presentation_values_without_resource_loading(self) -> None:
        self.assertEqual(self.check('<svg><rect fill="currentColor" stroke="none" filter="none" /></svg>'), [])

    def test_ignores_comments_and_css_quoted_text(self) -> None:
        html = '''<!-- <script src="/ignored.js"></script> -->
<style nonce="__CSP_NONCE__">
/* @import "/ignored.css"; */
p::before { content: "url(/text.png) @import"; }
</style>'''
        self.assertEqual(self.check(html), [])

    def test_requires_strictly_less_than_80000_utf8_bytes(self) -> None:
        self.assertEqual(ui_static_check.check_html(b" " * 79_999), [])
        self.assertTrue(ui_static_check.check_html(b" " * 80_000))
        self.assertTrue(self.check("\u00e9" * 40_000))

    def test_rejects_invalid_utf8(self) -> None:
        self.assertTrue(ui_static_check.check_html(b"\xff"))

    def test_cli_reports_explicit_path_and_security_failure_exit_code(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture.html"
            for html, expected_status in ((SAFE_HTML, 0), ("<script></script>", 1)):
                with self.subTest(expected_status=expected_status):
                    path.write_text(html, encoding="utf-8")
                    output = io.StringIO()
                    with contextlib.redirect_stdout(output):
                        status = ui_static_check.main([str(path)])
                    self.assertEqual(status, expected_status)
                    self.assertIn(str(path), output.getvalue())

    def test_cli_process_exits_nonzero_for_each_security_failure(self) -> None:
        checker = Path(ui_static_check.__file__)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "fixture.html"
            fixtures = (
                "<script></script>",
                '<button ONCLICK="send()">Send</button>',
                '<p style="">Message</p>',
                '<img src="/outside.png">',
                '<style nonce="__CSP_NONCE__">@import "/outside.css";</style>',
                " " * 80_000,
            )
            for index, html in enumerate(fixtures):
                with self.subTest(fixture=index):
                    path.write_text(html, encoding="utf-8")
                    result = subprocess.run(
                        [sys.executable, str(checker), str(path)],
                        capture_output=True, text=True, timeout=5, check=False,
                    )
                    self.assertEqual(result.returncode, 1)
                    self.assertIn("FAIL", result.stdout)
                    self.assertEqual(result.stderr, "")

    def test_cli_handles_missing_input_without_traceback(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                status = ui_static_check.main([str(Path(directory) / "missing.html")])
            self.assertEqual(status, 1)
            self.assertIn("FAIL", output.getvalue())

    def test_default_is_the_rust_embedded_ui(self) -> None:
        expected = Path(__file__).resolve().parents[1] / "server-rust" / "src" / "index.html"
        self.assertEqual(ui_static_check.DEFAULT_HTML_PATH, expected)


if __name__ == "__main__":
    unittest.main()
