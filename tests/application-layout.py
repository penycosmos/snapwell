#!/usr/bin/env python3
"""Portrait output and active-capture monitor removal on an isolated Mutter display."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path

from gi.repository import Gio, GLib

from native_display import NativeDisplay

spec = importlib.util.spec_from_file_location("application_t10", Path(__file__).with_name("application-t10.py"))
t10 = importlib.util.module_from_spec(spec)
spec.loader.exec_module(t10)
native = t10.native


def portrait(display):
    mixed = display.mixed()
    modes = display.modes(display.current())
    left, right, scale = mixed["scaled_connector"], mixed["unscaled_connector"], mixed["requested_scale"]
    left_width = round(modes[left][1] / scale)
    logical = [(0, 0, scale, 0, True, [(left, modes[left][0], {})]),
               (left_width, 0, 1.0, 1, False, [(right, modes[right][0], {})])]
    current = display.apply(logical)
    assert current[2][1][3] == 1, current[2]
    return {"requested_transform": 1, "actual_logical_config": current[2], "desktop_changed": display.desktop_changed}


def remove_monitor(scenario, display):
    before = len(scenario.state()["history"])
    scenario.open_capture()
    native.wait_for(lambda: len(scenario.frame_windows()) == 2, "two actual fullscreen capture windows before monitor removal")
    state = display.current()
    modes = display.modes(state)
    x, y, scale, transform, _primary, connectors, _properties = next(m for m in state[2] if m[4])
    connector = connectors[0][0]
    changed_before = display.desktop_changed
    display.apply([(0, 0, scale, transform, True, [(connector, modes[connector][0], {})])])
    native.wait_for(lambda: not scenario.frame_windows(), "capture cancellation after disabling a real monitor")
    assert len(scenario.state()["history"]) == before, "Monitor-change cancellation entered history"
    assert display.desktop_changed > changed_before
    record = scenario.refresh_capture("single-monitor-after-cancel.png")
    assert len(scenario.capture["monitors"]) == 1, scenario.capture
    return {"active_capture_cancelled": True, "cancelled_history_added": 0,
            "remaining_monitors": scenario.capture["monitors"], "next_capture_scale": record["scale"],
            "next_png_pixels": [scenario.capture["width"], scenario.capture["height"]]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    display = NativeDisplay()
    scenario = t10.T10Scenario(args.binary, display)
    try:
        scenario.case("temporary portrait monitor config", lambda: portrait(display))
        scenario.bus.call_sync("org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties", "Set",
                               GLib.Variant("(ssv)", ("org.a11y.Status", "IsEnabled", GLib.Variant("b", True))),
                               None, Gio.DBusCallFlags.NONE, 3000, None)
        scenario.start_fixture(a11y="atspi")
        scenario.case("portrait real native coordinate calibration", scenario.calibrate)
        scenario.case("independent portrait capture metadata", scenario.probe)
        expected = next(m for m in scenario.capture["monitors"] if m["x"] == scenario.info["origin"]["x"])
        assert expected["width"] == 720 and expected["height"] == 1280, (expected, scenario.info)
        scenario.start_resident()
        scenario.case("portrait full-screen pixels", scenario.full)
        scenario.case("portrait current monitor pixels", scenario.screen)
        scenario.case("portrait logical area physical pixels", scenario.area)
        scenario.case("monitor removal cancels active native canvas", lambda: remove_monitor(scenario, display))
        print(json.dumps({"status": "passed", "cases": len(scenario.cases),
                          "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest(),
                          "negative_monitor_origin": "not claimed; this test uses Mutter logical layouts starting at 0,0"}), flush=True)
    except Exception:
        scenario.log.flush()
        print((scenario.cache / "application.log").read_text()[-12000:])
        raise
    finally:
        try:
            scenario.close()
        finally:
            display.restore()


if __name__ == "__main__":
    main()
