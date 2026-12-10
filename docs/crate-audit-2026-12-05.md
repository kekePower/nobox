# Crate and CVE review, 5 December 2026

**Baseline at v0.3.9.** RustSec and OSV returned no CVE-numbered match for the dependencies of Nobox v0.3.9 (commit `5b2bacd8`). They did identify two Rust memory-safety advisories. One has a compatible patch. Cargo also reported two yanked releases. An isolated resolution verified that three updates clear the patchable advisory and both yank warnings.

## Local v0.4.0 update

At the dependency-upgrade checkpoint, all 15 workspace packages declared version
0.4.0 and required Rust 1.92.
The lockfile contains all 17 proposed direct updates, the two yank replacements
and Jiff 1.1.0. RustSec found zero vulnerabilities, zero unsoundness notices
and zero yanked releases. OSV returned only the same five maintenance notices
across 377 registry packages and the Smithay Git revision.

| Area | Result |
|---|---|
| Time formatting | Both panel backends use the same validated Jiff formatter. An out-of-tree comparison against Chrono exercised 1,115 combinations of dates, offsets, padding and directives. All agreed, including the repeated Oslo autumn hour and dates before the Unix epoch. Screenshot filenames keep local time and their existing format. |
| Wayland | Smithay is pinned at the upstream cgmath-to-glam revision. Its touch frame markers are forwarded to each surface. The lockfile keeps its compatible winit beta.2. Smithay still resolves x11rb 0.13.2 internally alongside Nobox's direct 0.14.0. |
| Accessibility | The disposable helper uses zbus 6.6.0 for session bus discovery. AT-SPI 0.30.0 uses zbus 5.19.0 for its own connection, including PID lookups against the accessibility bus. This leaves the three maintenance notices for zbus_names and zvariant. |
| Fonts and renderer | fontdb 0.24 removes its path to ttf-parser. fontdue still needs it, and Pixman still uses paste. Both are maintenance notices. |

### Verification on Rust 1.92.0

The tests ran on x86-64 Linux with GTK 4.20.4 and libadwaita 1.8.3.
Starting from v0.3.9, each of the 14 compatible changes was applied in
sequence and followed by the affected crate's tests.

| Isolated update | Tests run after the change |
|---|---|
| rustix | Runtime |
| async-executor, futures-lite, libc | Accessibility helper after each update |
| pin-project-lite | Agent Seat |
| anyhow | Shared Nobox utilities |
| clap, signal-hook | X11 backend after each update |
| fontdue | Panel |
| serde_json | Agent wire format |
| thiserror | Core |
| toml, toml_edit | Configuration after each update |
| xcursor | Wayland backend |
| x11rb | 132 tests across the X11 backend, panel, screenshots and agent |
| fontdb | 50 panel and Wayland tests |
| gtk4 and libadwaita | 9 Settings and screenshot tests with GUI features enabled. The bindings were updated together because they share the native GTK library. |

The full workspace passed an all-features, all-targets compile on Rust 1.92.0.
The CMake development build included both backends, XWayland, both GTK
interfaces, the panel and accessibility helper. The check preset passed
formatting, Clippy with warnings denied, and 496 Rust test executions.
All-feature, all-target Clippy also passed on the workstation's Rust 1.95.0. The clock comparison used Chrono 0.4.45 only in an
external test harness. The lockfile SHA-256 at that checkpoint was
`0264bd1fedc7c6ff388810421ee71151350bcc7332f759e390ce7ef4ed12f98f`.

The final CTest run passed **78 of 78** in 502 seconds, with zero skips.
It covered installed-layout startup, nested GLES2 and Pixman rendering,
XWayland, X11 and Openbox screenshot feedback and dialogs, session recovery,
and the AT-SPI probes on both backends. The Chromium case used the locally
cached Chrome for Testing 156.0.8078.47. An earlier staged-install run missed
the nested compositor's readiness deadline during concurrent builds. The final
run passed that case in 47 seconds with the same deadline. Physical DRM/KMS
hardware was outside this run.

## v0.3.9 audit and original proposal

| Crate | Locked → proposed | Reason and affected component |
|---|---|---|
| `rustix` | 1.1.4 → **1.1.6** | An extended-attribute read can mark unwritten bytes initialized. The affected version is in the X11 WM, panel and other binaries. A source search found no direct use of the named xattr functions in Nobox. The separate transitive 0.38.44 entry is outside the affected range. [RustSec advisory](https://rustsec.org/advisories/RUSTSEC-2026-0486.html) |
| `async-executor` | 1.14.0 → **1.14.1** | The locked version is yanked. It enters the accessibility helper through `zbus`. [Registry versions](https://crates.io/crates/async-executor/versions) |
| `pin-project-lite` | 0.2.17 → **0.2.19** | The locked version is yanked and is shared by several Linux components, including the X11 WM. [Registry versions](https://crates.io/crates/pin-project-lite/versions) |

Both yanks were confirmed against crates.io. Neither registry entry supplied a yank reason. In a copy of the release, Cargo resolved all three precise updates under the existing manifests. A second audit left one unsoundness warning and seven maintenance warnings. Build and runtime verification would follow approval. For the `rustix` change, the direct regression targets are X11 panel input and clock updates, the agent socket, and session process handling.

## Remaining advisories

| Dependency | Where it enters Nobox | Decision |
|---|---|---|
| `cgmath 0.18.0` | Wayland renderer through the pinned Smithay commit | Equal-index matrix column swaps can trigger undefined behavior. No patched `cgmath` version is listed. No direct `swap_columns` call was found in the pinned Smithay source or Nobox. Upstream has replaced `cgmath` with `glam`. The specific replacement commit declares Rust 1.87, while the upstream head checked on December 5 declares 1.88. Evaluate that specific revision in a separate Wayland compatibility run. [Advisory](https://osv.dev/vulnerability/RUSTSEC-2026-0197) · [Maintenance notice](https://rustsec.org/advisories/RUSTSEC-2026-0196.html) · [Smithay change](https://github.com/Smithay/smithay/commit/812bd33259ff58810dadef6086d8385eeac1ca55) |
| `chrono 0.4.45` | Panel clocks on both backends, configuration format validation and screenshot filenames | The latest release is marked unmaintained. Evaluate a maintained replacement against existing user clock formats, local time and screenshot naming. [Maintenance notice](https://rustsec.org/advisories/RUSTSEC-2026-0543.html) |
| `ttf-parser 0.25.1` | `fontdb` and `fontdue` in the panel and Wayland crates | Updating `fontdb` to 0.24 removes one path. Even `fontdue 0.9.5` still requires `ttf-parser`. Review the two font dependencies together. [Maintenance notice](https://rustsec.org/advisories/RUSTSEC-2026-0192.html) |
| `paste 1.0.15` | Compile-time procedural macro in Smithay's Pixman dependency | Track the upstream Pixman dependency. [Maintenance notice](https://rustsec.org/advisories/RUSTSEC-2024-0436.html) |
| `zbus_names 4.3.4`, `zvariant 5.14.0`, `zvariant_derive 5.14.0` | D-Bus and AT-SPI dependencies of the isolated accessibility helper | The three standalone crates were folded into zbus 6. The helper pins zbus 5.5.0 and the current AT-SPI crate requires zbus 5. Newer 5.x versions retain these notices. Coordinate a migration with AT-SPI and the compiler floor. [Names](https://rustsec.org/advisories/RUSTSEC-2026-0371.html) · [Wire format](https://rustsec.org/advisories/RUSTSEC-2026-0370.html) · [Derive macros](https://rustsec.org/advisories/RUSTSEC-2026-0372.html) |

## Outdated direct dependencies

Of 33 distinct external direct dependency names, 17 have a newer non-yanked stable registry release. The other 16, including `chrono`, match their latest stable registry version. Smithay is counted by package version here and audited separately by its exact Git revision. The comparison uses the versions actually locked, including optional GUI dependencies. [crates.io index](https://index.crates.io/)

| Update group | Locked → available |
|---|---|
| Covered by the first update | `rustix` 1.1.4 → 1.1.6 |
| Other updates the current manifests resolve | `anyhow` 1.0.104 → 1.0.105, `clap` 4.6.5 → 4.6.10, `fontdue` 0.9.4 → 0.9.5, `futures-lite` 2.6.1 → 2.7.0, `libc` 0.2.189 → 0.2.191, `serde_json` 1.0.151 → 1.0.154, `signal-hook` 0.4.4 → 0.4.6, `thiserror` 2.0.19 → 2.0.21, `toml` 1.1.4 → 1.2.3, `toml_edit` 0.25.13 → 0.25.21, `xcursor` 0.3.11 → 0.3.12 |
| Changes to review individually | `x11rb` 0.13.2 → 0.14.0, `fontdb` 0.23.0 → 0.24.0 |
| GUI bindings | `gtk4` 0.9.7 → 0.11.5, `libadwaita` 0.7.2 → 0.9.2. GTK 0.11.5 requires Rust 1.92. For the project's Rust 1.87 floor, GTK 0.10.3 and libadwaita 0.8.1 are a candidate pair for Settings and the screenshot dialog. |
| Accessibility helper | `zbus` 5.5.0 → 6.6.0. Version 6.6.0 requires Rust 1.89. Version 5.19.0 declares Rust 1.87 and is a possible interim step after reviewing the helper's exact pin. |

A full Cargo resolution respecting the existing requirements reported 124 packages locked, including 112 version updates. It also brings in `x11rb 0.14.0` transitively alongside Nobox's direct 0.13.2. Its audit leaves precisely the same eight warnings as the three-package update. The narrower first change has the same advisory benefit with a smaller regression surface.

## Minimum Rust version

The workspace declares Rust 1.87, but Nobox already uses Rust 2024 let chains in the configuration editor, core and panel. The existing source therefore needs at least Rust 1.88. The three priority updates each declare Rust 1.65 or earlier, and Jiff 1.1.0 declares Rust 1.85. None raises that source-level lower bound. [Configuration editor](../crates/nobox-config/src/document.rs) · [Rust 1.88 release notes](https://blog.rust-lang.org/2025/06/26/Rust-1.88.0/)

For the full set of listed upgrades, use Rust 1.92 as the candidate minimum. In an isolated all-features resolution for x86-64 Linux, zbus 6.6.0 declares Rust 1.89 and GTK 0.11.5 and its GLib stack declare Rust 1.92, the highest declared requirement in the resolved graph. GTK is used by Settings and the optional screenshot dialog. This was a dependency-resolution check. Compile and test the migrated workspace with Rust 1.92.0 before promising support at that minimum. [GTK crate](https://crates.io/crates/gtk4/0.11.5) · [zbus crate](https://crates.io/crates/zbus/6.6.0)

## Scope and evidence

The release lockfile contains 387 package entries, including 371 registry entries, one pinned Git dependency and 15 workspace packages. Cargo Audit 0.22.2 scanned the full lockfile against the December 5 RustSec database, commit `7720381ba9643c278c87f0a39c94c5e129d1522d`. OSV was queried separately for every locked registry name/version and the full Smithay commit hash. It returned the same nine advisory IDs. Dependency paths were checked with all workspace features on the Linux host. The review covers Rust dependencies. System libraries such as GTK, libX11 and Mesa have separate distribution advisories. [RustSec database snapshot](https://github.com/RustSec/advisory-db/tree/7720381ba9643c278c87f0a39c94c5e129d1522d) · [OSV batch API](https://google.github.io/osv.dev/api/#tag/querybatch) · [Smithay pin rationale](wayland-dependencies.md)
