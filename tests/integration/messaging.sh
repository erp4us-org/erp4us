#!/bin/sh
set -eu

# Cargo does not expose integration test targets of Git dependencies.
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
sdk=$scratch/sdk
sh scripts/quality/checkout-sdk.sh "$sdk"

if [ -n "${COMPOSE_BIN:-}" ]; then
    set -- "$COMPOSE_BIN"
else
    set -- docker compose
fi
image=$("$@" -f compose.yaml -f compose.delivery.yaml config --images nats)
(
    # Bind a random port on loopback only. Remove exactly the test container.
    container=$(docker run -d --rm -p 127.0.0.1::4222 "$image" -js)
    trap 'docker stop "$container" >/dev/null' EXIT
    address=$(docker port "$container" 4222/tcp)
    cd "$sdk"
    NATS_TEST_URL="nats://$address" cargo test --locked --workspace --test broker -- --ignored
)
