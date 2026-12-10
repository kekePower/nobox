# Wayland dependency record

This record accompanies the
[Wayland roadmap](wayland-roadmap.md). It describes the exact dependency and
host-library boundary audited for the W9 release candidate.
Update it whenever a Smithay feature is enabled or a Wayland dependency
changes.

## Rust dependencies

`Cargo.lock` identifies Smithay 0.7.0 and applies the reviewed upstream commit
`812bd33259ff58810dadef6086d8385eeac1ca55`, which supplies the direct-runtime,
XWayland interoperability, and live modal-request APIs used throughout the
accepted milestones. This revision replaces cgmath with glam. Its nested backend uses
`winit 0.31.0-beta.2` and its XWayland integration uses `x11rb 0.13.2`.
Nobox uses `x11rb 0.14.0` directly. Keep winit at the locked beta when
refreshing dependencies because beta.4 changes its window and input APIs.
This pin also crosses Smithay's Dispatch2 transition;
Nobox retains its exact per-client resource validation before forwarding each
supported protocol/data pair. The workspace dependency disables Smithay's
default features and enables exactly:

| Feature | Current use |
| --- | --- |
| `wayland_frontend` | Wayland display, compositor/subcompositor, SHM, output, xdg-shell, seat, and socket support |
| `use_system_lib` | System `libwayland-server` rather than the Rust-only server backend |
| `desktop` | Toplevel/popup scene management and focus-aware surface lookup |
| `backend_winit` | Safe nested window/input integration for the primary renderer |
| `renderer_gl` | GLES2 client-surface and server-decoration rendering |
| `renderer_pixman` | Deterministic software fallback and forced regression path |
| `backend_session_libseat` | Safe libseat session acquisition and pause/resume notifications for the direct run path |
| `backend_udev` | Initial DRM discovery and bounded hotplug events by seat |
| `backend_libinput` | Direct keyboard/pointer device discovery and event delivery |
| `backend_drm` | KMS device, connector, CRTC, plane, and vblank lifecycle |
| `backend_gbm` | Scanout/render allocation over DRM file descriptors |
| `renderer_multi` | Smithay's safe GBM/GLES renderer manager and display/render-node fallback boundary |
| `xwayland` | Optional XWayland process, X11 socket, XWM, and XWayland-shell integration; only with `NOBOX_BUILD_XWAYLAND=ON` |
| `smithay-drm-extras 0.1.0` | MIT-licensed connector/CRTC scanner used by the explicit KMS runtime |

Smithay's `backend_x11` and Vulkan features remain disabled. The `xwayland`
feature is enabled only when `NOBOX_BUILD_XWAYLAND=ON` (the default when the
Wayland backend is built), and can still be disabled at runtime with
`[wayland].xwayland = false` (the current runtime default). The nested paths
are unchanged: safe winit transports GLES2 and the existing x11rb
path transports Pixman. W4's direct diagnostics enumerate udev, DRM render,
and input nodes and use `access(2)` permission checks without opening libseat,
device, or compositor sockets. Nobox itself remains free of `unsafe` blocks.

W3 directly uses `wayland-protocols 0.32.13` with its client, server, and
staging modules for `xdg-activation`, `ext-foreign-toplevel-list`, and
`ext-workspace-v1`. It uses `wayland-protocols-wlr 0.3.12` with client support
for the deterministic layer-shell probe; Smithay owns the corresponding server
dispatch. These additions enable no new Smithay backend or renderer feature.

Smithay's low-level EGL display and GLES renderer constructors remain unsafe in
0.7.0, so Nobox does not call them. Nested GLES2 uses Smithay's safe
`backend_winit` initialization. Direct rendering uses the safe
`GbmGlesBackend`/`GpuManager` API, which contains Smithay-owned audited unsafe
internals but does not require an unsafe Nobox call site.

The direct compositor publishes `zwp_linux_dmabuf_v1` v5 using Smithay's
default-feedback path and the actual render-node format set. It publishes
`wp_linux_drm_syncobj_manager_v1` v1 only when Smithay confirms that the DRM
device supports syncobj eventfd waits. Import work and the complete set of
queued or registered explicit-sync blockers are bounded in `nobox-wayland`;
neither protocol adds a new crate or system library dependency.

## System requirements

The W4 build requires development headers and pkg-config metadata for:

| pkg-config module/tool | Purpose |
| --- | --- |
| `wayland-server` | Native server backend selected by `use_system_lib` |
| `pixman-1` | Smithay software renderer |
| `xkbcommon` | Seat keyboard maps and state |
| `egl`, `glesv2` | Safe Smithay/winit GLES2 path |
| `libseat` | Unprivileged direct-session ownership and VT handoff |
| `libinput`, `libudev` | Direct input and seat-scoped device discovery |
| `libdrm`, `gbm` | KMS control, scanout allocation, and direct GLES rendering |
| X11 client libraries and protocol server | Nested winit/x11rb transport |
| `Xvfb` or `Xephyr`, XTEST, and `xdpyinfo` | Isolated input/render integration test |

The development host reports libseat 0.9.2, libinput 1.30.3, libudev 258,
libdrm 2.4.133, GBM/EGL 26.0.8/1.5, an ACL-accessible card/render pair, 24 input
event nodes, XWayland, and an active logind graphical seat. `nobox --backend
wayland doctor --tty` reports that same read-only inventory before the direct run path
attempts ownership.

## License review

The normal dependency closure is reproducible with:

```sh
cargo tree --package nobox-wayland --edges normal --prefix none \
  --format '{p} {l}' | sort -u
```

The v0.4.0 development lockfile gives 236 distinct records for the normal
Wayland closure on x86-64 Linux. Every package declares a license. The
Apache-2.0-only entries include winit, its platform crates and gethostname.
Smithay now uses glam under a choice of MIT or Apache-2.0.

That last fact matters because Nobox is GPL-2.0-only. The
[Free Software Foundation's compatibility guidance](https://www.gnu.org/licenses/license-compatibility.html)
considers Apache-2.0 incompatible with GPLv2 for a distributed combined
program. Nobox's supported distribution remains source-only, as the repository
guidance already requires; no binary release may be added on the strength of
this report. Before binary distribution or a licensing change is considered,
obtain a project-owner decision and qualified license review. This record is an
engineering inventory, not legal advice.

RustSec was rerun against the complete W9 `Cargo.lock` on 2026-08-16 with
`cargo-audit` 0.22.2 and the current advisory database. It initially found
`RUSTSEC-2026-0194` and `RUSTSEC-2026-0195` in `quick-xml 0.36.2` through the
AT-SPI helper. Updating the compatible `zbus_xml` lockfile dependency to 5.2.1
moved that path to patched `quick-xml 0.41.0`; the final audit reports zero
vulnerabilities.

The December 5 update removes cgmath and its two advisories. The Wayland
closure still contains the unmaintained paste procedural macro through Pixman
and ttf-parser through fontdue. The full workspace findings and remaining
AT-SPI notices are recorded in the [dependency review](crate-audit-2026-12-05.md).

## Verification commands

```sh
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
cmake -S . -B build/wayland-w0 -G Ninja \
  -DNOBOX_BUILD_X11=OFF -DNOBOX_BUILD_WAYLAND=ON
cmake --build build/wayland-w0
/usr/bin/ctest --test-dir build/wayland-w0 \
  -R '^wayland-managed-shell$' --output-on-failure
```

The CTest probe validates the managed shell's exact protocol globals, forced
GLES2 and Pixman rendering, layer-shell configure/render/unmap behavior,
serial-authorized activation, atomic workspace publication and switching,
viewport and fractional-scale rendering, per-client surface exhaustion,
clipboard/primary byte transfer and cancellation, an available native GTK4
startup smoke, malformed-client isolation, and ten clean compositor lifecycles
under Xvfb or Xephyr.
