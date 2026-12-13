#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."

scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
sdk=$scratch/sdk
sh scripts/quality/checkout-sdk.sh "$sdk"
revision=$(git -C "$sdk" rev-parse HEAD)

# Use committed bytes, independent of Git checkout filters and local edits.
git -C "$sdk" archive -o "$scratch/contracts.tar" "$revision" contracts
tar -xf "$scratch/contracts.tar" -C "$scratch"
printf 'Verifying the NATS envelope against SDK %s\n' "$revision"
python3 -B "$scratch/contracts/verify_nats_bundle.py" \
    --vendored-envelope contracts/schemas/nats-envelope-v1.json
python3 -B "$scratch/contracts/verify_business_values_bundle.py" \
    --vendored-schema contracts/schemas/business-values-v1.json
