"""Drive a standalone X11 panel with EWMH properties on the test's private Xvfb."""

from contextlib import closing
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

try:
    from Xlib import X, Xatom, display
except ImportError:
    print("SKIP: python-xlib is required for the X11 panel property test")
    sys.exit(77)


def until(check, description):
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.01)
    raise AssertionError(f"timed out waiting for {description}")


def exercise(d):
    root = d.screen().root
    atom = d.intern_atom

    def find_panel():
        return next(
            (
                w
                for w in root.query_tree().children
                if w.get_wm_class() == ("nobox-panel", "Nobox-panel")
            ),
            None,
        )

    panel = until(find_panel, "panel window")
    count = atom("_NOBOX_PANEL_TASK_COUNT")

    def wait_count(n):
        def matches():
            value = panel.get_full_property(count, Xatom.CARDINAL)
            return value is not None and list(value.value) == [n]

        until(matches, f"{n} panel tasks")

    def pixels():
        return panel.get_image(0, 0, 240, 24, X.ZPixmap, 0xFFFFFFFF).data

    def listed(*windows):
        root.change_property(
            atom("_NET_CLIENT_LIST"), Xatom.WINDOW, 32, [w.id for w in windows]
        )
        d.flush()

    def set_value(w, prop, kind, value):
        w.change_property(atom(prop), kind, 32, [value])
        d.flush()

    wait_count(0)
    empty = pixels()
    root.change_property(
        atom("_NET_DESKTOP_NAMES"), atom("UTF8_STRING"), 8, b"home\0lab"
    )
    until(lambda: pixels() != empty, "first workspace label")
    one_label = pixels()
    set_value(root, "_NET_NUMBER_OF_DESKTOPS", Xatom.CARDINAL, 2)
    until(lambda: pixels() != one_label, "second workspace label")
    root.delete_property(atom("_NET_NUMBER_OF_DESKTOPS"))
    until(lambda: pixels() == one_label, "default workspace count")
    root.delete_property(atom("_NET_DESKTOP_NAMES"))
    until(lambda: pixels() == empty, "default workspace label")
    w = root.create_window(
        0, 0, 10, 10, 0, X.CopyFromParent, X.InputOutput, X.CopyFromParent
    )
    w.set_wm_name("legacy title")
    listed(w)
    wait_count(1)
    watches = X.PropertyChangeMask | X.StructureNotifyMask
    assert w.get_attributes().all_event_masks & watches == watches
    original = pixels()
    w.change_property(atom("_NET_WM_NAME"), atom("UTF8_STRING"), 8, b"modern title")
    until(lambda: pixels() != original, "UTF-8 title repaint")
    w.delete_property(atom("_NET_WM_NAME"))
    until(lambda: pixels() == original, "fallback to WM_NAME")

    for prop, flag in [
        ("_NET_WM_WINDOW_TYPE", "_NET_WM_WINDOW_TYPE_DOCK"),
        ("_NET_WM_STATE", "_NET_WM_STATE_SKIP_TASKBAR"),
    ]:
        set_value(w, prop, Xatom.ATOM, atom(flag))
        wait_count(0)
        w.delete_property(atom(prop))
        wait_count(1)

    for flag in ["_NET_WM_STATE_DEMANDS_ATTENTION", "_NET_WM_STATE_HIDDEN"]:
        set_value(w, "_NET_WM_STATE", Xatom.ATOM, atom(flag))
        until(lambda: pixels() != original, flag)
        w.delete_property(atom("_NET_WM_STATE"))
        until(lambda: pixels() == original, "task state cleared")
    set_value(root, "_NET_ACTIVE_WINDOW", Xatom.WINDOW, w.id)
    until(lambda: pixels() != original, "active task")
    root.delete_property(atom("_NET_ACTIVE_WINDOW"))
    until(lambda: pixels() == original, "active task cleared")

    set_value(w, "_NET_WM_DESKTOP", Xatom.CARDINAL, 1)
    wait_count(0)
    set_value(root, "_NET_CURRENT_DESKTOP", Xatom.CARDINAL, 1)
    wait_count(1)
    set_value(w, "_NET_WM_DESKTOP", Xatom.CARDINAL, 0xFFFFFFFF)
    other = root.create_window(
        0, 0, 10, 10, 0, X.CopyFromParent, X.InputOutput, X.CopyFromParent
    )
    other.set_wm_name("second window")
    set_value(other, "_NET_WM_DESKTOP", Xatom.CARDINAL, 0)
    listed(w, other)
    root.delete_property(atom("_NET_CURRENT_DESKTOP"))
    wait_count(2)
    ordered = pixels()
    listed(other, w)
    until(lambda: pixels() != ordered, "reordered tasks")
    listed(w, other)
    until(lambda: pixels() == ordered, "original client order")

    listed()
    wait_count(0)
    # This client and the test's private server have no other subscribers.
    assert not w.get_attributes().all_event_masks & watches
    assert not other.get_attributes().all_event_masks & watches
    other.destroy()
    w.set_wm_name("changed while unlisted")
    listed(w)
    wait_count(1)
    assert pixels() != original
    w.destroy()
    # Leave the destroyed ID on the root to exercise the BadWindow race.
    wait_count(0)
    listed()
    panel.destroy()
    d.sync()


def main():
    with tempfile.TemporaryDirectory() as scratch, closing(display.Display()) as d:
        path = Path(scratch) / "panel.toml"
        path.write_text(
            '[panel]\nenabled = true\nitems = ["workspaces", "tasks"]\nclock_format = "fixed"\n'
            'height = 28\ntask_scope = "current_workspace"\n[theme]\nfont = "fixed"\n'
        )
        child = subprocess.Popen(
            [sys.argv[1], "--backend", "x11", "--config", str(path)],
            env={**os.environ, "XDG_DATA_HOME": scratch},
        )
        try:
            exercise(d)
            assert child.wait(timeout=3) == 0
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=3)


if __name__ == "__main__":
    main()
