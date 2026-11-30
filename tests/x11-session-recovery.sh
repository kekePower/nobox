#!/usr/bin/env bash
set -euo pipefail

binary=${1:?usage: x11-session-recovery.sh NOBOX [PANEL]}
for dependency in Xvfb xprop xwininfo timeout cc; do
    command -v "$dependency" >/dev/null || exit 77
done
source "$(dirname "$0")/nested-x.sh"
dir=$(mktemp -d)
isolate_nested_session "$dir"
export NOBOX_CONFIG_FILE="$dir/config.toml"
export XDG_CONFIG_HOME="$dir/config"
server= session= client= wm=
cleanup() {
    if [[ -n $server ]]; then kill -CONT "$server" 2>/dev/null || true; fi
    if [[ -n $wm ]]; then kill -CONT "$wm" 2>/dev/null || true; fi
    for pid in "$session" "$client" "$server"; do
        if [[ -n $pid ]]; then kill "$pid" 2>/dev/null || true; fi
    done
    wait || true
    rm -rf -- "$dir"
}
trap cleanup EXIT
trap 'echo "failed at line $LINENO" >&2; tail -40 "$dir/session.log" >&2 || true' ERR
cc "$(dirname "$0")/agent-input-client.c" -o "$dir/input-client" -lX11
cc "$(dirname "$0")/selection-client.c" -o "$dir/selection-client" -lX11
for helper in press-key pointer-gesture; do
    cc "$(dirname "$0")/$helper.c" -o "$dir/$helper" -lX11 -lXtst || exit 77
done
cat >"$dir/config.toml" <<'TOML'
[[keyboard.bindings]]
key = "W-F1"
action = { type = "next_workspace" }
[[keyboard.bindings]]
key = "W-F2"
action = { type = "show_menu", menu = "root" }
[[keyboard.bindings]]
key = "W-F3"
action = { type = "restart", command = "/bin/false" }
TOML
if [[ -x ${2:-} ]]; then
    export NOBOX_PANEL_EXECUTABLE=$2
    echo -e '\n[panel]\nenabled = true' >>"$dir/config.toml"
fi
export AUTOSTART_MARKER="$dir/starts"
echo 'echo started >>"$AUTOSTART_MARKER"' >"$dir/autostart"
Xvfb -displayfd 1 -screen 0 800x600x24 >"$dir/display" 2>"$dir/server.log" &
server=$!
for _ in {1..100}; do [[ -s $dir/display ]] && break; sleep .05; done
export DISPLAY=":$(cat "$dir/display")"
"$binary" --x11-session >"$dir/session.log" 2>&1 &
session=$!
manager_pid() {
    local owner
    owner=$(xprop -root _NET_SUPPORTING_WM_CHECK | awk '/window id/ {print $NF}')
    [[ -n $owner ]] && xprop -id "$owner" _NET_WM_PID 2>/dev/null | awk '/ = / {print $NF}'
}
wait_manager() {
    local old=$1 pid
    for _ in {1..350}; do
        pid=$(manager_pid || true)
        if [[ -n $pid && $pid != "$old" ]] &&
            timeout 2 "$dir/selection-client" request WM_S0 timestamp >/dev/null; then
            wm=$pid
            return 0
        fi
        sleep .1
    done
    echo "no replacement for manager $old" >&2
    return 1
}
wait_manager ''
"$dir/input-client" recovery-client >"$dir/input" 2>&1 &
client=$!
window=
for _ in {1..100}; do
    window=$(xwininfo -root -tree | awk '/"recovery-client"/ {print $1; exit}')
    [[ -n $window ]] && break
    sleep .05
done
[[ -n $window ]]
click_client() { "$dir/pointer-gesture" "$window" 1 click 100 100 0 0; }
click_client
"$dir/press-key" --plain a
sleep .3
grep -q '^key a text a$' "$dir/input"

# Longer than all four probe intervals. The same manager must remain usable.
kill -STOP "$server"
sleep 26
kill -0 "$wm"
kill -CONT "$server"
[[ $(manager_pid) == "$wm" ]]
"$dir/press-key" F2
for _ in {1..60}; do
    menu=$(xwininfo -root -tree | awk '/nobox:menu/ {print $1; exit}')
    if [[ -n $menu ]] && xwininfo -id "$menu" | grep -q IsViewable; then break; fi
    sleep .05
done
xwininfo -id "$menu" | grep -q IsViewable
timeout 2 "$dir/selection-client" request WM_S0 timestamp >/dev/null
old_panel=
if [[ -x ${2:-} ]]; then old_panel=$(pgrep -P "$wm" -x nobox-panel); fi
kill -STOP "$wm"
wait_manager "$wm"
grep -q 'manager missed 4 selection probes' "$dir/session.log"
if [[ -n $old_panel ]]; then
    pgrep -P "$wm" -x nobox-panel >/dev/null
    [[ ! -e /proc/$old_panel/stat || $(awk '{print $3}' "/proc/$old_panel/stat") == Z ]]
fi
before=$(awk '/^button 1 at/ {n++} END {print n+0}' "$dir/input")
click_client
"$dir/press-key" --plain b
sleep .3
grep -q '^key b text b$' "$dir/input"
[[ $(grep -c '^button 1 at' "$dir/input") -gt $before ]]
"$dir/press-key" F1
sleep .3
xprop -root _NET_CURRENT_DESKTOP | grep -q '= 1$'

# Direct process loss takes the same recovery path without the probe delay.
kill -KILL "$wm"
wait_manager "$wm"
[[ $(wc -l <"$dir/starts") == 1 ]]
"$binary" --exit
wait "$session"
session= wm=

# An externally configured replacement owns the session even on failure.
"$binary" --x11-session >"$dir/handoff.log" 2>&1 &
session=$!
wait_manager ''
"$dir/press-key" F3
if wait "$session"; then
    echo "external replacement exit status was lost" >&2
    exit 1
fi
session= wm=
grep -q 'replacing nobox after clean backend shutdown' "$dir/handoff.log"
if grep -q 'recovering in' "$dir/handoff.log"; then exit 1; fi
echo "X11 session survived server stall, grabbed manager stall, and manager death"
