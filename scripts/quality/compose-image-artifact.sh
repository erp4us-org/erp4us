#!/usr/bin/env bash
# Exchange exact amd64 images only between jobs of the same unprivileged CI run.
set -euo pipefail
catalog_names=$(python3 scripts/quality/service-catalog.py names)
mapfile -t services <<< "$catalog_names"
: "${GITHUB_SHA:?Expected exact workflow checkout SHA}"
[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]
check_image() {
    local service=$1 image
    image="erp4us-ci-$service:latest"
    if [[ $(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$image") != linux/amd64 ]]; then
        echo "Unexpected platform for $image" >&2
        return 1
    fi
    if [[ $(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$image") != "$GITHUB_SHA" ]]; then
        echo "Unexpected source revision for $image" >&2
        return 1
    fi
}
case "$#:${1:-}" in
    3:save)
        dir=$2
        service=$3
        if ! grep -Fxq -- "$service" <<< "$catalog_names"; then
            echo "Unexpected service: $service" >&2
            exit 2
        fi
        check_image "$service"
        mkdir -p -- "$dir"
        docker image inspect --format '{{json .Config}}' "erp4us-ci-$service:latest" > "$dir/config.json"
        docker image inspect --format '{{json .RootFS.Layers}}' "erp4us-ci-$service:latest" > "$dir/layers.json"
        printf '%s\n' "$GITHUB_SHA" > "$dir/source-commit.txt"
        docker image save --platform linux/amd64 "erp4us-ci-$service:latest" | gzip -1 > "$dir/image.tar.gz"
        (cd -- "$dir" && sha256sum image.tar.gz > SHA256SUMS)
        ;;
    2:load)
        root=$2
        for service in "${services[@]}"; do
            dir="$root/compose-image-$service-$GITHUB_SHA"
            test "$(cat "$dir/source-commit.txt")" = "$GITHUB_SHA"
            (cd -- "$dir" && test "$(sha256sum image.tar.gz)" = "$(cat SHA256SUMS)")
            docker image load --input "$dir/image.tar.gz"
            check_image "$service"
            # The containerd image/index ID can change when saving a single platform.
            # Compare the runtime configuration and uncompressed layer identities instead.
            image="erp4us-ci-$service:latest"
            docker image inspect --format '{{json .Config}}' "$image" > "$dir/loaded-config.json"
            docker image inspect --format '{{json .RootFS.Layers}}' "$image" > "$dir/loaded-layers.json"
            python3 - "$dir" <<'PY'
import json
import sys
from pathlib import Path

root = Path(sys.argv[1])
for field in ("config", "layers"):
    original = json.loads((root / f"{field}.json").read_text())
    loaded = json.loads((root / f"loaded-{field}.json").read_text())
    if original != loaded:
        raise SystemExit(f"Runtime {field} mismatch: {root.name}")
PY
            printf 'Verified runtime config and layers for %s\n' "$service"
        done
        ;;
    *) printf 'Usage: %s save DIRECTORY SERVICE | load DIRECTORY\n' "$0" >&2; exit 2 ;;
esac
