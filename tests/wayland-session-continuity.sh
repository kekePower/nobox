#!/usr/bin/env bash
# Run under a private Xvfb. Exercise both client protocols through a panel reload.
set -euo pipefail

nobox=${1:?missing selector}
settings=${2:?missing Settings}
panel=${3:?missing panel}
for dep in cc xterm xwininfo xprop Xwayland python3; do
    command -v "$dep" >/dev/null || { echo "SKIP: $dep is required"; exit 77; }
done
source "$(dirname "$0")/nested-x.sh"
root=$(mktemp -d)
children=()
cleanup() {
    for pid in "${children[@]}"; do kill "$pid" 2>/dev/null || true; done
    for pid in "${children[@]}"; do wait "$pid" 2>/dev/null || true; done
    rm -rf -- "$root"
}
trap cleanup EXIT
isolate_nested_session "$root"
if ! cc "$(dirname "$0")/press-key.c" -lX11 -lXtst -o "$root/key"; then
    echo "SKIP: XTest development files are required"
    exit 77
fi
export XDG_CONFIG_HOME="$root/config" XDG_CACHE_HOME="$root/cache"
export NOBOX_CONFIG_FILE="$root/nobox.toml" NOBOX_STATE_FILE="$root/session.toml"
mkdir -p "$XDG_CONFIG_HOME/gtk-4.0"
# A local animation exercises Settings' own presentation objects.
cat >"$XDG_CONFIG_HOME/gtk-4.0/gtk.css" <<'CSS'
@keyframes pulse { from { opacity: 0.6; } to { opacity: 1; } }
label { animation: pulse 1s linear infinite alternate; }
CSS
cat >"$NOBOX_CONFIG_FILE" <<'TOML'
[wayland]
xwayland = true
[panel]
enabled = true
[workspaces]
names = ["one", "two"]
[keyboard]
inherit_defaults = false
[[keyboard.bindings]]
key = "W-Right"
action = { type = "move_to_next_workspace", follow = true }
TOML
export NOBOX_PANEL_EXECUTABLE="$root/panel" PANEL_FIXTURE="$panel" FAIL_MARKER="$root/fail"
cat >"$root/panel" <<'PANEL'
#!/bin/sh
[ ! -e "$FAIL_MARKER" ] || exit 1
exec "$PANEL_FIXTURE" "$@"
PANEL
chmod 700 "$root/panel"
"$nobox" --backend wayland run --nested-x11 --no-autostart >"$root/wm.log" 2>&1 &
wm=$!
children+=("$wm")
for _ in {1..120}; do
    grep -Fq 'XWayland and its XWM are ready' "$root/wm.log" && grep -q '^ready: ' "$root/wm.log" && break
    sleep 0.1
done
socket=$(sed -n 's/^ready: //p' "$root/wm.log" | head -1)
test -n "$socket"
xwpid=$(pgrep -P "$wm" -x Xwayland)
xd=$(tr '\0' '\n' <"/proc/$xwpid/cmdline" | awk '/^:[0-9]+$/ {print; exit}')
test -n "$xd"
DISPLAY="$xd" xterm -title m3-xterm -e cat >"$root/xterm.log" 2>&1 &
children+=("$!")
for _ in {1..100}; do
    DISPLAY="$xd" xwininfo -name m3-xterm >"$root/xid" 2>/dev/null && break
    sleep 0.1
done
xid=$(awk '/Window id/ {print $4}' "$root/xid")
test -n "$xid"
env -u DISPLAY WAYLAND_DISPLAY="$socket" WAYLAND_DEBUG=client GDK_BACKEND=wayland \
    "$settings" --config "$NOBOX_CONFIG_FILE" >"$root/settings.log" 2>&1 &
settings_pid=$!
children+=("$settings_pid")
for _ in {1..160}; do
    kill -0 "$settings_pid"
    count=$(grep -Ec 'wp_presentation_feedback[#@][0-9]+\.presented\(' "$root/settings.log" || true)
    if ((count >= 300)); then break; fi
    sleep 0.15
done
if ((count < 300)); then echo "Settings completed only $count presentation requests" >&2; exit 1; fi
cc "$(dirname "$0")/set-input-focus.c" -lX11 -o "$root/focus"
host_window=
for win in $(xwininfo -root -children | awk '$1 ~ /^0x/ {print $1}'); do
    if [[ $(xprop -id "$win" _NET_WM_PID) == *" = $wm" ]]; then host_window=$win; break; fi
done
[[ -n "$host_window" ]] || { xwininfo -root -children >&2; exit 1; }
"$root/focus" "$host_window"
"$root/key" Right
panel_pid() { sed -n 's/.*started optional panel pid=\([0-9]*\).*/\1/p' "$root/wm.log" | tail -1; }
first=$(panel_pid)
test -n "$first"
touch "$FAIL_MARKER"
kill -HUP "$wm"
for _ in {1..80}; do grep -q 'retaining previous panel' "$root/wm.log" && break; sleep 0.1; done
grep -q 'retaining previous panel' "$root/wm.log"
kill -0 "$first"
rm -- "$FAIL_MARKER"
kill -HUP "$wm"
for _ in {1..80}; do [[ $(panel_pid) != "$first" ]] && break; sleep 0.1; done
replacement=$(panel_pid)
[[ $replacement != "$first" ]]
kill -0 "$replacement" "$settings_pid"
DISPLAY="$xd" xwininfo -id "$xid" >/dev/null
"$nobox" --backend wayland --exit
wait "$wm"
python3 - "$NOBOX_STATE_FILE" <<'PY'
import sys
import tomllib

with open(sys.argv[1], "rb") as source:
    snapshot = tomllib.load(source)
clients = snapshot["clients"]
assert snapshot["current_workspace"] == 1, snapshot
assert len(clients) == 2, clients
terminal = next(c for c in clients if c["identity"]["title"] == "m3-xterm")
native = next(c for c in clients if c["identity"]["application_id"] == "nobox-settings")
assert terminal["workspace"] == 0 and not terminal["focused"], terminal
assert native["workspace"] == 1 and native["focused"], native
PY
echo "Settings completed $count presentation requests. Both clients retained their workspace and focus state across panel failure and replacement."
