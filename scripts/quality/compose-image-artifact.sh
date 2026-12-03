#!/usr/bin/env bash
# Exchange exact amd64 images only between jobs of the same unprivileged CI run.
set -euo pipefail
services=(master-data article-delivery manufacturing diagnostics sales inventory procurement)
: "${GITHUB_SHA:?Expected exact workflow checkout SHA}"
[[ "$GITHUB_SHA" =~ ^[0-9a-f]{40}$ ]]
check_image() {
    local service=$1 image
    image="erp4us-ci-$service:latest"
    test "$(docker image inspect --format '{{.Os}}/{{.Architecture}}' "$image")" = linux/amd64
    test "$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$image")" = "$GITHUB_SHA"
}
case "$#:${1:-}" in
    3:save)
        dir=$2
        service=$3
        case "$service" in
            master-data|article-delivery|manufacturing|diagnostics|sales|inventory|procurement) ;;
            *) echo "Unexpected service: $service" >&2; exit 2 ;;
        esac
        check_image "$service"
        mkdir -p -- "$dir"
        docker image inspect --format '{{.Id}}' "erp4us-ci-$service:latest" > "$dir/image-id.txt"
        printf '%s\n' "$GITHUB_SHA" > "$dir/source-commit.txt"
        docker image save --platform linux/amd64 "erp4us-ci-$service:latest" | gzip -1 > "$dir/image.tar.gz"
        (cd -- "$dir" && sha256sum image.tar.gz > SHA256SUMS)
        ;;
    2:load)
        root=$2
        for service in "${services[@]}"; do
            dir="$root/compose-image-$service-$GITHUB_SHA"
            test "$(cat "$dir/source-commit.txt")" = "$GITHUB_SHA"
            expected=$(cat "$dir/image-id.txt")
            [[ "$expected" =~ ^sha256:[0-9a-f]{64}$ ]]
            (cd -- "$dir" && test "$(sha256sum image.tar.gz)" = "$(cat SHA256SUMS)")
            docker image load --input "$dir/image.tar.gz"
            check_image "$service"
            test "$(docker image inspect --format '{{.Id}}' "erp4us-ci-$service:latest")" = "$expected"
            printf 'Verified %s at %s\n' "$service" "$expected"
        done
        ;;
    *) printf 'Usage: %s save DIRECTORY SERVICE | load DIRECTORY\n' "$0" >&2; exit 2 ;;
esac
