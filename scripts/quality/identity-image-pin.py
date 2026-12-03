"""Select a previously published identity image only for identical build inputs."""
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def main():
    pin = json.loads((ROOT / "infrastructure/preview-identity-image.json").read_text())
    if not re.fullmatch(r"ghcr\.io/erp4us-org/preview-keycloak@sha256:[0-9a-f]{64}", pin["image"]):
        raise ValueError("Invalid identity image reference")
    if not re.fullmatch(r"[0-9a-f]{40}", pin["source"]):
        raise ValueError("Invalid identity source revision")
    current = {}
    raw = subprocess.check_output(
        ["git", "ls-tree", "-r", "-z", "HEAD", "infrastructure/preview-identity"],
        cwd=ROOT,
    )
    for entry in raw.decode().split("\0"):
        if not entry:
            continue
        meta, path = entry.split("\t", 1)
        mode, kind, sha = meta.split()
        if kind != "blob" or mode not in {"100644", "100755"}:
            raise ValueError(f"Unexpected identity build input: {path}")
        current[path] = sha
    expected = {entry["path"]: entry["sha"] for entry in pin["files"]}
    if not expected or len(expected) != len(pin["files"]):
        raise ValueError("Empty or duplicate identity build inputs")
    qualified = current == expected
    print(f"qualified={str(qualified).lower()}")
    if qualified:
        print(f"image={pin['image']}")
        print(f"source={pin['source']}")


if __name__ == "__main__":
    main()
