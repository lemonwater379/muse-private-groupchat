#!/usr/bin/env python3
"""Check the Rust server's embedded, self-contained HTML UI using only stdlib.

Usage: python3 tests/ui_static_check.py [path/to/index.html]

The default is server-rust/src/index.html, which server.rs embeds and substitutes
per response. Every script/style must use nonce="__CSP_NONCE__". HTML must be
strictly smaller than 80,000 UTF-8 bytes. Only fixed same-origin avatar image
endpoints may load outside the document. CSS resource loading, inline event
handlers, and style attributes are forbidden.

This checks source only: runtime HTTP CSP headers, nonce uniqueness, dynamically
constructed resources/markup, and browser behavior still need separate QA.
"""

from __future__ import annotations

import argparse
import re
from html.parser import HTMLParser
from pathlib import Path


DEFAULT_HTML_PATH = Path(__file__).resolve().parents[1] / "server-rust" / "src" / "index.html"
MAX_HTML_BYTES = 80_000
CSP_NONCE_PLACEHOLDER = "__CSP_NONCE__"
AVATAR_IMAGE_SOURCE = re.compile(r"/?api/avatars/(?:pm|dev|qa|ops|human)(?:\?v=[0-9]+)?")
URL_ATTRIBUTES = frozenset({
    "action", "archive", "attributionsrc", "background", "cite", "classid",
    "code", "codebase", "data", "definitionurl", "dynsrc", "formaction",
    "href", "icon", "imagesrcset", "longdesc", "lowsrc", "manifest", "ping",
    "poster", "profile", "src", "srcset", "usemap", "xlink:href",
})
FRAGMENT_ATTRIBUTES = frozenset({"href", "usemap", "xlink:href"})
CSS_PRESENTATION_ATTRIBUTES = frozenset({
    "fill", "stroke", "filter", "clip-path", "mask", "marker", "marker-start",
    "marker-mid", "marker-end", "cursor",
})
CSS_COMMENTS_AND_STRINGS = re.compile(
    r'''/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*' ''',
    re.DOTALL | re.VERBOSE,
)
CSS_ESCAPE = re.compile(r"\\([0-9a-fA-F]{1,6})(?:\r\n|[ \t\r\n\f])?|\\([^\r\n\f])")
CSS_RESOURCE = re.compile(
    r"@import\b|(?<![\w-])(?:url|(?:-webkit-)?image-set|src)\s*\(",
    re.IGNORECASE,
)


def is_avatar_image_source(tag: str, attribute: str, value: str | None) -> bool:
    """Allow only the fixed raster avatar endpoint in an image source."""

    return tag == "img" and attribute == "src" and AVATAR_IMAGE_SOURCE.fullmatch(value or "") is not None


def css_loads_resources(css: str) -> bool:
    """Find resource directives without matching comments or quoted prose."""

    css = CSS_COMMENTS_AND_STRINGS.sub(
        lambda match: "" if match.group().startswith("/*") else " ", css,
    )
    css = re.sub(r"\\(?:\r\n|[\r\n\f])", "", css)

    def decode_escape(match: re.Match[str]) -> str:
        if match.group(1) is None:
            return match.group(2)
        value = int(match.group(1), 16)
        return chr(value) if 0 < value <= 0x10FFFF else "\ufffd"

    return CSS_RESOURCE.search(CSS_ESCAPE.sub(decode_escape, css)) is not None


class SecurityParser(HTMLParser):
    """Collect violations without logging attribute values or embedded data."""

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.errors: list[str] = []
        self.style_chunks: list[str] | None = None
        self.style_line = 0
        self.open_rawtext: tuple[str, int] | None = None

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        line = self.getpos()[0]
        if tag in {"script", "style"}:
            self.open_rawtext = (tag, line)
            nonces = [value for name, value in attrs if name == "nonce"]
            if nonces != [CSP_NONCE_PLACEHOLDER]:
                self.errors.append(
                    f'line {line}: <{tag}> requires exactly one nonce="{CSP_NONCE_PLACEHOLDER}"'
                )
        if tag == "base":
            self.errors.append(f"line {line}: <base> is forbidden")
        if tag == "meta" and any(
            name == "http-equiv" and (value or "").strip().lower() == "refresh"
            for name, value in attrs
        ):
            self.errors.append(f"line {line}: meta refresh is forbidden")
        for name, value in attrs:
            if name.startswith("on") or name in {"style", "srcdoc"}:
                self.errors.append(f"line {line}: <{tag}> has forbidden {name} attribute")
            if name in URL_ATTRIBUTES:
                fragment = (value or "").strip(" \t\r\n\f").startswith("#")
                if not is_avatar_image_source(tag, name, value) and (name not in FRAGMENT_ATTRIBUTES or not fragment):
                    self.errors.append(
                        f"line {line}: <{tag}> has off-document {name} reference"
                    )
            if name in CSS_PRESENTATION_ATTRIBUTES and css_loads_resources(value or ""):
                self.errors.append(
                    f"line {line}: <{tag}> has CSS resource loading in {name} attribute"
                )
        if tag == "style":
            self.style_chunks = []
            self.style_line = line

    def handle_startendtag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        self.handle_starttag(tag, attrs)
        if tag in {"script", "style"}:
            self.errors.append(
                f"line {self.getpos()[0]}: <{tag}> requires an explicit closing tag"
            )
        self.handle_endtag(tag)

    def handle_data(self, data: str) -> None:
        if self.style_chunks is not None:
            self.style_chunks.append(data)

    def handle_endtag(self, tag: str) -> None:
        if self.open_rawtext is not None and self.open_rawtext[0] == tag:
            self.open_rawtext = None
        if tag == "style":
            self.finish_style()

    def finish_style(self) -> None:
        if self.style_chunks is not None:
            if css_loads_resources("".join(self.style_chunks)):
                self.errors.append(f"line {self.style_line}: CSS resource loading is forbidden")
            self.style_chunks = None

    def finish(self) -> None:
        if self.open_rawtext is not None:
            tag, line = self.open_rawtext
            self.errors.append(f"line {line}: <{tag}> requires an explicit closing tag")
        self.finish_style()


def check_html(content: bytes) -> list[str]:
    """Return source-policy failures for the exact input bytes."""

    errors: list[str] = []
    if len(content) >= MAX_HTML_BYTES:
        errors.append(f"HTML must be <{MAX_HTML_BYTES:,} bytes (found {len(content):,})")
    try:
        html = content.decode("utf-8")
    except UnicodeDecodeError:
        return errors + ["HTML must be valid UTF-8"]
    parser = SecurityParser()
    parser.feed(html)
    parser.close()
    parser.finish()
    return errors + parser.errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Check self-contained UI HTML: every script/style must use the exact "
            '__CSP_NONCE__ nonce placeholder, and file size must be <80,000 bytes.'
        ),
        epilog=(
            "Only fixed same-origin img avatar sources may load outside the document. "
            "Rejects CSS resource loading, inline event handlers, and style attributes. "
            "Source only: verify runtime HTTP CSP, "
            "nonce uniqueness, dynamic resources/markup, and browser behavior separately."
        ),
    )
    parser.add_argument(
        "html_path", nargs="?", type=Path, default=DEFAULT_HTML_PATH,
        help="HTML source to scan (default: server-rust/src/index.html embedded by Rust server)",
    )
    path = parser.parse_args(argv).html_path.resolve()
    try:
        content = path.read_bytes()
    except OSError as error:
        print(f"FAIL - {path}: cannot read HTML ({type(error).__name__})")
        return 1
    errors = check_html(content)
    if errors:
        print(f"FAIL - {path} ({len(content):,} bytes; {len(errors)} violations)")
        for error in errors:
            print(f"  {error}")
        return 1
    print(f"PASS - {path} ({len(content):,} bytes; nonce/security/size checks passed)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
