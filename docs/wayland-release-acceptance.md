# Wayland release acceptance

**6 December 2026 decision. Hold daily-use acceptance.** Spurven has a prepared
two-output candidate. The guarded W4 run, two fresh LightDM Wayland logins and
a working day on that same executable still require an operator. The August
LightDM runs remain historical evidence. [Hardening plan](wayland-hardening-plan.md)

This record maps the nine end-result statements in
[wayland-roadmap.md](wayland-roadmap.md) to evidence without treating a nested
compositor as proof of DRM/KMS lifecycle.

| Result | Evidence |
| --- | --- |
| Explicit dual backend | CLI refusal/doctor tests, distinct installed X11 and Wayland session entries, and staged smoke runs of both backends. |
| Nested and direct mechanics | Nested renderer/protocol suite plus read-only TTY doctor; final DRM, hotplug, suspend, VT, mixed-output, cursor, and cleanup proof is the outstanding guarded hardware record. |
| Shared policy | Core unit tests and the ten-cycle managed-shell test cover native actions, menus, rules, workspaces, restoration, panel behavior, and output fallback; XWayland lifecycle uses the same identities/actions. |
| Daily protocols | Exact advertised versions, hostile resource limits, toolkit clients, selection/DND, activation, input extensions, scaling/presentation, idle, and lock are exercised by `wayland-managed-shell`. |
| Optional XWayland | Clean no-XWayland build plus runtime disable/re-enable, crash/restart, selection/DND, groups, live modal add/remove focus redirection, activation, focus, and cleanup tests. |
| Separate panel | Layer-shell/foreign-toplevel/workspace protocols, interaction, failed replacement retention, crash isolation, and recovery are in the managed-shell fixture. |
| Agent Seat parity | Foundation and accessibility tests cover stock MCP discovery, grants/consent/revoke, structure/events, management, launch, capture, input, human preemption, freeze, flood shedding, and native AT-SPI correlation. |
| Failure isolation | Protocol exhaustion, invalid imports/locks, renderer fallback, panel failure, XWayland crash, Agent Seat flood/helper failure, repeated shutdown, and socket cleanup remain green. Direct seat/device recovery awaits the hardware record. |
| Build/install/diagnosis | Default dual-backend, X11-only, and Wayland-only/no-XWayland builds; TTY/nested doctors; source and dependency-boundary audits; staged install of the selector, backend binaries, matching sessions, config, and documentation; nested smoke from the staged prefix. |

## 6 December candidate and verification

The physical candidate on spurven is the local development build of
`nobox-wayland` 0.4.3 with XWayland, panel and Settings 0.4.1.
Its Wayland SHA-256 is
`a2ea74ca933d7a9a758a2f2cf463043559d5bac473e19ba0feb3ebd3923e93e2`.
The corresponding fixes on main use the 0.3.4 Wayland patch version. The
local candidate also includes the workstation's pending 0.4-series changes.
Use the retained binary for the hardware run. An independent build of main
has a different dependency lock and identity.

Spurven was running LightDM X11 with the NVIDIA GTX 1660 SUPER, DVI-D-1 and
HDMI-A-1 on kernel `6.18.60-desktop-1.mga10`. The normal Wayland entry
still launches 0.4.0. The private staged install and the refreshed W4 kit
contain the same 0.4.3 compositor. In Xvfb, native and X11 input counters
stayed fixed while swaylock held the lock and after its death. A second
compositor started after socket cleanup. The direct doctor reports `direct=false`.

The private kit is in
`~/.local/state/nobox/wayland-m5-20261206-Hhovociz/` on spurven.
Its `vt/`, `interaction/` and `w4/` directories contain the physical
checkpoints for this executable. The top-level `operator-record.md` covers
candidate deployment, authenticated unlock and the two LightDM logins. The configured Ctrl+Alt+L shortcut invokes an X11 locker.
The kit includes a signed swaylock package for the later native-lock test.
All physical observations for this candidate are pending.

The build matrix uses Ninja, Rust 1.95.0 and Xvfb. The workstation run
disabled Cargo debug symbols and incremental compilation to fit three isolated
build trees. Each staged-install test checks the installed sessions and
backends, checks whether Settings was requested, and launches the available
backends from the staged prefix.

| Configuration | Build and check | CTest |
| --- | --- | --- |
| Default, X11 + Wayland + XWayland + Settings | Passed | 80 of 80 passed |
| X11 only, Settings off | Passed | 67 of 67 passed |
| Wayland only, XWayland and Settings off | Passed | 18 of 18 passed |

The matrix exposed stale Settings detection when a build directory was
reconfigured with Settings disabled. Staged installation now asserts the
presence or absence of its binary and desktop entry. The runtime-control test
can exercise a standalone Wayland backend, and the direct doctor reports
XWayland as disabled in that build. The Agent Seat unit test now waits for
the transport wakeup before reading the reply. The Chromium fixture retries
private-bus cleanup while its portal mount is released. Three consecutive
Chromium reruns passed.
An earlier dual-backend pass missed a keystroke in the X11 recovery fixture
after manager replacement. The same candidate passed its isolated rerun and
the final full suite.

On main's separate dependency lock, Wayland clippy passed with and without
XWayland. Its library suite passed 47 tests without XWayland and 52 with it.
The default build, direct doctor, runtime controls and staged-install smoke
also passed on that source.

Each of five Xvfb profile runs completed 120 frame callbacks, exited normally
and removed its socket. Median startup was 440 ms. Across the five runs the
median callback interval ranged from 15.5 to 15.9 ms. The raw samples are in
`final-performance.log` in the operator kit. The two-output DRM measurements
remain open.

The source audit verified the Smithay source and feature allowlist and 236
licensed dependency records. Cargo audit scanned 393 dependencies against
1,617 advisories. It reported zero vulnerabilities and five informational
unmaintained-package warnings.

## Working-day acceptance on spurven

Use the default dual-backend candidate for both W4 and the working day. Retain
the backend SHA-256 from the W4 record and verify the executable behind the
running Wayland socket in both LightDM logins. Record the session ID, VT, host,
kernel, GPU, connector layout, and start and finish times for each login. Sum
the actual working time across the two sessions, excluding breaks and time
spent in the greeter.

| Checkpoint | Observation to retain |
| --- | --- |
| Physical entry gate | Completed VT, two-output interaction and guarded W4 records, including locked resume, locker death, KMS rejection and reacquisition. |
| Two logins | Select **nobox (Wayland)** twice. Record distinct LightDM sessions, matching candidate hashes and a clean return to the greeter after each. |
| Ordinary work | Use a native terminal, a browser and an XTerm across both monitors. Record the browser protocol and any lost clicks, focus changes or rendering faults. |
| Settings | Use **Save and apply** for a visible reversible change. Confirm the result and restore the original setting with the applications still open. |
| Clipboard | Transfer distinct harmless markers in both directions between native and X11 applications using CLIPBOARD. Record the observed results. |
| Lock and recovery | Lock both displays and unlock with the configured native locker. Confirm ordinary windows stay concealed until authentication and accept input afterward. |
| Finish | Confirm the X11 fallback is usable. Record working duration, interruptions, recovery actions, outstanding defects and the final decision. |

A stuck seat, forced restart, lost input, exposed locked content or unrecovered
output blocks acceptance. After a fix, repeat the affected gates and the
working day on the identified replacement. Keep the candidate in pre-release
while either physical record is incomplete. [W4 procedure](wayland-hardware-acceptance.md)

## Automated commands

```sh
cmake --preset dev
cmake --build --preset dev
cmake --build --preset check
NOBOX_XSERVER=xvfb /usr/bin/ctest --preset dev --output-on-failure

cmake -S . -B build/w9-x11-only -G Ninja \
  -DNOBOX_BUILD_WAYLAND=OFF -DNOBOX_BUILD_XWAYLAND=OFF \
  -DNOBOX_BUILD_SETTINGS=OFF
cmake --build build/w9-x11-only
cmake --build build/w9-x11-only --target check
NOBOX_XSERVER=xvfb \
  /usr/bin/ctest --test-dir build/w9-x11-only --output-on-failure

cmake -S . -B build/w9-wayland-no-xwayland -G Ninja \
  -DNOBOX_BUILD_X11=OFF -DNOBOX_BUILD_WAYLAND=ON \
  -DNOBOX_BUILD_XWAYLAND=OFF -DNOBOX_BUILD_SETTINGS=OFF
cmake --build build/w9-wayland-no-xwayland
cmake --build build/w9-wayland-no-xwayland --target check
NOBOX_XSERVER=xvfb \
  /usr/bin/ctest --test-dir build/w9-wayland-no-xwayland --output-on-failure

NOBOX_XSERVER=xvfb \
  cmake --build --preset dev --target wayland-performance-report
python3 tests/wayland-release-audit.py .
cargo audit
```

The 2026-08-16 source audit confirmed the exact reviewed Smithay source and
feature allowlist, 230 licensed normal dependency records, no unsafe Nobox Rust,
redacted Wayland tracing fields, and the explicit installed TTY command. A
fresh `cargo-audit` 0.22.2 run found and prompted removal of the vulnerable
`quick-xml 0.36.2` lockfile path; the final run reports zero vulnerabilities
and four documented informational warnings. Performance method and observations
are in [performance.md](performance.md).

The 2026-08-18 post-fix gate passed the default 65-test suite, the 56-test
X11-only configuration, and the 64-test Wayland-without-XWayland configuration;
only the four documented missing-Xvfb environment skips appeared where
applicable. `cargo-audit` 0.22.2 scanned 385 dependencies against 1,217
advisories with zero vulnerabilities and the same four allowed unmaintained or
unsound informational warnings. A fresh five-run nested profile for
`nobox-wayland` 0.2.64 is recorded in [performance.md](performance.md).
The same three matrices remained green for `nobox-wayland` 0.2.65 after the
direct udev transaction was corrected to retain a still-connected output until
CRTC reassignment validation completes. They remain green for
`nobox-wayland` 0.2.66 after native absolute geometry actions and initial
application geometry rules gained the complete live-output selector semantics;
the X11-only application-rules fixture passed on immediate isolated rerun after
one transient property-read race in the full Xvfb sequence. A fresh five-run
nested profile of that installed 0.2.66 build completed every frame request,
clean exit, and socket cleanup; its measurements are recorded in
[performance.md](performance.md).

A second 2026-08-18 LightDM dogfood session exposed continuous direct redraw,
cumulative presentation-feedback accounting, US-default XKB configuration,
decoration/content layer separation, and coarse text rendering. The fixes are
implemented in `nobox-wayland` 0.2.67 with XKB configuration and Settings
support in `nobox-config` 0.2.6 and `nobox-settings` 0.2.3. The 2026-08-18
automated rerun is green: the complete build/check gate and all 65 CTest cases
passed, including 300 sequential presentation-feedback lifecycles, nested
decoration/menu rendering, X11 tests isolated from a live Wayland environment,
and the 60-second bidirectional XWayland DND/selection/lifecycle case. The
installed-session retest remains required before these fixes become hardware
evidence.

## Remaining hardware record

The 2026-08-18 preliminary run proved that LightDM can start Nobox directly on
the development workstation's NVIDIA GeForce GTX 1660 SUPER and two physical
outputs. It also found actionable menu-output, overlay-order, cursor-theme,
VT-switch, and XWayland-readiness defects. The session remained alive until a
remote LightDM restart. These observations and the intentionally reduced next
run are recorded in [wayland-hardware-acceptance.md](wayland-hardware-acceptance.md);
they do not claim hotplug, suspend/resume, rollback, or device-recovery proof.

Run W4 from a disposable local VT with two physical outputs. Retain its date,
host, GPU, connectors, kernel, artifact path and the result of every checkpoint.
Keep `BackendCapabilities::direct_session` false until W4 passes. Daily-use
acceptance also requires the completed working-day record on the same candidate.
[Hardware procedure](wayland-hardware-acceptance.md)
