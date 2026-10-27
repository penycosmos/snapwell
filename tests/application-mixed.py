#!/usr/bin/env python3
"""Assert real mixed-scale capture/input through public interfaces in a private Shell."""
import argparse
import hashlib
import importlib.util
import json
import math
import os
import subprocess
import sys
from pathlib import Path

from gi.repository import Gio

from native_display import NativeDisplay
from native_input import fixture_call, pump

spec = importlib.util.spec_from_file_location("application_native", Path(__file__).with_name("application-native.py"))
native = importlib.util.module_from_spec(spec)
spec.loader.exec_module(native)


class MixedScenario(native.Scenario):
    def calibrate(self):
        fixture_call("ClearEvents")
        x, y = self.info["origin"]["x"] + 90, self.info["origin"]["y"] + 90
        self.driver.drag((x, y), (x + 160, y + 100))
        events = json.loads(fixture_call("Events")[0])
        begin = next(e for e in events if e["kind"] == "drag-begin")
        end = next(e for e in events if e["kind"] == "drag-end")
        assert abs(begin["x"] - 90) < 0.01 and abs(begin["y"] - 90) < 0.01, events
        assert abs(end["dx"] - 160) < 0.01 and abs(end["dy"] - 100) < 0.01, events
        return {"fixture_stage_origin": self.info["origin"], "native_drag_begin": begin, "native_drag_end": end}

    def probe(self):
        assert not self.owner(), "Capture probe must precede the real application"
        result = subprocess.run(["gjs", "-m", str(Path(__file__).with_name("capture_probe.js"))],
                                capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, (result.stdout, result.stderr)
        self.capture = json.loads(result.stdout)
        assert not self.owner(), "Independent caller kept the application name"
        assert not Path(self.capture["path"]).exists(), "Capture probe failed to release its private image"
        image = native.png(self.capture["reference_path"])
        assert [image.get_width(), image.get_height()] == [self.capture["width"], self.capture["height"]]
        self.assert_quadrants(image)
        return {key: self.capture[key] for key in ["scale", "width", "height", "origin", "monitors"]}

    def pixel_point(self, x, y):
        return ((x - self.capture["origin"]["x"]) * self.capture["scale"],
                (y - self.capture["origin"]["y"]) * self.capture["scale"])

    def pixel_rect(self, rect):
        left, top = self.pixel_point(rect["x"], rect["y"])
        right, bottom = self.pixel_point(rect["x"] + rect["width"], rect["y"] + rect["height"])
        # The public crop contract rounds each edge, then clamps to the captured texture.
        edge = lambda value, maximum: min(maximum, max(0, math.floor(value + 0.5)))
        left, right = edge(left, self.capture["width"]), edge(right, self.capture["width"])
        top, bottom = edge(top, self.capture["height"]), edge(bottom, self.capture["height"])
        return left, top, right - left, bottom - top

    def assert_quadrants(self, image):
        for index, expected in enumerate(self.info["colors"]):
            x = self.info["origin"]["x"] + self.info["width"] * (0.25 + 0.5 * (index % 2))
            y = self.info["origin"]["y"] + self.info["height"] * (0.25 + 0.5 * (index // 2))
            px, py = self.pixel_point(x, y)
            native.assert_color(image, px, py, expected)

    def output(self, name, arguments, rect=None):
        path = self.cache / name
        before = len(self.state()["history"])
        self.cli("snip", *arguments, "-o", path)
        image = native.wait_for(lambda: native.png(path), f"complete mixed {name}")
        self.wait_state(lambda s: len(s["history"]) == before + 1, f"mixed {name} history")
        expected = (self.capture["width"], self.capture["height"]) if rect is None else self.pixel_rect(rect)[2:]
        assert (image.get_width(), image.get_height()) == expected, (name, image.get_width(), image.get_height(), expected)
        return image

    def full(self):
        image = self.output("mixed-full.png", ["--full"])
        self.assert_quadrants(image)
        return {"png_pixels": [image.get_width(), image.get_height()], "known_quadrants": 4}

    def screen(self):
        self.driver.move_to(self.info["origin"]["x"] + 150, self.info["origin"]["y"] + 150)
        rect = next(m for m in self.capture["monitors"] if m["x"] == self.info["origin"]["x"] and m["y"] == self.info["origin"]["y"])
        image = self.output("mixed-screen.png", ["--active-screen"], rect)
        native.assert_color(image, image.get_width() / 4, image.get_height() / 4, [255, 0, 0])
        return {"logical_monitor": rect, "png_pixels": [image.get_width(), image.get_height()]}

    def scaled_screen(self):
        rect = next(m for m in self.capture["monitors"] if m["x"] != self.info["origin"]["x"])
        self.driver.move_to(rect["x"] + rect["width"] / 2, rect["y"] + rect["height"] / 2)
        image = self.output("mixed-scaled-screen.png", ["--active-screen"], rect)
        return {"logical_monitor": rect, "png_pixels": [image.get_width(), image.get_height()]}

    def area_rect(self):
        return {"x": self.info["origin"]["x"] + 90, "y": self.info["origin"]["y"] + 90, "width": 120, "height": 60}

    def area(self):
        rect = self.area_rect()
        image = self.output("mixed-area.png", ["--area", *rect.values()], rect)
        native.assert_color(image, image.get_width() / 2, image.get_height() / 2, [255, 0, 0])
        return {"logical_rect": rect, "png_pixels": [image.get_width(), image.get_height()]}

    def assert_last_rect(self, expected):
        settings = Gio.Settings.new(native.APP)
        actual = json.loads(settings.get_string("last-region"))
        assert all(abs(actual[key] - value) < 0.001 for key, value in expected.items()), (actual, expected)
        return actual

    def selection(self, cross_screen=False, reverse=False, nudge=False):
        before = len(self.state()["history"])
        self.open_capture()
        rect = self.area_rect()
        if cross_screen:
            rect.update(x=self.info["origin"]["x"] - 60, width=150, height=100)
        ends = [(rect["x"], rect["y"]), (rect["x"] + rect["width"], rect["y"] + rect["height"])]
        self.driver.drag(*(reversed(ends) if reverse else ends))
        if nudge:
            self.driver.press(106)  # KEY_RIGHT: one captured pixel, irrespective of output scale.
            rect["x"] += 1 / self.capture["scale"]
        self.driver.press(native.C, (native.CTRL,))
        self.wait_state(lambda s: len(s["history"]) == before + 1, "mixed native selection history")
        self.focus_fixture()
        size = self.pixel_rect(rect)[2:]
        image = self.clipboard_png(f"mixed-selection-{cross_screen}-{reverse}-{nudge}.png", size)
        actual_rect = self.assert_last_rect(rect)
        # The right side of a cross-output rectangle lies within the fixture's red quadrant.
        native.assert_color(image, image.get_width() * 0.85, image.get_height() / 2, [255, 0, 0])
        return {"logical_rect": actual_rect, "png_pixels": list(size), "reverse_drag": reverse, "one_pixel_nudge": nudge}

    def captured_pin(self):
        self.open_capture()
        rect = self.area_rect()
        self.driver.drag((rect["x"], rect["y"]), (rect["x"] + rect["width"], rect["y"] + rect["height"]))
        pin = self.new_pin(lambda: self.driver.press(20, (native.CTRL,)))  # Ctrl+T
        image = self.asset(pin)
        assert (image.get_width(), image.get_height()) == self.pixel_rect(rect)[2:]
        assert abs(pin["zoom"] - 1 / self.capture["scale"]) < 1e-8, (pin, self.capture["scale"])
        assert abs(pin["x"] - rect["x"]) < 0.001 and abs(pin["y"] - rect["y"]) < 0.001, pin
        native.assert_color(image, image.get_width() / 2, image.get_height() / 2, [255, 0, 0])
        self.focus_pin(pin["id"])
        self.driver.press(native.ESC)
        self.wait_state(lambda s: any(p["id"] == pin["id"] and p["status"] == "closed" for p in s["pins"]), "native mixed pin Escape")
        return {"png_pixels": [image.get_width(), image.get_height()], "initial_zoom": pin["zoom"],
                "logical_size": [image.get_width() * pin["zoom"], image.get_height() * pin["zoom"]]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path(os.environ.get("SNAPWELL_BINARY", "target/release/snapwell")))
    parser.add_argument("--probe-only", action="store_true")
    args = parser.parse_args()
    display, scenario = NativeDisplay(), MixedScenario(args.binary)
    try:
        scenario.case("temporary fractional monitor layout and DesktopChanged", display.mixed)
        scenario.start_fixture()
        scenario.case("mixed native driver real coordinate calibration", scenario.calibrate)
        scenario.case("independent authenticated Shell capture metadata", scenario.probe)
        if not args.probe_only:
            scenario.start_resident()
            scenario.case("mixed CLI full-screen physical PNG", scenario.full)
            scenario.case("mixed CLI current monitor physical PNG", scenario.screen)
            scenario.case("mixed CLI scaled monitor physical PNG", scenario.scaled_screen)
            scenario.case("mixed CLI logical area to physical pixels", scenario.area)
            scenario.case("native cross-output selection", lambda: scenario.selection(cross_screen=True))
            scenario.case("native reverse cross-output selection", lambda: scenario.selection(cross_screen=True, reverse=True))
            scenario.case("native single captured-pixel nudge", lambda: scenario.selection(nudge=True))
            scenario.case("native capture to pin initial scale", scenario.captured_pin)
        print(json.dumps({"status": "passed", "cases": len(scenario.cases),
                          "binary_sha256": hashlib.sha256(args.binary.read_bytes()).hexdigest()}), flush=True)
    except Exception:
        scenario.log.flush()
        print((scenario.cache / "application.log").read_text()[-12000:], file=sys.stderr)
        raise
    finally:
        try:
            scenario.close()
        finally:
            display.restore()


if __name__ == "__main__":
    main()
