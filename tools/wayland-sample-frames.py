#!/usr/bin/env python3
"""Measure a steady 60-second workload in an already running direct session."""

import argparse
import os
import re
import time
from pathlib import Path


def cpu_ticks(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    return int(fields[19]), int(fields[11]) + int(fields[12])


def sample(pid, stream, outputs):
    # The next complete report marks the start, even if we joined mid-report.
    active = True
    for line in stream:
        if "direct Wayland session paused" in line:
            active = False
        elif "direct Wayland session resumed" in line:
            active = True
    if not active:
        raise ValueError("the compositor VT is inactive")
    row = re.compile(r"direct frame counters output=(\S+) dispatches=(\d+) submitted=(\d+) completed=(\d+)")
    terminal_codes = re.compile(r"\x1b\[[0-9;]*m")
    first = None
    batch = {}
    dispatch = None
    deadline = time.monotonic() + 5
    delays = 0
    while time.monotonic() < deadline:
        line = stream.readline()
        if not line:
            time.sleep(0.05)
            continue
        if "direct Wayland session paused" in line or "direct Wayland session resumed" in line:
            raise ValueError("the session changed during the sample")
        if first and "event processing lagging behind" in line:
            delays += 1
        match = row.search(terminal_codes.sub("", line))
        if not match:
            continue
        name, seq, submits, completions = match.groups()
        if name not in outputs:
            raise ValueError(f"unexpected output {name}; check the connector list")
        if int(seq) != dispatch:
            if first and batch.keys() != outputs:
                raise ValueError("incomplete output report during the sample")
            batch = {}
            dispatch = int(seq)
        batch[name] = (int(submits), int(completions))
        if batch.keys() != outputs:
            continue
        now = time.monotonic()
        generation, ticks = cpu_ticks(pid)
        if first is None:
            first = (now, generation, ticks, dispatch, batch.copy())
            deadline = now + 65
            print("Sampling for 60 seconds", flush=True)
            continue
        start, initial_generation, initial_ticks, initial_dispatch, initial = first
        if generation != initial_generation or dispatch < initial_dispatch:
            raise ValueError("the compositor restarted")
        if now - start < 60:
            continue
        cpu = 100 * (ticks - initial_ticks) / os.sysconf("SC_CLK_TCK") / (now - start)
        print(f"elapsed_s={now-start:.2f} cpu_pct={cpu:.2f} dispatches={dispatch-initial_dispatch} logged_input_delays={delays}")
        for output in sorted(outputs):
            queued = batch[output][0] - initial[output][0]
            presented = batch[output][1] - initial[output][1]
            if min(queued, presented) < 0:
                raise ValueError(f"counter reset on {output}")
            print(f"{output} submitted={queued} completed={presented}")
        return
    raise ValueError("missing frame reports; check the compositor log, filter and outputs")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("pid", type=int)
    parser.add_argument("log", type=Path)
    parser.add_argument("outputs", nargs="+", help="active connector names from the output probe")
    args = parser.parse_args()
    try:
        proc = Path(f"/proc/{args.pid}")
        if b"--tty" not in (proc / "cmdline").read_bytes().split(b"\0"):
            raise ValueError("expected the direct compositor PID")
        if not any(os.path.samefile(proc / "fd" / fd, args.log) for fd in ("1", "2")):
            raise ValueError("the supplied log is not the compositor's stdout or stderr")
        with args.log.open(errors="replace") as log:
            sample(args.pid, log, set(args.outputs))
    except (OSError, ValueError) as error:
        parser.exit(1, f"Frame measurement failed: {error}\n")
