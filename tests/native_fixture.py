#!/usr/bin/env python3
"""Known pixels and an independent GTK input/clipboard peer for private sessions."""
import json
import os
import sys
from pathlib import Path

import cairo
import gi
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk

if os.environ.get("SNAPWELL_TEST_SESSION") != "1":
    raise SystemExit("The fixture only runs inside scripts/test-session.sh")

INTERFACE = "org.snapwell.NativeFixture.Test"
OBJECT = "/org/snapwell/NativeFixture"
XML = """<node><interface name="org.snapwell.NativeFixture.Test">
<method name="Info"><arg type="s" direction="out"/></method>
<method name="Events"><arg type="s" direction="out"/></method>
<method name="ClearEvents"/>
<method name="ShowControl"><arg type="b" direction="in"/></method>
<method name="SetClipboard"><arg type="s" direction="in"/><arg type="ay" direction="in"/><arg type="b" direction="out"/></method>
<method name="SaveClipboardPng"><arg type="s" direction="in"/><arg type="b" direction="out"/></method>
<method name="Quit"/>
</interface></node>"""


class Fixture(Gtk.Application):
    def __init__(self):
        super().__init__(application_id="org.snapwell.NativeFixture")
        self.events = []
        self.info = {}
        self.connect("activate", self.activate_window)

    def activate_window(self, _app):
        if hasattr(self, "window"):
            self.window.present()
            return
        self.window = Gtk.ApplicationWindow(application=self, title="Snapwell native fixture", decorated=False)
        self.area = Gtk.Picture(hexpand=True, vexpand=True, focusable=True, content_fit=Gtk.ContentFit.FILL)
        overlay = Gtk.Overlay(child=self.area)
        self.control = Gtk.Button(label="Target", halign=Gtk.Align.START, valign=Gtk.Align.START,
                                  margin_start=320, margin_top=240, width_request=180, height_request=70,
                                  visible=False)
        self.control.connect("clicked", lambda _button: self.record("control-activated"))
        overlay.add_overlay(self.control)
        self.window.set_child(overlay)
        keys = Gtk.EventControllerKey()
        keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        keys.connect("key-pressed", self.key_pressed)
        keys.connect("key-released", self.key_released)
        self.window.add_controller(keys)
        click = Gtk.GestureClick(button=0)
        click.connect("pressed", self.clicked)
        self.area.add_controller(click)
        drag = Gtk.GestureDrag(button=1)
        drag.connect("drag-begin", lambda _gesture, x, y: self.record("drag-begin", x=x, y=y))
        drag.connect("drag-update", lambda _gesture, dx, dy: self.record("drag-update", dx=dx, dy=dy))
        drag.connect("drag-end", lambda _gesture, dx, dy: self.record("drag-end", dx=dx, dy=dy))
        self.area.add_controller(drag)
        motion = Gtk.EventControllerMotion()
        motion.connect("motion", lambda _controller, x, y: self.record("motion", x=x, y=y))
        self.area.add_controller(motion)
        monitor = Gdk.Display.get_default().get_monitors().get_item(0)
        geometry = monitor.get_geometry()
        self.origin = {"x": geometry.x, "y": geometry.y}
        pattern = Path(os.environ["XDG_CACHE_HOME"]) / "fixture-pattern.png"
        surface = cairo.ImageSurface(cairo.FORMAT_RGB24, geometry.width, geometry.height)
        self.draw(None, cairo.Context(surface), geometry.width, geometry.height)
        surface.write_to_png(str(pattern))
        self.area.set_paintable(Gdk.Texture.new_from_filename(str(pattern)))
        self.window.fullscreen_on_monitor(monitor)
        self.window.present()
        self.area.grab_focus()
        self.registration = self.get_dbus_connection().register_object(
            OBJECT, Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0], self.method, None, None)
        GLib.timeout_add(400, self.ready)

    def draw(self, _area, cr, width, height):
        colors = [(1, 0, 0), (0, 1, 0), (0, 0, 1), (0.5, 0.5, 0.5)]
        for index, color in enumerate(colors):
            cr.set_source_rgb(*color)
            cr.rectangle((index % 2) * width / 2, (index // 2) * height / 2, width / 2, height / 2)
            cr.fill()

    def record(self, kind, **details):
        self.events.append({"kind": kind, **details})
        self.events = self.events[-200:]

    def key_pressed(self, _controller, keyval, keycode, state):
        self.record("key", keyval=keyval, keycode=keycode, state=int(state), pressed=True)
        return False

    def key_released(self, _controller, keyval, keycode, state):
        self.record("key", keyval=keyval, keycode=keycode, state=int(state), pressed=False)

    def clicked(self, gesture, count, x, y):
        self.area.grab_focus()
        self.record("button", button=gesture.get_current_button(), count=count, x=x, y=y)

    def ready(self):
        self.info = self.current_info()
        print(json.dumps({"fixture_ready": self.info}), flush=True)
        return GLib.SOURCE_REMOVE

    def current_info(self):
        monitors = Gdk.Display.get_default().get_monitors()
        geometries = []
        for index in range(monitors.get_n_items()):
            rect = monitors.get_item(index).get_geometry()
            geometries.append({"x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height})
        monitor = Gdk.Display.get_default().get_monitor_at_surface(self.window.get_surface())
        geometry = monitor.get_geometry()
        self.origin = {"x": geometry.x, "y": geometry.y}
        allocation = self.control.get_allocation()
        return {"pid": os.getpid(), "origin": self.origin, "width": self.window.get_width(),
                     "height": self.window.get_height(), "monitors": geometries,
                     "colors": [[255, 0, 0], [0, 255, 0], [0, 0, 255], [128, 128, 128]],
                     "control": {"x": allocation.x, "y": allocation.y, "width": allocation.width,
                                 "height": allocation.height, "visible": self.control.get_visible()}}

    def method(self, _connection, _sender, _path, _interface, name, parameters, invocation):
        try:
            if name == "Info":
                value = {**self.current_info(), "active": self.window.props.is_active}
                invocation.return_value(GLib.Variant("(s)", (json.dumps(value),)))
            elif name == "Events":
                invocation.return_value(GLib.Variant("(s)", (json.dumps(self.events),)))
            elif name == "ClearEvents":
                self.events.clear()
                invocation.return_value(GLib.Variant("()", ()))
            elif name == "ShowControl":
                self.control.set_visible(parameters.unpack()[0])
                invocation.return_value(GLib.Variant("()", ()))
            elif name == "SetClipboard":
                mime, content = parameters.unpack()
                provider = Gdk.ContentProvider.new_for_bytes(mime, GLib.Bytes.new(bytes(content)))
                result = self.window.get_clipboard().set_content(provider)
                invocation.return_value(GLib.Variant("(b)", (result,)))
            elif name == "SaveClipboardPng":
                path = Path(parameters.unpack()[0])
                allowed = Path(os.environ["XDG_CACHE_HOME"]).resolve()
                if not path.resolve().is_relative_to(allowed):
                    raise ValueError("Fixture clipboard outputs belong in its private cache")
                self.window.get_clipboard().read_texture_async(None, self.save_clipboard, (str(path), invocation))
            elif name == "Quit":
                invocation.return_value(GLib.Variant("()", ()))
                self.quit()
        except Exception as error:
            invocation.return_dbus_error("org.snapwell.NativeFixture.Error", str(error))

    @staticmethod
    def save_clipboard(clipboard, result, data):
        path, invocation = data
        try:
            texture = clipboard.read_texture_finish(result)
            invocation.return_value(GLib.Variant("(b)", (texture.save_to_png(path),)))
        except Exception as error:
            invocation.return_dbus_error("org.snapwell.NativeFixture.Error", str(error))


sys.exit(Fixture().run(sys.argv))
