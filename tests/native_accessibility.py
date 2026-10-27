#!/usr/bin/env python3
"""Read-only accessibility observations for our private native UI tests."""
import gi
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib

from native_input import private_session


class Accessibility:
    def __init__(self):
        private_session()
        Atspi.set_timeout(500, 1000)

    @staticmethod
    def visible(node):
        state = node.get_state_set()
        return state.contains(Atspi.StateType.SHOWING) and state.contains(Atspi.StateType.VISIBLE)

    def application(self, pid):
        root = Atspi.get_desktop(0)
        if root is None:
            return None
        matches = []
        for index in range(root.get_child_count()):
            child = root.get_child_at_index(index)
            try:
                if child and child.get_process_id() == pid:
                    matches.append(child)
            except GLib.Error:
                continue
        assert len(matches) <= 1, f"Ambiguous accessibility provider for PID {pid}"
        return matches[0] if matches else None

    def nodes(self, pid):
        app = self.application(pid)
        pending, result = ([app] if app else []), []
        while pending and len(result) < 600:
            node = pending.pop(0)
            result.append(node)
            for index in range(node.get_child_count()):
                child = node.get_child_at_index(index)
                if child:
                    pending.append(child)
        return result

    def find(self, pid, predicate):
        return next((node for node in self.nodes(pid) if self.visible(node) and predicate(node)), None)

    def find_any(self, predicate):
        root = Atspi.get_desktop(0)
        if root is None:
            return None
        for index in range(root.get_child_count()):
            app = root.get_child_at_index(index)
            if app is None or "shell" in app.get_name().lower():
                continue
            match = self.find(app.get_process_id(), predicate)
            if match:
                return match
        return None

    @staticmethod
    def extents(node):
        rect = node.get_component_iface().get_extents(Atspi.CoordType.WINDOW)
        return {"x": rect.x, "y": rect.y, "width": rect.width, "height": rect.height}

    @staticmethod
    def descendant(node, ancestor):
        for _ in range(40):
            if node.path == ancestor.path:
                return True
            node = node.get_parent()
            if node is None or node.get_role() == Atspi.Role.APPLICATION:
                break
        return False

    def focus_by_tab(self, driver, pid, target, leave_text=False):
        for _ in range(35):
            focused = self.find(pid, lambda n: n.get_state_set().contains(Atspi.StateType.FOCUSED))
            if focused and self.descendant(focused, target):
                return
            driver.press(15, (29,) if leave_text and focused and focused.get_role() == Atspi.Role.TEXT else ())
        raise AssertionError(f"Keyboard focus did not reach {target.get_role_name()} {target.get_name()!r}")

    def describe(self, pid):
        return [{"path": n.path, "name": n.get_name(), "role": n.get_role_name(),
                 "focused": n.get_state_set().contains(Atspi.StateType.FOCUSED)}
                for n in self.nodes(pid) if self.visible(n)]
