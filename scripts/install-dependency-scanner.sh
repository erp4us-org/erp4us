#!/bin/sh
# Install a reviewed Linux release in a caller-supplied tools directory.
set -eu
case "$1" in
  cargo-audit)
    url=https://github.com/rustsec/rustsec/releases/download/cargo-audit/v0.23.0/cargo-audit-x86_64-unknown-linux-musl-v0.23.0.tgz
    sha=4f01c74ed84b2dffd0b1d37012a62cdf2a92c96e25bdf8eec7fcc0d4d3eb7811
    member=cargo-audit-x86_64-unknown-linux-musl-v0.23.0/cargo-audit ;;
  trivy)
    case "$(uname -m)" in
      x86_64)
        arch=64bit
        sha=bc0fc726e017b8927a62b2d3531d7a84ee01769daf5c99ed866dced54089fdbf ;;
      aarch64)
        arch=ARM64
        sha=ab9d51f86e6a5fb936f605faff6b593ac51bc378fff4d3e8b9d58358b9c367c3 ;;
      *) echo "Unsupported Trivy architecture" >&2; exit 2 ;;
    esac
    url="https://github.com/aquasecurity/trivy/releases/download/v0.76.2/trivy_0.76.2_Linux-$arch.tar.gz"
    member=trivy ;;
  cargo-deny)
    url=https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.0/cargo-deny-0.22.0-x86_64-unknown-linux-musl.tar.gz
    sha=98c56e6a408bfa5c3c60744b6015aaa6aa08f743fdeb88386d06fca035bb1786
    member=cargo-deny-0.22.0-x86_64-unknown-linux-musl/cargo-deny ;;
  *) exit 2 ;;
esac
mkdir -p "$2"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --retry 3 -o "$tmp/tool.tar.gz" "$url"
printf '%s  %s\n' "$sha" "$tmp/tool.tar.gz" | sha256sum -c -
tar -xzf "$tmp/tool.tar.gz" -C "$tmp" "$member"
install -m 0755 "$tmp/$member" "$2/$1"
