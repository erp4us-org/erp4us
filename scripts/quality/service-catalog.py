"""Validate the service inventory and generate CI matrices from one catalog."""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def read_catalog(root=ROOT):
    entries = json.loads((root / "services/catalog.json").read_text())
    if not isinstance(entries, list) or not entries:
        raise ValueError("Expected a nonempty service catalog")
    names = set()
    for entry in entries:
        name = entry["service"]
        if not re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", name) or name in names:
            raise ValueError(f"Invalid or duplicate service: {name}")
        names.add(name)
        if type(entry["evidence"]) is not bool:
            raise ValueError(f"Invalid evidence policy: {name}")
        arch = entry["architectures"]
        if arch not in (["amd64"], ["amd64", "arm64"]):
            raise ValueError(f"Unsupported architectures: {name}")
        if "arm64" in arch and not entry["evidence"]:
            raise ValueError(f"ARM runtime requires image evidence: {name}")
    actual = {p.parent.name for p in (root / "services").glob("*/Dockerfile")}
    if names != actual:
        raise ValueError(f"Service catalog mismatch: missing={sorted(actual - names)}, extra={sorted(names - actual)}")
    if not any("arm64" in e["architectures"] for e in entries):
        raise ValueError("Expected at least one ARM runtime")
    return entries


def main():
    entries = read_catalog()
    if sys.argv[1:] == ["names"]:
        print("\n".join(e["service"] for e in entries))
    elif not sys.argv[1:]:
        print("compose=" + json.dumps({"include": [
            {"service": e["service"], "evidence": e["evidence"]} for e in entries
        ]}, separators=(",", ":")))
        print("arm=" + json.dumps({"include": [
            {"service": e["service"], "arch": "arm64", "runner": "ubuntu-24.04-arm"}
            for e in entries if "arm64" in e["architectures"]
        ]}, separators=(",", ":")))
    else:
        raise ValueError("Use no arguments for matrices or 'names' for the service list")


if __name__ == "__main__":
    main()
