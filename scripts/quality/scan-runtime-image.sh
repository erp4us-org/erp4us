#!/bin/sh
set -eu

source=docker
if [ "${1:-}" = "--oci-layout" ]; then
    source=oci
    shift
fi
if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    echo "Usage: sh scripts/quality/scan-runtime-image.sh [--oci-layout] <trivy> <image-or-layout> [passed-report.json]" >&2
    exit 2
fi

scanner=$1
image=$2
output=${3:-}
if [ "$source" = oci ]; then
    set -- --input "$image"
else
    set -- --image-src docker "$image"
fi
report=$(mktemp)
trap 'rm -f "$report"' EXIT
"$scanner" image --scanners vuln --severity HIGH,CRITICAL --format json --output "$report" "$@"
"$scanner" convert --format table "$report"
jq -e '[.Results[].Vulnerabilities[]? | select((.FixedVersion // "") != "")] | length == 0' "$report"
if [ -n "$output" ]; then
    mv -- "$report" "$output"
fi
