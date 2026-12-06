# Wayland direct-session hardening plan

**Decision for the next cycle, 6 December 2026.** Make the installed **nobox (Wayland)** session dependable enough to use for a working day on the two-output, single-GPU workstation. Start with a recorder fix that can be tested at a desk. Then prove that the user can leave and return to the physical seat before asking anyone to depend on it for work.

## Starting point

The compositor already manages native applications, optional XWayland clients, a separate layer-shell panel and the Agent Seat. Nested tests exercise both renderers, focus and stacking, selection and drag-and-drop, panel replacement and lock isolation. Reuse those fixtures. The original implementation and protocol matrix remain the references for shipped behavior. [Implementation roadmap](wayland-roadmap.md) · [Backend parity](wayland-parity.md)

The August LightDM runs reached both 2560×1600 outputs on a GTX 1660 SUPER. They also recorded about 64% compositor CPU at idle, 26–44 ms libinput delays, missed Kitty selection/tab clicks, incorrect keyboard layout, decoration ordering problems and unsuccessful VT switching. Several fixes landed in 0.2.67. There is no completed physical retest in the acceptance record. In December the checkout at HEAD `5b2bacd8` also has local dependency changes, including a revised Smithay pin. Record the exact source and lockfile used for each new run. The older measurements are reproduction leads. [Hardware observations](wayland-hardware-acceptance.md) · [Performance history](performance.md) · [Dependency record](wayland-dependencies.md)

On 6 December all ten Wayland-labelled CTest cases passed without skips against the existing development build (140 seconds). This run included managed shell, XWayland lifecycle, Agent Seat, direct-session refusal and LightDM integration. The remaining physical checks begin in step 2.

## Goals and non-goals

| Goals for this cycle | Outside this cycle |
| --- | --- |
| Reliably log in, switch VTs, suspend, resume and log out. Recover a usable session after secondary-output churn or a rejected mode change. | Multi-GPU migration, multi-seat, HDR, VRR and expanding the advertised protocol list. |
| Make ordinary work predictable on both outputs, including pointer targeting, Norwegian XKB input, legible menus, workspace changes, native lock and panel reload. | A new shell, panel redesign, compositor-wide refactor or new Agent Seat capabilities. |
| Publish a reproducible result with an explicit hardware support envelope and a working X11 login fallback. | Switching the default backend, promising support across drivers, or distributing binaries. |

Keep focus, geometry, stacking and workspace decisions in `nobox-core`. Keep Smithay, libseat and KMS mechanics in `nobox-wayland`. Use the Openbox/X11 behavior as the comparison when shared policy changes. Preserve independent panel startup, last-working-panel handoff and manager-side Agent Seat authorization. [Architecture](architecture.md) · [Security boundaries](wayland-security.md)

## 1. Make a failed rollback visible

The recorder now scopes KMS diagnostics to the candidate reload. It requires the runtime to report successful restoration, compares the full advertised topology by connector name, runs the SHM probe, and asks the operator to click and repaint a client on every output before restoring the configuration. The previous check could pass with one surviving output even after a rollback error. [Recorder](../tools/wayland-hardware-acceptance.sh) · [Retained evidence and replay procedure](wayland-hardware-acceptance.md)

The offline fixture accepts changed registry IDs and output ordering. It rejects missing or renamed connectors, changed mode/refresh, position, transform or scale, ambiguous identities, incomplete snapshots, planner-only refusals and explicit restoration errors with identical output snapshots. The recorder retains both raw snapshots, the candidate configuration, the reload log and the source, binary and hardware fingerprints. [Verification logic](../tools/wayland-verify-rollback.py) · [Regression fixture](../tests/wayland-hardware-rollback.sh)

**Completed 6 December 2026.** The dev build and check preset passed on the working-tree candidate based on `e0427a46`. All 11 Wayland-labelled CTest cases passed under Xvfb, including release audit, direct doctor/refusal and the nested suites. The full run passed 78 of 79 with zero skips. The X11 panel missed its readiness deadline during concurrent compilation and passed three consecutive isolated reruns on the same binaries. Nested GLES reported llvmpipe. The guarded physical record remains open.

## 2. Establish a reliable way back from the compositor

Run the reduced LightDM procedure with one native and one XWayland client. First confirm the installed entries launch the intended binaries. Test Ctrl+Alt+Fn with the affected keyboard layout. If switching fails, trace the first missing transition from translated keysym and chord consumption through `change_vt`, libseat pause, activation, first completed frame and restored input. The code already recognizes F1–F12 and the XF86 VT symbols. A successful request alone does not demonstrate a handoff. Keep diagnostic events bounded and omit ordinary typed keys. [Input handling](../crates/nobox-wayland/src/lib.rs) · [Direct session callbacks](../crates/nobox-wayland/src/direct_runtime.rs)

**6 December preflight on spurven.** LightDM was running Nobox X11 on seat0,
VT1, with DVI-D-1 and HDMI-A-1 connected and `pc105/no` configured. The
installed Wayland selector chose an older adjacent `/usr/bin/nobox-wayland`
which rejected `--backend`. The intended libexec backend accepted the same
option. The selector fix confines installed dispatch to libexec. An offline
keymap replay with `compose:rwin` resolved all twelve Ctrl+Alt+Fn chords to
the expected VT symbols. The dev build, check preset and all 79 CTest cases
passed. After installing the selector and Wayland candidate, process traces
confirmed dispatch to the libexec Wayland 0.4.0 and X11 0.3.4 backends.
The installed Wayland doctor and user configuration check passed. The physical
round trips and fallback login are deferred. [Three-cycle test](wayland-hardware-acceptance.md#three-cycle-vt-test)

**Exit.** On the named machine, complete three consecutive away/back cycles. After each return both displays repaint, the same native and X11 clients accept input, and released modifiers stay released. Log out to the greeter and log into the X11 fallback. A forced LightDM restart is a failed cycle. Retain the last successful transition and fix that defect before longer physical tests.

## 3. Fix the interactions that interrupted real work

| Work item | Implementation and acceptance |
| --- | --- |
| Idle redraw and input delay | Measure 60 seconds each on a static desktop with clock and animations disabled, with the normal panel, and while moving the cursor and scrolling Kitty. Record per-output frame submissions/completions, compositor CPU and libinput delays. The direct loop has a 16 ms dispatch timeout, per-output pending frames and a shared redraw flag. Distinguish timer wakeups from actual KMS submissions. Test damage arriving while one output has a frame pending. Pass when the static scene queues no new frames after settling, damage reaches each affected output, and repeating the workload shows no input-delay warnings or lost clicks. |
| Pointer, keyboard and scene order | On each output repeatedly select a known line in Kitty, click its tabs and type a Norwegian sample including æøå. Overlap Kitty with Settings, raise each in turn and place a menu near the output boundary. Check the selected text, active tab, decoration ownership, cursor hotspot, menu text and hit target at normal and mixed scale. Add failing nested cases for reproducible coordinate, stacking or keymap errors. Check direct cursor and text legibility on the physical displays. |
| Panel and session continuity | With native and X11 clients mapped, switch workspaces, move a task, reload the panel configuration, make a replacement fail, then restore it. Check the old panel stays usable until a successful handoff and both clients retain focus behavior and task identity. Retest Settings through more than 256 completed presentation feedback requests. |

**6 December software verification.** The direct renderer now retains damage independently for each busy output and projects compositor artwork into scaled output coordinates. A hidden panel clock no longer causes buffer submissions. The real Settings/XTerm continuity fixture and nested Kitty checks exercise the daily-use paths. The two-output measurements and physical interaction run are deferred by the operator. [Measurements and physical procedure](wayland-interaction-acceptance.md)

**Exit.** Attach before/after measurements and a pass or reproduced defect for every row. Each fix gets a focused automated regression where the cause can be exercised offline. Repeat the affected physical scenario on the fixed build. Use the existing five-run nested performance target for a separate renderer baseline. [Managed shell fixture](../tests/wayland-managed-shell.sh) · [Performance method](performance.md)

## 4. Close the physical lifecycle record

Use the guarded W4 procedure on a disposable local VT with two physical outputs. Keep the native accelerated client and XTerm alive through VT changes, suspend/resume, mixed scale/transform, a real rejected mode, and unplug/replug during interactive move or resize. Use the strengthened recorder from step 1. The hotplug path can reject reassignment of a surviving connector's CRTC. If encountered, capture the old and proposed assignments and verify that the surviving connector really remains usable. Implement transactional reassignment if the supported topology cannot recover. [W4 procedure](wayland-hardware-acceptance.md) · [Topology planner](../crates/nobox-wayland/src/direct.rs)

Also exercise a native session locker on both outputs. Verify no ordinary content or input becomes accessible during resume, and test locker death on a disposable session. Check clean exit removes sockets, ends the owned XWayland generation and returns device access. Start a fresh direct session to confirm reacquisition.

**6 December 2026 preparation on spurven.** The recorder now checks a native locker through suspend and locker death, then starts a second direct compositor to verify both connectors and input. In a private Xvfb session the staged swaylock signaled readiness, the compositor refused a competing locker both before and after locker death, and a fresh compositor repainted an SHM client. Inventory found the GTX 1660 SUPER with DVI-D-1 and HDMI-A-1 connected. The dev build and check preset passed. Of 80 CTest cases, 79 passed on the first run. X11 session recovery missed its manager-replacement deadline and passed on an isolated rerun. The operator deferred the physical run. W4 remains open. [Physical checkpoints](wayland-hardware-acceptance.md#locked-resume-locker-death-and-device-reacquisition)

**Exit.** Retain a completed W4 record with date, host, GPU/driver, kernel, connectors and artifact location, plus the native-lock result. A skipped device transition or a setup that cannot produce a real KMS rejection leaves W4 open. The earlier desk and nested work can land independently.

## 5. Decide whether this build is ready for daily use

**6 December 2026 decision. Hold.** The working-day run is prepared on spurven. Physical VT, two-output and W4 observations are still open. Daily-use acceptance requires two fresh LightDM sessions and a working day on the same executable that passes W4. The [release acceptance record](wayland-release-acceptance.md) tracks the candidate, automated results and outstanding observations.

Use the same candidate for a working day, including two fresh logins, terminal and browser work, a Settings reload, clipboard transfer between native and X11 apps, lock/unlock, and a clean logout. Record duration, interruptions, recovery actions and outstanding defects. A stuck seat, forced restart, lost input, exposed locked content, or unrecovered output blocks acceptance. Repeat the affected gates and the working-day run after a blocker fix.

Re-run the default build and full suite, the X11-only and Wayland-without-XWayland matrices, and staged-install smoke tests. Use the configurations in the release record. For the default gate run:

```sh
cmake --preset dev
cmake --build --preset dev
cmake --build --preset check
NOBOX_XSERVER=xvfb /usr/bin/ctest --preset dev --output-on-failure
```

**End result.** A user can choose Wayland at LightDM, work across both monitors, lock and recover the seat, survive the recorded output changes, and return to the greeter unaided. Publish the evidence and remaining hardware limits in the release acceptance record. Update direct-session capability reporting only after W4 passes and verify the selector and doctor describe the accepted scope accurately. Keep the separate X11 entry available. Each accepted implementation milestone increments the patch version of its changed crates. [Release matrix and staged installation](wayland-release-acceptance.md)
