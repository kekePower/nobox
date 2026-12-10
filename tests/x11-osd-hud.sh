#!/usr/bin/env bash
set -euo pipefail

nobox_binary=${1:?usage: x11-osd-hud.sh /path/to/nobox}
for dependency in cc xdpyinfo xprop xwininfo; do
    if ! command -v "$dependency" >/dev/null 2>&1; then
        echo "SKIP: $dependency is required for the X11 OSD/HUD test"
        exit 77
    fi
done
source "$(dirname "$0")/nested-x.sh"
select_nested_x_server 800 600

test_dir=$(mktemp -d)
isolate_nested_session "$test_dir"
xserver_pid=
nobox_pid=
client_pid=
cleanup() {
    if [[ -n "$client_pid" ]]; then kill "$client_pid" 2>/dev/null || true; fi
    if [[ -n "$nobox_pid" ]]; then kill "$nobox_pid" 2>/dev/null || true; fi
    if [[ -n "$xserver_pid" ]]; then kill "$xserver_pid" 2>/dev/null || true; fi
    rm -rf -- "$test_dir"
}
trap cleanup EXIT INT TERM

source_dir=$(dirname "$0")
cc "$source_dir/presentation-client.c" -o "$test_dir/presentation-client" -lX11
if ! cc "$source_dir/press-key.c" -o "$test_dir/press-key" -lX11 -lXtst; then
    echo "SKIP: XTest development libraries are required for OSD/HUD tests"
    exit 77
fi

cat >"$test_dir/config.toml" <<'EOF'
[workspaces]
names = ["Code", "Web", "Chat"]

[keyboard]
chain_timeout_ms = 400

[osd]
key_chain = true
workspace = true
geometry = true
timeout_ms = 250

[[keyboard.bindings]]
key = "W-k f"
action = { type = "toggle_fullscreen" }

[[keyboard.bindings]]
key = "W-k n"
action = { type = "next_workspace" }

[[keyboard.bindings]]
key = "W-F2"
action = { type = "next_workspace" }
EOF

display=
for number in $(seq 751 770); do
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

osd_window=$(DISPLAY="$display" xwininfo -root -tree |
    awk '/nobox:osd/ {print $1; exit}')
if [[ -z "$osd_window" ]]; then
    echo "persistent nobox:osd window was not created" >&2
    exit 1
fi

wait_osd_map_state() {
    local expected=$1
    local observed=
    for _ in $(seq 1 50); do
        observed=$(DISPLAY="$display" xwininfo -id "$osd_window" |
            awk '/Map State:/ {print $3; exit}')
        if [[ "$observed" == "$expected" ]]; then return 0; fi
        sleep 0.05
    done
    echo "nobox:osd Map State was $observed, expected $expected" >&2
    return 1
}

# OSD starts unmapped at idle.
wait_osd_map_state IsUnMapped

# 1. Enter multi-chord key chain W-k -> Key-Chain HUD maps, then unmaps after chain_timeout_ms (400ms).
DISPLAY="$display" "$test_dir/press-key" k
wait_osd_map_state IsViewable
wait_osd_map_state IsUnMapped

# 2. Switch workspace -> Workspace OSD maps, then auto-hides after timeout_ms (250ms).
DISPLAY="$display" "$test_dir/press-key" F2
wait_osd_map_state IsViewable
wait_osd_map_state IsUnMapped
