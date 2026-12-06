# Wayland W4 hardware acceptance

W4 is accepted only by a named record produced on a disposable local VT. The
nested suite proves policy and protocol behavior, but it cannot prove DRM
master ownership, libseat pause/resume, KMS rollback, connector churn, or input
device recovery. Do not run this procedure inside X11 or another Wayland
session.

The guarded recorder is `tools/wayland-hardware-acceptance.sh`. It refuses to
start unless all of these are true:

- `DISPLAY` and `WAYLAND_DISPLAY` are unset;
- the current logind session is an active, local, non-remote `tty` user session
  with a seat and VT number;
- the caller supplies the exact `disposable-vt` acknowledgement;
- two physical outputs are connected; and
- a new, explicit record directory is supplied, so prior evidence is never
  overwritten.

Before leaving the graphical session, its read-only inventory mode can confirm
the exact GPU and currently connected DRM connector names that the retained
record will contain:

```sh
tools/wayland-hardware-acceptance.sh --inventory
```

Build and pass the normal gate before leaving the graphical session:

```sh
cmake --preset dev
cmake --build --preset dev
cmake --build --preset check
env NOBOX_XSERVER=xvfb /usr/bin/ctest --preset dev --output-on-failure
```

Have Alacritty, XTerm, glmark2-es2-wayland and a native swaylock with
`--ready-fd` available. Set `NOBOX_W4_SWAYLOCK` to an absolute executable
path to use a privately staged locker. The lock test uses a solid color,
records the readiness event, and deliberately ends the locker process on the
disposable seat. It requires no password entry.

Then switch to a fresh local TTY, log in as the ordinary desktop user, and
attach a second output. The compositor will replace that VT's text display, so
start the recorder in a fresh tmux server that can be attached from another
local TTY. From the repository root on the disposable VT:

```sh
unset DISPLAY WAYLAND_DISPLAY
: "${XDG_STATE_HOME:?set XDG_STATE_HOME to an explicit state directory}"
record_dir="$XDG_STATE_HOME/nobox/wayland-w4-$(date +%Y%m%d-%H%M%S)"
tmux_socket="nobox-w4-$(date +%Y%m%d-%H%M%S)"
tmux -L "$tmux_socket" new-session -d -s nobox-w4 \
  "NOBOX_WAYLAND_HARDWARE_ACCEPTANCE=disposable-vt \
   tools/wayland-hardware-acceptance.sh \
   '$PWD/build/dev/cargo/debug/nobox' \
   '$PWD/build/dev/cargo/debug/nobox-wayland-probe' \
   '$record_dir'"
echo "recorder tmux socket: $tmux_socket"
```

When Nobox appears on that VT, switch to a second text VT, log in as the same
user, and attach to the recorder with
`tmux -L "$tmux_socket" attach -t nobox-w4` (substitute the printed socket name
if this is a separate shell). Use the compositor VT for visual and input checks
and the second VT for the recorder prompts. After entering `PASS` on the
observer VT, switch back to the compositor VT so the recorder can collect fresh
frames. An SSH shell attached to the same tmux server also works for the
prompts. Keep the compositor VT active when suspending the machine, and watch
both screens during wake. Use a fresh tmux socket as shown;
reusing a server launched from the active desktop would defeat the
logind-session safety boundary.

Detach from the recorder tmux client when a checkpoint asks you to edit its
generated `config.toml`, make the edit from the second TTY, and then reattach.
Do not edit the normal desktop configuration for this run.

If `XDG_STATE_HOME` is unset, set `record_dir` to another explicit directory
owned by the test user; do not use the repository's `tmp/`. The recorder never
suspends the machine, switches VTs, changes output configuration, or unplugs
hardware on its own. It pauses with exact instructions and records a step only
after the human types `PASS`.

Run the recorder from its Git checkout with Python 3 available. The retained
record includes the checkout commit and a digest of its working-tree changes,
including non-ignored untracked files. Run
`tools/wayland-hardware-acceptance.sh --source-fingerprint` at build time to
retain the same source identity alongside the automated test results.
`sha256sums.txt` identifies the lockfile, selector, probe and running backend
executable. `drm-hardware.txt` records the
GPU, kernel driver and connected outputs. `renderer.txt` gives the GL renderer
reported during compositor startup. These identities let a later tester check
which binaries actually ran, including when using an installed selector.

The automated portions retain exact GPU and initial connector identities,
inventory globals and each `wl_output`, run an SHM client, run
`glmark2-es2-wayland --validate`, deliberately submit a
non-importable DMA-BUF, and prove that a later SHM client still receives frame
callbacks. The recorder's isolated configuration enables XWayland, requires a
compositor-owned XWayland process to map an XTerm, and retains both native and
X11 clients across VT, suspend/resume, and output churn. It also verifies output
counts after unplug/replug, compositor liveness, clean runtime-socket removal,
the exact XWayland child generation's termination, and post-exit device
diagnostics.

The human checkpoints cover cursor visibility, VT switch, suspend/resume,
mixed scale and transform, a genuinely KMS-rejected two-output mode candidate,
and unplug during an Alacritty move/resize. The rollback checkpoint saves the
candidate configuration and the combined compositor log excerpt for that reload.
It requires one real KMS rejection with successful restoration and compares
the last-good and post-rejection probe snapshots by connector name, current
mode and refresh, position, transform and advertised integer scale. On each
display, click a client and trigger a visible change before restoring the good
configuration. A failed or skipped checkpoint leaves the record `IN PROGRESS`.

To replay the automated comparison from retained raw evidence, run
`tools/wayland-hardware-acceptance.sh --check-rollback /path/to/record`.
This read-only command also drives the offline `wayland-hardware-rollback`
CTest fixture. Physical paint and input remain operator checkpoints.

### Locked resume, locker death and device reacquisition

Place Alacritty on one connector and XTerm on the other. Each displays a
counter when you click it and press lowercase `p`. The clients write only the
count to the record. Check both respond before the recorder starts swaylock.
Observe the blue lock surface on each output. While locked, click where each
terminal was and press `p` followed by Escape. Suspend while the compositor VT
is active. On wake, inspect both outputs from their first visible frame and
repeat the input check. The recorder compares the kernel's successful-suspend
counter when it is available.

The recorder ends its own locker process. Check both screens stay black and
repeat the clicks and test key. The original clients must remain alive with
their original counts. A competing native lock request must be refused before
suspend, after resume and after locker death. Replay the saved protocol and
input evidence with `tools/wayland-hardware-acceptance.sh --check-lock RECORD`.
Record any flash of ordinary content or misdirected input as a failure.

The recorder then shuts down that compositor through its private control socket
and starts a fresh direct compositor on the same seat. It checks the original
connectors by name, verifies an SHM repaint and starts a fresh Alacritty.
Move it to each display, click it and press `p` to confirm device input and
repaint. Both compositor generations must release their Wayland sockets and
owned XWayland processes on exit.

If connector churn is rejected, retain `compositor.log`, the hotplug log
excerpt and the output snapshots. The diagnostic includes the old and proposed
CRTC and configuration for the surviving connector. Record whether clicking
and repainting on that connector succeeded. A run that cannot demonstrate an
actual KMS rejection remains open.

## Incremental LightDM dogfood

A normal **nobox (Wayland)** LightDM login is useful before attempting the
guarded W4 record, but it does not replace that record. This reduced run does
not ask the tester to suspend the workstation, unplug displays, edit modes, or
operate a recorder from a second TTY. Keep the separate **nobox** X11 session
installed as the login-screen fallback, and keep remote access available until
VT switching has been observed on the machine.

### Three-cycle VT test

1. From the current login, check the installed session entries and run their
   selector with `--backend wayland --version` and `--backend x11 --version`.
   Confirm each reports the intended installed backend. Record the Wayland
   executable's SHA-256, host, kernel, connector names and configured keyboard
   layout. A leftover `bin/nobox-wayland` from an older install can reject
   `--backend` before the compositor ever opens the seat.
2. Save work and select **nobox (Wayland)** at LightDM. In a terminal run
   `loginctl show-session "$XDG_SESSION_ID" -p Type -p VTNr -p Seat`. Record
   the Wayland VT number for the return chord. Open a native terminal and an
   XTerm on the compositor-owned XWayland display, one on each output. Run
   `echo "$$"` in both shells and retain the two PIDs. Check both screens
   repaint and that a root menu opens under the pointer on each.
3. Press Ctrl+Alt+Fn for a different text VT. Release all modifiers there and
   confirm the text console is visible. Return to the recorded Wayland VT.
   Click each terminal and type `echo "$$" æøå` on the Norwegian layout.
   Check the output appears on the intended screen, both PIDs match, and the
   characters arrive without a stuck Ctrl or Alt. Repeat for **three
   consecutive round trips**, recording the time, target VT and result for
   each. Stop on the first failure.
4. Log out normally, observe the LightDM greeter, select **nobox**, and confirm
   `loginctl show-session "$XDG_SESSION_ID" -p Type` reports `Type=x11`.
   Record whether manual recovery was needed. A forced display-manager restart
   ends the attempt as a failure.

For a failure, retain the first missing observation and timestamp. Match it
against the session log entries `requested direct-session VT switch`,
`direct Wayland session paused` and `direct Wayland session resumed`.
Record the first visible repaint and successful click per output separately.
A request can succeed while the active VT, rendering or client input fails to
recover. Keep ordinary keystrokes out of diagnostic logs.

For the known Terminology 1.14/EFL 1.28 EGL incompatibility on this host, use
`ELM_ENGINE=wayland_shm terminology` as the native client and
`ELM_ENGINE=software_x11 terminology` as the XWayland client. These per-process
overrides keep the checkpoint deterministic without changing the session-wide
toolkit renderer.

Preliminary record (2026-08-18): LightDM successfully started a direct session
on Linux 6.18.39 with an NVIDIA GeForce GTX 1660 SUPER and connected DVI-D-1
and HDMI-A-1 outputs. The compositor stayed alive until LightDM was restarted
remotely. The run exposed a primary-output menu-placement bug, empty overlay
text caused by reversed render ordering, a server cursor painted below the
menu, missing themed cursor loading, missing direct Ctrl+Alt+F-key handling,
and autostart beginning before XWayland readiness. This is diagnostic evidence,
not a completed W4 record; the subsequent fixes require another LightDM run.

Second dogfood observation (2026-08-18): a later installed session again
started both 2560x1600 outputs and ran native Kitty and Zen (including browser
audio), but remained unsuitable for daily use. The compositor continuously
redrew both outputs at vblank and held roughly 64% CPU, with libinput reporting
26–44 ms event-processing delays. Kitty pointer selection and tab clicks were
unreliable. The seat used the US XKB default instead of the host's Norwegian
layout. GTK Settings was disconnected at its 257th cumulative
`wp_presentation.feedback` request even though earlier one-shot objects had
completed. Decorations were globally separated from client surfaces, allowing
Kitty to appear between the Settings titlebar and content. Menu text remained
visibly coarse, the cursor appearance was poor, and Ctrl+Alt+F-key switching
still failed. Version 0.2.67 stops idle vblank redraw chaining, makes pointer
motion explicitly damage the cursor, releases completed presentation slots,
interleaves each decoration with its own client surface, and adds explicit XKB
controls plus a canonical installed-theme cursor fallback. These are fixes
awaiting another installed-session observation, not acceptance claims. Menu
font quality and VT switching remain open defects.

The same session also ran XScreenSaver 6.15, but the daemon attached to
XWayland's synthetic `DISPLAY=:0` root rather than the native Wayland outputs.
It remained alive and reported its X11 idle state, but it is not an
`ext_session_lock_v1` client and therefore cannot serve as Nobox's secure
Wayland locker. Partial drawing or blanking through XWayland is compatibility
behavior, not lock acceptance; a native session-lock client is required for
that record.

On successful completion of the guarded record, retain its directory and add
the exact date, host, GPU, connectors, kernel, and path to the W4 evidence
paragraph in
[`wayland-roadmap.md`](wayland-roadmap.md). Only then may
`BackendCapabilities::direct_session` become true.
