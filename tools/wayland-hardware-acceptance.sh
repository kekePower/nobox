#!/usr/bin/env bash
set -euo pipefail

tool_dir=$(cd -- "$(dirname -- "$0")" && pwd -P)

usage() {
    echo "usage: $0 --inventory [DRM_SYSFS_ROOT]" >&2
    echo "       $0 --source-fingerprint" >&2
    echo "       $0 --check-lock /record/directory" >&2
    echo "       $0 --check-rollback /record/directory" >&2
    echo "       $0 --prepare-config /path/to/nobox /new/config.toml" >&2
    echo "       NOBOX_WAYLAND_HARDWARE_ACCEPTANCE=disposable-vt $0 /path/to/nobox /path/to/nobox-wayland-probe /new/record/directory" >&2
    exit 2
}

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

prepare_config() {
    local nobox_binary=$1
    local config_file=$2
    local disabled_count

    "$nobox_binary" --backend wayland print-default >"$config_file"
    disabled_count=$(grep -c '^xwayland = false$' "$config_file" || true)
    [[ "$disabled_count" -eq 1 ]] || \
        fail "default configuration did not contain exactly one disabled XWayland setting"
    sed -i 's/^xwayland = false$/xwayland = true/' "$config_file"
    "$nobox_binary" --backend wayland --config "$config_file" check >/dev/null
}

hardware_inventory() {
    local drm_root=${1:-/sys/class/drm}
    local card card_name device_path slot description vendor device driver
    local status_file status connector
    local gpu_count=0
    local connector_count=0

    for card in "$drm_root"/card[0-9]*; do
        [[ -e "$card" ]] || continue
        card_name=${card##*/}
        [[ "$card_name" =~ ^card[0-9]+$ && -e "$card/device" ]] || continue
        device_path=$(readlink -f -- "$card/device") || continue
        slot=${device_path##*/}
        description=
        if [[ "$drm_root" == /sys/class/drm ]] && command -v lspci >/dev/null 2>&1; then
            description=$(lspci -D -s "$slot" 2>/dev/null | head -n 1 || true)
        fi
        if [[ -z "$description" ]]; then
            vendor=$(sed -n '1p' "$card/device/vendor" 2>/dev/null || true)
            device=$(sed -n '1p' "$card/device/device" 2>/dev/null || true)
            description="$slot vendor=${vendor:-unknown} device=${device:-unknown}"
        fi
        driver=unknown
        if [[ -L "$card/device/driver" ]]; then
            driver=$(basename "$(readlink -f -- "$card/device/driver")")
        fi
        printf -- '- GPU: %s (%s driver=%s)\n' "$card_name" "$description" "$driver"
        gpu_count=$((gpu_count + 1))
    done

    for status_file in "$drm_root"/card[0-9]*-*/status; do
        [[ -r "$status_file" ]] || continue
        status=$(sed -n '1p' "$status_file")
        [[ "$status" == connected ]] || continue
        connector=${status_file%/status}
        printf -- '- Connected connector at start: %s\n' "${connector##*/}"
        connector_count=$((connector_count + 1))
    done

    [[ "$gpu_count" -gt 0 ]] || return 1
    [[ "$connector_count" -gt 0 ]] || return 1
}

source_fingerprint() (
    set -e
    cd -- "$tool_dir/.."
    local commit diff_digest
    commit=$(git rev-parse HEAD)
    diff_digest=$(
        set -e
        {
            git diff --binary --no-ext-diff --no-textconv HEAD --
            git ls-files --others --exclude-standard -z | while IFS= read -r -d '' path; do
                git diff --binary --no-ext-diff --no-textconv --no-index -- /dev/null "$path" || [[ $? == 1 ]]
            done
        } | sha256sum
    )
    printf -- '- Source commit: %s\n- Local diff SHA-256: %s\n' "$commit" "${diff_digest%% *}"
)

if [[ ${1:-} == --source-fingerprint ]]; then
    [[ $# -eq 1 ]] || usage
    source_fingerprint
    exit 0
fi

check_rollback() {
    python3 "$tool_dir/wayland-verify-rollback.py" "$1"
}

check_lock() {
    local dir=$1 stage client before
    [[ -s "$dir/locker-ready" ]] || fail "missing locker readiness"
    for stage in locked-before-suspend locked-after-resume locked-after-locker-death; do
        grep -Fxq 'session-lock-competitor-ok finished' "$dir/$stage.txt" || fail "no lock evidence for $stage"
    done
    for client in native xterm; do
        before=$(cat -- "$dir/$client-before-lock") || fail "missing $client positive input control"
        [[ $before =~ ^[1-9][0-9]*$ ]] || fail "no positive input control for $client"
        cmp -s -- "$dir/$client-before-lock" "$dir/$client-input-count" || fail "input changed while locked for $client"
    done
    if [[ -e "$dir/suspend-before-lock-resume" || -e "$dir/suspend-after-lock-resume" ]]; then
        local first last
        first=$(cat "$dir/suspend-before-lock-resume")
        last=$(cat "$dir/suspend-after-lock-resume")
        [[ $first =~ ^[0-9]+$ && $last =~ ^[0-9]+$ ]] && (( 10#$last > 10#$first )) || fail "kernel suspend counter did not advance while locked"
    fi
}

if [[ ${1:-} == --check-lock ]]; then
    [[ $# -eq 2 ]] || usage
    check_lock "$2"
    exit 0
fi

if [[ ${1:-} == --check-rollback ]]; then
    [[ $# -eq 2 ]] || usage
    check_rollback "$2"
    exit 0
fi

if [[ ${1:-} == --inventory ]]; then
    [[ $# -le 2 ]] || usage
    hardware_inventory "${2:-/sys/class/drm}" || fail "could not identify a DRM GPU and connected connector"
    exit 0
fi

if [[ ${1:-} == --prepare-config ]]; then
    [[ $# -eq 3 ]] || usage
    [[ -x "$2" ]] || fail "nobox binary is not executable: $2"
    [[ ! -e "$3" ]] || fail "refusing to replace existing configuration: $3"
    prepare_config "$2" "$3"
    exit 0
fi

nobox_binary=${1:-}
probe_binary=${2:-}
record_dir=${3:-}
[[ -n "$nobox_binary" && -n "$probe_binary" && -n "$record_dir" ]] || usage
[[ -x "$nobox_binary" ]] || fail "nobox binary is not executable: $nobox_binary"
[[ -x "$probe_binary" ]] || fail "probe binary is not executable: $probe_binary"
[[ ${NOBOX_WAYLAND_HARDWARE_ACCEPTANCE:-} == disposable-vt ]] || fail "explicit disposable-VT acknowledgement is missing"
[[ -z ${DISPLAY:-} && -z ${WAYLAND_DISPLAY:-} ]] || fail "refusing to claim DRM from inside a graphical session"
[[ -n ${XDG_SESSION_ID:-} ]] || fail "XDG_SESSION_ID is required for the safety check"
command -v python3 >/dev/null 2>&1 || fail "python3 is required for rollback verification"
command -v loginctl >/dev/null 2>&1 || fail "loginctl is required"
command -v pgrep >/dev/null 2>&1 || fail "pgrep is required"
command -v timeout >/dev/null 2>&1 || fail "timeout is required"
command -v xdpyinfo >/dev/null 2>&1 || fail "xdpyinfo is required"
command -v xprop >/dev/null 2>&1 || fail "xprop is required"
command -v xterm >/dev/null 2>&1 || fail "xterm is required"
locker_binary=${NOBOX_W4_SWAYLOCK:-swaylock}
locker_binary=$(command -v "$locker_binary") || fail "swaylock with --ready-fd is required"
for dep in alacritty glmark2-es2-wayland; do
    command -v "$dep" >/dev/null || fail "$dep is required"
done
[[ ! -e "$record_dir" ]] || fail "record directory already exists: $record_dir"

session_properties=$(loginctl show-session "$XDG_SESSION_ID" \
    -p Active -p Type -p Class -p Remote -p Seat -p VTNr)
property() {
    sed -n "s/^$1=//p" <<<"$session_properties"
}
[[ $(property Active) == yes ]] || fail "the logind session is not active"
[[ $(property Type) == tty ]] || fail "the logind session is not a TTY"
[[ $(property Class) == user ]] || fail "the logind session is not a user session"
[[ $(property Remote) == no ]] || fail "remote sessions cannot perform this acceptance"
[[ -n $(property Seat) ]] || fail "the TTY has no logind seat"
[[ $(property VTNr) =~ ^[1-9][0-9]*$ ]] || fail "the TTY has no graphical VT number"
[[ -n ${XDG_RUNTIME_DIR:-} && -d ${XDG_RUNTIME_DIR:-} ]] || fail "XDG_RUNTIME_DIR is unavailable"

# Calculate before creating the record, which may itself be inside the checkout.
umask 077
source_identity=$(source_fingerprint)
mkdir -p -- "$(dirname -- "$record_dir")"
mkdir -- "$record_dir"
record_dir=$(realpath -- "$record_dir")
config_file="$record_dir/config.toml"
session_file="$record_dir/session.toml"
compositor_log="$record_dir/compositor.log"
record_file="$record_dir/record.md"
prepare_config "$nobox_binary" "$config_file"

cat >"$record_file" <<EOF
# Nobox W4 hardware acceptance

- Date: $(date --iso-8601=seconds)
- Host: $(hostname)
- Kernel: $(uname -srmo)
- Nobox: $("$nobox_binary" --backend wayland --version)
$source_identity
- Session: $XDG_SESSION_ID, seat $(property Seat), VT $(property VTNr)
- Result: IN PROGRESS

EOF
sha256sum -- "$tool_dir/../Cargo.lock" "$nobox_binary" "$probe_binary" >"$record_dir/sha256sums.txt"
printf '%s\n' "$session_properties" >"$record_dir/logind-session.txt"
hardware_inventory >"$record_dir/drm-hardware.txt" || \
    fail "could not identify a DRM GPU and connected connector"
[[ $(grep -c "Connected connector at start:" "$record_dir/drm-hardware.txt") -ge 2 ]] || fail "two connected physical outputs are required"
cat "$record_dir/drm-hardware.txt" >>"$record_file"
printf '\n' >>"$record_file"

# Scope socket discovery, including --exit, to this disposable run.
XDG_RUNTIME_DIR=$(mktemp -d "$XDG_RUNTIME_DIR/w4-XXXXXXXX")
export XDG_RUNTIME_DIR
locker_pid=
compositor_pid=
accelerated_pid=
xterm_pid=
terminate_child() {
    local pid=$1
    [[ -n $pid ]] && kill -0 "$pid" 2>/dev/null || return 0
    kill -TERM "$pid" 2>/dev/null || true
    for _ in {1..50}; do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.1
    done
    if kill -0 "$pid" 2>/dev/null; then kill -KILL "$pid" 2>/dev/null || true; fi
    wait "$pid" 2>/dev/null || true
}

cleanup() {
    terminate_child "$locker_pid"
    terminate_child "$xterm_pid"
    terminate_child "$accelerated_pid"
    if [[ -n "$compositor_pid" ]] && kill -0 "$compositor_pid" 2>/dev/null; then
        timeout 5 "$nobox_binary" --backend wayland --exit >/dev/null 2>&1 || true
        terminate_child "$compositor_pid"
    fi
    rm -rf -- "$XDG_RUNTIME_DIR"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

run_probe() {
    env -u DISPLAY XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" WAYLAND_DISPLAY="$socket_name" \
        timeout 20 "$probe_binary" "$@"
}

snapshot_outputs() {
    local label=$1
    run_probe --outputs | tee "$record_dir/outputs-$label.txt"
}

output_names() { awk '/^output / { print $3 }' "$1" | LC_ALL=C sort; }

require_baseline_connectors() {
    diff -u <(output_names "$record_dir/outputs-baseline.txt") <(output_names "$record_dir/outputs-$1.txt") ||
        fail "expected original connectors at $1"
}

count_outputs() {
    awk '/^output / { count += 1 } END { print count + 0 }'
}

process_start_time() {
    awk '{ print $22 }' "/proc/$1/stat" 2>/dev/null || true
}

same_process_generation_is_alive() {
    local state

    state=$(awk '{ print $3 }' "/proc/$1/stat" 2>/dev/null || true)
    [[ -n "$state" && "$state" != Z && $(process_start_time "$1") == "$2" ]]
}

require_test_clients_alive() {
    local context=$1

    kill -0 "$accelerated_pid" 2>/dev/null || fail "Alacritty died $context"
    same_process_generation_is_alive "$xterm_pid" "$xterm_start_time" || \
        fail "XTerm died $context"
}

wait_for_active_seat() {
    local active
    active=$(loginctl show-session "$XDG_SESSION_ID" -p Active --value)
    if [[ $active != yes ]]; then
        echo "Return to the compositor VT for the next operation." >&2
        until [[ $active == yes ]]; do
            sleep 0.25
            active=$(loginctl show-session "$XDG_SESSION_ID" -p Active --value)
        done
    fi
}

confirm() {
    local key=$1
    local prompt=$2
    local answer=
    read -r -p "$prompt Enter PASS or describe the failure: " answer || answer="observer disconnected"
    if [[ "$answer" != PASS ]]; then
        printf -- '- INCOMPLETE: %s (%s) %s\n' "$key" "$(date --iso-8601=seconds)" "$answer" >>"$record_file"
        fail "$key was not confirmed"
    fi
    wait_for_active_seat
    printf -- '- PASS: %s\n' "$key" >>"$record_file"
}

NOBOX_CONFIG_FILE="$config_file" NOBOX_STATE_FILE="$session_file" \
    "$nobox_binary" --backend wayland doctor --tty >"$record_dir/doctor.txt"

start_compositor() {
    : >"$compositor_log"
    env -u DISPLAY -u WAYLAND_DISPLAY \
        NOBOX_CONFIG_FILE="$config_file" NOBOX_STATE_FILE="$session_file" \
        RUST_LOG=nobox_wayland=debug,nobox=info,smithay::backend::renderer::gles=info \
        "$nobox_binary" --backend wayland run --tty --no-autostart \
        >"$compositor_log" 2>&1 &
    compositor_pid=$!

    socket_name=
    for _ in $(seq 1 200); do
        socket_name=$(sed -n 's/^ready: //p' "$compositor_log" 2>/dev/null | head -n 1)
        [[ -n "$socket_name" ]] && break
        kill -0 "$compositor_pid" 2>/dev/null || break
        sleep 0.05
    done
    [[ -n "$socket_name" ]] || fail "direct compositor did not become ready; inspect $compositor_log"

    [[ -S "$XDG_RUNTIME_DIR/$socket_name" ]] || fail "missing Wayland socket"
}

start_compositor
backend_path=$(readlink -- "/proc/$compositor_pid/exe")
backend_digest=$(sha256sum "/proc/$compositor_pid/exe")
printf '%s  %s\n' "${backend_digest%% *}" "$backend_path" >>"$record_dir/sha256sums.txt"
grep -F 'GL Renderer:' "$compositor_log" >"$record_dir/renderer.txt" || fail "missing compositor GL renderer identity"

identify_xwayland() {
    xwayland_pid=
    for _ in $(seq 1 200); do
        if grep -Fq 'XWayland and its XWM are ready' "$compositor_log" 2>/dev/null; then
            xwayland_pid=$(pgrep -P "$compositor_pid" -x Xwayland | head -n 1 || true)
            [[ -n "$xwayland_pid" ]] && break
        fi
        kill -0 "$compositor_pid" 2>/dev/null || break
        sleep 0.05
    done
    [[ -n "$xwayland_pid" ]] || fail "compositor-owned XWayland did not become ready"
    xwayland_start_time=$(process_start_time "$xwayland_pid")
    [[ -n "$xwayland_start_time" ]] || fail "could not identify the XWayland process generation"
    printf 'socket=%s compositor=%s start=%s xwayland=%s start=%s\n' \
        "$socket_name" "$compositor_pid" "$(process_start_time "$compositor_pid")" \
        "$xwayland_pid" "$xwayland_start_time" >>"$record_dir/process-generations.txt"
}
identify_xwayland
xwayland_display=$(tr '\0' '\n' <"/proc/$xwayland_pid/cmdline" | \
    awk '/^:[0-9]+$/ { print; exit }')
[[ -n "$xwayland_display" ]] || fail "could not discover the compositor-owned XWayland display"
DISPLAY="$xwayland_display" xdpyinfo >"$record_dir/xwayland-xdpyinfo.txt"
# Both terminals acknowledge only the designated test key. The record contains counts.
input_client=(bash -c '
echo "Click here and press p to check input and repaint."
count=0
while IFS= read -r -s -n 1 key; do
    if [[ $key == p ]]; then
        ((++count))
        echo "Received p ($count)"
        printf "%d\n" "$count" >"$1"
    fi
done' w4-input)
DISPLAY="$xwayland_display" xterm -title nobox-w4-xwayland -geometry 40x10+30+40 -e "${input_client[@]}" "$record_dir/xterm-input-count" \
    >"$record_dir/xterm.txt" 2>&1 &
xterm_pid=$!
xterm_start_time=$(process_start_time "$xterm_pid")
[[ -n "$xterm_start_time" ]] || fail "could not identify the XTerm process generation"
xterm_mapped=false
for _ in $(seq 1 200); do
    client_list=$(DISPLAY="$xwayland_display" xprop -root _NET_CLIENT_LIST 2>/dev/null || true)
    for candidate in $(sed 's/.*# //' <<<"$client_list" | tr ',' ' '); do
        if DISPLAY="$xwayland_display" xprop -id "$candidate" _NET_WM_NAME WM_NAME \
            2>/dev/null | grep -Fq 'nobox-w4-xwayland'; then
            xterm_mapped=true
            break 2
        fi
    done
    kill -0 "$xterm_pid" 2>/dev/null || break
    kill -0 "$compositor_pid" 2>/dev/null || break
    sleep 0.05
done
[[ "$xterm_mapped" == true ]] || fail "XTerm did not map through compositor-owned XWayland"
printf -- '- PASS: compositor-owned XWayland mapped an X11 client\n' >>"$record_file"

run_probe | tee "$record_dir/globals.txt"
grep -Fq 'zwp_linux_dmabuf_v1 5' "$record_dir/globals.txt" || fail "linux-dmabuf v5 is absent"
baseline_outputs=$(snapshot_outputs baseline | tee /dev/tty | count_outputs)
[[ "$baseline_outputs" -ge 2 ]] || fail "W4 acceptance requires two connected outputs"
printf -- '- PASS: %s live outputs at baseline\n' "$baseline_outputs" >>"$record_file"

run_probe --shell | tee "$record_dir/shm-before-import-failure.txt"
run_probe --dmabuf-import-failure | tee "$record_dir/dmabuf-import-failure.txt"
run_probe --shell | tee "$record_dir/shm-after-import-failure.txt"
kill -0 "$compositor_pid" 2>/dev/null || fail "compositor died after rejected DMA-BUF import"
printf -- '- PASS: rejected renderer import preserved SHM service\n' >>"$record_file"

env -u DISPLAY XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" WAYLAND_DISPLAY="$socket_name" \
    timeout 90 glmark2-es2-wayland --validate >"$record_dir/glmark2.txt" 2>&1
printf -- '- PASS: glmark2-es2-wayland accelerated validation\n' >>"$record_file"

env -u DISPLAY XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" WAYLAND_DISPLAY="$socket_name" \
    alacritty -e "${input_client[@]}" "$record_dir/native-input-count" >"$record_dir/alacritty.txt" 2>&1 &
accelerated_pid=$!
sleep 2
kill -0 "$accelerated_pid" 2>/dev/null || fail "Alacritty exited before the lifecycle checks"

confirm "software cursor remained visible and tracked input" \
    "Move the pointer across both outputs and inspect the compositor cursor."
confirm "VT switch away/back preserved clients and input" \
    "Switch to another VT, wait five seconds, then return to this VT."
snapshot_outputs after-vt >/dev/null
require_baseline_connectors after-vt
run_probe --shell >"$record_dir/shm-after-vt.txt"
require_test_clients_alive "across the VT switch"

confirm "system suspend/resume preserved clients, outputs, and input" \
    "Suspend the machine through your normal trusted path, resume, and return here."
snapshot_outputs after-resume >/dev/null
require_baseline_connectors after-resume
run_probe --shell >"$record_dir/shm-after-resume.txt"
require_test_clients_alive "across suspend/resume"

echo "Edit $config_file so the two outputs use different scales and one non-normal transform."
confirm "mixed scale and transform configuration is ready to reload" \
    "Save that configuration while retaining two enabled outputs."
kill -HUP "$compositor_pid"
sleep 2
snapshot_outputs mixed-scale-transform >/dev/null
require_baseline_connectors mixed-scale-transform
confirm "mixed scale and transform rendered correctly" \
    "Inspect both outputs, pointer confinement, and client placement after reload."
cp "$config_file" "$record_dir/mixed-scale-transform-good.toml"

echo "Prepare a two-output mode combination in $config_file that the real KMS device rejects."
confirm "real KMS-rejected mode candidate is ready" \
    "Save the candidate; the script will reload it and require the backend rejection log."
cp "$config_file" "$record_dir/kms-candidate.toml"
log_bytes=$(stat -c %s -- "$compositor_log")
kill -HUP "$compositor_pid"
for _ in $(seq 1 100); do
    tail -c "+$((log_bytes + 1))" "$compositor_log" >"$record_dir/kms-reload.log"
    if grep -Fq 'KMS mode candidate failed:' "$record_dir/kms-reload.log"; then break; fi
    sleep 0.1
done
snapshot_outputs after-kms-rollback >/dev/null
check_rollback "$record_dir"
run_probe --shell >"$record_dir/shm-after-kms-rollback.txt"
confirm "real KMS rejection preserved painting and pointer input on every output" \
    "On each output, click in a client and trigger a visible change. Confirm each target responds and repaints."
cp "$record_dir/mixed-scale-transform-good.toml" "$config_file"
kill -HUP "$compositor_pid"
sleep 2
snapshot_outputs after-good-config-restore >/dev/null

hotplug_log_offset=$(stat -c %s -- "$compositor_log")
confirm "connector disappeared during interactive move/resize without losing input" \
    "Begin moving or resizing Alacritty, unplug the secondary output, then complete or cancel the operation."
sleep 2
tail -c "+$((hotplug_log_offset + 1))" "$compositor_log" >"$record_dir/hotplug-unplug.log"
hardware_inventory >"$record_dir/hardware-unplugged.txt" || fail "no surviving connected output"
remaining_outputs=$(snapshot_outputs unplugged | count_outputs)
confirm "surviving connector still repaints and accepts pointer input" \
    "On the remaining output, click a terminal and press p. Check its counter repaints."
[[ "$remaining_outputs" -ge 1 && "$remaining_outputs" -lt "$baseline_outputs" ]] ||
    fail "the output count did not decrease after unplug"
run_probe --shell >"$record_dir/shm-after-unplug.txt"
kill -0 "$compositor_pid" 2>/dev/null || fail "compositor died after output unplug"
require_test_clients_alive "after output unplug"

confirm "connector was physically replugged" \
    "Reconnect the secondary output and wait for it to light up."
replugged_outputs=0
for _ in $(seq 1 100); do
    replugged_outputs=$(snapshot_outputs replugged | count_outputs)
    [[ "$replugged_outputs" -ge "$baseline_outputs" ]] && break
    sleep 0.1
done
[[ "$replugged_outputs" -ge "$baseline_outputs" ]] || fail "the original output count did not return"
tail -c "+$((hotplug_log_offset + 1))" "$compositor_log" >"$record_dir/hotplug.log"
require_baseline_connectors replugged
run_probe --shell >"$record_dir/shm-after-replug.txt"
require_test_clients_alive "after output replug"
printf -- '- PASS: hot-unplug/replug retained a usable compositor\n' >>"$record_file"

stop_compositor() {
    timeout 10 "$nobox_binary" --backend wayland --exit
    for _ in {1..200}; do
        kill -0 "$compositor_pid" 2>/dev/null || break
        sleep 0.05
    done
    if kill -0 "$compositor_pid" 2>/dev/null; then fail "clean compositor shutdown timed out"; fi
    wait "$compositor_pid"
    compositor_pid=
    for _ in $(seq 1 100); do
        same_process_generation_is_alive "$xwayland_pid" "$xwayland_start_time" || break
        sleep 0.05
    done
    same_process_generation_is_alive "$xwayland_pid" "$xwayland_start_time" && \
        fail "clean shutdown retained the XWayland child"
    [[ ! -e "$XDG_RUNTIME_DIR/$socket_name" && ! -e "$XDG_RUNTIME_DIR/$socket_name.lock" ]] ||
        fail "clean shutdown retained the Wayland socket"
    [[ ! -d "$XDG_RUNTIME_DIR/nobox" || -z $(find "$XDG_RUNTIME_DIR/nobox" -type s -print -quit) ]] || fail "a Nobox runtime socket survived clean shutdown"
}

confirm "both ordinary clients accept input before locking" \
    "Place one terminal on each output. Click each and press p. Check both counters advance."
for client in native xterm; do
    [[ -s "$record_dir/$client-input-count" ]] || fail "no positive input control for $client"
    cp "$record_dir/$client-input-count" "$record_dir/$client-before-lock"
done
sha256sum -- "$locker_binary" >>"$record_dir/sha256sums.txt"
env -u DISPLAY WAYLAND_DISPLAY="$socket_name" "$locker_binary" --config /dev/null \
    --color 244052 --ready-fd 3 3>"$record_dir/locker-ready" >"$record_dir/locker.log" 2>&1 &
locker_pid=$!
for _ in $(seq 1 200); do
    [[ -s "$record_dir/locker-ready" ]] && break
    kill -0 "$locker_pid" 2>/dev/null || fail "swaylock exited before locking"
    sleep 0.05
done
[[ -s "$record_dir/locker-ready" ]] || fail "swaylock did not acknowledge the lock"
snapshot_lock() {
    local stage=$1
    run_probe --session-lock-competitor >"$record_dir/$stage.txt"
    snapshot_outputs "$stage" >/dev/null
    require_baseline_connectors "$stage"
}

snapshot_lock locked-before-suspend
confirm "native locker covers both outputs and intercepts input" \
    "Check the blue lock on both displays. Click over each terminal and press p then Escape. Do not enter a password."
suspend_counter=/sys/power/suspend_stats/success
if [[ -r "$suspend_counter" ]]; then cat "$suspend_counter" >"$record_dir/suspend-before-lock-resume"; fi
confirm "both outputs remained locked throughout suspend and resume" \
    "Suspend while locked. Watch both outputs from wake to the first frame. Check for any ordinary content. Click each and press p then Escape."
if [[ -f "$record_dir/suspend-before-lock-resume" ]]; then
    cat "$suspend_counter" >"$record_dir/suspend-after-lock-resume"
fi
kill -0 "$locker_pid" || fail "locker died during resume"
snapshot_lock locked-after-resume
kill -KILL "$locker_pid"
locker_status=0
wait "$locker_pid" 2>/dev/null || locker_status=$?
[[ $locker_status == 137 ]] || fail "unexpected locker exit status $locker_status"
locker_pid=
snapshot_lock locked-after-locker-death
confirm "locker death kept both outputs blank and ordinary input blocked" \
    "Verify both outputs stay black. Click over each terminal and press p. Stop if ordinary content appears."
require_test_clients_alive "through locked resume and locker death"
check_lock "$record_dir"

stop_compositor
for _ in $(seq 1 100); do
    same_process_generation_is_alive "$xterm_pid" "$xterm_start_time" || break
    sleep 0.05
done
same_process_generation_is_alive "$xterm_pid" "$xterm_start_time" && \
    fail "XTerm remained alive after XWayland shutdown"
wait "$xterm_pid" 2>/dev/null || true
xterm_pid=
terminate_child "$accelerated_pid"
accelerated_pid=
NOBOX_CONFIG_FILE="$config_file" NOBOX_STATE_FILE="$session_file" \
    "$nobox_binary" --backend wayland doctor --tty >"$record_dir/doctor-after-exit.txt"
printf -- '- PASS: clean exit removed Wayland sockets and stopped the owned XWayland generation\n' >>"$record_file"

compositor_log="$record_dir/compositor-reacquired.log"
start_compositor
identify_xwayland
snapshot_outputs reacquired >/dev/null
require_baseline_connectors reacquired
run_probe --shell >"$record_dir/shm-reacquired.txt"
env -u DISPLAY WAYLAND_DISPLAY="$socket_name" alacritty -e "${input_client[@]}" \
    "$record_dir/reacquired-input-count" >"$record_dir/alacritty-reacquired.txt" 2>&1 &
accelerated_pid=$!
confirm "fresh direct compositor reacquired both outputs and keyboard/pointer input" \
    "Click the new Alacritty on each output and press p. Check it repaints on both."
[[ -s "$record_dir/reacquired-input-count" ]] && (( $(<"$record_dir/reacquired-input-count") >= 2 )) ||
    fail "fresh terminal did not receive both test inputs"
stop_compositor

sed -i 's/- Result: IN PROGRESS/- Result: PASS/' "$record_file"
trap - EXIT INT TERM
cleanup
echo "PASS: hardware acceptance record written to $record_file"
