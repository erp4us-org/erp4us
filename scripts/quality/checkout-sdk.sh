#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    printf '%s\n' 'Usage (from the backend workspace root): sh scripts/quality/checkout-sdk.sh <directory>' >&2
    exit 2
fi

url=https://github.com/erp4us-org/erp4us-sdk
revision=$(python3 - "$url" <<'PY'
import re
import sys
import tomllib

with open("Cargo.toml", "rb") as manifest:
    dependencies = tomllib.load(manifest)["workspace"]["dependencies"]
identity, messaging = (dependencies[name] for name in ("erp4us-identity", "erp4us-messaging"))
revision = identity.get("rev", "")
if not re.fullmatch(r"[a-f0-9]{40}", revision) or any(
    dependency.get("git") != sys.argv[1] or dependency.get("rev") != revision
    for dependency in (identity, messaging)
):
    raise SystemExit("Both SDK crates must use the same full revision from the public SDK repository")
print(revision)
PY
)

mkdir -- "$1"
git init --quiet "$1"
GIT_TERMINAL_PROMPT=0 git -C "$1" -c credential.helper= fetch --quiet --depth 1 "$url" "$revision"
git -C "$1" checkout --quiet --detach "$revision"
