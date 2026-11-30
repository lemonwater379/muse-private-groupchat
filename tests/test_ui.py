from __future__ import annotations

from html.parser import HTMLParser
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from ui_static_check import is_avatar_image_source


ROOT = Path(__file__).resolve().parents[1]
HTML_PATHS = (ROOT / "server-rust/src/index.html", ROOT / "web/index.html")


class DocumentInspection(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.language = ""
        self.errors: list[str] = []
        self.scripts: list[str] = []
        self.styles: list[str] = []
        self.active_block: str | None = None
        self.blocks: dict[str, int] = {"script": 0, "style": 0}

    def handle_starttag(self, tag: str, attributes: list[tuple[str, str | None]]) -> None:
        values = dict(attributes)
        if tag == "html":
            self.language = values.get("lang") or ""
        for name, value in attributes:
            if name == "style" or name.startswith("on"):
                self.errors.append(f"Inline {name} attribute on {tag}")
            if name in {"src", "srcset", "poster", "background"}:
                if not is_avatar_image_source(tag, name, value):
                    self.errors.append(f"Resource attribute {name} on {tag}")
            if name in {"href", "data", "action", "formaction"} and value:
                if re.match(r"(?i)(?:[a-z][a-z0-9+.-]*:|//)", value.strip()):
                    self.errors.append(f"External reference in {tag} {name}")
        if tag == "link":
            self.errors.append("External link resource element")
        if tag in self.blocks:
            self.blocks[tag] += 1
            if values.get("nonce") != "__CSP_NONCE__":
                self.errors.append(f"Missing CSP nonce on {tag}")
            self.active_block = tag
            (self.scripts if tag == "script" else self.styles).append("")

    def handle_endtag(self, tag: str) -> None:
        if tag == self.active_block:
            self.active_block = None

    def handle_data(self, data: str) -> None:
        if self.active_block == "script":
            self.scripts[-1] += data
        elif self.active_block == "style":
            self.styles[-1] += data


def inspect_document(path: Path) -> tuple[list[str], DocumentInspection]:
    errors: list[str] = []
    content = path.read_bytes()
    if len(content) >= 80_000:
        errors.append(f"File size is {len(content)} bytes; expected less than 80000")
    inspection = DocumentInspection()
    inspection.feed(content.decode("utf-8"))
    inspection.close()
    if not inspection.language.lower().startswith("zh"):
        errors.append("Document language is not Chinese")
    for tag, count in inspection.blocks.items():
        if count == 0:
            errors.append(f"Missing inline {tag} block")
    errors.extend(inspection.errors)
    styles = "\n".join(inspection.styles)
    scripts = "\n".join(inspection.scripts)
    if re.search(r"(?i)@import\b|url\s*\(", styles):
        errors.append("CSS requests an external resource")
    if re.search(r"\beval\s*\(|\bnew\s+Function\s*\(", scripts):
        errors.append("Dynamic code evaluation is not permitted")
    if re.search(r"['\"]/api(?:/|['\"])", scripts):
        errors.append("API URL has a leading slash")
    if not re.search(r"['\"`]api/", scripts):
        errors.append("No relative API URL base found")
    if re.search(r"\bfetch\s*\(\s*['\"](?:[a-z][a-z0-9+.-]*:|//)", scripts, re.I):
        errors.append("Fetch uses an external absolute URL")
    return errors, inspection


def main() -> int:
    failed = False
    inspections: list[tuple[Path, DocumentInspection]] = []
    for path in HTML_PATHS:
        errors, inspection = inspect_document(path)
        inspections.append((path, inspection))
        label = path.relative_to(ROOT)
        if errors:
            failed = True
            for error in errors:
                print(f"FAIL {label}: {error}")
        else:
            print(f"PASS {label}: CSP, Chinese language, relative APIs, no external resources, {path.stat().st_size} bytes")
    if HTML_PATHS[0].read_bytes() != HTML_PATHS[1].read_bytes():
        failed = True
        print("FAIL HTML copies differ")
    else:
        print("PASS HTML copies are byte-identical")
    bun = shutil.which("bun")
    if bun:
        result = subprocess.run([bun, str(ROOT / "scripts/build_ui.mjs"), "--check"], capture_output=True, text=True, timeout=30)
        if result.returncode:
            failed = True
            print("FAIL UI source and embedded bundle parity")
            print(result.stdout.strip())
            print(result.stderr.strip())
        else:
            print(f"PASS {result.stdout.strip()}")
    else:
        failed = True
        print("FAIL UI source and embedded bundle parity: Bun is not installed")
    node = shutil.which("node")
    if node:
        with tempfile.TemporaryDirectory(prefix="muse-ui-check-") as temporary:
            for document_index, (path, inspection) in enumerate(inspections):
                for script_index, source in enumerate(inspection.scripts):
                    script_path = Path(temporary) / f"document-{document_index}-script-{script_index}.js"
                    script_path.write_text(source, encoding="utf-8")
                    result = subprocess.run([node, "--check", str(script_path)], capture_output=True, text=True, timeout=20)
                    if result.returncode:
                        failed = True
                        print(f"FAIL {path.relative_to(ROOT)}: node --check")
                        print(result.stderr.strip())
                    else:
                        print(f"PASS {path.relative_to(ROOT)}: extracted JavaScript node --check")
    else:
        print("SKIP JavaScript syntax: node is not installed")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
