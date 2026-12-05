#!/usr/bin/env bash
set -euo pipefail

for dependency in Xvfb xvfb-run xauth; do
    command -v "$dependency" >/dev/null || { echo "SKIP: $dependency unavailable"; exit 77; }
done
source "$(dirname "$0")/nested-x.sh"
test_dir=$(mktemp -d)
trap 'rm -rf -- "$test_dir"' EXIT
isolate_nested_session "$test_dir"
export XDG_CONFIG_HOME="$test_dir/config"
xvfb-run -a sh -c 'export NOBOX_TEST_X11_DISPLAY="$DISPLAY"; exec "$@"' sh "$@"
