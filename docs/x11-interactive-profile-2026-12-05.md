# X11 interaction, placement and resource profile, 5 December 2026

Two changes in v0.3.8 improved measured X11 workloads. The panel now wakes when input arrives. Smart placement skips duplicate candidate rectangles while retaining the first position with the lowest score. Measurements used release builds, Openbox 3.6.1 and private 1280×800 Xvfb displays on Linux 6.18.60.

## Click response

The workspace pager probe alternates between two buttons and waits for the root's desktop property to change. A deterministic spread of delays between clicks samples different phases of the old 200 ms sleep. Each row covers 100 clicks after warm-up.

| Click to workspace change | Median | p95 | p99 |
|---|---:|---:|---:|
| Previous X11 panel | 104.87 ms | 192.92 ms | 198.97 ms |
| Revised X11 panel | 0.165 ms | 0.217 ms | 0.298 ms |

The panel waits on its X connection until the next one-second refresh deadline. It checks events already buffered by X11 replies before sleeping. The refresh still updates clocks and client properties when no input arrives. The panel regression also checks that a seconds clock advances on an idle display.

For application clicks, the probe alternates between two mapped windows. Timing starts immediately before an XTest button press and ends when the probe receives the target's normal `FocusIn`. Each condition has 1,000 timed clicks after ten warm-ups. The title workload changes eight titles immediately before each click. Each map burst replaces eight positioned windows away from the click target. Background maps set `_NET_WM_USER_TIME=0`. Ordinary maps leave the hint unset.

| Workload | Nobox median / p95 / p99, ms | Openbox median / p95 / p99, ms |
|---|---:|---:|
| Idle | 0.156 / 0.192 / 0.211 | 0.100 / 0.120 / 0.155 |
| Eight title updates | 0.313 / 0.398 / 0.473 | 0.799 / 1.034 / 1.130 |
| Eight background maps | 2.708 / 3.921 / 4.836 | 3.800 / 5.230 / 5.951 |
| Eight ordinary maps | 2.974 / 4.114 / 4.603 | 4.999 / 7.023 / 8.499 |

In this run all 8,000 clicks retained keyboard focus at the verification checkpoint. A repeat through the CMake target observed one focus loss for Openbox during a background-map burst and zero for Nobox. Map trials waited for the new client IDs to appear before the final check. These timings include the probe and X server. Physical input, compositor presentation and monitor scanout require a separate measurement.

## Placement

The policy replay incrementally fills a desktop with 200 uniform windows or 64 mixed-size windows at a negative output origin. It repeats each layout with free-space centering both enabled and disabled. All 528 chosen rectangles matched the previous release byte for byte in the replay output. A second differential check matched another 8,000 rectangles over seeded layouts, including origins near both signed coordinate limits.

| Replay | Previous scores / distinct rectangles | Column obstacle comparisons before → after | Median elapsed before → after |
|---|---:|---:|---:|
| Uniform, 400 placements | 1,672,660 / 634,954 | 52,303,543 → 19,493,437 | 96.07 → 36.25 ms |
| Mixed, 128 placements | 461,646 / 437,666 | 8,751,436 → 8,265,544 | 22.98 → 16.69 ms |

A separately instrumented copy counted each scoring call, the distinct (x, y) positions within that placement, and each obstacle visited in the bounded column scorer. Timings are the medians of nine uninstrumented runs per build. Candidate positions derived from one edge can coincide with positions derived from an earlier edge. The revised search keeps the first such position on each axis and computes horizontal overlaps once per surviving column. A regression checks the entire unique corner visitation order, including ties and zero-size input.

| Release X11 end-to-end workload | Before | After |
|---|---:|---:|
| 50 smart-placed clients | 22.11 ms | 19.64 ms |
| 50 positioned clients | 17.72 ms | 19.06 ms |
| 200 smart-placed clients | 137.28 ms | 96.32 ms |
| 200 positioned clients | 73.06 ms | 72.32 ms |

Each cell is a five-run mean. Build order alternated between repetitions. The timing includes publishing the client list and applying final focus. The 200-window smart workload improved by about 30%. The positioned controls show the variation in work outside smart placement.

## Idle work

Each condition ran for 60 seconds with one resident client. The panel clock displayed seconds. The connected Agent Seat held an observe subscription. The title workload changed the client's title once per second. Per-process CPU measurements have 10 ms resolution on this host. The kernel omitted per-thread scheduler wakeup counters, so the table reports voluntary context switches summed over threads. A reported zero CPU delta means less than one measured tick may have accrued.

| Setup | Client title | WM switches | Panel switches | Xvfb switches | CPU ms after, WM / panel / Xvfb |
|---|---|---:|---:|---:|---:|
| WM | Static | 0 → 0 | — | 4 → 3 | 0 / — / 0 |
| WM | 1 update/s | 180 → 180 | — | 243 → 246 | 0 / — / 0 |
| WM + panel | Static | 60 → 60 | 660 → 419 | 424 → 425 | 0 / 0 / 20 |
| WM + panel | 1 update/s | 240 → 240 | 664 → 420 | 662 → 663 | 0 / 10 / 10 |
| WM + panel + seat | Static | 60 → 60 | 659 → 427 | 422 → 420 | 0 / 0 / 10 |
| WM + panel + seat | 1 update/s | 300 → 300 | 660 → 420 | 662 → 662 | 10 / 10 / 0 |

The panel with a static title and no seat subscription went from 660 to 419 voluntary switches per minute. CPU deltas were too small relative to the sampling resolution to establish a CPU saving.

A separate ten-second X RECORD trace counted protocol requests from the manager and panel. With the seconds clock and a static title, the panel issued 150 property reads, 40 property writes and 130 drawing requests in both builds. With a changing title, the revised panel issued 135 reads, 36 writes and 117 drawing requests in the sampled interval. The event-driven wait addresses input delay and idle polling. The 15 property reads per clock refresh are a separate opportunity to investigate caching task and desktop metadata with reliable invalidation.

## Long sessions

One mixed cycle maps 32 short-lived clients, connects a real observe-granted seat client, transfers clipboard ownership twice, captures the focused window with feedback and switches the virtual output to 800×600 and back. The panel is replaced on the first cycle and every twelfth cycle thereafter. Sampling waits for the panel handoff and a return to the same two clients. Process start times identify panel replacements.

The revised build completed 118 accelerated cycles in 108 seconds (3,776 short-lived clients). At cycles 1, 12, 24 and 118, manager private dirty memory was 1,116, 1,140, 1,180 and 1,228 KiB. Manager and panel XRes counts matched the first drained checkpoint at every subsequent sample. The final manager held 12 FDs and seven threads. The 112 KiB private-dirty increase warrants observation over longer intervals. The old build completed 120 cycles and increased by 64 KiB from its first drained sample.

A separate Memcheck run exercised the debug manager through 11 mixed cycles and a clean control-socket exit. It reported zero bytes definitely, indirectly or possibly lost, zero errors and 36,696 bytes still reachable in ten blocks. The accelerated release runs also logged nine non-fatal X11 `SendEvent` and nine `ChangeProperty` errors on windows that no longer existed, in each build.

A separate 48-hour run started on the revised, pinned release binaries at 17:32 UTC on 5 December. It waits five minutes between cycles and writes a timestamped JSON checkpoint and a rolling Markdown report. At launch the long-run result was pending. A warm-up run showed that recently copied executable pages can temporarily count as private dirty. The pinned files were synced before the measured run. Xvfb covers server resources and the panel lifecycle. GPU-driver memory and a multi-week physical session are outside this run.

## Reproduce

Build the release preset with the X11 backend, panel and agent enabled. The harness uses Linux procfs, Python 3 with python-xlib (XTEST, RECORD and X-Resource), Xvfb, xauth, mcookie, xrandr and Openbox. It creates a separate authenticated display, runtime directory and configuration. JSON samples go to standard output. Use a fresh path for the optional rolling report.

```sh
cmake --preset release
cmake --build --preset release
cmake --build build/release --target x11-focus-profile
tools/x11-interactive-profile.sh pager --samples 100
tools/x11-interactive-profile.sh traffic --seconds 10
tools/x11-interactive-profile.sh idle --seconds 60
tools/x11-interactive-profile.sh soak --hours 48 --interval 300 \
    --report run-report.md > checkpoints.jsonl

CARGO_TARGET_DIR=build/release/cargo cargo run --release --locked \
    -p nobox-core --example placement-profile
```

Pass `-- --rectangles` to the placement replay to compare exact coordinates across builds. The standard batch benchmark and its Openbox control are documented in [Performance evidence](performance.md).

## Verification

The check preset passed 491 Rust test executions. The first development CTest run passed 75 of 77 cases and skipped the Chromium accessibility probe because the configured browser was unavailable. The XWayland lifecycle case timed out transferring a drag-and-drop payload and passed on its isolated rerun. The release-build X11 panel, placement and XWayland lifecycle cases also passed.

## Panel property cache in v0.3.9

A seconds clock now advances with **zero X11 property reads**, with either one or 32 application windows open. The previous panel read five properties from the root and five more from every listed window, including its own dock. The new panel subscribes before reading a client's initial state. Workspace and focus changes refresh the corresponding root properties. A title change reads the preferred UTF-8 name and the legacy fallback from the affected window.

| Ten-second workload | Panel property reads before → after | Panel property writes before → after |
|---|---:|---:|
| One window, static | 150 → 0 | 40 → 10 |
| One window, ten title changes | 135 → 20 | 36 → 9 |
| 32 windows, static | 1,530 → 0 | 36 → 10 |
| 32 windows, ten title changes | 1,700 → 20 | 40 → 9 |

The release-build X RECORD trace began after the expected task count appeared. Each interval included nine or ten clock changes depending on its start time. All 20 reads in each revised title workload were name reads. The panel publishes its diagnostic clock when the formatted value changes and its diagnostic counts when their values change. It still paints the full panel when the seconds change.

Over a separate 20-second interval with one static window and no seat subscription, panel voluntary context switches fell from 141 to 20. With one title change per second they fell from 144 to 41. Panel CPU deltas were below the host's 10 ms measurement resolution in these samples. On the revised build, 100 workspace-pager clicks reached the published desktop selection in 0.125 ms at the median and 0.205 ms at p99.

### Memory and client lifetime

A panel needs to notice when a hidden task becomes visible. It keeps watching listed clients across workspace, type and skip-taskbar changes, then releases the subscription when a client leaves the list. It keeps at most the first 255 characters of each task title, the limit of the core X11 text request. Removing a UTF-8 title restores the legacy title.

The footprint probe listed 512 windows on a private Xvfb server, moved them to another workspace and cleared the list while keeping the windows alive. The same panel process then repeated the sequence with longer titles. Values are private dirty KiB for one release process per build. The revised executable was synced before sampling.

| 512-window workload | Visible before → after | Off-workspace before → after | Unlisted before → after |
|---|---:|---:|---:|
| 80-byte ASCII titles | 908 → 832 | 960 → 980 | 960 → 980 |
| 4,096-byte ASCII titles | 4,936 → 1,372 | 4,828 → 1,480 | 4,828 → 1,480 |

The short-title run used 20 KiB more after the windows moved off the current workspace. While the 512 windows were listed, XRes reported 513 resources of type `OTHER CLIENT` on the panel connection, up from one on the empty display. This returned to one when the list cleared. The polling baseline held one throughout.

A separate panel instance handled 128 batches of 64 windows without a restart. All 8,192 listings released their event subscriptions before the windows were destroyed. Private dirty memory measured 384 KiB after batch one and 396 KiB at batches 16, 32, 64 and 128. Each checkpoint had four open descriptors, one thread and identical XRes counts. Memcheck repeated the workload on a debug build and observed a clean exit with zero bytes definitely, indirectly or possibly lost, 548 bytes still reachable and zero errors. A mixed Nobox session also completed 90 panel/seat/clipboard/screenshot/output cycles. Manager and panel XRes counts matched their first drained sample at all 90 checkpoints. Manager private dirty memory grew by 104 KiB in this short run. The separate 48-hour run started with the pinned v0.3.8 binaries.

### Reproduce the panel measurements

Run the traffic probe against each release build. Set `NOBOX_PROFILE_BIN` to its binary directory. The JSON includes a breakdown of reads by atom. The nested regression also exercises property deletion, title fallback, task order, workspace labels, wheel cycling and client destruction. A separate Openbox 3.6.1 smoke test verified title refresh, adding and removing skip-taskbar, and task removal after window destruction.

```sh
tools/x11-interactive-profile.sh traffic --seconds 10 --clients 1
tools/x11-interactive-profile.sh traffic --seconds 10 --clients 32
tools/x11-interactive-profile.sh panel-footprint
tools/x11-interactive-profile.sh panel-churn
tools/x11-interactive-profile.sh idle --seconds 20
/usr/bin/ctest --test-dir build/release -R '^x11-panel' --output-on-failure
```

The v0.3.9 check preset passed 493 Rust test executions. The development CTest run passed 77 cases. It skipped the Chromium accessibility probe because its configured browser was unavailable. Both X11 panel cases also passed on the final debug and release builds.
