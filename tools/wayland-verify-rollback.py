"""Verify retained evidence from one W4 mode reload."""

import re
import sys
from pathlib import Path


OUTPUT = re.compile(
    r"output id=\d+ name=(?P<name>\S+) position=(?P<position>-?\d+,-?\d+) "
    r"mode=(?P<mode>[1-9]\d*x[1-9]\d*@\d+\.\d{3}) "
    r"transform=(?P<transform>Normal|_90|_180|_270|Flipped(?:90|180|270)?) "
    r"scale=(?P<scale>[1-9]\d*)"
)


def topology(path):
    outputs = {}
    for line in path.read_text().splitlines():
        match = OUTPUT.fullmatch(line)
        if not match:
            raise ValueError(f"{path.name}: incomplete output evidence: {line!r}")
        fields = match.groupdict()
        name = fields.pop("name")
        if name in outputs or re.fullmatch(r"global-\d+", name):
            raise ValueError(f"{path.name}: ambiguous connector {name}")
        outputs[name] = fields
    if len(outputs) < 2:
        raise ValueError(f"{path.name}: expected at least two named outputs")
    return outputs


def verify(record):
    before = topology(record / "outputs-mixed-scale-transform.txt")
    after = topology(record / "outputs-after-kms-rollback.txt")
    log = (record / "kms-reload.log").read_text(errors="replace")
    rejections = [line for line in log.splitlines() if "KMS mode candidate failed:" in line]
    if "rollback failures:" in log:
        raise ValueError("KMS reported a rollback failure")
    if len(rejections) != 1 or not all(
        marker in rejections[0]
        for marker in ("direct output reload rejected", "; previous modes restored")
    ):
        raise ValueError("expected one KMS rejection with successful mode restoration")
    for name in sorted(before.keys() | after.keys()):
        if before.get(name) != after.get(name):
            raise ValueError(f"{name}: expected {before.get(name)}, observed {after.get(name)}")


if __name__ == "__main__":
    try:
        verify(Path(sys.argv[1]))
    except (OSError, ValueError) as error:
        sys.exit(f"FAIL: {error}")
