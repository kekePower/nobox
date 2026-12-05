"""Helper for x11-interactive-profile.sh. All X clients use its private display."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import runpy
import select
import shutil
import signal
import subprocess
import sys
import threading
import tempfile
import time

from Xlib import X, Xatom, Xutil, display
from Xlib.ext import record, xtest
from Xlib import error


def emit(kind, **fields):
    print(json.dumps(dict(kind=kind, **fields)), flush=True)


def wait_for(check, description, timeout=5):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = check()
        if result:
            return result
        time.sleep(0.01)
    raise RuntimeError(f"timed out waiting for {description}")


@contextmanager
def process(args, **options):
    child = subprocess.Popen(args, **options)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(3)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()


def window(d, name, x, y, quiet=False):
    screen = d.screen()
    w = screen.root.create_window(
        x,
        y,
        150,
        100,
        0,
        screen.root_depth,
        X.InputOutput,
        X.CopyFromParent,
        background_pixel=0x335577,
        event_mask=X.FocusChangeMask,
    )
    w.set_wm_name(name)
    w.set_wm_normal_hints(flags=Xutil.USPosition)
    if quiet:
        w.change_property(d.intern_atom("_NET_WM_USER_TIME"), Xatom.CARDINAL, 32, [0])
    w.map()
    return w


def prop(win, atom):
    value = win.get_full_property(atom, X.AnyPropertyType)
    return list(value.value) if value else []


@contextmanager
def manager(d, wm, *, panel=False, seat=False, pager=False):
    config = Path(os.environ["NOBOX_CONFIG_FILE"])
    binary = Path(shutil.which("nobox-x11")).resolve()
    probe = binary.parent / "examples/nobox-agent-wire-probe"
    if pager:
        settings = (
            '[panel]\nenabled = true\nitems = ["workspaces"]\npadding = 0\nspacing = 0\n'
            '[workspaces]\nnames = ["1", "2"]\n[theme]\nfont = "fixed"\n'
        )
    else:
        settings = (
            f'[panel]\nenabled = {str(panel).lower()}\nclock_format = "%H:%M:%S"\n'
        )
    settings += f"[agent]\nenabled = {str(seat).lower()}\n"
    if seat:
        for executable in (probe, binary.parent / "nobox-agent"):
            path = json.dumps(str(executable), ensure_ascii=False)
            settings += (
                f'[[agent.grants]]\nlabel = "{executable.name}"\nexecutable = {path}\n'
                'capabilities = ["observe"]\n'
            )
    config.write_text(settings)
    if wm == "openbox":
        xml = config.with_suffix(".xml")
        xml.write_text(
            '<openbox_config xmlns="http://openbox.org/3.4/rc">'
            "<focus><followMouse>no</followMouse><focusNew>yes</focusNew></focus>"
            "</openbox_config>"
        )
        command = ["openbox", "--sm-disable", "--config-file", str(xml)]
    else:
        command = [str(binary), "run", "--no-autostart"]
    root = d.screen().root
    check = d.intern_atom("_NET_SUPPORTING_WM_CHECK")
    with process(command, stdout=sys.stderr) as child:

        def ready():
            if child.poll() is not None:
                raise RuntimeError(f"{wm} exited with {child.returncode}")
            ids = prop(root, check)
            if ids:
                owner = d.create_resource_object("window", ids[0])
                return owner if prop(owner, check) == ids else None

        owner = wait_for(ready, "EWMH owner")
        test = window(d, "ready", 500, 300)
        listed = d.intern_atom("_NET_CLIENT_LIST")

        def managed():
            if test.id in prop(root, listed):
                return True
            test.unmap()
            test.map()
            d.sync()

        wait_for(managed, "first managed window")
        test.destroy()
        d.sync()
        wait_for(lambda: test.id not in prop(root, listed), "startup probe to close")
        yield child, owner, probe
        if wm == "nobox":
            subprocess.run(
                [binary, "--exit"], check=True, stdout=subprocess.DEVNULL, timeout=10
            )
            if child.wait(10) != 0:
                raise RuntimeError("Nobox reported an unsuccessful shutdown")
    # Openbox and Nobox may leave an old root property after exit.
    root.delete_property(check)
    d.sync()


def percentile(values, p):
    return round(sorted(values)[math.ceil(len(values) * p) - 1] / 1000, 1)


def focus_profile(d, samples):
    root = d.screen().root
    clients = d.intern_atom("_NET_CLIENT_LIST")
    for wm in ("nobox", "openbox"):
        for load in ("idle", "titles", "maps", "ordinary-maps"):
            mapping = load in ("maps", "ordinary-maps")
            with manager(d, wm):
                targets = [window(d, "left", 30, 70), window(d, "right", 380, 70)]
                background = [
                    window(d, "background", 800, 360, quiet=True) for _ in range(8)
                ]
                d.sync()
                wait_for(lambda: len(prop(root, clients)) == 10, "all ten windows")
                points = [root.translate_coords(w, 60, 50) for w in targets]
                durations = []
                losses = 0
                for i in range(samples + 10):
                    index = i % 2
                    target = targets[index]
                    point = points[index]
                    xtest.fake_input(d, X.MotionNotify, x=point.x, y=point.y)
                    d.sync()
                    if root.query_pointer().child != target.query_tree().parent:
                        raise RuntimeError("pointer missed a frame")
                    while d.pending_events():
                        d.next_event()
                    if mapping:
                        for j, w in enumerate(background):
                            background[j] = window(
                                d, f"background-{i}-{j}", 800, 360, quiet=load == "maps"
                            )
                            w.destroy()
                    elif load == "titles":
                        for j, w in enumerate(background):
                            w.set_wm_name(f"title-{i}-{j}")
                    d.flush()
                    start = time.monotonic_ns()
                    xtest.fake_input(d, X.ButtonPress, 1)
                    xtest.fake_input(d, X.ButtonRelease, 1)
                    d.flush()
                    while True:
                        if (
                            not d.pending_events()
                            and not select.select([d.fileno()], [], [], 2)[0]
                        ):
                            raise RuntimeError(f"{wm}/{load}: no FocusIn at sample {i}")
                        event = d.next_event()
                        if (
                            event.type == X.FocusIn
                            and event.window == target
                            and event.mode == X.NotifyNormal
                        ):
                            break
                    elapsed = time.monotonic_ns() - start
                    # For a map burst wait for every new window to be published
                    # before checking that the click still owns keyboard focus.
                    if mapping:
                        expected = {w.id for w in background}
                        wait_for(
                            lambda: expected.issubset(prop(root, clients)), "map burst"
                        )
                    time.sleep(0.002)
                    if i >= 10:
                        durations.append(elapsed)
                        losses += d.get_input_focus().focus != target
                emit(
                    "focus",
                    manager=wm,
                    load=load,
                    n=samples,
                    p50_us=percentile(durations, 0.5),
                    p95_us=percentile(durations, 0.95),
                    p99_us=percentile(durations, 0.99),
                    max_us=round(max(durations) / 1000, 1),
                    focus_losses=losses,
                )
                for w in targets + background:
                    w.destroy()
                d.sync()
                wait_for(lambda: not prop(root, clients), "all clients to close")


def resources(d, xid):
    return {
        d.get_atom_name(item.resource_type): item.count
        for item in d.res_query_client_resources(xid).types
    }


def usage(pid):
    proc = Path(f"/proc/{pid}")
    stat = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    tasks = list((proc / "task").iterdir())
    voluntary = 0
    wakeups = []
    for task in tasks:
        for line in (task / "sched").read_text().splitlines():
            if line.partition(":")[0].strip() == "se.statistics.nr_wakeups":
                wakeups.append(int(line.partition(":")[2]))
        for line in (task / "status").read_text().splitlines():
            if line.startswith("voluntary_ctxt_switches:"):
                voluntary += int(line.split()[1])
    memory = {
        line.split(":")[0]: int(line.split()[1])
        for line in (proc / "smaps_rollup").read_text().splitlines()
        if line.startswith(("Pss:", "Private_Dirty:", "Swap:"))
    }
    return dict(
        pid=pid,
        start_ticks=int(stat[19]),
        threads=len(tasks),
        fds=len(list((proc / "fd").iterdir())),
        cpu_ticks=int(stat[11]) + int(stat[12]),
        voluntary_switches=voluntary,
        wakeups=sum(wakeups) if len(wakeups) == len(tasks) else None,
        **memory,
    )


def panel_info(d, wm):
    panel_pid = None
    for tasks in Path(f"/proc/{wm.pid}/task").glob("*/children"):
        for child in tasks.read_text().split():
            path = Path(f"/proc/{child}/comm")
            if path.exists() and path.read_text().strip() == "nobox-panel":
                panel_pid = int(child)
    clock = d.intern_atom("_NOBOX_PANEL_CLOCK")
    for xid in prop(d.screen().root, d.intern_atom("_NET_CLIENT_LIST")):
        w = d.create_resource_object("window", xid)
        try:
            if panel_pid and prop(w, clock):
                return panel_pid, w
        except error.BadWindow:
            continue


def socket_path():
    return (
        Path(os.environ["XDG_RUNTIME_DIR"])
        / "nobox"
        / f"agent-seat-{os.environ['DISPLAY'][1:].split('.')[0]}.sock"
    )


def idle_profile(d, seconds, server_pid):
    for panel, seat in ((False, False), (True, False), (True, True)):
        with (
            manager(d, "nobox", panel=panel, seat=seat) as (wm, _, probe),
            ExitStack() as stack,
        ):
            w = window(d, "terminal", 150, 100)
            d.sync()
            wait_for(lambda: d.get_input_focus().focus == w, "focused terminal")
            pids = dict(wm=wm.pid, xserver=server_pid)
            if panel:
                pids["panel"] = wait_for(lambda: panel_info(d, wm), "panel")[0]
            if seat:
                fixture = (
                    Path(__file__).resolve().parents[1] / "tests/agent-mcp-flow.py"
                )
                companion = runpy.run_path(str(fixture))["Companion"](
                    "nobox-agent", str(socket_path())
                )
                stack.callback(companion.close)
                companion.ok("desktop_subscribe", {})
            for changing in (False, True):
                time.sleep(0.3)
                before = {name: usage(pid) for name, pid in pids.items()}
                start = time.monotonic()
                for tick in range(seconds):
                    if changing:
                        w.set_wm_name(f"terminal {tick}")
                        d.flush()
                    time.sleep(max(0, start + tick + 1 - time.monotonic()))
                for name, pid in pids.items():
                    after = usage(pid)
                    emit(
                        "idle",
                        panel=panel,
                        seat=seat,
                        titles=changing,
                        process=name,
                        seconds=seconds,
                        cpu_ms=(after["cpu_ticks"] - before[name]["cpu_ticks"])
                        * 1000
                        / os.sysconf("SC_CLK_TCK"),
                        voluntary_switches=after["voluntary_switches"]
                        - before[name]["voluntary_switches"],
                        wakeups=None
                        if after["wakeups"] is None or before[name]["wakeups"] is None
                        else after["wakeups"] - before[name]["wakeups"],
                    )
                if seat and companion.process.poll() is not None:
                    raise RuntimeError("observer disconnected")
            w.destroy()
            d.sync()


def pager_profile(d, samples):
    root = d.screen().root
    with manager(d, "nobox", panel=True, pager=True) as (wm, _, _):
        _, panel = wait_for(lambda: panel_info(d, wm), "panel to draw")
        desktop = d.intern_atom("_NET_CURRENT_DESKTOP")
        root.change_attributes(event_mask=X.PropertyChangeMask)
        d.sync()
        durations = []
        for i in range(samples + 4):
            expected = 1 - i % 2
            point = root.translate_coords(panel, 14 + 28 * expected, 10)
            xtest.fake_input(d, X.MotionNotify, x=point.x, y=point.y)
            d.sync()
            while d.pending_events():
                d.next_event()
            start = time.monotonic_ns()
            xtest.fake_input(d, X.ButtonPress, 1)
            xtest.fake_input(d, X.ButtonRelease, 1)
            d.flush()
            while True:
                if (
                    not d.pending_events()
                    and not select.select([d.fileno()], [], [], 2)[0]
                ):
                    raise RuntimeError("pager click did not switch desktop")
                event = d.next_event()
                if event.type == X.PropertyNotify and event.atom == desktop:
                    elapsed = time.monotonic_ns() - start
                    if prop(root, desktop) == [expected]:
                        break
            if i >= 4:
                durations.append(elapsed)
            # Spread clicks across the old polling interval deterministically.
            time.sleep(((i * 73) % 211) / 1000)
        emit(
            "pager",
            n=samples,
            p50_us=percentile(durations, 0.5),
            p95_us=percentile(durations, 0.95),
            p99_us=percentile(durations, 0.99),
        )


def traffic_profile(d, seconds, clients):
    """Count core X11 requests separately from the CPU/idle measurement."""
    with manager(d, "nobox", panel=True) as (wm, owner, _):
        _, panel = wait_for(lambda: panel_info(d, wm), "panel")
        windows = [window(d, f"initial title {i}", 150, 100) for i in range(clients)]
        w = windows[-1]
        d.sync()
        wait_for(lambda: d.get_input_focus().focus == w, "focused terminal")
        count_atom = d.intern_atom("_NOBOX_PANEL_TASK_COUNT")
        wait_for(lambda: prop(panel, count_atom) == [clients], "panel task list")
        owners = {}
        for c in d.res_query_clients().clients:
            for name, xid in [("wm", owner.id), ("panel", panel.id)]:
                if xid & ~c.resource_mask == c.resource_base:
                    owners[c.resource_base] = name
        if len(owners) != 2:
            raise RuntimeError("could not identify the WM and panel connections")
        request_range = dict(
            core_requests=(1, 127),
            core_replies=(0, 0),
            ext_requests=(0, 0, 0, 0),
            ext_replies=(0, 0, 0, 0),
            delivered_events=(0, 0),
            device_events=(0, 0),
            errors=(0, 0),
            client_started=False,
            client_died=False,
        )
        for changing in (False, True):
            with closing(display.Display()) as reader:
                counts = {name: Counter() for name in owners.values()}
                property_reads = {name: Counter() for name in owners.values()}
                ready = threading.Event()

                def receive(reply):
                    if reply.category == record.StartOfData:
                        ready.set()
                    if reply.category == record.FromClient:
                        # A wire reply can batch several complete X requests.
                        data = reply.data
                        endian = sys.byteorder
                        if reply.client_swapped:
                            endian = "big" if endian == "little" else "little"
                        offset = 0
                        while offset < len(data):
                            units = int.from_bytes(
                                data[offset + 2 : offset + 4], endian
                            )
                            if units == 0:
                                units = int.from_bytes(
                                    data[offset + 4 : offset + 8], endian
                                )
                            if not units or offset + units * 4 > len(data):
                                raise RuntimeError("invalid X RECORD request length")
                            owner_name = owners[reply.id_base]
                            opcode = data[offset]
                            counts[owner_name][opcode] += 1
                            if opcode == 20:  # GetProperty
                                atom = int.from_bytes(
                                    data[offset + 8 : offset + 12], endian
                                )
                                property_reads[owner_name][atom] += 1
                            offset += units * 4

                ctx = d.record_create_context(0, list(owners), [request_range])
                d.sync()
                with ThreadPoolExecutor(max_workers=1) as pool:
                    recording = pool.submit(reader.record_enable_context, ctx, receive)
                    try:
                        if not ready.wait(3):
                            raise RuntimeError("X RECORD did not start")
                        for tick in range(seconds):
                            if changing:
                                w.set_wm_name(f"terminal {tick}")
                                d.flush()
                            time.sleep(1)
                    finally:
                        d.record_disable_context(ctx)
                        d.sync()
                        recording.result(timeout=3)
                        d.record_free_context(ctx)
                for name, opcodes in counts.items():
                    emit(
                        "traffic",
                        titles=changing,
                        process=name,
                        clients=clients,
                        seconds=seconds,
                        get_property=opcodes[20],
                        reads_by_atom={
                            d.get_atom_name(atom): n
                            for atom, n in property_reads[name].items()
                        },
                        change_property=opcodes[18],
                        draw_requests=sum(opcodes[i] for i in range(61, 78)),
                        core_requests=sum(opcodes.values()),
                    )
        for window_to_close in windows:
            window_to_close.destroy()
        d.sync()


def panel_memory_profile(d, mode):
    """Supply the panel with an EWMH list on the private display, without a WM."""
    root = d.screen().root
    listed = d.intern_atom("_NET_CLIENT_LIST")
    count = d.intern_atom("_NOBOX_PANEL_TASK_COUNT")
    workspace = d.intern_atom("_NET_WM_DESKTOP")
    path = Path(os.environ["NOBOX_CONFIG_FILE"])
    path.write_text(
        '[panel]\nenabled = true\nitems = ["tasks"]\nclock_format = "fixed"\n'
        '[theme]\nfont = "fixed"\n'
    )
    binary = Path(os.environ["NOBOX_PROFILE_BIN"]) / "nobox-panel"

    def new_clients(n):
        return [
            root.create_window(
                0, 0, 1, 1, 0, X.CopyFromParent, X.InputOutput, X.CopyFromParent
            )
            for _ in range(n)
        ]

    def find_panel():
        return next(
            (
                w
                for w in root.query_tree().children
                if w.get_wm_class() == ("nobox-panel", "Nobox-panel")
            ),
            None,
        )

    with process([binary, "--backend", "x11", "--config", path]) as child:
        panel = wait_for(find_panel, "standalone panel")

        def wait_count(n):
            wait_for(lambda: prop(panel, count) == [n], f"{n} panel tasks")

        def publish(windows):
            root.change_property(listed, Xatom.WINDOW, 32, [w.id for w in windows])
            d.flush()
            wait_count(len(windows))

        def sample(phase, **fields):
            emit(
                mode,
                phase=phase,
                panel=usage(child.pid),
                xres=resources(d, panel.id),
                **fields,
            )

        wait_count(0)
        if mode == "panel-footprint":
            sample("empty")
            windows = new_clients(512)
            for size in (80, 4096):
                for i, w in enumerate(windows):
                    w.set_wm_name(f"{i:05d}" + "x" * (size - 5))
                publish(windows)
                time.sleep(2.2)  # Include periodic redraws of the polling baseline.
                sample("visible", title_bytes=size)
                for w in windows:
                    w.change_property(workspace, Xatom.CARDINAL, 32, [1])
                wait_count(0)
                sample("off_workspace", title_bytes=size)
                publish([])
                for w in windows:
                    w.delete_property(workspace)
                d.sync()
                time.sleep(1.2)
                sample("unlisted", title_bytes=size)
            for w in windows:
                w.destroy()
        else:
            seen = set()
            watches = X.PropertyChangeMask | X.StructureNotifyMask
            for cycle in range(1, 129):
                windows = new_clients(64)
                for i, w in enumerate(windows):
                    seen.add(w.id)
                    w.set_wm_name(f"cycle {cycle} window {i}")
                publish(windows)
                publish([])
                for w in windows:
                    if w.get_attributes().all_event_masks & watches:
                        raise RuntimeError(
                            "unlisted window retained a panel subscription"
                        )
                    w.destroy()
                d.sync()
                if cycle in (1, 16, 32, 64, 128):
                    sample("drained", cycle=cycle, distinct_window_ids=len(seen))
        panel.destroy()
        d.sync()
        if child.wait(timeout=5) != 0:
            raise RuntimeError("standalone panel did not exit cleanly")


def update_soak_report(path, first, last, hours, complete):
    if path is None:
        return
    status = "Complete" if complete else "In progress"
    text = [
        "# X11 mixed-session memory profile",
        "",
        f"{status}. The requested duration is {hours:g} hours. The last drained checkpoint was "
        f"{last['utc']} after {last['elapsed_s'] / 3600:.2f} hours and {last['cycle']} cycles.",
        "",
        "| Process | First drained private dirty KiB | Latest KiB | Latest FDs | Latest threads |",
        "|---|---:|---:|---:|---:|",
    ]
    for name in ("wm", "panel", "xserver"):
        old, new = first[name], last[name]
        text.append(
            f"| {name} | {old['Private_Dirty']} | {new['Private_Dirty']} | {new['fds']} | {new['threads']} |"
        )
    text.extend(
        [
            "",
            f"The WM retained PID {last['wm']['pid']}. The panel is replaced every 12 cycles.",
            f"The drained client count is {last['clients']}.",
            "",
        ]
    )
    for name in ("wm_xres", "panel_xres"):
        changes = {
            key: last[name].get(key, 0) - first[name].get(key, 0)
            for key in sorted(first[name].keys() | last[name].keys())
            if first[name].get(key, 0) != last[name].get(key, 0)
        }
        text.append(
            f"Changes in {name} since the first drained checkpoint: {changes or 'none'}."
        )
    text.append(
        "\nThe JSON checkpoint stream records every sample, including PSS, swap and process start times."
    )
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as out:
        out.write("\n".join(text) + "\n")
    Path(out.name).replace(path)


def soak(d, hours, interval, server_pid, report):
    root = d.screen().root
    listed = d.intern_atom("_NET_CLIENT_LIST")
    with manager(d, "nobox", panel=True, seat=True) as (wm, owner, probe):
        panel_pid, panel = wait_for(lambda: panel_info(d, wm), "panel")
        client = window(d, "resident terminal", 40, 100)
        d.sync()
        wait_for(lambda: d.get_input_focus().focus == client, "resident client")
        baseline = set(prop(root, listed))
        subprocess.run(
            [
                "xrandr",
                "--newmode",
                "profile-small",
                "40",
                "800",
                "840",
                "968",
                "1056",
                "600",
                "601",
                "605",
                "628",
            ],
            check=True,
        )
        subprocess.run(["xrandr", "--addmode", "screen", "profile-small"], check=True)
        started = time.monotonic()
        cycle = 0

        def sample():
            row = dict(
                cycle=cycle,
                utc=datetime.now(timezone.utc).isoformat(),
                elapsed_s=round(time.monotonic() - started, 2),
                clients=len(prop(root, listed)),
                wm=usage(wm.pid),
                panel=usage(panel_pid),
                xserver=usage(server_pid),
                wm_xres=resources(d, owner.id),
                panel_xres=resources(d, panel.id),
            )
            emit("checkpoint", **row)
            return row

        sample()
        first_drained = None
        while True:
            cycle += 1
            churn = [window(d, f"churn-{n}", 300, 240, quiet=True) for n in range(32)]
            d.sync()
            wait_for(
                lambda: {w.id for w in churn}.issubset(prop(root, listed)), "32 clients"
            )
            subprocess.run(
                [probe, socket_path(), "granted"], check=True, stdout=subprocess.DEVNULL
            )
            clipboard = d.intern_atom("CLIPBOARD")
            for w in churn[:2]:
                w.set_selection_owner(clipboard, X.CurrentTime)
                if d.get_selection_owner(clipboard) != w:
                    raise RuntimeError("clipboard ownership transfer failed")
            subprocess.run(
                [
                    "nobox-screenshot",
                    "-w",
                    "--no-sound",
                    "--file",
                    str(Path(os.environ["XDG_RUNTIME_DIR"]) / "capture.png"),
                ],
                check=True,
                stdout=subprocess.DEVNULL,
            )
            for mode in ("profile-small", "1280x800"):
                subprocess.run(
                    ["xrandr", "--output", "screen", "--mode", mode], check=True
                )
            for w in churn:
                w.destroy()
            d.sync()
            expected = baseline
            if (cycle - 1) % 12 == 0:
                old_panel = panel.id
                config = Path(os.environ["NOBOX_CONFIG_FILE"])
                lines = [
                    line
                    for line in config.read_text().splitlines()
                    if not line.startswith("height =")
                ]
                lines.insert(
                    lines.index("[panel]") + 1,
                    f"height = {30 + ((cycle - 1) // 12) % 2}",
                )
                config.write_text("\n".join(lines) + "\n")
                wm.send_signal(signal.SIGHUP)
                old_pid = panel_pid
                wait_for(
                    lambda: not Path(f"/proc/{old_pid}").exists(), "old panel exit"
                )
                panel_pid, panel = wait_for(
                    lambda: panel_info(d, wm), "replacement panel"
                )
                expected = (baseline - {old_panel}) | (
                    {panel.id} if old_panel in baseline else set()
                )
            wait_for(lambda: set(prop(root, listed)) == expected, "drained client set")
            baseline = expected
            time.sleep(0.25)
            last = sample()
            if first_drained is None:
                first_drained = last
            left = hours * 3600 - (time.monotonic() - started)
            update_soak_report(report, first_drained, last, hours, left <= 0)
            if left <= 0:
                break
            time.sleep(min(left, interval))
        emit(
            "complete",
            cycles=cycle,
            elapsed_s=last["elapsed_s"],
            wm_private_dirty_change_kib=last["wm"]["Private_Dirty"]
            - first_drained["wm"]["Private_Dirty"],
            wm_xres_matches_first_drained=last["wm_xres"] == first_drained["wm_xres"],
            panel_xres_matches_first_drained=last["panel_xres"]
            == first_drained["panel_xres"],
        )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "mode",
        choices=[
            "focus",
            "pager",
            "idle",
            "traffic",
            "panel-footprint",
            "panel-churn",
            "soak",
        ],
    )
    parser.add_argument("--samples", type=int, default=1000)
    parser.add_argument("--seconds", type=int, default=60)
    parser.add_argument(
        "--clients",
        type=int,
        help="resident application windows in traffic mode (default 1)",
    )
    parser.add_argument("--hours", type=float, default=48)
    parser.add_argument("--interval", type=float, default=300)
    parser.add_argument(
        "--report", type=Path, help="write a rolling Markdown report in soak mode"
    )
    args = parser.parse_args()
    if args.clients is not None and (
        args.mode != "traffic" or not 1 <= args.clients <= 4095
    ):
        parser.error(
            "--clients requires traffic mode and 1 to 4095 application windows"
        )
    if not math.isfinite(args.hours) or not math.isfinite(args.interval):
        parser.error("duration and interval must be finite")
    if min(args.samples, args.seconds, args.hours, args.interval) <= 0:
        parser.error("sampling parameters must be positive")
    server_pid = int(os.environ.get("NOBOX_PROFILE_XSERVER_PID", "0"))
    if (
        server_pid <= 0
        or Path(f"/proc/{server_pid}/comm").read_text().strip() != "Xvfb"
        or Path(os.environ.get("NOBOX_CONFIG_FILE", "")).name != "profile.toml"
    ):
        parser.error("use x11-interactive-profile.sh to create a private Xvfb session")
    if args.report is not None:
        if args.mode != "soak" or args.report.exists():
            parser.error("--report requires soak mode and a new file path")
        args.report.touch(exist_ok=False)
    d = display.Display()
    try:
        if args.mode == "focus":
            focus_profile(d, args.samples)
        elif args.mode == "idle":
            idle_profile(d, args.seconds, server_pid)
        elif args.mode == "pager":
            pager_profile(d, args.samples)
        elif args.mode == "traffic":
            traffic_profile(d, args.seconds, args.clients or 1)
        elif args.mode in ("panel-footprint", "panel-churn"):
            panel_memory_profile(d, args.mode)
        else:
            try:
                soak(d, args.hours, args.interval, server_pid, args.report)
            except Exception as exc:
                if args.report is not None:
                    with args.report.open("a") as out:
                        out.write(
                            f"\nRun stopped at {datetime.now(timezone.utc).isoformat()} with {exc}.\n"
                        )
                raise
    finally:
        d.close()


if __name__ == "__main__":
    main()
