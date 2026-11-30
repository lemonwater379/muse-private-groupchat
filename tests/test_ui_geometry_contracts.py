"""Offline source guards; these do not substitute for rendered DOM geometry."""

from __future__ import annotations

import re
import unittest

from test_ui_visuals import CSS, control_properties, media_matches, responsive_rules


def properties_for(selector: str) -> dict[str, str]:
    properties = {}
    for selectors, body, conditions in responsive_rules(CSS):
        if not conditions and selector in (part.strip() for part in selectors.split(",")):
            properties.update(re.findall(r"([\w-]+)\s*:\s*([^;]+)", body))
    return properties


def padding_edges(value: str) -> list[float]:
    sizes = [float(part.removesuffix("px")) for part in value.split()]
    return (sizes * 4)[:4] if len(sizes) <= 2 else sizes


def pixels(value: str) -> float:
    return float(value.removesuffix("px"))


def editable_properties(tag: str, element_id: str, width: int) -> dict[str, str]:
    matched = []
    for order, (selectors, body, conditions) in enumerate(responsive_rules(CSS)):
        if not all(media_matches(condition, width, 740, width < 900) for condition in conditions):
            continue
        for selector in selectors.split(","):
            selector = selector.strip()
            simple = re.fullmatch(r"([a-z][\w-]*)?(#[\w-]+)?", selector)
            if simple and (not simple[1] or simple[1] == tag) and (not simple[2] or simple[2][1:] == element_id):
                matched.append(((selector.count("#"), bool(simple[1])), order, body))
    properties = {}
    for _, _, body in sorted(matched):
        for name, value in re.findall(r"([\w-]+)\s*:\s*([^;]+)", body):
            properties[name] = value.strip()
            if name == "padding":
                parts = value.split()
                inline = parts[1] if len(parts) > 1 else parts[0]
                properties["padding-left"] = parts[3] if len(parts) == 4 else inline
                properties["padding-right"] = inline
            elif name == "padding-inline":
                parts = value.split()
                properties["padding-left"] = parts[0]
                properties["padding-right"] = parts[-1]
    return properties


class GeometrySourceContracts(unittest.TestCase):
    def focus_extent(self, selector: str) -> float:
        properties = properties_for(":focus-visible")
        properties.update(properties_for(selector))
        properties.update(properties_for(selector + ":focus-visible"))
        outline_width = float(re.match(r"([\d.]+)px", properties["outline"])[1])
        offset = float(properties.get("outline-offset", "0px").removesuffix("px"))
        return max(0, outline_width + offset)

    def test_transcript_focus_stays_inside_its_flush_scrollport(self) -> None:
        self.assertLessEqual(self.focus_extent(".transcript"), 0,
                             "The transcript is flush with the clipping app edges")

    def test_code_copy_focus_fits_the_rounded_clipping_block(self) -> None:
        header = properties_for(".code-header")
        self.assertGreaterEqual(min(padding_edges(header.get("padding", "0px"))),
                                self.focus_extent(".code-header button"),
                                "Code-copy focus extends outside overflow:hidden")

    def test_context_menu_padding_contains_keyboard_focus(self) -> None:
        menu = properties_for(".conversation-menu")
        self.assertGreaterEqual(min(padding_edges(menu["padding"])),
                                self.focus_extent(".conversation-menu button"))

    def test_full_width_search_input_cannot_compress_its_label_button(self) -> None:
        button = control_properties("button", {"secondary"}, None, 360, 740, True)
        button.update(properties_for("#message-search-form button"))
        shrink = "0" if button.get("flex") == "none" else button.get("flex-shrink", "1")
        self.assertEqual(shrink, "0",
                         "Only the min-width:0 search input should absorb the flex deficit")

    def test_connection_stays_on_one_line_and_shrinks_with_its_label(self) -> None:
        for width in (320, 390, 768, 1280):
            with self.subTest(width=width):
                connection = control_properties("div", {"connection"}, "connection", width, 740, width < 900)
                self.assertEqual(connection.get("white-space"), "nowrap")
                self.assertEqual(connection.get("min-width"), "0")
                self.assertNotEqual(connection.get("flex-shrink", "1"), "0")
                self.assertGreaterEqual(pixels(connection["max-width"]), 88)
                label = control_properties("span", set(), "connection-label", width, 740, width < 900)
                self.assertEqual(label.get("min-width"), "0")
                self.assertEqual(label.get("overflow"), "hidden")
                self.assertEqual(label.get("text-overflow"), "ellipsis")
                dot = control_properties("span", {"status-dot"}, None, width, 740, width < 900)
                self.assertEqual(dot.get("flex-shrink"), "0")

    def test_members_keep_fixed_avatars_and_clear_rows_for_two_or_five_people(self) -> None:
        members = properties_for("#members")
        self.assertEqual(members.get("display"), "grid")
        gap = pixels(members.get("gap", "0px"))
        self.assertGreaterEqual(gap, 8)
        self.assertGreaterEqual(pixels(members.get("margin-top", "0px")), 8)
        for width in (320, 390, 1280):
            row = control_properties("div", {"member"}, None, width, 740, width < 900)
            self.assertEqual(row.get("align-items"), "center")
            height = pixels(row.get("min-height", "0px"))
            self.assertGreaterEqual(height, 44)
            avatar = control_properties("span", {"avatar"}, None, width, 740, width < 900)
            self.assertEqual(avatar.get("width"), "36px")
            self.assertEqual(avatar.get("height"), "36px")
            self.assertEqual(avatar.get("flex-shrink"), "0")
            outlined = properties_for(".member:has(.online) .avatar")
            outline = pixels(outlined.get("outline", "0px").split()[0])
            offset = pixels(outlined.get("outline-offset", "0px"))
            avatar_extent = pixels(avatar["height"]) + 2 * (outline + offset)
            for count in (2, 5):
                with self.subTest(width=width, count=count):
                    bounds = [(index * (height + gap) + (height - avatar_extent) / 2,
                               index * (height + gap) + (height + avatar_extent) / 2)
                              for index in range(count)]
                    self.assertGreaterEqual(bounds[0][0], 0)
                    self.assertTrue(all(after[0] - before[1] >= gap for before, after in zip(bounds, bounds[1:])))
                    self.assertLessEqual(bounds[-1][1], count * height + (count - 1) * gap)

    def test_search_status_has_clearance_below_the_input_border(self) -> None:
        status = properties_for("#message-search-status")
        self.assertGreaterEqual(pixels(status.get("margin-top", "0px")), 12)

    def test_focused_editables_keep_the_first_character_inside_the_text_inset(self) -> None:
        for width in (320, 390, 1280):
            for tag, element_id, minimum in (("input", "group-name", 16), ("input", "message-search", 16), ("textarea", "message-body", 4)):
                with self.subTest(width=width, control=element_id):
                    properties = editable_properties(tag, element_id, width)
                    self.assertEqual(properties.get("text-indent"), "0")
                    self.assertGreaterEqual(pixels(properties.get("padding-left", "0px")), minimum)
                    self.assertGreaterEqual(pixels(properties.get("padding-right", "0px")), minimum)

    def test_sidebar_footer_reserves_space_for_a_framed_avatar_and_toggle(self) -> None:
        for width in (320, 390, 900, 1280):
            with self.subTest(width=width):
                footer = control_properties("div", {"sidebar-footer", "row"}, None, width, 740, width < 900)
                self.assertEqual(footer.get("display"), "grid")
                self.assertEqual(re.sub(r"\s+", "", footer.get("grid-template-columns", "")), "36pxminmax(0,1fr)auto44px")
                self.assertLessEqual(pixels(footer["gap"]), 8)
                avatar = control_properties("span", {"avatar"}, "human-avatar", width, 740, width < 900)
                self.assertEqual(avatar.get("border-radius"), "50%")
                self.assertTrue(re.match(r"[1-9][\d.]*px\b", avatar.get("border", "")) or
                                re.search(r"\binset\b", avatar.get("box-shadow", "")),
                                "The fallback initial needs a visible circular frame")
        label = properties_for(".sidebar-footer>.grow")
        self.assertEqual(label.get("white-space"), "nowrap")
        self.assertEqual(label.get("overflow"), "hidden")
        self.assertEqual(label.get("text-overflow"), "ellipsis")
        toggle = properties_for(".theme-toggle")
        knob = properties_for(".theme-toggle::before")
        translated = properties_for('.theme-toggle[aria-checked="true"]::before')
        distance = re.search(r"translateX\(([\d.]+)px\)", translated.get("transform", ""))
        self.assertIsNotNone(distance)
        self.assertLessEqual(pixels(knob["left"]) + pixels(knob["width"]) + float(distance[1]), pixels(toggle["width"]))
        self.assertLessEqual(pixels(knob["top"]) + pixels(knob["height"]), pixels(toggle["height"]))
        image = properties_for(".avatar img")
        self.assertEqual(image.get("width"), "100%")
        self.assertEqual(image.get("height"), "100%")
        self.assertEqual(image.get("object-fit"), "cover")

    def test_sent_receipts_stay_at_the_bubble_left_edge_with_a_small_vertical_gap(self) -> None:
        actions = control_properties("div", {"message-actions"}, None, 390, 740, True)
        self.assertGreaterEqual(pixels(actions.get("min-height", "0px")), 44)
        self.assertEqual(actions.get("align-items"), "flex-start")
        self.assertLessEqual(pixels(actions.get("margin-top", "0px")), 4)
        self.assertEqual(properties_for(".message-state").get("line-height"), "1")
        self.assertEqual(properties_for(".message.own .message-actions").get("justify-content"), "start")

    def test_every_dialog_and_drawer_share_the_same_stronger_backdrop(self) -> None:
        shared = [body for selectors, body, _ in responsive_rules(CSS)
                  if {part.strip() for part in selectors.split(",")} >= {".drawer-backdrop", "dialog::backdrop"}]
        self.assertEqual(len(shared), 1, "Use one shared scrim color for native dialogs and drawers")
        backgrounds = dict(re.findall(r"([\w-]+)\s*:\s*([^;]+)", shared[0]))
        color = backgrounds.get("background", "")
        self.assertRegex(color, r"^#[0-9a-fA-F]{8}$")
        self.assertGreaterEqual(int(color[-2:], 16) / 255, .58)
        dialog = properties_for("dialog::backdrop")
        drawer = properties_for(".drawer-backdrop")
        self.assertEqual(dialog.get("background"), drawer.get("background"))
        for selectors, _, _ in responsive_rules(CSS):
            for selector in selectors.split(","):
                if "::backdrop" in selector:
                    self.assertEqual(selector.strip(), "dialog::backdrop", "Per-dialog scrims can drift apart")

    def test_stronger_drawer_scrim_still_sits_below_interactive_drawers(self) -> None:
        for width in (320, 390, 768, 1024):
            backdrop = control_properties("button", {"drawer-backdrop"}, "drawer-backdrop", width, 740, True)
            self.assertEqual(backdrop.get("pointer-events", "auto"), "auto")
            self.assertEqual(backdrop.get("position"), "fixed")
            for drawer, maximum in (("sidebar", 899), ("details", 1199)):
                if width > maximum:
                    continue
                with self.subTest(width=width, drawer=drawer):
                    opened = control_properties("aside", {drawer, "open"}, drawer, width, 740, True)
                    self.assertGreater(int(opened["z-index"]), int(backdrop["z-index"]))
                    self.assertEqual(opened.get("pointer-events"), "auto")


if __name__ == "__main__":
    unittest.main()
