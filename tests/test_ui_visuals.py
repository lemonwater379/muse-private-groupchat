"""Source contracts for the self-contained, accessible visual refresh."""

from __future__ import annotations

from html.parser import HTMLParser
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]
HTML = (ROOT / "server-rust/src/index.html").read_text(encoding="utf-8")
CSS = "\n".join(re.findall(r"<style\b[^>]*>(.*?)</style>", HTML, re.S))
RULES = re.findall(r"([^{}]+)\{([^{}]*)\}", CSS)


class VisualMarkup(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.switches: list[dict[str, str | None]] = []
        self.progress: list[dict[str, str | None]] = []
        self.buttons: list[dict[str, str | None]] = []
        self.dialogs: list[str | None] = []
        self.parents: dict[str, str | None] = {}
        self.ancestors: list[tuple[str, str | None]] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        values = dict(attrs)
        element_id = values.get("id")
        if element_id:
            self.parents[element_id] = self.ancestors[-1][1] if self.ancestors else None
        if tag not in {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"}:
            self.ancestors.append((tag, element_id))
        classes = (values.get("class") or "").split()
        if "theme-toggle" in classes:
            self.switches.append({**values, "tag": tag})
        if tag == "progress" and values.get("id") == "breaker-meter":
            self.progress.append(values)
        if tag == "button":
            self.buttons.append(values)
        if tag == "dialog":
            self.dialogs.append(values.get("id"))

    def handle_endtag(self, tag: str) -> None:
        for index in range(len(self.ancestors) - 1, -1, -1):
            if self.ancestors[index][0] == tag:
                del self.ancestors[index:]
                break


def declarations(selector: str) -> str:
    return ";".join(body for selectors, body in RULES if selector in selectors)


def responsive_rules(css: str, conditions: tuple[str, ...] = ()):
    position = 0
    while (opening := css.find("{", position)) >= 0:
        selector = css[position:opening].strip()
        depth = 1
        closing = opening + 1
        while depth and closing < len(css):
            depth += (css[closing] == "{") - (css[closing] == "}")
            closing += 1
        body = css[opening + 1:closing - 1]
        position = closing
        if selector.startswith("@media"):
            yield from responsive_rules(body, (*conditions, selector[6:]))
        elif not selector.startswith("@"):
            yield selector, body, conditions


def media_matches(condition: str, width: int, height: int, coarse: bool) -> bool:
    for branch in condition.split(","):
        matches = []
        for feature, value in re.findall(r"\(\s*([\w-]+)\s*:\s*([^()]+)\)", branch):
            if feature in {"max-width", "min-width", "max-height", "min-height"}:
                dimension = width if feature.endswith("width") else height
                limit = float(value.removesuffix("px"))
                matches.append(dimension <= limit if feature.startswith("max") else dimension >= limit)
            elif feature == "pointer":
                matches.append((value == "coarse") == coarse)
            elif feature == "hover":
                matches.append((value == "none") == coarse)
        if all(matches):
            return True
    return False


def control_properties(tag: str, classes: set[str], element_id: str | None, width: int, height: int, coarse: bool) -> dict[str, str]:
    matched = []
    for order, (selectors, body, conditions) in enumerate(responsive_rules(CSS)):
        if not all(media_matches(condition, width, height, coarse) for condition in conditions):
            continue
        for selector in selectors.split(","):
            selector = selector.strip()
            simple = re.fullmatch(r"([a-z][\w-]*)?((?:[.#][\w-]+)*)", selector)
            if not simple or (simple[1] and simple[1] != tag):
                continue
            qualifiers = re.findall(r"([.#])([\w-]+)", simple[2])
            if not all(value in classes if prefix == "." else value == element_id for prefix, value in qualifiers):
                continue
            specificity = (selector.count("#"), selector.count("."), bool(simple[1]))
            matched.append((specificity, order, body))
    properties = {}
    for _, _, body in sorted(matched):
        for name, value in re.findall(r"([\w-]+)\s*:\s*([^;]+)", body):
            properties[name] = value.strip()
    return properties


class VisualContractTests(unittest.TestCase):
    def test_theme_controls_keep_labeled_native_buttons_and_sliding_affordance(self) -> None:
        markup = VisualMarkup()
        markup.feed(HTML)
        self.assertEqual(len(markup.switches), 2)
        for switch in markup.switches:
            with self.subTest(switch=switch):
                self.assertEqual(switch.get("tag"), "button")
                self.assertTrue(switch.get("aria-label"))
        self.assertRegex(CSS, r"\.theme-toggle::(?:before|after)")
        self.assertRegex(declarations(".theme-toggle"), r"transform\s*:")

    def test_controls_retain_keyboard_focus_disabled_and_press_feedback(self) -> None:
        self.assertRegex(declarations(":focus-visible"), r"(?:outline|box-shadow)\s*:")
        self.assertRegex(declarations(":disabled"), r"cursor\s*:\s*not-allowed")
        self.assertRegex(declarations(":disabled"), r"opacity\s*:")
        self.assertRegex(declarations(":active"), r"(?:transform|opacity)\s*:")
        self.assertRegex(CSS, r"(?:12\d|1[3-7]\d|180)ms|\.(?:12|13|14|15|16|17|18)s")

    def test_motion_is_optional_and_unread_indicators_remain_calm(self) -> None:
        self.assertRegex(CSS, r"@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)")
        self.assertRegex(CSS, r"animation\s*:\s*none\s*!important")
        self.assertRegex(CSS, r"transition\s*:\s*none\s*!important")
        self.assertRegex(declarations(".entering"), r"animation\s*:")
        for selector in (".badge", ".unread-dot", ".status-dot"):
            with self.subTest(selector=selector):
                self.assertNotRegex(declarations(selector), r"animation\s*:(?!\s*none)")

    def test_breaker_is_a_labeled_native_progress_with_slim_track(self) -> None:
        markup = VisualMarkup()
        markup.feed(HTML)
        self.assertEqual(len(markup.progress), 1)
        self.assertTrue(markup.progress[0].get("aria-label"))
        self.assertRegex(declarations(".breaker-meter"), r"height\s*:\s*[1-8]px")
        self.assertRegex(declarations(".breaker-meter"), r"border-radius\s*:")
        self.assertIn("var(--amber)", declarations(".breaker-meter.warning"))

    def test_composer_and_overflow_surfaces_have_accessible_visual_affordances(self) -> None:
        self.assertRegex(declarations(".composer:focus-within"), r"(?:outline|box-shadow|border-color)\s*:")
        self.assertRegex(CSS, r"scrollbar-width\s*:\s*thin")
        self.assertRegex(declarations(".receipt-icon"), r"width\s*:\s*\d+px")
        self.assertRegex(declarations(".receipt-icon"), r"height\s*:\s*\d+px")

    def test_message_actions_and_quote_navigation_keep_their_visual_feedback(self) -> None:
        exact_rules = {
            selector.strip(): body
            for selectors, body in RULES
            for selector in selectors.split(",")
        }
        self.assertIn(".message-actions", exact_rules)
        self.assertRegex(exact_rules[".message-actions"], r"min-height\s*:")
        self.assertIn(".message.flash", exact_rules)
        self.assertRegex(exact_rules[".message.flash"], r"(?:outline|box-shadow)\s*:")

    def test_artwork_motifs_are_self_contained_css_shapes(self) -> None:
        for selector in (".brand-mark", ".empty-symbol"):
            with self.subTest(selector=selector):
                self.assertRegex(CSS, re.escape(selector) + r"::(?:before|after)")
                self.assertRegex(declarations(selector + "::"), r"content\s*:")
        self.assertNotRegex(CSS, r"(?i)@import\b|url\s*\(")

    def test_mobile_controls_keep_touch_floors_after_selector_cascade(self) -> None:
        markup = VisualMarkup()
        markup.feed(HTML)
        targets = markup.buttons + [{"class": name} for name in ("quiet", "mention-option", "conversation", "reply-action")]
        for width, height, coarse in ((320, 740, True), (390, 844, True), (768, 1024, True), (844, 390, True), (1280, 800, False)):
            for target in targets:
                with self.subTest(width=width, height=height, control=target):
                    properties = control_properties("button", set((target.get("class") or "").split()), target.get("id"), width, height, coarse)
                    for dimension in ("width", "height"):
                        sizes = [float(value[:-2]) for name in (dimension, "min-" + dimension) if (value := properties.get(name, "")).endswith("px")]
                        self.assertGreaterEqual(max(sizes, default=0), 44)
                    self.assertEqual(properties.get("touch-action"), "manipulation")

    def test_mobile_editable_text_does_not_trigger_small_text_zoom(self) -> None:
        for width, height in ((320, 740), (768, 1024), (844, 390)):
            for tag, element_id in (("input", "admin-token"), ("input", "conversation-search"), ("textarea", "message-body"), ("select", "invite-role")):
                with self.subTest(width=width, tag=tag, element_id=element_id):
                    properties = control_properties(tag, set(), element_id, width, height, True)
                    self.assertGreaterEqual(float(properties["font-size"].removesuffix("px")), 16)

    def test_mobile_viewport_and_safe_area_surfaces_remain_bounded(self) -> None:
        for selector in (".app", ".sidebar", ".details"):
            with self.subTest(selector=selector):
                self.assertRegex(declarations(selector), r"height\s*:\s*var\(--vh,\s*100dvh\)")
        for side in ("top", "right", "bottom", "left"):
            self.assertIn(f"env(safe-area-inset-{side})", CSS)
        for selector in (".sidebar-scroll", ".details", "dialog"):
            self.assertRegex(declarations(selector), r"overscroll-behavior\s*:\s*contain")
        self.assertRegex(declarations("body.drawer-open"), r"overflow\s*:\s*hidden")
        self.assertTrue(any("max-height" in condition for _, _, conditions in responsive_rules(CSS) for condition in conditions))

    def test_mobile_drawers_and_scrim_share_the_app_stacking_context(self) -> None:
        markup = VisualMarkup()
        markup.feed(HTML)
        for drawer in ("sidebar", "details"):
            with self.subTest(drawer=drawer):
                self.assertEqual(markup.parents[drawer], "app")
                self.assertEqual(markup.parents["drawer-backdrop"], markup.parents[drawer])

    def test_mobile_drawers_remain_above_the_scrim_and_accept_pointer_events(self) -> None:
        for width, height, coarse in ((320, 740, True), (390, 844, True), (768, 1024, True), (844, 390, True), (899, 800, False), (900, 800, False), (1024, 768, True), (1199, 800, False)):
            backdrop = control_properties("button", {"drawer-backdrop"}, "drawer-backdrop", width, height, coarse)
            self.assertEqual(backdrop.get("position"), "fixed")
            self.assertEqual(backdrop.get("pointer-events", "auto"), "auto")
            for drawer, breakpoint, display in (("sidebar", 899, "flex"), ("details", 1199, "block")):
                if width > breakpoint:
                    continue
                with self.subTest(width=width, height=height, drawer=drawer):
                    closed = control_properties("aside", {drawer}, drawer, width, height, coarse)
                    opened = control_properties("aside", {drawer, "open"}, drawer, width, height, coarse)
                    self.assertEqual(closed.get("display"), "none")
                    self.assertEqual(opened.get("position"), "fixed")
                    self.assertEqual(opened.get("display"), display)
                    self.assertGreater(int(opened["z-index"]), int(backdrop["z-index"]))
                    self.assertEqual(opened.get("pointer-events"), "auto")

    def test_drawer_scroll_containers_and_desktop_panels_keep_their_layout(self) -> None:
        for width in (390, 768, 1024, 1200, 1280):
            for tag, classes, element_id in (("div", {"sidebar-scroll"}, None), ("aside", {"details", "open"}, "details")):
                with self.subTest(width=width, scroll_container=classes):
                    properties = control_properties(tag, classes, element_id, width, 800, width < 1200)
                    self.assertEqual(properties.get("overflow-y"), "auto")
        for drawer, widths, display, column in (("sidebar", (900, 1199, 1200, 1280), "flex", "1"), ("details", (1200, 1280), "block", "3")):
            for width in widths:
                for classes in ({drawer}, {drawer, "open"}):
                    with self.subTest(width=width, classes=classes):
                        properties = control_properties("aside", classes, drawer, width, 800, False)
                        self.assertEqual(properties.get("position", "static"), "static")
                        self.assertEqual(properties.get("display", "block"), display)
                        self.assertEqual(properties.get("grid-column"), column)

    def test_tiny_viewports_keep_a_readable_composer_and_scrollable_controls(self) -> None:
        properties = control_properties("textarea", set(), "message-body", 390, 180, True)
        self.assertGreaterEqual(float(properties["min-height"].removesuffix("px")), 42)
        composer = declarations(".tiny .composer-wrap")
        maximum = re.search(r"max-height\s*:\s*calc\(100%\s*-\s*(\d+)px\)", composer)
        self.assertIsNotNone(maximum)
        self.assertGreaterEqual(int(maximum[1]), 88)
        self.assertRegex(composer, r"overflow\s*:\s*auto")
        self.assertRegex(declarations(".tiny .autocomplete"), r"position\s*:\s*static")
        self.assertRegex(declarations(".tiny .sidebar.open"), r"display\s*:\s*block")
        self.assertRegex(declarations(".tiny .sidebar.open"), r"overflow\s*:\s*auto")

    def test_native_dialogs_and_long_content_keep_local_scroll_containers(self) -> None:
        markup = VisualMarkup()
        markup.feed(HTML)
        self.assertTrue({"search-dialog", "group-dialog", "rename-dialog", "confirm-dialog", "shortcuts-dialog"}.issubset(markup.dialogs))
        for selector in ("dialog", ".autocomplete"):
            with self.subTest(selector=selector):
                self.assertRegex(declarations(selector), r"max-height\s*:[^;]*var\(--vh")
                self.assertRegex(declarations(selector), r"overflow\s*:\s*auto")
        self.assertRegex(declarations(".code-block pre"), r"overflow\s*:\s*auto")
        self.assertRegex(declarations(".code-block pre"), r"max-width\s*:\s*100%")
        self.assertRegex(declarations(".message-content"), r"min-width\s*:\s*0")
        self.assertRegex(declarations(".bubble"), r"overflow-wrap\s*:\s*anywhere")
        for selector in (".chat-title", ".conversation-title", ".preview"):
            with self.subTest(selector=selector):
                self.assertRegex(declarations(selector), r"text-overflow\s*:\s*ellipsis")


if __name__ == "__main__":
    unittest.main()
