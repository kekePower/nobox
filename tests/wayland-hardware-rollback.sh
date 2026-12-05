#!/usr/bin/env bash
set -euo pipefail

recorder=${1:?missing recorder}
record=$(mktemp -d)
trap 'rm -rf -- "$record"' EXIT
before="$record/outputs-mixed-scale-transform.txt"
after="$record/outputs-after-kms-rollback.txt"
log="$record/kms-reload.log"

cat >"$before" <<'OUTPUTS'
output id=3 name=DP-1 position=-1920,0 mode=1920x1080@59.940 transform=Normal scale=1
output id=7 name=HDMI-A-1 position=0,0 mode=2560x1600@60.000 transform=_90 scale=2
OUTPUTS
equivalent() {
    tac "$before" | sed -e 's/id=3 /id=20 /' -e 's/id=7 /id=21 /' >"$after"
}

reject() {
    if "$recorder" --check-rollback "$record"; then
        echo "accepted invalid rollback evidence: $1" >&2
        exit 1
    fi
}

equivalent
echo 'direct output reload rejected; retaining live topology error=renderer failed: KMS mode candidate failed: rejected; previous modes restored' >"$log"
"$recorder" --check-rollback "$record"
head -1 "$before" >"$after"
reject 'one surviving connector'
for change in 's/DP-1/DP-2/' 's/1920x1080/1280x720/' 's/59.940/60.000/' \
              's/-1920,0/-1280,0/' 's/Normal/Flipped/' 's/scale=1/scale=2/' \
              's/DP-1/HDMI-A-1/' 's/DP-1/global-3/' 's/Normal/unknown/'; do
    sed "$change" "$before" >"$after"
    reject "$change"
done
equivalent
sed -i 's/previous modes restored/rollback failures: restoration failed/' "$log"
reject 'identical outputs after failed rollback'
echo 'output topology reload failed: unsupported mode' >"$log"
reject 'planner rejection'
: >"$log"
reject 'no new rejection'
