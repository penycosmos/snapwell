#!/usr/bin/env python3
"""Temporary DisplayConfig layouts, restricted to the private test compositor."""
import json

from gi.repository import Gio, GLib

from native_input import private_session, pump

NAME = "org.gnome.Mutter.DisplayConfig"
PATH = "/org/gnome/Mutter/DisplayConfig"


class NativeDisplay:
    def __init__(self):
        private_session()
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.original = self.current()
        self.desktop_changed = 0
        self.subscription = self.bus.signal_subscribe("org.snapwell.Shell", "org.snapwell.Shell", "DesktopChanged",
                                                     "/org/snapwell/Shell", None, Gio.DBusSignalFlags.NONE,
                                                     self.changed, None)

    def changed(self, *_args):
        self.desktop_changed += 1

    def current(self):
        return self.bus.call_sync(NAME, PATH, NAME, "GetCurrentState", None, None,
                                  Gio.DBusCallFlags.NONE, 5000, None).unpack()

    @staticmethod
    def modes(state):
        return {spec[0]: next((mode for mode in modes if mode[6].get("is-current")),
                              next((mode for mode in modes if mode[6].get("is-preferred")), modes[0]))
                for spec, modes, _properties in state[1]}

    def apply(self, logical):
        state = self.current()
        modes = self.modes(state)
        current = [(x, y, scale, transform, primary, tuple((spec[0], modes[spec[0]][0]) for spec in connectors))
                   for x, y, scale, transform, primary, connectors, _properties in state[2]]
        requested = [(x, y, scale, transform, primary, tuple((connector, mode) for connector, mode, _properties in connectors))
                     for x, y, scale, transform, primary, connectors in logical]
        if sorted(current) == sorted(requested):
            return state
        before = self.desktop_changed
        serial = state[0]
        self.bus.call_sync(NAME, PATH, NAME, "ApplyMonitorsConfig",
                           GLib.Variant("(uua(iiduba(ssa{sv}))a{sv})",
                                        (serial, 1, logical, {"layout-mode": GLib.Variant("u", 1)})),
                           None, Gio.DBusCallFlags.NONE, 5000, None)
        import time
        deadline = time.monotonic() + 5
        while self.desktop_changed == before and time.monotonic() < deadline:
            pump(0.04)
        assert self.desktop_changed > before, "Monitor change did not emit DesktopChanged"
        return self.current()

    def mixed(self):
        state = self.current()
        modes = self.modes(state)
        supported = {connector: mode[5] for connector, mode in modes.items()}
        candidates = []
        for connector, mode in modes.items():
            for preference in [5 / 3, 1.5, 1.25]:
                scale = next((value for value in mode[5] if abs(value - preference) < 1e-5), None)
                if scale is not None:
                    candidates.append((abs(scale - 5 / 3), -(mode[1] * mode[2]), connector, scale))
                    break
        assert candidates, f"No fractional scale supported: {supported}"
        _distance, _size, scaled, scale = min(candidates)
        other = next(connector for connector in modes if connector != scaled)
        left_width = round(modes[scaled][1] / scale)
        logical = [
            (0, 0, scale, 0, True, [(scaled, modes[scaled][0], {})]),
            (left_width, 0, 1.0, 0, False, [(other, modes[other][0], {})]),
        ]
        actual = self.apply(logical)
        return {"supported_scales": supported, "requested_scale": scale, "scaled_connector": scaled,
                "unscaled_connector": other, "logical": actual[2], "desktop_changed": self.desktop_changed}

    def restore_layout(self):
        modes = self.modes(self.original)
        logical = [(x, y, scale, transform, primary, [(spec[0], modes[spec[0]][0], {}) for spec in connectors])
                   for x, y, scale, transform, primary, connectors, _properties in self.original[2]]
        if self.current()[2] != self.original[2]:
            return self.apply(logical)
        return self.current()

    def restore(self):
        try:
            self.restore_layout()
        finally:
            self.bus.signal_unsubscribe(self.subscription)


if __name__ == "__main__":
    display = NativeDisplay()
    try:
        print(json.dumps(display.mixed()), flush=True)
    finally:
        display.restore()
