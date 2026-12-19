"""Verify offline signing with the real nabsctl verifier and generated test keys."""

import argparse
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[2]
FIXTURE = ROOT / "crates/nabsctl/tests/fixtures/nightly.json"


def new_key(directory, name):
    key = directory / name
    subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", key], check=True)
    public = subprocess.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])
    return key, public[-32:].hex()


def rehearse(cli):
    with TemporaryDirectory(prefix="nabsctl-signing-") as directory:
        work = Path(directory)
        key, pin = new_key(work, "test.pem")
        _, wrong_pin = new_key(work, "wrong.pem")
        manifest = work / "manifest.json"
        manifest.write_bytes(FIXTURE.read_bytes())
        signature = work / "manifest.sig"
        args = (
            sys.executable, ROOT / "scripts/sign-release-manifest.py", "--nabsctl", cli,
            "--manifest", manifest, "--signature", signature, "--test-key", key,
        )
        for channel, public_key, expected in (
            ("preview", pin, "manifest validation or channel check failed"),
            ("nightly", wrong_pin, "signature did not verify"),
        ):
            result = subprocess.run(
                (*args, "--channel", channel, "--public-key", public_key),
                capture_output=True, text=True, check=False,
            )
            assert result.returncode == 1 and expected in result.stderr, result
            assert not signature.exists()

        valid = (*args, "--channel", "nightly", "--public-key", pin)
        subprocess.run(valid, check=True)
        original_signature = signature.read_bytes()
        assert len(original_signature) == 64
        repeated = subprocess.run(valid, capture_output=True, text=True, check=False)
        assert repeated.returncode == 1 and "signature destination already exists" in repeated.stderr
        assert signature.read_bytes() == original_signature

        verify = (cli, "release", "validate", manifest, "--signature", signature, "--public-key", pin)
        subprocess.run(verify, check=True)
        manifest.write_bytes(manifest.read_bytes() + b"\n")
        changed = subprocess.run(verify, capture_output=True, text=True, check=False)
        assert changed.returncode == 4, changed
        print("Verified detached signing; rejected wrong channel, wrong key, overwrite and changed bytes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--nabsctl", required=True, type=Path)
    rehearse(parser.parse_args().nabsctl.resolve())
