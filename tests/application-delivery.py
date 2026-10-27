#!/usr/bin/env python3
"""Install in a private prefix and exercise cold D-Bus activation from the desktop."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess

spec = importlib.util.spec_from_file_location("application_native", Path(__file__).with_name("application-native.py"))
native = importlib.util.module_from_spec(spec)
spec.loader.exec_module(native)


def main():
    root = Path(__file__).resolve().parents[1]
    scenario = native.Scenario(root / "target/release/snapwell")
    prefix = Path(os.environ["XDG_RUNTIME_DIR"]) / "Native Install $quote%"
    try:
        subprocess.run(["sh", str(root / "scripts/install.sh"), "install", "--prefix", str(prefix)], check=True)
        data = Path(os.environ["XDG_DATA_HOME"])
        for folder, suffix in [("applications", "desktop"), ("dbus-1/services", "service")]:
            destination = data / folder
            destination.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(prefix / "share" / folder / f"{native.APP}.{suffix}", destination / f"{native.APP}.{suffix}")
        scenario.start_fixture()
        assert not scenario.owner(), "Cold-activation check must start without a resident process"
        scenario.case("installed service cold F1 activation and Esc", scenario.cancel_capture)
        assert scenario.owner(), "The shortcut did not start the installed application"
        scenario.action("quit")
        native.wait_for(lambda: not scenario.owner(), "cold shortcut process exit")
        image = scenario.image_fixture()

        def desktop_open():
            desktop = data / "applications" / f"{native.APP}.desktop"
            # Keep the launcher connection alive, as a graphical file manager does.
            app = native.Gio.DesktopAppInfo.new_from_filename(str(desktop))
            assert app.launch([native.Gio.File.new_for_path(str(image))], None)
            state = scenario.wait_state(lambda state: len(state["pins"]) == 1, "desktop Open activation", 15)
            pin = state["pins"][0]
            rendered = scenario.asset(pin)
            assert (rendered.get_width(), rendered.get_height()) == (70, 40)
            native.assert_color(rendered, 35, 20, [255, 128, 0])
            return {"cold_open_pixels": [70, 40], "quoted_prefix": str(prefix)}

        scenario.case("installed desktop file cold Open activation", desktop_open)
        scenario.action("quit")
        native.wait_for(lambda: not scenario.owner(), "desktop Open process exit")
        def direct_exec():
            desktop = data / "applications" / f"{native.APP}.desktop"
            desktop.write_text(desktop.read_text().replace("DBusActivatable=true", "DBusActivatable=false"))
            app = native.Gio.DesktopAppInfo.new_from_filename(str(desktop))
            assert app.launch([native.Gio.File.new_for_path(str(image))], None)
            state = scenario.wait_state(lambda state: len(state["pins"]) == 2, "quoted desktop Exec activation", 15)
            native.assert_color(scenario.asset(state["pins"][-1]), 35, 20, [255, 128, 0])
            return {"literal_dollar_and_percent_path_executed": True}
        scenario.case("quoted desktop Exec fallback", direct_exec)
        print(json.dumps({"status": "passed", "cases": scenario.cases,
                          "binary_sha256": hashlib.sha256((prefix / "bin/snapwell").read_bytes()).hexdigest()}, ensure_ascii=False), flush=True)
    except Exception:
        scenario.log.flush()
        print(scenario.state(), flush=True)
        print((scenario.cache / "application.log").read_text(), flush=True)
        raise
    finally:
        if scenario.owner():
            scenario.action("quit")
            native.wait_for(lambda: not scenario.owner(), "installed test process exit")
        scenario.close()
        if (prefix / "share/snapwell/install-manifest.json").exists():
            subprocess.run(["sh", str(root / "scripts/install.sh"), "uninstall", "--prefix", str(prefix)], check=True)


if __name__ == "__main__":
    main()
