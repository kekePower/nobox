# X11 resource audit, 5 December 2026

**Status in v0.3.7.** Both reproduced Agent Seat retention cases were fixed in v0.3.6. With the revised screenshot helper, the user saw the outline at capture time and no second flash when clicking away from Kitty. [Repair and repeat measurements](#repair-and-repeat-measurements) · [Physical Kitty comparison](#physical-kitty-comparison)

**The X11 manager can retain two records per closed window while the Agent Seat is enabled, even with no companion connected.** In a release run with 32,000 short-lived windows, private dirty memory grew by 2 MiB. A separate debugger run found all 3,200 departed window IDs in both maps. Disabling the seat while windows are open provides a second way to leave stale records. Across 64,000 window lifecycles with the seat disabled throughout, private dirty memory settled below 1 MiB and manager-owned X11 resources returned to baseline.

**The original nested tests reproduced only the immediate flash.** The screenshot helper can still be flashing when focus changes immediately after capture. When focus moved three seconds later, the nested tests saw the four flash windows already destroyed and the captured frame's perimeter matching the ordinary unfocused frame.

The audit used commit `320ecbd9` (tag `v0.3.5`), `nobox-x11` 0.3.6, `nobox-screenshot` 0.3.3, Xvfb at 24-bit depth, and Linux 6.18.60. All workloads ran on separate test displays. The CMake development build and check preset passed, as did all 76 CTest cases. This is a findings-only milestone.

## Confirmed retained client records

The manager registers a client's visibility and generation as soon as it manages the client. A later pass builds a second record, called the shadow, to publish desktop changes. Cleanup of the first two records depends on finding the client in that shadow. Two workloads exposed the gap.

**Continuously enabled seat.** One persistent load client mapped 32 windows, waited for the complete client list and final focus, destroyed the windows immediately, and waited for the list to empty. At shutdown after 100 batches and two seconds of idle time, the debugger found 3,200 visibility entries, 3,200 generation entries and zero shadow entries. Adding a 50 ms hold before destroying each batch gave **0 / 0 / 0** under the same debugger. The event loop updates its shadow when the deferred queue drains. A client can complete its managed lifetime before that update.

**Disable while windows are open.** With 32 windows fully settled, the same debugger inspected the maps across a config reload. Neither experiment required a companion connection.

| Checkpoint | Managed clients | Visibility records | Generation records | Shadow entries |
|---|---:|---:|---:|---:|
| Before disabling the seat | 32 | 32 | 32 | 32 |
| After closing all clients with the seat disabled | 0 | 32 | 32 | 0 |
| After enabling and disabling the seat again | 0 | 32 | 32 | 0 |

To repeat the reload case, use an isolated display and config with the panel disabled. Start the debug manager under GDB, pass SIGHUP through, and break at `nobox_x11::WindowManager::stop_agent_seat`. Map 32 positioned windows with the performance client, wait for final focus, disable the seat and reload. Close the client process, verify that `_NET_CLIENT_LIST` is empty, enable and reload, then disable and reload again. At each breakpoint inspect `self.agent_state.visibility.length`, `self.agent_state.generations.length` and `self.agent_shadow.length`.

The close-event pass calls `forget_agent_client` while iterating departed members of the shadow. Stopping the seat clears the shadow. While the seat is off, the pass returns early, and `unmanage` has no independent cleanup for those records. Re-enabling the seat does not recover the departed IDs. Further transitions with distinct IDs can accumulate entries for the lifetime of the manager. A clean process exit can release all of them and still yield a clean Memcheck result. [X11 lifecycle](../crates/nobox-x11/src/lib.rs) · [AgentState ownership](../crates/nobox-core/src/agent.rs)

The repair should tie removal to the end of each managed client lifetime, preserve the visibility needed to deliver its last close event, and retain visibility restrictions on still-live clients across a reload. Regression cases should cover closure with the seat disabled, closure before the first shadow update, and ordinary subscribed close delivery.

Two other cleanup paths warrant review. In `capture_drawable`, a successful Composite redirect precedes fallible pixmap setup, with unredirect below that setup. In `reload_config`, a failed input-binding rollback can return before the newly allocated colors and font are released. These are source-level findings. Their incidence and retained bytes were not measured. [X11 capture and reload](../crates/nobox-x11/src/lib.rs)

## Long-session measurements

Each window-churn run used one release manager and 1,000 batches of 32 positioned clients. Each batch reached the expected EWMH client count and final focus, destroyed its windows, and drained to an empty client list before sampling. The first run reconnected the load client for every batch. The second kept one connection to generate 32,000 distinct XIDs, which also tests caches keyed by window ID. Both ran with the Agent Seat disabled. A third repeated the distinct-ID workload with the seat enabled continuously. The panel was disabled throughout.

| Workload and drained checkpoint | RSS (KiB) | Private dirty (KiB) |
|---|---:|---:|
| Reconnecting, before the first batch | 6,340 | 624 |
| Reconnecting, batch 1 / 100 / 1,000 | 6,668 / 6,700 / 6,704 | 824 / 856 / 860 |
| Distinct IDs, batch 1 / 100 / 1,000 | 6,608 / 6,640 / 6,644 | 820 / 852 / 856 |
| Distinct IDs, seat enabled, batch 1 / 100 / 1,000 | 6,908 / 7,132 / 8,956 | 940 / 1,164 / 2,988 |
| 200 alternating theme reloads, reload 1 / 100 / 200 | 6,688 / 6,792 / 6,792 | 780 / 884 / 884 |

Measurements came from the manager's `/proc/PID/smaps_rollup`, FD directory, thread directory and the X-Resource extension queried for its support window's owner. At drained checkpoints both seat-disabled runs had **9 FDs, 5 threads, 7 windows, 1 GC, 1 font, 10 cursors and 172 passive grabs**. The continuously enabled run held at 12 FDs, 7 threads, 8 windows and 176 passive grabs while its private dirty memory increased at every sampled checkpoint. The remaining reported X resource types also stayed constant. A separate release run alternated a border color and the `fixed` / `6x13` fonts and waited for each successful reload. Font and GC counts remained at one. These counts cover resources owned by the WM connection, not all server or GPU allocations.

Valgrind Memcheck 3.24.0 on the debug manager, eight batches of eight clients followed by a clean `--exit`, reported **0 bytes definitely, indirectly or possibly lost**, 36,701 bytes still reachable in 11 blocks and zero reported errors. Normal `unmanage` removes titles, icons, frame-part indices and per-client synchronization state, and destroys the parent frame. The process reaper checks launched children and removes those that exit. Incomplete startup-notification messages are bounded to 64 buffers of at most 4,096 payload bytes each. [Client and resource lifecycle](../crates/nobox-x11/src/lib.rs)

These runs exercise frequent daily operations. They cannot establish a zero leak rate over weeks of graphics-driver activity, clipboard ownership, agent captures, or every I/O failure. For a real session, compare the **same backend process** at comparable client counts over time. Take an idle baseline and repeat after closing a workload. Record the PID, start time, manager private dirty memory, swap, FDs, threads and live window count. Track Xorg, the panel and applications separately. For example, with the manager PID in `wm_pid`, this collects one read-only sample:

```sh
date -Is
ps -p "$wm_pid" -o pid,lstart,nlwp,rss,comm
awk '/^(Pss|Private_Dirty|Swap):/' "/proc/$wm_pid/smaps_rollup"
ls -1 "/proc/$wm_pid/fd" | wc -l
xprop -root _NET_CLIENT_LIST | awk '{ print gsub(/0x[[:xdigit:]]+/, "") }'
```

## Speed and footprint

Five fresh release runs per cell compared local Xvfb sessions with Openbox 3.6.1. Readiness ends with the first client managed and focused. The 50-window measurement ends when the final client is focused and the list is complete. Values are arithmetic means. To reproduce, run the following from the repository after building the release preset. Passing the backend ELF also measures the correct executable footprint.

```sh
for workload in smart positioned; do
    NOBOX_XSERVER=xvfb bash tools/performance-report.sh \
        "$PWD/build/release/cargo/release/nobox-x11" "$(command -v openbox)" 5 50 "$workload"
done
```

| Manager and placement | Ready (ms) | Manage 50 (ms) | Idle RSS (KiB) | Loaded RSS (KiB) |
|---|---:|---:|---:|---:|
| Nobox, smart | 74.7 | 23.0 | 6,810 | 7,192 |
| Openbox, smart | 92.2 | 55.1 | 27,850 | 28,366 |
| Nobox, positioned | 66.0 | 17.7 | 6,779 | 7,106 |
| Openbox, positioned | 81.5 | 50.8 | 27,768 | 28,284 |

The release backend was 5,770,032 bytes and resolved three shared objects totaling 2,792,320 bytes. The Openbox executable was 403,896 bytes and resolved 69 totaling 42,992,520 bytes. The `nobox` launcher itself is a shell script. These file sizes and resident memory measure different things. [Benchmark method](performance.md)

1. **Keep the selected icon dimensions and avoid copying unused pixels.** The WM fetches up to 65,538 CARDINALs per icon property, collects them into a temporary vector, and copies the selected ARGB pixels into a per-client vector. The backend currently inserts, replaces and removes those vectors. No production drawing path reads them. With 32 windows carrying one 256×256 icon apiece, private dirty memory rose to 9,520 and 9,532 KiB in two trials. With the same windows and no icons it measured 812 and 940 KiB. After the icon windows closed it fell to 940 and 952 KiB. The selected payloads alone account for 8 MiB. Preserve bounded parsing, deterministic selection, live updates and advertised support. The existing nested regression checks selected dimensions and deletion. [Icon implementation](../crates/nobox-x11/src/lib.rs) · [Icon regression](../tests/x11-icons.sh)
2. **Profile frame creation and title drawing before changing placement policy.** Callgrind on a debug manager, including startup, shutdown and six batches of 16 positioned windows, attributed 34.7% of inclusive instruction reads to `manage`, 5.35% to `create_frame`, 5.07% to `draw_title`, and 2.64% to `unmanage`. Inclusive costs overlap. Each frame creates 12 resize-handle windows, even for policies that leave them unmapped. Measure lazy handle creation on fixed-size or undecorated clients, including later changes that enable resizing. Remeasure a release build before assigning a speedup. [Frame creation and rendering](../crates/nobox-x11/src/lib.rs)
3. **Bound the screenshot helper's working set separately.** It currently holds the RGB capture while encoding into a second buffer and delivering feedback. A 3840×2160 RGB buffer alone is 23.7 MiB. Dropping the RGB data after encoding can shorten its lifetime, especially for clipboard delivery. Streaming file output is a separate change with partial-file and error handling to preserve. This is transient helper memory. [Screenshot delivery](../crates/nobox-screenshot/src/main.rs)

## Dependency review

| Candidate | Actual use and decision |
|---|---|
| `serde`, `serde_json`, `toml` in the X11 manifest | No direct references found in the crate's Rust targets. Candidates for removing three direct declarations after a locked build and feature comparison. Wire, config and runtime still require serialization. No runtime saving established. |
| `xkeysym` | Small call surface for key names, Num Lock and conversion to Unicode. Reimplementation would own keyboard and character tables, including non-US symbols and XF86 names. Keep. |
| `signal-hook`, `rustix` | Signal delivery and supervision use a few operations, including process signals, descriptor duplication and close-on-exec behavior. A local syscall wrapper would conflict with the safe-Rust boundary. Keep. |
| `png`, `x11rb` | Encoder configuration is short, but image encoding and protocol handling are substantial. Keep the libraries. Evaluate buffers and round trips in their callers. |
| `chrono` in the separate screenshot tool | One local timestamp format for default filenames. UTC or epoch filenames would change visible behavior. Config also uses the crate. Keep unless filename requirements change. |

The strongest footprint improvement is in the caller's icon storage. A dependency rewrite has no comparable measured payoff here. [X11 manifest](../crates/nobox-x11/Cargo.toml) · [Screenshot manifest](../crates/nobox-screenshot/Cargo.toml)

## Alt+Print, Kitty and focus loss

The helper finds the active window's outer frame, reads the root pixels there, encodes the image, and finishes output delivery. File delivery includes `sync_all`. Only then does it create four two-pixel, input-transparent, override-redirect strips on a separate X connection. They have fixed screen coordinates and stay mapped during a 400 ms sleep. Closing the connection destroys them. The helper does not subscribe to later focus changes. Slow output can delay the **first** flash. The WM's focus switcher has a separate set of indicator windows for its selected candidate. [Screenshot helper](../crates/nobox-screenshot/src/main.rs) · [WM focus indicator](../crates/nobox-x11/src/lib.rs)

| Nested experiment | Observation |
|---|---|
| Kitty 0.48.2 under software GL, Alt+Print, switch focus immediately | In one run focus had moved by 29 ms when the probe observed the outline. In another the outline was visible by 46 ms, focus moved by 206 ms, and the strips were gone by 447 ms. This reproduces a brief overlap. |
| Same Kitty, wait three seconds, activate another window | Three captures each on the installed 0.3.4 manager and current 0.3.6 manager. The four strips mapped and were destroyed before focus moved. No new map occurred and sampled perimeter pixels matched the no-capture inactive control. |
| Wait three seconds, click a second window | Sampled the captured frame's entire two-pixel perimeter for 900 ms after focus moved. All three captures matched the inactive control on every sample. Repeating with ordinary file naming and the sound launcher enabled in an audio-isolated session gave the same result. |
| Same delayed click with Picom’s XRender backend | The probe detected the initial outline on all 10,512 perimeter pixels of the 1604×1028 frame. In three repeats, every perimeter sample after the delayed click matched the inactive control. |
| Decorated and fullscreen synthetic clients under Nobox and Openbox | Compared full-screen pixels after the focus switch against the inactive no-capture control. Zero differing pixels with silent capture, outlined capture, stdout and Alt+Print. The shared fixture also checked saved bytes and destruction of all feedback windows. |

The nested tests could not establish what Kitty displayed on the physical monitor. This prompted the same-display comparison of ordinary Alt+Print and `--no-flash` below.

## Repair and repeat measurements

Nobox v0.3.6 includes `nobox-x11` 0.3.7 and `nobox-screenshot` 0.3.4. The manager now retires Agent Seat records as soon as a client leaves the managed set. If observers saw the window, the manager publishes its close before forgetting visibility and scope. A client that closes before its first shadow update also releases its launch token. Live windows retain their visibility restrictions when the seat stops.

| Same workload on Xvfb | Audit baseline | After repair |
|---|---:|---:|
| Visibility / generation / shadow entries after 3,200 short-lived windows | 3,200 / 3,200 / 0 | 0 / 0 / 0 |
| Same entries after disabling the seat, closing 32 clients and re-enabling it | 32 / 32 / 0 | 0 / 0 / 0 |
| Seat enabled, private dirty KiB after batches 1 / 100 / 1,000 (32,000 distinct windows) | 940 / 1,164 / 2,988 | 944 / 984 / 988 |
| 32 live 256×256 icons, manager private dirty KiB in two trials | 9,520 / 9,532 | 948 / 956 |
| Manager-owned X windows with 32 fixed-size clients | 487 | 103 |

The churn run ended with 12 FDs and seven threads. A separate seat-enabled debug Memcheck run completed a clean exit with zero bytes definitely, indirectly or possibly lost. Two hundred alternating theme reloads retained one font and one GC. These results cover the reproduced lifecycles.

The icon reader skips pixel payloads in the property reply and stores only selected dimensions. Frames that begin without a resize border or resize capability defer creating their 12 input windows. A live policy change can create and map all 12. Across 15 positioned, fixed-size batches per release, median management time for 32 windows was 10.82 ms before and 10.77 ms after. The measurable benefit here is the reduction in X resources. The regular five-run release benchmark averaged 22.50 ms for 50 smart-placed clients and 17.50 ms for 50 positioned clients.

The X11 manifest dropped three unused direct serialization dependencies. A locked comparison of resolved crate features found only the X11 version change. Composite capture now unredirects after pixmap setup failure. Reload attempts release provisional or superseded colors and fonts on failure.

The screenshot helper releases RGB storage after encoding and ends the delivery phase before feedback. During a 3840×2160 PNG flash, default-allocator private dirty memory remained about 28 MiB in both builds. A diagnostic repeat with glibc's mmap threshold fixed at 128 KiB measured about 28 MiB before and 4.3 MiB after. The default allocator can retain freed pages. No allocator setting is required by the release.

The nested regressions check client cleanup before shadow publication and across a seat shutdown, a failed Composite capture, XRes font counts after a failed key-grab rollback, and the transition from borderless to resizable. The Nobox/Openbox screenshot test now compares the entire inactive scene to its no-capture control after a three-second delay and focus change.

Development and release builds passed. The check preset passed 490 Rust test executions. All 77 development CTest cases passed, as did the release checks for icon updates, mouse bindings, synchronized resize and screenshot feedback.

## Physical Kitty comparison

The running desktop used Nobox 0.3.4 and the installed screenshot helper 0.3.3. On a fresh Kitty window, the user pressed Alt+Print, waited at least three seconds, then clicked another window. With the ordinary binding they saw the outline at the click. With the same binding and `--no-flash` they saw no late outline. Both trials used the same display and window.

Agent Seat trials sampled a 16×2 or 2×16 pixel patch on each of the four frame edges. With ordinary feedback, the samples showed the black-and-white outline roughly 0.2 seconds after Alt+Print. It was gone by 0.62 seconds. With feedback disabled, both repeats omitted that pattern. Agent-injected input also produced its own orange frame for about 1.5 seconds. After a click at 3.3 seconds, samples for the following second matched the gray inactive frame from the no-capture control. This held with ordinary feedback and a focus target on either monitor. The sampled pixels distinguish the normal flash from the agent highlight. They did not capture the late flash the user saw.

The candidate release build removed the `save_under` hint from the four feedback strips. The user captured a 1271×791 Kitty window with this build, waited three seconds, then clicked away. They confirmed that the outline appeared before the click and stayed gone afterward. A second capture used the unmodified 0.3.4 helper on a different, 1271×1576 Kitty window. Its timing was not established separately. The candidate result is one confirmed physical trial. It does not identify which layer of the display stack produced the original delayed repaint.

The screenshot crate advances to 0.3.5. The shared nested regression now checks the save-under attribute on every feedback window alongside its dimensions, input shape, lifetime and the delayed inactive scene. After the comparison, the original desktop configuration was restored byte for byte and reloaded.

The previous helper failed the new attribute check. Both release-build feedback tests passed under Nobox and Openbox. The development suite passed all 77 CTest cases and the check preset passed 490 Rust test executions.
