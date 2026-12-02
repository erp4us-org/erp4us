#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    printf '%s\n' 'Usage (from the workspace root): sh scripts/quality/owner-coverage.sh <output-directory>' >&2
    exit 2
fi

out=$1
mkdir -p -- "$out"
cargo llvm-cov --workspace --locked --remap-path-prefix --lcov --output-path "$out/workspace.lcov"
for package in erp4us-identity erp4us-messaging master-data article-delivery inventory procurement; do
    cargo llvm-cov report --locked --remap-path-prefix -p "$package" --lcov --output-path "$out/$package.lcov"
done
git rev-parse HEAD > "$out/source-commit.txt"
