#!/usr/bin/env python3
"""Public-interface T10 checks with real native input and independent AT-SPI observations."""
import argparse
import hashlib
import importlib.util
import json
import math
import os
import subprocess
import sys
import time
from pathlib import Path

from gi.repository import Gio, GLib

from native_accessibility import Accessibility, Atspi
from native_display import NativeDisplay
from native_input import fixture_call, pump

spec = importlib.util.spec_from_file_location("application_mixed", Path(__file__).with_name("application-mixed.py"))
mixed = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mixed)
native = mixed.native


class T10Scenario(mixed.MixedScenario):
    def __init__(self, binary, display):
        super().__init__(binary)
        self.display = display
        self.ui = Accessibility()

    def start_resident(self):
        self.resident = subprocess.Popen([str(self.binary), "--gapplication-service"], stdout=self.log, stderr=self.log,
                                         env={**os.environ, "GTK_A11Y": "atspi"})
        native.wait_for(self.owner, "Snapwell D-Bus registration")
        native.wait_for(lambda: self.bus.call_sync(native.APP, native.APP_PATH, "org.gtk.Actions", "DescribeAll", None, None,
                                                   Gio.DBusCallFlags.NONE, 1000, None).unpack()[0].get("snip"), "Snapwell actions")

    def setting(self, name, value):
        subprocess.run(["gsettings", "set", native.APP, name, value], check=True)
        pump(0.05)

    def frame_windows(self):
        return [n for n in self.ui.nodes(self.resident.pid)
                if n.get_role() == Atspi.Role.FRAME and self.ui.visible(n) and n.get_name().startswith("Snapwell:")]

    def refresh_fixture(self):
        self.info = json.loads(fixture_call("Info")[0])

    def refresh_capture(self, name):
        path, before = self.cache / name, len(self.state()["history"])
        self.cli("snip", "--full", "-o", path)
        image = native.wait_for(lambda: native.png(path), f"complete {name}")
        state = self.wait_state(lambda s: len(s["history"]) == before + 1, f"{name} history")
        record = state["history"][-1]
        self.refresh_fixture()
        self.capture = {"scale": record["scale"], "origin": record["origin"], "width": image.get_width(),
                        "height": image.get_height(), "monitors": self.info["monitors"]}
        return record

    def fixture_control(self):
        fixture_call("ShowControl", "(b)", (True,))
        def ready():
            self.refresh_fixture()
            control = self.info["control"]
            return control if control["width"] == 180 and control["height"] == 70 else None
        return native.wait_for(ready, "allocated fixture control")

    def provider_probe(self):
        control = self.fixture_control()
        node = native.wait_for(lambda: self.ui.find(self.info["pid"],
                                                   lambda n: n.get_role() == Atspi.Role.PUSH_BUTTON and n.get_name() == "Target"),
                               "independent accessible fixture button")
        actual = self.ui.extents(node)
        assert actual == {k: control[k] for k in ["x", "y", "width", "height"]}, (actual, control)
        window = self.ui.find(self.info["pid"], lambda n: n.get_role() == Atspi.Role.FRAME)
        point = (control["x"] + control["width"] - 4, control["y"] + control["height"] / 2)
        hit = window.get_component_iface().get_accessible_at_point(*map(int, point), Atspi.CoordType.WINDOW)
        assert hit and hit.path == node.path, (point, None if not hit else (hit.get_name(), hit.get_role_name(), self.ui.extents(hit)))
        return {"provider_pid": self.info["pid"], "window_relative_control": actual, "stage_origin": self.info["origin"],
                "independent_button_hit_point": list(point)}

    def elements(self, provider=True):
        if not provider:
            self.fixture.terminate()
            self.fixture.wait(timeout=5)
            pump(0.2)
            self.start_fixture(a11y="none")
        control = self.fixture_control()
        if provider:
            self.provider_probe()
        else:
            assert self.ui.application(self.info["pid"]) is None, "GTK_A11Y=none unexpectedly published a provider"
        self.setting("detect-elements", "true")
        self.setting("detect-windows", "true")
        before = len(self.state()["history"])
        self.open_capture()
        point = (self.info["origin"]["x"] + control["x"] + control["width"] - 4,
                 self.info["origin"]["y"] + control["y"] + control["height"] / 2)
        self.driver.move_to(*point)
        pump(0.35)  # The product deliberately caps each asynchronous provider request at 100 ms.
        self.driver.button(True)
        self.driver.button(False)
        self.driver.press(native.C, (native.CTRL,))
        self.wait_state(lambda s: len(s["history"]) == before + 1, "element/fallback screenshot")
        self.focus_fixture()
        rect = ({"x": self.info["origin"]["x"] + control["x"], "y": self.info["origin"]["y"] + control["y"],
                 "width": control["width"], "height": control["height"]} if provider else
                {"x": self.info["origin"]["x"], "y": self.info["origin"]["y"],
                 "width": self.info["width"], "height": self.info["height"]})
        size = self.pixel_rect(rect)[2:]
        image = self.clipboard_png(f"elements-{provider}.png", size)
        actual = self.assert_last_rect(rect)
        fixture_call("ShowControl", "(b)", (False,))
        self.setting("detect-elements", "false")
        self.setting("detect-windows", "false")
        return {"provider_present": provider, "logical_rect": actual,
                "png_pixels": [image.get_width(), image.get_height()], "fallback": None if provider else "window"}

    def presets_delay_shadow(self):
        fixture_call("ShowControl", "(b)", (False,))
        x, y = self.info["origin"]["x"] + 200, 150
        self.driver.move_to(x, y)
        rect = {"x": x - 60, "y": y - 30, "width": 120, "height": 60}
        image = self.output("preset-size.png", ["--size", "120", "60"], rect)
        native.assert_color(image, image.get_width() / 2, image.get_height() / 2, [255, 0, 0])
        self.assert_last_rect(rect)
        self.driver.move_to(self.info["origin"]["x"] + self.info["width"] * 0.8, self.info["height"] * 0.8)
        last = self.output("preset-last.png", ["--last"], rect)
        native.assert_color(last, last.get_width() / 2, last.get_height() / 2, [255, 0, 0])
        output, before = self.cache / "delayed.png", len(self.state()["history"])
        started = time.monotonic()
        self.cli("snip", "--area", *rect.values(), "--delay", "1", "-o", output)
        pump(0.25)
        assert not output.exists() and len(self.state()["history"]) == before, "Delayed output completed before its deadline"
        delayed = native.wait_for(lambda: native.png(output), "delayed complete PNG")
        self.wait_state(lambda s: len(s["history"]) == before + 1, "delayed history")
        elapsed = time.monotonic() - started
        assert elapsed >= 0.95, elapsed
        native.assert_color(delayed, delayed.get_width() / 2, delayed.get_height() / 2, [255, 0, 0])
        path, before = self.cache / "shadow.png", len(self.state()["history"])
        self.cli("snip", "--area", *rect.values(), "--shadow", "-o", path)
        shadow = native.wait_for(lambda: native.png(path), "complete shadow PNG")
        self.wait_state(lambda s: len(s["history"]) == before + 1, "shadow history")
        pad = max(4, min(256, math.floor(12 * self.capture["scale"] + 0.5)))
        size = self.pixel_rect(rect)[2:]
        assert (shadow.get_width(), shadow.get_height()) == (size[0] + 2 * pad, size[1] + 2 * pad)
        assert shadow.get_has_alpha()
        pixels, stride, channels = shadow.get_pixels(), shadow.get_rowstride(), shadow.get_n_channels()
        assert pixels[3] == 0 and any(0 < pixels[y * stride + x * channels + 3] < 255
                                    for y in range(shadow.get_height()) for x in range(shadow.get_width())), "Missing transparent shadow gradient"
        native.assert_color(shadow, pad + size[0] / 2, pad + size[1] / 2, [255, 0, 0])
        plain = self.output("no-shadow.png", ["--area", *rect.values(), "--no-shadow"], rect)
        return {"preset_pixels": list(size), "delayed_seconds": round(elapsed, 3), "shadow_padding_pixels": pad,
                "shadow_pixels": [shadow.get_width(), shadow.get_height()], "plain_pixels": [plain.get_width(), plain.get_height()]}

    def replay_across_scale(self):
        rect = self.area_rect()
        self.output("historical-mixed.png", ["--area", *rect.values()], rect)
        historical = self.state()["history"][-1]
        expected_pixel = self.pixel_rect(rect)
        assert historical["full_frame"] and abs(historical["scale"] - self.capture["scale"]) < 1e-9, historical
        assert historical["rect"] == dict(zip(["x", "y", "width", "height"], expected_pixel)), historical
        original_scale = self.capture["scale"]
        self.display.restore_layout()
        def fixture_reconfigured():
            self.refresh_fixture()
            return any(m["x"] == self.info["origin"]["x"] and m["y"] == self.info["origin"]["y"]
                       and (m["width"], m["height"]) == (self.info["width"], self.info["height"])
                       for m in self.info["monitors"])
        native.wait_for(fixture_reconfigured, "fullscreen fixture after restored unit-scale layout")
        path = self.cache / "live-unit.png"
        before = len(self.state()["history"])
        self.cli("snip", "--full", "-o", path)
        live = native.wait_for(lambda: native.png(path), "unit-scale live frame")
        state = self.wait_state(lambda s: len(s["history"]) == before + 1, "unit-scale live history")
        current = state["history"][-1]
        assert current["scale"] == 1 and original_scale > 1, (historical, current)
        self.capture = {"scale": current["scale"], "origin": current["origin"], "width": live.get_width(),
                        "height": live.get_height(), "monitors": self.info["monitors"]}
        before = len(state["history"])
        self.open_capture()
        self.driver.press(51)  # Comma: unit-scale saved full frame.
        self.driver.press(51)  # Comma: previous fractional-scale area.
        self.driver.press(native.C, (native.CTRL,))
        state = self.wait_state(lambda s: len(s["history"]) == before + 1, "replayed output history")
        self.focus_fixture()
        image = self.clipboard_png("replayed-mixed.png", expected_pixel[2:])
        native.assert_color(image, image.get_width() / 2, image.get_height() / 2, [255, 0, 0])
        replay = state["history"][-1]
        assert all(replay[key] == historical[key] for key in ["scale", "rect", "origin", "full_frame"]), (historical, replay)
        source = native.png(self.data / "assets" / historical["asset"])
        saved = native.png(self.data / "assets" / replay["asset"])
        assert (source.get_width(), source.get_height(), source.get_pixels()) == (saved.get_width(), saved.get_height(), saved.get_pixels()), "Replay changed the saved full-frame pixels"
        self.assert_last_rect({"x": historical["origin"]["x"] + expected_pixel[0] / original_scale,
                               "y": historical["origin"]["y"] + expected_pixel[1] / original_scale,
                               "width": expected_pixel[2] / original_scale, "height": expected_pixel[3] / original_scale})
        return {"live_scale": current["scale"], "replayed_scale": replay["scale"], "frame_pixel_rect": replay["rect"],
                "clipboard_pixels": [image.get_width(), image.get_height()], "full_frame_asset_preserved": True}

    def whiteboard(self):
        before = len(self.state()["history"])
        self.focus_fixture()
        self.cli("whiteboard")
        native.wait_for(lambda: len(self.frame_windows()) == 2, "whiteboard fullscreen windows")
        self.wait_canvas_input()
        self.driver.press(native.ESC)  # Whiteboard remains open until an explicit action.
        self.driver.press(native.C, (native.CTRL,))
        self.wait_state(lambda s: len(s["history"]) == before + 1, "whiteboard output after Escape")
        self.focus_fixture()
        size = (self.capture["width"], self.capture["height"])
        image = self.clipboard_png("whiteboard.png", size)
        for x, y in [(0, 0), (size[0] // 2, size[1] // 2), (size[0] - 1, size[1] - 1)]:
            native.assert_color(image, x, y, [255, 255, 255])
        return {"escape_keeps_whiteboard_open": True, "white_png_pixels": list(size)}

    def custom_dialog(self):
        before = len(self.state()["history"])
        self.focus_fixture()
        self.cli("snip", "--custom")
        def controls():
            spins = [n for n in self.ui.nodes(self.resident.pid) if self.ui.visible(n) and n.get_role() == Atspi.Role.SPIN_BUTTON]
            return sorted(spins, key=lambda n: self.ui.extents(n)["y"]) if len(spins) == 5 else None
        spins = native.wait_for(controls, "five native custom-capture fields")
        assert [n.get_value_iface().get_current_value() for n in spins] == [0, 0, 800, 600, 0]
        rect = self.area_rect()
        values = [rect["x"], rect["y"], rect["width"], rect["height"], 0]
        for node, value in zip(spins, values):
            self.ui.focus_by_tab(self.driver, self.resident.pid, node)
            self.driver.press(30, (native.CTRL,))
            for digit in str(int(value)):
                self.driver.press(11 if digit == "0" else int(digit) + 1)
            self.driver.press(15)  # Commit SpinButton's editable text through its ordinary focus behavior.
            assert node.get_value_iface().get_current_value() == value, (value, node.get_value_iface().get_current_value())
        button = native.wait_for(lambda: self.ui.find(self.resident.pid, lambda n: n.get_role() == Atspi.Role.PUSH_BUTTON
                                                     and n.get_name() == "截图"), "custom dialog capture response")
        self.ui.focus_by_tab(self.driver, self.resident.pid, button)
        self.driver.press(28)
        native.wait_for(lambda: len(self.frame_windows()) == 2, "custom capture fullscreen windows")
        self.wait_canvas_input()
        self.driver.press(native.C, (native.CTRL,))
        self.wait_state(lambda s: len(s["history"]) == before + 1, "custom capture output")
        self.focus_fixture()
        size = self.pixel_rect(rect)[2:]
        image = self.clipboard_png("custom-dialog.png", size)
        self.assert_last_rect(rect)
        native.assert_color(image, image.get_width() / 2, image.get_height() / 2, [255, 0, 0])
        return {"native_fields": values, "png_pixels": list(size)}

    def delayed_cancel(self):
        path, before = self.cache / "cancelled-delay.png", len(self.state()["history"])
        self.cli("snip", "--area", *self.area_rect().values(), "--delay", "1.5", "-o", path)
        pump(0.15)
        if self.display.current()[2] == self.display.original[2]:
            self.display.mixed()
        else:
            self.display.restore_layout()
        pump(1.6)
        assert not path.exists() and len(self.state()["history"]) == before, "DesktopChanged-cancelled delay produced output"
        self.refresh_capture("after-cancelled-delay.png")
        return {"desktop_changed_cancelled_delayed_png": True, "cancelled_history_added": 0}

    def focus_loss(self):
        before = len(self.state()["history"])
        self.open_capture()
        rect = self.area_rect()
        self.driver.drag((rect["x"], rect["y"]), (rect["x"] + rect["width"], rect["y"] + rect["height"]))
        self.driver.press(15, (56,))  # Real Alt+Tab to the independent fixture application.
        def fixture_has_keyboard():
            fixture_call("ClearEvents")
            self.driver.press(16)
            return any(e["kind"] == "key" and e["keyval"] == 113 and e["pressed"]
                       for e in json.loads(fixture_call("Events")[0]))
        native.wait_for(fixture_has_keyboard, "Alt+Tab focus on the independent application")
        native.wait_for(lambda: not self.frame_windows(), "capture destroyed after external focus loss")
        assert len(self.state()["history"]) == before, "Focus-loss cancellation entered history"
        self.setting("close-on-focus-loss", "false")
        self.open_capture()
        self.driver.drag((rect["x"], rect["y"]), (rect["x"] + rect["width"], rect["y"] + rect["height"]))
        self.driver.press(15, (56,))
        native.wait_for(fixture_has_keyboard, "external focus with cancellation disabled")
        assert len(self.frame_windows()) == 2, "Disabled focus-loss cancellation destroyed the canvas"
        self.driver.click(rect["x"] + rect["width"] / 2, rect["y"] + rect["height"] / 2)
        self.wait_canvas_input()
        self.driver.press(native.C, (native.CTRL,))
        self.wait_state(lambda s: len(s["history"]) == before + 1, "output after returning to retained canvas")
        self.focus_fixture()
        self.clipboard_png("focus-policy-retained.png", self.pixel_rect(rect)[2:])
        self.setting("close-on-focus-loss", "true")
        return {"real_alt_tab": True, "default_policy_cancelled_without_history": True,
                "disabled_policy_kept_native_canvas": True}

    def own_text_dialog(self):
        before = len(self.state()["history"])
        self.open_capture()
        rect = {**self.area_rect(), "width": 240, "height": 160}
        self.driver.drag((rect["x"], rect["y"]), (rect["x"] + rect["width"], rect["y"] + rect["height"]))
        self.driver.press(20)  # T: text tool.
        self.driver.click(rect["x"] + 30, rect["y"] + 30)
        text = native.wait_for(lambda: self.ui.find(self.resident.pid, lambda n: n.get_role() == Atspi.Role.TEXT
                                                   and n.get_state_set().contains(Atspi.StateType.EDITABLE)), "native text annotation dialog")
        self.ui.focus_by_tab(self.driver, self.resident.pid, text)
        self.driver.press(30)
        button = native.wait_for(lambda: self.ui.find(self.resident.pid, lambda n: n.get_role() == Atspi.Role.PUSH_BUTTON
                                                     and n.get_name() == "添加"), "text dialog Add button")
        self.ui.focus_by_tab(self.driver, self.resident.pid, button, leave_text=True)
        self.driver.press(28)
        self.driver.press(native.C, (native.CTRL,))
        state = self.wait_state(lambda s: len(s["history"]) == before + 1, "output after own annotation dialog")
        self.focus_fixture()
        image = self.clipboard_png("own-text-dialog.png", self.pixel_rect(rect)[2:])
        sidecar = self.data / "assets" / (state["history"][-1]["asset"] + ".json")
        annotations = json.loads(sidecar.read_text())
        assert len(annotations) == 1 and annotations[0]["text"] == "a", annotations
        return {"own_dialog_preserved_capture": True, "editable_text": "a", "png_pixels": [image.get_width(), image.get_height()]}

    def replay_edit_boundaries(self):
        results = []
        for cycle in [False, True]:
            before = len(self.state()["history"])
            self.open_capture()
            rect = {"x": self.info["origin"]["x"] + int(self.info["width"] * 0.65),
                    "y": self.info["origin"]["y"] + 90, "width": 240, "height": 160}
            self.driver.drag((rect["x"], rect["y"]), (rect["x"] + rect["width"], rect["y"] + rect["height"]))
            self.driver.press(native.R)
            self.driver.drag((rect["x"] + 20, rect["y"] + 20), (rect["x"] + 120, rect["y"] + 80))
            if cycle:
                self.driver.press(51)  # Historical frame, followed by return to edited live frame.
            self.driver.press(52)  # Period at live boundary must preserve both annotations and undo history.
            self.driver.press(native.Z, (native.CTRL,))
            self.driver.press(native.Y, (native.CTRL,))
            self.driver.press(native.C, (native.CTRL,))
            state = self.wait_state(lambda s: len(s["history"]) == before + 1, "retained frame edits output")
            self.focus_fixture()
            image = self.clipboard_png(f"frame-cache-{cycle}.png", self.pixel_rect(rect)[2:])
            sample_x = round(20 * self.capture["scale"])
            sample_y = round(50 * self.capture["scale"])
            stroke = native.color(image, sample_x, sample_y)
            assert stroke[0] > 150 and stroke[1] < 150, stroke
            sidecar = self.data / "assets" / (state["history"][-1]["asset"] + ".json")
            assert len(json.loads(sidecar.read_text())) == 1, "Frame switch or boundary erased editable annotations"
            results.append({"history_roundtrip": cycle, "undo_redo_annotation_count": 1})
        return {"frame_edit_cases": results}

    def open_uri(self):
        self.hide_pins()
        image_path = self.image_fixture()
        pin = self.new_pin(lambda: self.bus.call_sync(native.APP, native.APP_PATH, "org.freedesktop.Application", "Open",
                                                       GLib.Variant("(asa{sv})", ([image_path.as_uri()], {})),
                                                       None, Gio.DBusCallFlags.NONE, 5000, None))
        image = self.asset(pin)
        assert (image.get_width(), image.get_height()) == (70, 40)
        native.assert_color(image, 35, 20, [255, 128, 0])
        self.focus_pin(pin["id"])
        self.driver.press(native.ESC, (native.SHIFT,))
        self.wait_state(lambda s: all(p["id"] != pin["id"] for p in s["pins"]), "file-manager Open pin native destroy")
        return {"interface": "org.freedesktop.Application.Open", "native_image_pin_pixels": [70, 40]}

    def history_pin_scale(self):
        self.hide_pins()
        self.display.mixed()
        self.refresh_capture("history-pin-mixed-frame.png")
        rect = self.area_rect()
        self.output("history-pin-region.png", ["--area", *rect.values()], rect)
        historical = self.state()["history"][-1]
        source_scale = historical["scale"]
        assert source_scale > 1, historical
        pixel = historical["rect"]
        expected = {"x": historical["origin"]["x"] + pixel["x"] / source_scale,
                    "y": historical["origin"]["y"] + pixel["y"] / source_scale,
                    "width": pixel["width"] / source_scale, "height": pixel["height"] / source_scale}
        self.display.restore_layout()
        self.refresh_capture("history-pin-unit-live.png")
        assert self.capture["scale"] == 1
        self.action("open-history", historical["id"])
        native.wait_for(lambda: len(self.frame_windows()) == 1, "native history editor window")
        self.wait_canvas_input()
        pin = self.new_pin(lambda: self.driver.press(20, (native.CTRL,)))
        image = self.asset(pin)
        assert (image.get_width(), image.get_height()) == (pixel["width"], pixel["height"])
        assert abs(pin["zoom"] - 1 / source_scale) < 1e-8, pin
        assert abs(pin["x"] - expected["x"]) < 0.001 and abs(pin["y"] - expected["y"]) < 0.001, (pin, expected)
        assert abs(image.get_width() * pin["zoom"] - expected["width"]) < 0.001
        assert abs(image.get_height() * pin["zoom"] - expected["height"]) < 0.001
        self.assert_last_rect(expected)
        self.focus_pin(pin["id"])
        self.driver.press(native.ESC, (native.SHIFT,))
        self.wait_state(lambda s: all(p["id"] != pin["id"] for p in s["pins"]), "history-scaled pin native destroy")
        return {"historical_scale": source_scale, "live_scale": self.capture["scale"], "initial_pin_zoom": pin["zoom"],
                "logical_geometry_and_last_region": expected}

    def uri_owner_repeat(self):
        self.hide_pins()
        self.focus_fixture()
        path = self.image_fixture()
        uri = (path.as_uri() + "\r\n").encode()
        fixture_call("SetClipboard", "(say)", ("text/uri-list", uri))
        pump(0.15)
        first = self.new_pin(lambda: self.driver.press(native.F3))
        assert (self.asset(first).get_width(), self.asset(first).get_height()) == (70, 40)
        self.hide_pins()
        self.focus_fixture()
        second = self.new_pin(lambda: self.driver.press(native.F3))
        text = self.asset(second)
        assert (text.get_width(), text.get_height()) != (70, 40)
        native.assert_color(text, 1, 1, [255, 255, 255])
        self.hide_pins()
        reference = self.new_pin(lambda: self.cli("paste", "--plain", str(path)))
        expected_text = self.asset(reference)
        assert (text.get_width(), text.get_height(), text.get_pixels()) == (expected_text.get_width(), expected_text.get_height(), expected_text.get_pixels()), "Repeated URI did not render the exact path text"
        self.hide_pins()
        self.focus_fixture()
        fixture_call("SetClipboard", "(say)", ("text/uri-list", uri))
        pump(0.15)
        third = self.new_pin(lambda: self.driver.press(native.F3))
        image = self.asset(third)
        assert (image.get_width(), image.get_height()) == (70, 40)
        native.assert_color(image, 35, 20, [255, 128, 0])
        self.hide_pins()
        self.focus_fixture()
        before = len(self.state()["pins"])
        self.setting("paste-file-paths", "false")
        self.driver.press(native.F3)
        close = native.wait_for(lambda: self.ui.find(self.resident.pid, lambda n: n.get_role() == Atspi.Role.PUSH_BUTTON
                                                     and n.get_name() == "关闭"), "disabled path-text conversion error")
        assert len(self.state()["pins"]) == before, "Disabled repeated path paste created a pin"
        self.ui.focus_by_tab(self.driver, self.resident.pid, close)
        self.driver.press(28)
        self.setting("paste-file-paths", "true")
        return {"same_owner_first": "image", "same_owner_second": "exact path text", "reowned_identical_uri": "image",
                "disabled_path_text_added_pins": 0}

    def preferences_snapshot(self):
        self.hide_pins()
        self.cli("preferences")
        native.wait_for(lambda: self.ui.find(self.resident.pid, lambda n: n.get_name() == "Snapwell 设置"), "real preferences window")
        pump(0.2)
        output = Path(__file__).resolve().parents[1] / ".cache" / "snapwell-preferences-native.png"
        output.parent.mkdir(exist_ok=True)
        self.cli("snip", "--full", "-o", output)
        image = native.wait_for(lambda: native.png(output), "real private preferences screenshot")
        return {"real_preferences_png": str(output), "png_pixels": [image.get_width(), image.get_height()]}

    def print_cancel(self):
        before = len(self.state()["history"])
        self.portal_responses = []
        def response(_bus, _sender, path, _interface, _signal, parameters, _data):
            code, values = parameters.unpack()
            self.portal_responses.append({"response": code, "keys": sorted(values), "request_path": path})
        self.bus.signal_subscribe("org.freedesktop.portal.Desktop", "org.freedesktop.portal.Request", "Response", None,
                                  None, Gio.DBusSignalFlags.NONE, response, None)
        self.open_capture()
        rect = self.area_rect()
        self.driver.drag((rect["x"], rect["y"]), (rect["x"] + rect["width"], rect["y"] + rect["height"]))
        self.driver.press(25, (native.CTRL,))  # Ctrl+P.
        def print_dialog():
            return self.ui.find_any(lambda n: n.get_role() in [Atspi.Role.FRAME, Atspi.Role.DIALOG]
                                    and n.get_name() in ["打印截图", "打印", "Print"])
        dialog = native.wait_for(print_dialog, "actual native printing dialog", 10)
        title = dialog.get_name()
        self.print_provider = dialog.get_process_id()
        cancel = native.wait_for(lambda: self.ui.find(dialog.get_process_id(),
                                                      lambda n: n.get_role() == Atspi.Role.PUSH_BUTTON
                                                      and n.get_name() in ["取消", "Cancel"]
                                                      and self.ui.descendant(n, dialog)), "visible printing dialog Cancel button")
        native.wait_for(lambda: self.ui.find(dialog.get_process_id(),
                                             lambda n: n.get_state_set().contains(Atspi.StateType.FOCUSED)
                                             and self.ui.descendant(n, dialog)), "keyboard focus within native printing dialog")
        print(json.dumps({"native_print_dialog_ready": title, "provider_pid": dialog.get_process_id(),
                          "cancel_states": [state.value_nick for state in cancel.get_state_set().get_states()]}), flush=True)
        self.driver.press(native.ESC)
        native.wait_for(lambda: print_dialog() is None, "native printing dialog dismissal")
        assert len(self.state()["history"]) == before, "Cancelled printing entered history"
        pump(0.2)
        self.driver.click(rect["x"] + rect["width"] / 2, rect["y"] + rect["height"] / 2)
        self.driver.press(native.C, (native.CTRL,))
        self.wait_state(lambda s: len(s["history"]) == before + 1, "editor output after print cancellation")
        self.focus_fixture()
        self.clipboard_png("after-print-cancel.png", self.pixel_rect(rect)[2:])
        return {"real_print_dialog_title": title, "cancelled_history_added": 0,
                "native_editor_recovered": True, "print_job_submitted": False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--cases", default="presets,replay,custom,delay-cancel,whiteboard,focus,dialog,elements,fallback")
    parser.add_argument("--fixture-only", action="store_true")
    parser.add_argument("--final-features", action="store_true", help="Include the final review fixes and desktop Open contract")
    args = parser.parse_args()
    display = NativeDisplay()
    scenario = T10Scenario(args.binary, display)
    try:
        display.mixed()
        scenario.bus.call_sync("org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties", "Set",
                               GLib.Variant("(ssv)", ("org.a11y.Status", "IsEnabled", GLib.Variant("b", True))),
                               None, Gio.DBusCallFlags.NONE, 3000, None)
        scenario.start_fixture(a11y="atspi")
        scenario.case("independent accessible fixture control", scenario.provider_probe)
        scenario.probe()
        if not args.fixture_only:
            scenario.start_resident()
            cases = {"presets": scenario.presets_delay_shadow, "replay": scenario.replay_across_scale,
                     "custom": scenario.custom_dialog, "delay-cancel": scenario.delayed_cancel,
                     "whiteboard": scenario.whiteboard, "focus": scenario.focus_loss, "dialog": scenario.own_text_dialog,
                     "elements": scenario.elements, "fallback": lambda: scenario.elements(provider=False),
                     "boundary": scenario.replay_edit_boundaries, "open": scenario.open_uri, "history-pin": scenario.history_pin_scale,
                     "uri": scenario.uri_owner_repeat, "preferences": scenario.preferences_snapshot, "print": scenario.print_cancel}
            names = args.cases.split(",")
            if args.final_features:
                names += ["boundary", "open", "history-pin", "uri", "print", "preferences"]
            for case in names:
                scenario.case(case, cases[case])
        print(json.dumps({"status": "passed", "cases": len(scenario.cases),
                          "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest()}), flush=True)
    except Exception:
        scenario.log.flush()
        print((scenario.cache / "application.log").read_text()[-12000:], file=sys.stderr)
        print(json.dumps({"fixture_info": getattr(scenario, "info", None)}), file=sys.stderr)
        print(json.dumps({"last_history": scenario.state()["history"][-1:]}, ensure_ascii=False), file=sys.stderr)
        if scenario.resident:
            print(json.dumps({"visible_accessible_ui": scenario.ui.describe(scenario.resident.pid)}, ensure_ascii=False), file=sys.stderr)
        if hasattr(scenario, "print_provider"):
            print(json.dumps({"print_provider_ui": scenario.ui.describe(scenario.print_provider)}, ensure_ascii=False), file=sys.stderr)
        if hasattr(scenario, "portal_responses"):
            print(json.dumps({"portal_responses": scenario.portal_responses}), file=sys.stderr)
        raise
    finally:
        try:
            scenario.close()
        finally:
            display.restore()


if __name__ == "__main__":
    main()
