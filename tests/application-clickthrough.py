#!/usr/bin/env python3
"""Check native input regions against an independent GTK window beneath the pin."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path

from native_input import fixture_call, pump

spec = importlib.util.spec_from_file_location("application_native", Path(__file__).with_name("application-native.py"))
native = importlib.util.module_from_spec(spec)
spec.loader.exec_module(native)


class Scenario(native.Scenario):
    def click_through(self):
        source = self.image_fixture()
        x, y = self.info["origin"]["x"] + 100, self.info["origin"]["y"] + 180
        pin = self.new_pin(lambda: self.cli("paste", "--files", source, "--pos", x, y))
        center = self.pin_center(pin)

        def underlying_clicks():
            fixture_call("ClearEvents")
            self.driver.click(*center)
            return [event for event in json.loads(fixture_call("Events")[0]) if event["kind"] == "button"]

        assert not underlying_clicks(), "Opaque pin passed the click to the underlying application"
        self.action("toggle-click-through")
        self.wait_state(lambda state: any(p["id"] == pin["id"] and p["click_through"] for p in state["pins"]), "enabled native input region")
        pump(0.15)
        clicks = underlying_clicks()
        assert len(clicks) == 1, ("Empty input region did not pass exactly one click", clicks)
        assert abs(clicks[0]["x"] - (center[0] - self.info["origin"]["x"])) < 1
        assert abs(clicks[0]["y"] - (center[1] - self.info["origin"]["y"])) < 1
        native.assert_color(self.screen_probe("click-through-visible.png"), *center, [255, 128, 0])
        self.cli("no-click-through")
        self.wait_state(lambda state: all(not p["click_through"] for p in state["pins"]), "global input-region recovery")
        pump(0.15)
        assert not underlying_clicks(), "Global recovery did not restore the pin input region"
        return {"underlying_clicks_while_through": len(clicks), "visible_rgb": [255, 128, 0], "globally_recovered": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/snapwell"))
    scenario = Scenario(parser.parse_args().binary)
    try:
        scenario.start()
        scenario.case("real pointer click-through and global recovery", scenario.click_through)
        print(json.dumps({"status": "passed", "cases": scenario.cases,
                          "binary_sha256": hashlib.sha256(scenario.binary.read_bytes()).hexdigest()}, ensure_ascii=False), flush=True)
    finally:
        scenario.close()


if __name__ == "__main__":
    main()
