#!/usr/bin/env python3
"""Mutter input-only driver, deliberately restricted to our isolated test bus."""
import json
import math
import os
import subprocess
import sys
import time
from pathlib import Path

from gi.repository import Gio, GLib

NAME = "org.gnome.Mutter.RemoteDesktop"
ROOT = "/org/gnome/Mutter/RemoteDesktop"
SESSION = "org.gnome.Mutter.RemoteDesktop.Session"


def private_session():
    if os.environ.get("SNAPWELL_TEST_SESSION") != "1":
        raise RuntimeError("Input injection is allowed only inside scripts/test-session.sh")
    runtime = Path(os.environ["XDG_RUNTIME_DIR"]).resolve()
    if not runtime.parent.name.startswith("snapwell-session."):
        raise RuntimeError("Unexpected private compositor runtime directory")


def pump(seconds=0.05):
    deadline = time.monotonic() + seconds
    context = GLib.MainContext.default()
    while time.monotonic() < deadline:
        while context.pending():
            context.iteration(False)
        time.sleep(0.005)


class NativeInput:
    def __init__(self):
        private_session()
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        result = self.bus.call_sync(NAME, ROOT, NAME, "CreateSession", None,
                                    GLib.VariantType.new("(o)"), Gio.DBusCallFlags.NONE, 5000, None)
        self.path = result.unpack()[0]
        self.held_keys = set()
        self.held_buttons = set()
        self.call("Start")

    def call(self, method, signature="()", values=()):
        return self.bus.call_sync(NAME, self.path, SESSION, method, GLib.Variant(signature, values),
                                  None, Gio.DBusCallFlags.NONE, 5000, None)

    def key(self, code, pressed):
        self.call("NotifyKeyboardKeycode", "(ub)", (code, pressed))
        (self.held_keys.add if pressed else self.held_keys.discard)(code)
        pump(0.03)

    def press(self, code, modifiers=()):
        for modifier in modifiers:
            self.key(modifier, True)
        self.key(code, True)
        self.key(code, False)
        for modifier in reversed(modifiers):
            self.key(modifier, False)
        pump(0.08)

    def move(self, dx, dy):
        self.call("NotifyPointerMotionRelative", "(dd)", (float(dx), float(dy)))
        pump(0.08)

    def move_to(self, x, y):
        if self.held_buttons:
            raise RuntimeError("Use relative motion while dragging")
        state = self.bus.call_sync("org.gnome.Mutter.DisplayConfig", "/org/gnome/Mutter/DisplayConfig",
                                   "org.gnome.Mutter.DisplayConfig", "GetCurrentState", None, None,
                                   Gio.DBusCallFlags.NONE, 5000, None).unpack()
        modes = {spec[0]: next((mode for mode in monitor_modes if mode[6].get("is-current")), monitor_modes[0])
                 for spec, monitor_modes, _properties in state[1]}
        monitors = []
        for left, top, scale, transform, _primary, connectors, _properties in state[2]:
            mode = modes[connectors[0][0]]
            width, height = mode[1:3]
            if transform % 2:
                width, height = height, width
            monitors.append({"x": left, "y": top, "width": round(width / scale), "height": round(height / scale)})
        monitors.sort(key=lambda monitor: monitor["x"])
        assert monitors[0]["x"] == 0 and all(m["y"] == 0 for m in monitors), "Input calibration requires top-aligned horizontal monitors"
        assert all(a["x"] + a["width"] == b["x"] for a, b in zip(monitors, monitors[1:])), "Input calibration requires adjacent monitors"
        common_y = min(100, min(m["height"] for m in monitors) / 4)
        step = min(m["width"] for m in monitors) / 2
        total_width = max(m["x"] + m["width"] for m in monitors)
        # Outside-all-viewports motion clamps to the current monitor, so reset in bounded steps.
        self.move(0, -10000)
        self.move(0, common_y)
        for _ in range(math.ceil(total_width / step) + 1):
            self.move(-step, 0)
        self.move(x, y - common_y)

    def click(self, x, y):
        self.move_to(x, y)
        self.button(True)
        self.button(False)

    def drag(self, start, end):
        self.move_to(*start)
        self.button(True)
        self.move(end[0] - start[0], end[1] - start[1])
        self.button(False)

    def button(self, pressed, button=272):
        self.call("NotifyPointerButton", "(ib)", (button, pressed))
        (self.held_buttons.add if pressed else self.held_buttons.discard)(button)
        pump(0.05)

    def close(self):
        for code in list(self.held_keys):
            self.key(code, False)
        for button in list(self.held_buttons):
            self.button(False, button)
        self.call("Stop")


def fixture_call(method, signature="()", values=()):
    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    return bus.call_sync("org.snapwell.NativeFixture", "/org/snapwell/NativeFixture", "org.snapwell.NativeFixture.Test",
                         method, GLib.Variant(signature, values), None, Gio.DBusCallFlags.NONE, 5000, None).unpack()


def probe():
    private_session()
    fixture = subprocess.Popen([sys.executable, str(Path(__file__).with_name("native_fixture.py"))], stdout=subprocess.PIPE, text=True)
    driver = None
    try:
        line = fixture.stdout.readline()
        if not line:
            raise RuntimeError("Native fixture failed to start")
        ready = json.loads(line)["fixture_ready"]
        driver = NativeInput()
        fixture_call("ClearEvents")
        driver.move_to(ready["origin"]["x"] + 150, ready["origin"]["y"] + 150)
        driver.button(True)
        driver.button(False)
        pump(0.25)
        driver.press(30)  # Linux evdev KEY_A; the GTK event uses XKB keycode 38.
        driver.press(30)
        start = (ready["origin"]["x"] + 90, ready["origin"]["y"] + 90)
        driver.drag(start, (start[0] + 160, start[1] + 100))
        events = json.loads(fixture_call("Events")[0])
        assert any(e["kind"] == "button" and e["button"] == 1 for e in events), events
        assert any(e["kind"] == "key" and e["keyval"] == 97 and e["pressed"] for e in events), events
        assert any(e["kind"] == "drag-begin" and abs(e["x"] - 90) < 1 and abs(e["y"] - 90) < 1 for e in events), events
        assert any(e["kind"] == "drag-end" and abs(e["dx"] - 160) < 1 and abs(e["dy"] - 100) < 1 for e in events), events
        print(json.dumps({"mutter_input_only": "passed", "fixture": ready, "events": events}))
    finally:
        if driver:
            driver.close()
        fixture.terminate()
        fixture.wait(timeout=5)


if __name__ == "__main__":
    probe()
