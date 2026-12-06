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
names = ("erp4us-identity", "erp4us-messaging")
revision = dependencies[names[0]].get("rev", "")
if not re.fullmatch(r"[a-f0-9]{40}", revision) or any(
    dependencies[name].get("git") != sys.argv[1] or dependencies[name].get("rev") != revision
    for name in names
):
    raise SystemExit("Both SDK crates must use the same full revision from the public SDK repository")
with open("Cargo.lock", "rb") as lockfile:
    packages = tomllib.load(lockfile)["package"]
source = f"git+{sys.argv[1]}?rev={revision}#{revision}"
for name in names:
    if [package.get("source") for package in packages if package["name"] == name] != [source]:
        raise SystemExit(f"Cargo.lock: {name} must resolve to the pinned SDK revision {revision}")
print(revision)
PY
)

mkdir -- "$1"
git init --quiet "$1"
if [ -n "${SDK_GIT:-}" ]; then
    source=$(git -C "$SDK_GIT" rev-parse --absolute-git-dir)
    test "$(git -C "$source" rev-parse --verify "${revision}^{commit}")" = "$revision"
    GIT_ALLOW_PROTOCOL='file' git -C "$1" fetch --quiet --depth 1 --no-tags "$source" "$revision"
else
    GIT_TERMINAL_PROMPT=0 git -C "$1" -c credential.helper= fetch --quiet --depth 1 --no-tags "$url" "$revision"
fi
git -C "$1" checkout --quiet --detach "$revision"
