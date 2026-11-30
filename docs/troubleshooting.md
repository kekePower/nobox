# Troubleshooting nobox

Start with the read-only doctor for the backend you intend to run:

```sh
nobox --backend x11 doctor
nobox --backend wayland doctor --nested-x11
nobox --backend wayland doctor --tty
```

The nested Wayland form validates the host X display and GLES/Pixman path. The
TTY form validates config, runtime-directory ownership, libseat selection, DRM
card/render access, input discovery, and optional XWayland without claiming the
seat or opening a compositor socket.

If the launcher reports that a backend is not installed, install the matching
`nobox-x11` or `nobox-wayland` package. The selector deliberately does not use
the other backend as a fallback. Packagers and local source builders can check
the concrete artifacts directly with `nobox-x11 doctor` or
`nobox-wayland doctor --nested-x11`.

## An older version starts after installation or reboot

Check `type -a nobox` and the executable behind the running manager's
`/proc/<pid>/exe`. An older `/usr/local/bin/nobox` can precede a newer
`/usr/bin/nobox` on PATH. Rebooting does not correct that lookup order.
X11 session entries now use the absolute launcher path for their installation
prefix, including when `cmake --install ... --prefix ...` overrides it.

An older manager may also retain the `gnome-screenshot -w` default for
Alt+Print, even when `nobox-screenshot` is installed. If direct capture is
stable but the shortcut flashes, set `commands.screenshot` and
`commands.window_screenshot` explicitly to `nobox-screenshot` and
`nobox-screenshot -w`, then choose **Reconfigure**. This takes effect without
ending the session. Log out and back in to use the corrected manager launcher.

## Selecting Nobox starts IceWM instead

On Mageia, check the `Exec` line in the selected
`/usr/share/xsessions/nobox.desktop`. Version 0.3.2 installed
`Exec="/usr/bin/nobox"`. Mageia's Xsession looks up that single command with
the quotes still attached, then silently selects its fallback desktop because
the lookup fails. Nobox never starts, so its configuration and crash logs do
not explain the fallback.

Install version 0.3.3 or later. For a normal `/usr` installation, the corrected
launcher path is `/usr/bin/nobox`. The supervised X11 session entry adds
`--x11-session` to its Exec line. The corrected entry takes
effect at the next login; restarting LightDM is unnecessary and ends the
current session. Removing older `/usr/local/bin` binaries does not fix this
separate quoting problem.

## X11 desktop stops responding after memory pressure

The X11 display-manager session keeps a supervisor alive alongside the manager.
It restarts a manager that dies after startup. It also asks the manager to
convert its ICCCM selection to `TIMESTAMP` every five seconds. Four successive
misses while the X server answers promptly trigger recovery. A stalled X server
or a long scheduling delay invalidates the sample. Nobox cannot restore an X
server that has exited or release another application's input grab.

A replacement adopts surviving X clients and skips the login autostart script.
A clean logout ends the session. A configured handoff lets the replacement
command own the rest of the session. Three retries with increasing delays
bound repeated failures within short runs. Direct `nobox run` launches remain
available for nested displays and custom session managers.

On Mageia with LightDM, inspect `~/.xsession-errors` for `nobox session:`
messages. A missed-probe report records a responsive X server and a silent
manager. For the kernel's OOM victim, inspect the kernel journal from the
affected boot, for example `journalctl -k -b -1 -g 'oom-kill:|Killed process'`
after a reboot.

## A Wayland login returns to the display manager

Choose the separate **nobox** X11 session as the fallback. From a text TTY run
the TTY doctor above. Common blockers are a runtime directory not owned by the
user, no active local logind/seatd session, inaccessible DRM/input devices, or
an output rule that names an unavailable mode. Do not test `run --tty` from
inside another graphical session; use the guarded procedure in
[wayland-hardware-acceptance.md](wayland-hardware-acceptance.md).

Some Mageia LightDM installations search only `/usr/share/xsessions` and run
the XDM `Xstartup`, `Xreset`, and `Xsession` scripts for every session. Native
Wayland has no `$DISPLAY` while these hooks run, so `sessreg` exits unsuccessfully
and LightDM rejects the session before Nobox starts. Install the example at
`/usr/share/doc/nobox/lightdm/90-nobox-wayland.conf.example` as a LightDM
configuration drop-in. Its helpers preserve the distribution hooks for X11
and skip only the X-specific paths for Wayland. Verify the effective result
with `lightdm --show-config` before logging out; restarting LightDM ends the
current graphical session.

LightDM can also start Nobox just before its Xorg greeter has released DRM
master. This is especially visible with the proprietary NVIDIA driver as a
brief `Failed to grab modeset ownership` error. Nobox retries only temporary
DRM ownership/access failures for up to three seconds so the normal greeter
handoff can finish; permanent DRM initialization errors still fail
immediately. If the login still returns to LightDM after that interval, inspect
the previous session's `.xsession-errors` and the kernel journal rather than
adding an unconditional session startup delay.

Set `RUST_LOG=nobox_wayland=debug` only for a short diagnostic run. Logs redact
application titles, command strings, activation tokens, clipboard content,
Agent Seat payloads, and pixels by design.

## A client is blank or fails to start

Use the nested doctor to confirm both renderers. A failed DMA-BUF import is a
client/buffer problem when later SHM clients continue to render. Try a simple
SHM client, then inspect the client's own EGL/Vulkan diagnostics. Nobox does not
fall back to displaying stale or partially imported content.

If an X11 application is involved, confirm `[wayland].xwayland = true`, that
the build used `-DNOBOX_BUILD_XWAYLAND=ON`, and that `Xwayland` is installed.
XWayland failure should remove only X11 clients and recover; native clients
remaining healthy is expected.

On the Mageia/NVIDIA development host, Terminology 1.14 with EFL 1.28 fails
inside EGL initialization before creating a usable surface under both nested
and direct Wayland. Its native SHM engine works:

```sh
ELM_ENGINE=wayland_shm terminology
```

To test the same application through XWayland instead, use
`ELM_ENGINE=software_x11 terminology` after `DISPLAY` is present. Keep either
override application-local; setting it for the whole session would force every
EFL application onto that renderer. The successful SHM path and continued
compositor liveness distinguish this host toolkit/driver issue from a Nobox
surface-protocol failure.

## Input, clipboard, panel, or lock behavior

- Input-method globals are private and exist only when a strict
  `[wayland].input_method` argv is configured. Ordinary clients never receive
  the privileged manager.
- Clipboard ownership disappears when its source disconnects. Cross-XWayland
  bridging is available only while XWayland is healthy.
- The panel is optional. A replacement must publish readiness before the old
  panel exits; failure intentionally retains the working instance.
- A lock client that dies after lock acceptance leaves a black locked session.
  Start a new locker or end the compositor from another TTY; ordinary clients
  are deliberately not restored into an ambiguous security state.

## Agent Seat

Under Wayland, start the companion from a compositor-launched command so it
inherits `AGENT_SEAT_SOCKET`, or pass `--socket` explicitly. There is no X11
root-property fallback. Run `nobox-agent doctor` in that same environment to
distinguish discovery, peer identity, grant, and protocol-version failures.
