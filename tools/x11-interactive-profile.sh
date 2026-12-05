#!/usr/bin/env bash
# Run only on a fresh, disposable X server. The first argument is the profile.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
scratch=$(mktemp -d)
server_pid=
cleanup() {
    if [[ -n "$server_pid" ]]; then
        kill "$server_pid" 2>/dev/null || true
        wait "$server_pid" 2>/dev/null || true
    fi
    rm -r -- "$scratch"
}
trap cleanup EXIT
source "$root/tests/nested-x.sh"
isolate_nested_session "$scratch"
export XDG_CONFIG_HOME="$scratch/config" XDG_DATA_HOME="$scratch/data"
export NOBOX_CONFIG_FILE="$scratch/profile.toml" RUST_LOG=warn
export NOBOX_PROFILE_BIN="${NOBOX_PROFILE_BIN:-$root/build/release/cargo/release}"
[[ -x "$NOBOX_PROFILE_BIN/nobox-x11" ]] || { echo "Build the release preset first" >&2; exit 1; }
export PATH="$NOBOX_PROFILE_BIN:$PATH"
unset AGENT_SEAT_SOCKET
export XAUTHORITY="$scratch/Xauthority"
touch "$XAUTHORITY"
cookie=$(mcookie)
xauth -q source - <<< "add :0 MIT-MAGIC-COOKIE-1 $cookie"
coproc PROFILE_XVFB { exec Xvfb -displayfd 1 -screen 0 1280x800x24 -noreset -nolisten tcp -auth "$XAUTHORITY" 2>"$scratch/xserver.log"; }
server_pid=$PROFILE_XVFB_PID
if ! read -r -t 10 number <&"${PROFILE_XVFB[0]}"; then
    cat "$scratch/xserver.log" >&2
    exit 1
fi
[[ "$number" =~ ^[0-9]+$ ]]
export DISPLAY=":$number" NOBOX_PROFILE_XSERVER_PID="$server_pid"
xauth -q source - <<< "add $DISPLAY MIT-MAGIC-COOKIE-1 $cookie"
python3 -s -u "$root/tools/x11-interactive-profile.py" "$@"
