#!/usr/bin/env bash
set -euo pipefail

usage="usage: staged-install.sh CMAKE BUILD_DIR SOURCE_DIR X11_ENABLED WAYLAND_ENABLED WAYLAND_PROBE WAYLAND_SHELL SETTINGS_ENABLED"
cmake_binary=${1:?$usage}
build_dir=${2:?$usage}
source_dir=${3:?$usage}
x11_enabled=${4:?$usage}
wayland_enabled=${5:?$usage}
wayland_probe=${6:-}
wayland_shell=${7:-}
settings_enabled=${8:?$usage}

test_dir=$(mktemp -d)
cleanup() {
    find "$test_dir" -type f -delete 2>/dev/null || true
    find "$test_dir" -depth -type d -empty -delete 2>/dev/null || true
}
trap cleanup EXIT INT TERM

prefix="$test_dir/prefix"
"$cmake_binary" --install "$build_dir" --prefix "$prefix" \
    >"$test_dir/install.log"

test -x "$prefix/bin/nobox"
test -x "$prefix/bin/nobox-screenshot"
if [[ $settings_enabled == 1 ]]; then
    test -x "$prefix/bin/nobox-settings"
    test -f "$prefix/share/applications/nobox-settings.desktop"
else
    test ! -e "$prefix/bin/nobox-settings"
    test ! -e "$prefix/share/applications/nobox-settings.desktop"
fi
test ! -e "$prefix/bin/nobox-x11"
test -f "$prefix/share/doc/nobox/examples/config.toml"
test -f "$prefix/share/doc/nobox/README.md"
test -f "$prefix/share/doc/nobox/nobox-screenshot.md"
test -f "$prefix/share/doc/nobox/CHANGELOG.md"
test -f "$prefix/share/doc/nobox/LICENSE"
test -f "$prefix/share/doc/nobox/configuration.md"
test -f "$prefix/share/doc/nobox/troubleshooting.md"
test -f "$prefix/share/doc/nobox/usage.md"
test ! -e "$prefix/share/doc/nobox/architecture.md"
test ! -e "$prefix/share/doc/nobox/release-v0.3.0.md"
test ! -e "$prefix/share/doc/nobox/wayland-roadmap.md"

if [[ ${x11_enabled,,} == on || ${x11_enabled} == 1 || \
      ${x11_enabled,,} == true ]]; then
    test -x "$prefix/libexec/nobox/nobox-x11"
    test -f "$prefix/share/xsessions/nobox.desktop"
    grep -Fxq "Exec=$prefix/bin/nobox --x11-session" "$prefix/share/xsessions/nobox.desktop"
    grep -Fxq "TryExec=$prefix/bin/nobox" "$prefix/share/xsessions/nobox.desktop"
    NOBOX_XSERVER="${NOBOX_XSERVER:-}" \
        bash "$source_dir/tests/x11-smoke.sh" "$prefix/bin/nobox"
    bash "$source_dir/tests/x11-session-entry.sh" \
        "$prefix/share/xsessions/nobox.desktop" "$source_dir"
else
    test ! -e "$prefix/libexec/nobox/nobox-x11"
    test ! -e "$prefix/share/xsessions/nobox.desktop"
fi

if [[ ${wayland_enabled,,} == on || ${wayland_enabled} == 1 || \
      ${wayland_enabled,,} == true ]]; then
    test -x "$prefix/libexec/nobox/nobox-wayland"
    test ! -e "$prefix/bin/nobox-wayland"
    test -f "$prefix/share/wayland-sessions/nobox-wayland.desktop"
    grep -Fxq 'Exec=nobox --backend wayland run --tty' \
        "$prefix/share/wayland-sessions/nobox-wayland.desktop"
    test -x "$prefix/libexec/nobox/nobox-lightdm-session-wrapper"
    test -x "$prefix/libexec/nobox/nobox-lightdm-session-setup"
    test -x "$prefix/libexec/nobox/nobox-lightdm-session-cleanup"
    test -f "$prefix/share/doc/nobox/lightdm/90-nobox-wayland.conf.example"
    bash "$source_dir/tests/lightdm-session-integration.sh" "$source_dir"
    [[ -x "$wayland_probe" ]]
    NOBOX_XSERVER="${NOBOX_XSERVER:-}" \
        bash "$source_dir/tests/wayland-managed-shell.sh" \
        "$prefix/bin/nobox" \
        "$wayland_shell" "$wayland_probe"
fi

echo "staged install layout and nested backend smoke tests passed"
