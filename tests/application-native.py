#!/usr/bin/env python3
"""Run Snapwell's public CLI and real GTK gestures inside the private compositor."""
import argparse
import hashlib
import json
import os
import select
import subprocess
import sys
import time
from pathlib import Path

import cairo
import gi
gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf, Gio, GLib

from native_input import NativeInput, fixture_call, private_session, pump

APP = "org.snapwell.Snapwell"
APP_PATH = "/org/snapwell/Snapwell"
F1, F3, ESC, CTRL, SHIFT, C, R, Z, Y = 59, 61, 1, 29, 42, 46, 19, 44, 21


def wait_for(predicate, description, timeout=8):
    deadline = time.monotonic() + timeout
    last_error = None
    while time.monotonic() < deadline:
        try:
            value = predicate()
            if value:
                return value
        except (FileNotFoundError, json.JSONDecodeError, GLib.Error) as error:
            last_error = error
        pump(0.04)
    raise AssertionError(f"Timed out waiting for {description}: {last_error or 'condition remained false'}")


def png(path):
    return GdkPixbuf.Pixbuf.new_from_file(str(path))


def color(image, x, y):
    offset = int(y) * image.get_rowstride() + int(x) * image.get_n_channels()
    return list(image.get_pixels()[offset:offset + 3])


def assert_color(image, x, y, expected, tolerance=2):
    actual = color(image, x, y)
    assert all(abs(a - b) <= tolerance for a, b in zip(actual, expected)), (x, y, actual, expected)


class Scenario:
    def __init__(self, binary):
        private_session()
        self.binary = binary.resolve()
        assert self.binary.is_file(), f"Build Snapwell first: {self.binary}"
        self.cache = Path(os.environ["XDG_CACHE_HOME"]) / "application-native"
        self.cache.mkdir(mode=0o700)
        self.data = Path(os.environ["XDG_DATA_HOME"]) / "snapwell"
        self.manifest = self.data / "state.json"
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.cases = []
        self.driver = None
        self.resident = None
        self.fixture = None
        self.log = (self.cache / "application.log").open("w+")

    def owner(self):
        return self.bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                                 "NameHasOwner", GLib.Variant("(s)", (APP,)), None,
                                 Gio.DBusCallFlags.NONE, 1000, None).unpack()[0]

    def start(self):
        self.start_fixture()
        self.start_resident()

    def start_fixture(self, a11y=None):
        self.fixture = subprocess.Popen([sys.executable, str(Path(__file__).with_name("native_fixture.py"))],
                                        stdout=subprocess.PIPE, text=True,
                                        env=None if a11y is None else {**os.environ, "GTK_A11Y": a11y})
        assert select.select([self.fixture.stdout], [], [], 10)[0], "Fixture did not become ready"
        self.info = json.loads(self.fixture.stdout.readline())["fixture_ready"]
        assert self.info["width"] > 100 and len(self.info["monitors"]) == 2, self.info
        if self.driver is None:
            self.driver = NativeInput()
        self.focus_fixture()
        self.driver.press(30)
        self.driver.press(30)
        for key, value in [("detect-windows", "false"), ("auto-save", "false"), ("auto-backup", "true")]:
            subprocess.run(["gsettings", "set", APP, key, value], check=True)

    def start_resident(self):
        self.resident = subprocess.Popen([str(self.binary), "--gapplication-service"], stdout=self.log, stderr=self.log)
        wait_for(self.owner, "Snapwell D-Bus registration")
        wait_for(lambda: self.bus.call_sync(APP, APP_PATH, "org.gtk.Actions", "DescribeAll", None, None,
                                           Gio.DBusCallFlags.NONE, 1000, None).unpack()[0].get("snip"), "Snapwell actions")
        pump(0.2)

    def state(self):
        if not self.manifest.exists():
            return {"history": [], "pins": [], "groups": [], "active_group": "default"}
        return json.loads(self.manifest.read_text())

    def wait_state(self, predicate, description, timeout=8):
        return wait_for(lambda: (state if predicate(state := self.state()) else None), description, timeout)

    def cli(self, *args, success=True):
        result = subprocess.run([str(self.binary), *map(str, args)], capture_output=True, text=True, timeout=15)
        if success:
            assert result.returncode == 0, (args, result.stdout, result.stderr)
        else:
            assert result.returncode != 0, (args, "Invalid CLI input was accepted")
        return result

    def action(self, name, parameter=None):
        parameters = [] if parameter is None else [GLib.Variant("s", parameter)]
        self.bus.call_sync(APP, APP_PATH, "org.gtk.Actions", "Activate",
                           GLib.Variant("(sava{sv})", (name, parameters, {})), None,
                           Gio.DBusCallFlags.NONE, 5000, None)

    def case(self, name, function):
        started = time.monotonic()
        try:
            details = function() or {}
            record = {"case": name, "status": "passed", "seconds": round(time.monotonic() - started, 3), **details}
        except Exception as error:
            record = {"case": name, "status": "failed", "error": str(error)}
            self.cases.append(record)
            print(json.dumps(record, ensure_ascii=False), flush=True)
            raise
        self.cases.append(record)
        print(json.dumps(record, ensure_ascii=False), flush=True)

    def focus_fixture(self):
        self.driver.click(self.info["origin"]["x"] + 150, self.info["origin"]["y"] + 150)
        fixture_call("ClearEvents")
        for _ in range(3):
            self.driver.press(30)
            events = json.loads(fixture_call("Events")[0])
            if any(e["kind"] == "key" and e["keyval"] == 97 and e["pressed"] for e in events):
                return
            pump(0.1)
        raise AssertionError(f"Fixture did not receive keyboard input: {events}")

    def hide_pins(self):
        self.cli("hide-images")
        self.wait_state(lambda s: all(p["status"] != "visible" for p in s["pins"] if p["group"] == s["active_group"]), "hidden pins")
        pump(0.2)

    def full_capture(self):
        output = self.cache / "full.png"
        before = len(self.state()["history"])
        started = time.monotonic()
        self.cli("snip", "--full", "-o", output)
        wait_for(output.exists, "full-screen PNG")
        state = self.wait_state(lambda s: len(s["history"]) == before + 1, "full-screen history record")
        image = wait_for(lambda: png(output), "complete full-screen PNG")
        capture_ms = round((time.monotonic() - started) * 1000, 1)
        width = max(m["x"] + m["width"] for m in self.info["monitors"])
        height = max(m["y"] + m["height"] for m in self.info["monitors"])
        assert (image.get_width(), image.get_height()) == (width, height)
        for index, expected in enumerate(self.info["colors"]):
            x = self.info["origin"]["x"] + self.info["width"] * (0.25 + 0.5 * (index % 2))
            y = self.info["origin"]["y"] + self.info["height"] * (0.25 + 0.5 * (index // 2))
            assert_color(image, x, y, expected)
        self.cli("snip", "--area", "0", "0", "-1", "20", success=False)
        assert len(self.state()["history"]) == len(state["history"])
        return {"png_pixels": [width, height], "known_quadrants": 4, "cli_to_decoded_png_ms": capture_ms}

    def open_capture(self):
        self.focus_fixture()
        fixture_call("ClearEvents")
        started = time.monotonic()
        self.driver.press(F1)
        self.wait_canvas_input()
        return round((time.monotonic() - started) * 1000, 1)

    def wait_canvas_input(self):
        def canvas_has_input():
            fixture_call("ClearEvents")
            self.driver.press(16)  # Q is inert in the canvas and proves focus left the fixture.
            events = json.loads(fixture_call("Events")[0])
            return not any(e["kind"] == "key" and e["keyval"] == 113 and e["pressed"] for e in events)
        wait_for(canvas_has_input, "native capture keyboard input", 8)

    def cancel_capture(self):
        before = len(self.state()["history"])
        hotkey_ms = self.open_capture()
        self.driver.press(ESC)
        self.focus_fixture()
        pump(0.25)
        assert len(self.state()["history"]) == before, "Cancelled capture entered history"
        return {"hotkey_input_ready_ms": hotkey_ms, "timing_note": "includes native driver and Q focus probe waits"}

    def clipboard_png(self, name, expected_size):
        output = self.cache / name
        observed = set()
        def ready():
            fixture_call("SaveClipboardPng", "(s)", (str(output),))
            image = png(output)
            actual = (image.get_width(), image.get_height())
            observed.add(actual)
            return image if actual == expected_size else None
        try:
            return wait_for(ready, f"clipboard PNG {expected_size}", 5)
        except AssertionError as error:
            raise AssertionError(f"{error}; actual clipboard sizes={sorted(observed)}") from error

    def select_copy(self, annotations=None):
        before = len(self.state()["history"])
        hotkey_ms = self.open_capture()
        x = self.info["origin"]["x"] + (90 if annotations is None else int(self.info["width"] * 0.65))
        y = self.info["origin"]["y"] + 90
        self.driver.drag((x, y), (x + 160, y + 100))
        if annotations:
            self.driver.press(R)
            self.driver.drag((x + 20, y + 20), (x + 120, y + 80))
            self.driver.press(Z, (CTRL,))
            if annotations == "redo":
                self.driver.press(Y, (CTRL,))
        self.driver.press(C, (CTRL,))
        state = self.wait_state(lambda s: len(s["history"]) == before + 1, "selected capture history")
        self.focus_fixture()
        image = self.clipboard_png(f"selection-{annotations or 'plain'}.png", (160, 100))
        if annotations is None:
            assert_color(image, 80, 50, [255, 0, 0])
        elif annotations == "undo":
            assert_color(image, 20, 50, [0, 255, 0])
        else:
            assert color(image, 20, 50)[0] > 150 and color(image, 20, 50)[1] < 150, color(image, 20, 50)
        sidecar = self.data / "assets" / (state["history"][-1]["asset"] + ".json")
        editable = json.loads(sidecar.read_text())
        assert len(editable) == (1 if annotations == "redo" else 0), editable
        return {"selection_pixels": [160, 100], "editable_annotations": len(editable), "hotkey_input_ready_ms": hotkey_ms}

    def pin(self, identifier):
        return next(p for p in self.state()["pins"] if p["id"] == identifier)

    def asset(self, pin):
        return png(self.data / "assets" / pin["asset"])

    def new_pin(self, trigger):
        identifiers = {p["id"] for p in self.state()["pins"]}
        trigger()
        state = self.wait_state(lambda s: any(p["id"] not in identifiers for p in s["pins"]), "new native pin", 25)
        created = [p for p in state["pins"] if p["id"] not in identifiers]
        assert len(created) == 1, created
        pump(0.35)
        return self.pin(created[0]["id"])

    def paste_clipboard(self, mime, data):
        self.hide_pins()
        self.focus_fixture()
        assert fixture_call("SetClipboard", "(say)", (mime, data))[0], "Fixture clipboard ownership failed"
        pump(0.1)
        return self.new_pin(lambda: self.driver.press(F3))

    def image_fixture(self):
        path = self.cache / "orange.png"
        surface = cairo.ImageSurface(cairo.FORMAT_RGB24, 70, 40)
        cr = cairo.Context(surface)
        cr.set_source_rgb(1, 0.5, 0)
        cr.paint()
        surface.write_to_png(str(path))
        return path

    def pin_center(self, pin):
        image = self.asset(pin)
        return pin["x"] + image.get_width() * pin["zoom"] / 2, pin["y"] + image.get_height() * pin["zoom"] / 2

    def focus_pin(self, identifier):
        pump(0.25)
        pin = self.pin(identifier)
        self.driver.click(*self.pin_center(pin))
        pump(0.1)
        return pin

    def png_pin_lifecycle(self):
        image_path = self.image_fixture()
        pin = self.paste_clipboard("image/png", image_path.read_bytes())
        identifier = pin["id"]
        image = self.asset(pin)
        assert (image.get_width(), image.get_height()) == (70, 40)
        assert_color(image, 35, 20, [255, 128, 0])
        initial_zoom = self.focus_pin(identifier)["zoom"]
        self.driver.press(13)  # Equal/plus increases zoom through the real GTK key controller.
        self.wait_state(lambda s: any(p["id"] == identifier and p["zoom"] > initial_zoom for p in s["pins"]), "native pin zoom")
        self.driver.press(ESC)
        self.wait_state(lambda s: any(p["id"] == identifier and p["status"] == "closed" for p in s["pins"]), "closed recoverable pin")
        self.focus_fixture()
        self.driver.press(F3)
        self.wait_state(lambda s: any(p["id"] == identifier and p["status"] == "visible" for p in s["pins"]), "F3 closed-pin recovery")
        assert len(self.state()["pins"]) == 1, "Closed recovery created another pin"
        self.focus_pin(identifier)
        self.driver.press(ESC, (SHIFT,))
        self.wait_state(lambda s: all(p["id"] != identifier for p in s["pins"]), "native irreversible pin destruction")
        replacement = self.paste_clipboard("image/png", image_path.read_bytes())
        assert replacement["id"] != identifier, "Destroyed pin was recovered"
        self.driver.press(F3, (SHIFT,))
        self.wait_state(lambda s: all(p["status"] == "hidden" for p in s["pins"]), "global Shift+F3 hide")
        self.driver.press(F3, (SHIFT,))
        self.wait_state(lambda s: any(p["id"] == replacement["id"] and p["status"] == "visible" for p in s["pins"]), "global Shift+F3 show")
        return {"png_pixels": [70, 40], "closed_id_restored": identifier, "destroyed_id_replaced": replacement["id"]}

    def clipboard_text(self):
        pin = self.paste_clipboard("text/plain;charset=utf-8", b"#123456")
        image = self.asset(pin)
        assert (image.get_width(), image.get_height()) == (320, 190), "Color text did not become a color card"
        assert_color(image, 160, 40, [18, 52, 86])
        return {"color_card_pixels": [320, 190], "color": "#123456"}

    def clipboard_html(self):
        html = b"<div style='width:96px;height:48px;background:#00ff00'>native HTML</div>"
        pin = self.paste_clipboard("text/html", html)
        image = self.asset(pin)
        assert image.get_width() >= 128 and image.get_height() >= 80, "Styled HTML dimensions were lost"
        assert_color(image, 64, 54, [0, 255, 0])
        return {"styled_html_pixels": [image.get_width(), image.get_height()]}

    def clipboard_files(self):
        path = self.image_fixture()
        pin = self.paste_clipboard("text/uri-list", (path.resolve().as_uri() + "\r\n").encode())
        image = self.asset(pin)
        assert (image.get_width(), image.get_height()) == (70, 40)
        assert_color(image, 35, 20, [255, 128, 0])
        return {"file_uri_pixels": [70, 40]}

    def screen_probe(self, name):
        path = self.cache / name
        self.cli("snip", "--full", "-o", path)
        wait_for(path.exists, name)
        return wait_for(lambda: png(path), f"complete {name}")

    def groups_and_restart(self):
        self.hide_pins()
        previous_group = self.state()["active_group"]
        self.action("create-group", "Native e2e group")
        state = self.wait_state(lambda s: s["active_group"] != previous_group, "create-group action")
        group = state["active_group"]
        path = self.image_fixture()
        x, y = self.info["origin"]["x"] + 100, self.info["origin"]["y"] + 420
        pin = self.new_pin(lambda: self.cli("paste", "--files", path, "--pos", str(x), str(y)))
        identifier = pin["id"]
        assert pin["group"] == group
        assert_color(self.asset(pin), 35, 20, [255, 128, 0])
        self.focus_pin(identifier)
        self.driver.press(13)
        self.wait_state(lambda s: any(p["id"] == identifier and p["zoom"] > pin["zoom"] for p in s["pins"]), "group pin native zoom")
        pin = self.pin(identifier)
        center = self.pin_center(pin)
        self.action("switch-group", previous_group)
        self.wait_state(lambda s: s["active_group"] == previous_group, "switch-group action")
        pump(0.3)
        assert_color(self.screen_probe("inactive-group.png"), *center, [0, 0, 255])
        self.cli("switch-group", group)
        self.wait_state(lambda s: s["active_group"] == group, "switch-group CLI")
        pump(0.3)
        assert_color(self.screen_probe("active-group.png"), *center, [255, 128, 0])
        before = self.state()
        self.cli("quit")
        self.resident.wait(timeout=8)
        wait_for(lambda: not self.owner(), "old application bus release")
        persisted = self.state()
        assert {p["id"] for p in persisted["pins"]} == {p["id"] for p in before["pins"]}
        self.start_resident()
        pump(1.0)
        self.focus_pin(identifier)
        self.driver.press(ESC)
        self.wait_state(lambda s: any(p["id"] == identifier and p["status"] == "closed" for p in s["pins"]), "restored native pin keyboard close")
        return {"active_group_restored": group, "pin_id_restored": identifier,
                "hidden_pins_preserved": sum(p["status"] == "hidden" for p in persisted["pins"])}

    def close(self):
        if self.resident and self.resident.poll() is None:
            try:
                self.cli("quit")
                self.resident.wait(timeout=5)
            except Exception:
                self.resident.terminate()
                self.resident.wait(timeout=5)
        if self.driver:
            try:
                self.driver.close()
            except GLib.Error as error:
                print(f"Private input session cleanup: {error}", file=sys.stderr)
        if self.fixture:
            self.fixture.terminate()
            self.fixture.wait(timeout=5)
        self.log.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path(os.environ.get("SNAPWELL_BINARY", "target/debug/snapwell")))
    parser.add_argument("--capture-smoke", action="store_true", help="Run CLI PNG, F1/Esc and real selection before the broader suite")
    args = parser.parse_args()
    scenario = Scenario(args.binary)
    try:
        scenario.start()
        scenario.case("cli full-screen pixels and history", scenario.full_capture)
        scenario.case("native F1/Esc cancellation", scenario.cancel_capture)
        scenario.case("native drag and Ctrl+C", scenario.select_copy)
        if not args.capture_smoke:
            scenario.case("native annotation undo", lambda: scenario.select_copy("undo"))
            scenario.case("native annotation redo", lambda: scenario.select_copy("redo"))
            scenario.case("background PNG F3 and native pin lifecycle", scenario.png_pin_lifecycle)
            scenario.case("background text F3 color card", scenario.clipboard_text)
            scenario.case("background styled HTML F3", scenario.clipboard_html)
            scenario.case("background file URI F3", scenario.clipboard_files)
            scenario.case("group visibility pixels and native restart recovery", scenario.groups_and_restart)
        print(json.dumps({"status": "passed", "cases": len(scenario.cases),
                          "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest()}, ensure_ascii=False))
    except Exception:
        scenario.log.flush()
        print((scenario.cache / "application.log").read_text()[-12000:], file=sys.stderr)
        raise
    finally:
        scenario.close()


if __name__ == "__main__":
    main()
