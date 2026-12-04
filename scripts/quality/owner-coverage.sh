#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    printf '%s\n' 'Usage (from the workspace root): sh scripts/quality/owner-coverage.sh <output-directory>' >&2
    exit 2
fi

out=$1
mkdir -p -- "$out"
out=$(cd "$out" && pwd)
cargo llvm-cov --workspace --locked --remap-path-prefix --lcov --output-path "$out/workspace.lcov"
for package in master-data article-delivery inventory procurement; do
    cargo llvm-cov report --locked --remap-path-prefix -p "$package" --lcov --output-path "$out/$package.lcov"
done
git rev-parse HEAD > "$out/source-commit.txt"

# External crates have their own workspace, fixtures and coverage profiles.
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
sdk=$scratch/sdk
sh scripts/quality/checkout-sdk.sh "$sdk"
cd "$sdk"
cargo llvm-cov --workspace --locked --remap-path-prefix --no-report
for package in erp4us-identity erp4us-messaging; do
    cargo llvm-cov report --locked --remap-path-prefix -p "$package" --lcov --output-path "$out/$package.lcov"
done
git rev-parse HEAD > "$out/sdk-source-commit.txt"
