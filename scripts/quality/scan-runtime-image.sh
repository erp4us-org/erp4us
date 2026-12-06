#!/bin/sh
set -eu

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
    echo "Usage: sh scripts/quality/scan-runtime-image.sh <trivy> <local-image> [passed-report.json]" >&2
    exit 2
fi

report=$(mktemp)
trap 'rm -f "$report"' EXIT
"$1" image --image-src docker --scanners vuln --severity HIGH,CRITICAL \
    --format json --output "$report" "$2"
"$1" convert --format table "$report"
jq -e '[.Results[].Vulnerabilities[]? | select((.FixedVersion // "") != "")] | length == 0' "$report"
if [ "$#" -eq 3 ]; then
    mv -- "$report" "$3"
fi
