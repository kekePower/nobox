#!/usr/bin/env bash
set -euo pipefail

nobox_binary=${1:?usage: x11-scratchpad.sh /path/to/nobox}
for dependency in cc xdpyinfo xprop xwininfo; do
    if ! command -v "$dependency" >/dev/null 2>&1; then
        echo "SKIP: $dependency is required for the X11 scratchpad test"
        exit 77
    fi
done
source "$(dirname "$0")/nested-x.sh"
select_nested_x_server 800 600

test_dir=$(mktemp -d)
isolate_nested_session "$test_dir"
xserver_pid=
nobox_pid=
client_pids=()
cleanup() {
    for pid in "${client_pids[@]}"; do kill "$pid" 2>/dev/null || true; done
    if [[ -n "$nobox_pid" ]]; then kill "$nobox_pid" 2>/dev/null || true; fi
    if [[ -n "$xserver_pid" ]]; then kill "$xserver_pid" 2>/dev/null || true; fi
    rm -rf -- "$test_dir"
}
trap cleanup EXIT INT TERM

source_dir=$(dirname "$0")
cc "$source_dir/presentation-client.c" -o "$test_dir/presentation-client" -lX11
cc "$source_dir/set-input-focus.c" -o "$test_dir/set-input-focus" -lX11
if ! cc "$source_dir/press-key.c" -o "$test_dir/press-key" -lX11 -lXtst; then
    echo "SKIP: XTest development libraries are required for scratchpad tests"
    exit 77
fi

cat >"$test_dir/launch-pad.sh" <<EOF
#!/usr/bin/env bash
exec "$test_dir/presentation-client" --title "scratch-pad" >"$test_dir/pad.window" 2>"$test_dir/pad.log"
EOF
chmod +x "$test_dir/launch-pad.sh"

cat >"$test_dir/config.toml" <<EOF
[focus]
focus_new = true
raise_on_focus = false

[workspaces]
names = ["one", "two"]

[[scratchpads]]
name = "pad"
command = "$test_dir/launch-pad.sh"
match = { class = "NoboxTest", title = "scratch-pad" }
width = "50%"
height = "50%"

[[keyboard.bindings]]
key = "W-F1"
action = { type = "toggle_scratchpad", name = "pad" }

[[keyboard.bindings]]
key = "W-F2"
action = { type = "next_workspace" }
EOF

display=
for number in $(seq 711 730); do
    if ! DISPLAY=":$number" xdpyinfo >/dev/null 2>&1; then
        display=":$number"
        break
    fi
done
if [[ -z "$display" ]]; then
    echo "no unused nested X11 display found" >&2
    exit 1
fi

"${x_server[@]}" "$display" "${x_server_args[@]}" >"$test_dir/xserver.log" 2>&1 &
xserver_pid=$!
for _ in $(seq 1 50); do
    if DISPLAY="$display" xdpyinfo >/dev/null 2>&1; then break; fi
    sleep 0.1
done

DISPLAY="$display" NOBOX_CONFIG_FILE="$test_dir/config.toml" \
    "$nobox_binary" run --no-autostart >"$test_dir/nobox.log" 2>&1 &
nobox_pid=$!
for _ in $(seq 1 50); do
    if DISPLAY="$display" xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null |
        grep -q 'window id'; then break; fi
    sleep 0.1
done
if ! DISPLAY="$display" xprop -root _NET_SUPPORTING_WM_CHECK 2>/dev/null |
    grep -q 'window id'; then
    echo "nobox did not claim the nested X11 display" >&2
    tail -n 100 "$test_dir/nobox.log" >&2 || true
    exit 1
fi

press() {
    DISPLAY="$display" "$test_dir/press-key" "$1"
}

wait_for_state() {
    local window=$1
    local state=$2
    local expected=$3
    local observed=
    for _ in $(seq 1 50); do
        observed=$(DISPLAY="$display" xprop -id "$window" _NET_WM_STATE 2>&1 || true)
        if [[ "$expected" == yes && "$observed" == *"$state"* ]] ||
            [[ "$expected" == no && "$observed" != *"$state"* ]]; then return 0; fi
        sleep 0.05
    done
    echo "$window state was $observed; expected $state=$expected" >&2
    return 1
}

wait_for_workspace() {
    local window=$1
    local expected=$2
    local observed=
    for _ in $(seq 1 50); do
        observed=$(DISPLAY="$display" xprop -id "$window" _NET_WM_DESKTOP)
        if grep -q "= $expected" <<<"$observed"; then return 0; fi
        sleep 0.05
    done
    echo "$window workspace was $observed, expected $expected" >&2
    return 1
}

wait_for_active() {
    local expected=${1#0x}
    local observed=
    for _ in $(seq 1 50); do
        observed=$(DISPLAY="$display" xprop -root _NET_ACTIVE_WINDOW 2>&1 || true)
        if grep -qi "window id # 0x$expected" <<<"$observed"; then return 0; fi
        sleep 0.05
    done
    echo "active window was $observed, expected $1" >&2
    return 1
}

# Launch a normal background window on workspace 1.
DISPLAY="$display" "$test_dir/presentation-client" --title "background" \
    >"$test_dir/bg.window" 2>"$test_dir/bg.log" &
client_pids+=("$!")
bg_window=
for _ in $(seq 1 50); do
    bg_window=$(awk 'NR == 1 { print; exit }' "$test_dir/bg.window" 2>/dev/null || true)
    if [[ -n "$bg_window" ]] && DISPLAY="$display" xprop -root _NET_CLIENT_LIST |
        grep -qi "$bg_window"; then break; fi
    sleep 0.05
done
[[ -n "$bg_window" ]]
wait_for_active "$bg_window"

# 1. Press W-F1 to launch the scratchpad on demand.
press "F1"
pad_window=
for _ in $(seq 1 80); do
    pad_window=$(awk 'NR == 1 { print; exit }' "$test_dir/pad.window" 2>/dev/null || true)
    if [[ -n "$pad_window" ]] && DISPLAY="$display" xprop -root _NET_CLIENT_LIST |
        grep -qi "$pad_window"; then break; fi
    sleep 0.05
done
[[ -n "$pad_window" ]]
wait_for_active "$pad_window"
wait_for_state "$pad_window" _NET_WM_STATE_ABOVE yes
wait_for_state "$pad_window" _NET_WM_STATE_HIDDEN no

# Verify geometry was resized to 50% of 800x600 outer size (content width <= 400).
pad_width=$(DISPLAY="$display" xwininfo -id "$pad_window" | awk '/Width:/ { print $2 }')
if ((pad_width < 380 || pad_width > 400)); then
    echo "expected scratchpad width near 400px (50% of 800), got $pad_width" >&2
    exit 1
fi

# 2. Focus background while scratchpad is open; pressing W-F1 focuses scratchpad instead of hiding it.
DISPLAY="$display" "$test_dir/set-input-focus" "$bg_window"
wait_for_active "$bg_window"
press "F1"
wait_for_active "$pad_window"
wait_for_state "$pad_window" _NET_WM_STATE_HIDDEN no

# 3. Rename the scratchpad window title; pressing W-F1 still dismisses the bound window and restores focus to background.
DISPLAY="$display" xprop -id "$pad_window" -f WM_NAME 8s -set WM_NAME "renamed-by-shell"
press "F1"
wait_for_state "$pad_window" _NET_WM_STATE_HIDDEN yes
wait_for_active "$bg_window"

# 4. Switch to workspace 2 and press W-F1; scratchpad moves to workspace 2, uniconifies, and takes focus.
press "F2"
for _ in $(seq 1 50); do
    if DISPLAY="$display" xprop -root _NET_CURRENT_DESKTOP | grep -q "= 1"; then break; fi
    sleep 0.05
done
press "F1"
wait_for_workspace "$pad_window" 1
wait_for_state "$pad_window" _NET_WM_STATE_HIDDEN no
wait_for_active "$pad_window"

# 5. Dismiss on workspace 2.
press "F1"
wait_for_state "$pad_window" _NET_WM_STATE_HIDDEN yes
