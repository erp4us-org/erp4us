#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
: "${COMPOSE_PROJECT_NAME:?Set an isolated project name}"
: "${TMPDIR:?Set the temporary directory}"
work=$(mktemp -d "$TMPDIR/registry-image.XXXXXX")
compose=(docker compose --env-file /dev/null -f compose.registry-image.yaml)
cleanup() {
    local result=$?
    if (( result != 0 )); then
        "${compose[@]}" logs --no-color registry >&2 || true
    fi
    "${compose[@]}" down --volumes || result=1
    rm -r -- "$work"
    exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

unset ERP4US_WORKSPACE_INTENT_CONFIG
python3 -B registry_image.py prepare "$work"
cp registry_image.py identity_fixture.py "$work/driver/"
"${compose[@]}" config --quiet
tar -C "$work" -cf - driver registry |
    "${compose[@]}" run --rm -T --no-deps seed tar -xf - --no-same-owner -C /seed
"${compose[@]}" up -d --wait --wait-timeout 20
container=$("${compose[@]}" ps -q registry)
docker inspect "$container" | jq -e '.[0] |
    .Config.User == "10001:10001" and
    .HostConfig.ReadonlyRootfs and .HostConfig.CapDrop == ["ALL"] and
    .HostConfig.Memory == 268435456 and .HostConfig.NanoCpus == 1000000000 and
    .HostConfig.PidsLimit == 64 and
    (.Mounts | length == 1 and .[0].Destination == "/fixture" and (.[0].RW | not))' >/dev/null

check_mode() {
    "${compose[@]}" exec -T fixture python -B /test/registry_image.py "$1"
}
check_mode absent
for mode in deterministic model; do
    export ERP4US_WORKSPACE_INTENT_CONFIG="/fixture/$mode.json"
    "${compose[@]}" up -d --no-deps --force-recreate --wait --wait-timeout 20 registry
    check_mode "$mode"
done

if output=$(ERP4US_WORKSPACE_INTENT_CONFIG=/fixture/invalid.json \
    "${compose[@]}" run --rm --no-deps registry 2>&1); then
    echo "Registry accepted a non-loopback owner socket" >&2
    exit 1
fi
grep -Fq 'Workspace owner sockets must be literal loopback' <<< "$output"
