"""Rehearse detached erp4us manifest signing offline with a test key."""

import argparse
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


MAX_MANIFEST_BYTES = 1024 * 1024
SIGNING_CONTEXT = b"erp4us-release-manifest-v1\0"


class SigningError(Exception):
    pass


def run(argv, failure):
    try:
        subprocess.run(
            argv, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, timeout=15, check=True,
        )
    except (OSError, subprocess.SubprocessError) as error:
        raise SigningError(failure) from error


def sign(args):
    if not re.fullmatch(r"[a-f0-9]{64}", args.public_key):
        raise SigningError("the public key pin must be 64 lowercase hexadecimal characters")
    try:
        with args.manifest.open("rb") as source:
            contents = source.read(MAX_MANIFEST_BYTES + 1)
        if len(contents) > MAX_MANIFEST_BYTES:
            raise SigningError("manifest exceeds the 1 MiB limit")
        # Verify the same private snapshot used to compute the signed digest.
        with tempfile.TemporaryDirectory(dir=args.signature.parent) as work:
            snapshot = Path(work) / "manifest.json"
            message = Path(work) / "message"
            signed = Path(work) / "signature"
            snapshot.write_bytes(contents)
            validate = (args.erpctl.resolve(), "release", "validate", snapshot, "--channel", args.channel)
            run(validate, "manifest validation or channel check failed")
            message.write_bytes(SIGNING_CONTEXT + hashlib.sha256(contents).digest())
            run(
                (
                    "openssl", "pkeyutl", "-sign", "-rawin", "-inkey", args.test_key.resolve(),
                    "-passin", "pass:", "-in", message, "-out", signed,
                ),
                "OpenSSL could not sign with the supplied test key",
            )
            run(
                (*validate, "--signature", signed, "--public-key", args.public_key),
                "signature did not verify against the supplied public key pin",
            )
            with args.manifest.open("rb") as source:
                if source.read(MAX_MANIFEST_BYTES + 1) != contents:
                    raise SigningError("input changed while it was being signed")
            os.link(signed, args.signature)
    except FileExistsError as error:
        raise SigningError("signature destination already exists") from error
    except OSError as error:
        raise SigningError("could not read inputs or write the signature") from error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--erpctl", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--signature", type=Path, required=True, help="new detached signature path")
    parser.add_argument("--channel", choices=("nightly", "preview", "stable"), required=True)
    parser.add_argument("--test-key", type=Path, required=True, help="ephemeral local Ed25519 PEM key")
    parser.add_argument("--public-key", required=True, help="separately supplied 32-byte public key in hex")
    args = parser.parse_args()
    try:
        sign(args)
    except SigningError as error:
        print(f"sign-release: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
