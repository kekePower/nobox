#!/usr/bin/env bash
set -euo pipefail

nobox_binary=${1:?usage: x11-aero-snap.sh /path/to/nobox}
for dependency in cc xdpyinfo xprop xwininfo; do
    if ! command -v "$dependency" >/dev/null 2>&1; then
        echo "SKIP: $dependency is required for the X11 Aero-Snap test"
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
if ! cc "$source_dir/interactive-drag.c" -o "$test_dir/interactive-drag" -lX11 -lXtst; then
    echo "SKIP: XTest development libraries are required for Aero-Snap tests"
    exit 77
fi

cat >"$test_dir/config.toml" <<'EOF'
[theme]
border_width = 2
titlebar_height = 24

[mouse]
edge_snap = true
tear_off_maximize = true
EOF

display=
for number in $(seq 731 750); do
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

window_geom() {
    DISPLAY="$display" xwininfo -id "$1" | awk '
        /Absolute upper-left X:/ { x = $4 }
        /Absolute upper-left Y:/ { y = $4 }
        /Width:/ { w = $2 }
        /Height:/ { h = $2 }
        END { printf "%d %d %d %d\n", x, y, w, h }
    '
}

wait_for_maximized() {
    local window=$1
    local expected=$2
    local observed=
    for _ in $(seq 1 50); do
        observed=$(DISPLAY="$display" xprop -id "$window" _NET_WM_STATE 2>&1 || true)
        if [[ "$expected" == yes && "$observed" == *_NET_WM_STATE_MAXIMIZED_HORZ* && "$observed" == *_NET_WM_STATE_MAXIMIZED_VERT* ]] ||
            [[ "$expected" == no && "$observed" != *_NET_WM_STATE_MAXIMIZED_HORZ* && "$observed" != *_NET_WM_STATE_MAXIMIZED_VERT* ]]; then
            return 0
        fi
        sleep 0.05
    done
    echo "$window maximize state was $observed; expected maximized=$expected" >&2
    return 1
}

drag_to() {
    local window=$1
    local mode=$2
    local target_x=$3
    local target_y=$4
    read -r cur_x cur_y _ _ < <(window_geom "$window")
    local start_x=$((cur_x + 10))
    local start_y=$((cur_y + 10))
    local dx=$((target_x - start_x))
    local dy=$((target_y - start_y))
    DISPLAY="$display" "$test_dir/interactive-drag" "$window" move "$mode" "$dx" "$dy"
}

DISPLAY="$display" "$test_dir/presentation-client" --title "snap-target" \
    >"$test_dir/client.window" 2>"$test_dir/client.log" &
client_pid=$!
client_window=
for _ in $(seq 1 50); do
    client_window=$(awk 'NR == 1 { print; exit }' "$test_dir/client.window" 2>/dev/null || true)
    if [[ -n "$client_window" ]] && DISPLAY="$display" xprop -root _NET_CLIENT_LIST |
        grep -qi "$client_window"; then break; fi
    sleep 0.05
done
[[ -n "$client_window" ]]

read -r _ _ init_w init_h < <(window_geom "$client_window")
if [[ "$init_w" != 320 || "$init_h" != 160 ]]; then
    echo "unexpected initial size ${init_w}x${init_h}, expected 320x160" >&2
    exit 1
fi

# 1. Drag pointer to left edge middle (2, 300) -> left half (outer 0,0-400x600 -> content 2,26-396x572).
drag_to "$client_window" commit 2 300
read -r x y w h < <(window_geom "$client_window")
if [[ "$x,$y-${w}x${h}" != "2,26-396x572" ]]; then
    echo "left-half snap produced $x,$y-${w}x${h}, expected 2,26-396x572" >&2
    exit 1
fi

# 2. Tear off snapped window into the interior (360, 240) -> restores 320x160 size.
drag_to "$client_window" commit 360 240
read -r _ _ w h < <(window_geom "$client_window")
if [[ "$w" != 320 || "$h" != 160 ]]; then
    echo "tear-off from snap produced ${w}x${h}, expected 320x160" >&2
    exit 1
fi

# 3. Drag pointer to top-right corner (798, 2) -> top-right quarter (outer 400,0-400x300 -> content 402,26-396x272).
drag_to "$client_window" commit 798 2
read -r x y w h < <(window_geom "$client_window")
if [[ "$x,$y-${w}x${h}" != "402,26-396x272" ]]; then
    echo "top-right quarter snap produced $x,$y-${w}x${h}, expected 402,26-396x272" >&2
    exit 1
fi

# 4. Drag pointer to top-center (400, 2) -> full maximize (content 2,26-796x572 + EWMH maximized).
drag_to "$client_window" commit 400 2
wait_for_maximized "$client_window" yes
read -r x y w h < <(window_geom "$client_window")
if [[ "$x,$y-${w}x${h}" != "2,26-796x572" ]]; then
    echo "top-edge maximize produced $x,$y-${w}x${h}, expected 2,26-796x572" >&2
    exit 1
fi

# 5. Start dragging maximized window, then press Escape -> stays maximized.
drag_to "$client_window" cancel 320 260
wait_for_maximized "$client_window" yes
read -r x y w h < <(window_geom "$client_window")
if [[ "$x,$y-${w}x${h}" != "2,26-796x572" ]]; then
    echo "Escape after maximize tear-off produced $x,$y-${w}x${h}, expected 2,26-796x572" >&2
    exit 1
fi

# 6. Tear off maximized window and commit -> unmaximizes and restores 320x160 size!
drag_to "$client_window" commit 320 260
wait_for_maximized "$client_window" no
read -r _ _ w h < <(window_geom "$client_window")
if [[ "$w" != 320 || "$h" != 160 ]]; then
    echo "tear-off from maximize produced ${w}x${h}, expected 320x160" >&2
    exit 1
fi
