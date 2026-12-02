"""Verify offline signing with the real erpctl verifier and generated test keys."""

import argparse
from datetime import datetime, timedelta, timezone
import hashlib
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[2]
FIXTURE = ROOT / "crates/erpctl/tests/fixtures/nightly.json"
WORKFLOW = "https://github.com/example/test/.github/workflows/release.yml@refs/heads/main"


def new_key(directory, name):
    key = directory / name
    subprocess.run(["openssl", "genpkey", "-algorithm", "Ed25519", "-out", key], check=True)
    public = subprocess.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])
    return key, public[-32:].hex()


def write_trust_policy(path, public_key):
    now = datetime.now(timezone.utc)
    document = {
        "schema_version": 1,
        "valid_from": (now - timedelta(minutes=5)).isoformat(),
        "expires_at": (now + timedelta(hours=1)).isoformat(),
        "signers": [{
            "id": "test",
            "public_key": public_key,
            "channel": "nightly",
            "workflow": WORKFLOW,
            "revoked": False,
        }],
    }
    data = json.dumps(document).encode()
    path.write_bytes(data)
    return "--trust-policy", path, "--trust-sha256", hashlib.sha256(data).hexdigest()


def sign_statement(directory, manifest, statement, key):
    digest = hashlib.sha256(manifest.read_bytes())
    message = directory / "authority-message"
    message.write_bytes(
        b"erp4us-release-authority-v1\0test\0"
        + WORKFLOW.encode("ascii") + b"\0nightly\0" + digest.digest()
    )
    signature = subprocess.check_output(
        ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", message]
    )
    statement.write_text(json.dumps({
        "schema_version": 1,
        "signer": "test",
        "workflow": WORKFLOW,
        "channel": "nightly",
        "manifest_sha256": digest.hexdigest(),
        "signature": signature.hex(),
    }))


def rehearse(cli):
    with TemporaryDirectory(prefix="erpctl-signing-") as directory:
        work = Path(directory)
        key, pin = new_key(work, "test.pem")
        wrong_key, wrong_pin = new_key(work, "wrong.pem")
        manifest = work / "manifest.json"
        manifest.write_bytes(FIXTURE.read_bytes())
        signature = work / "manifest.sig"
        args = (
            sys.executable, ROOT / "scripts/sign-release-manifest.py", "--erpctl", cli,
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

        manifest.write_bytes(FIXTURE.read_bytes())
        statement = work / "statement.json"
        trust = write_trust_policy(work / "policy.json", pin)
        verify = (cli, "release", "verify", "--output", "json", "--manifest", manifest,
                  "--signature", statement, *trust)
        sign_statement(work, manifest, statement, key)
        result = json.loads(subprocess.check_output((*verify, "--channel", "nightly")))
        assert result["manifest_sha256"] == hashlib.sha256(manifest.read_bytes()).hexdigest()
        denied = subprocess.run((*verify, "--channel", "preview"), capture_output=True, check=False)
        assert denied.returncode == 4 and not denied.stdout
        assert json.loads(denied.stderr)["code"] == "release_trust_denied"
        sign_statement(work, manifest, statement, wrong_key)
        denied = subprocess.run((*verify, "--channel", "nightly"), capture_output=True, check=False)
        assert denied.returncode == 4 and not denied.stdout
        assert json.loads(denied.stderr)["code"] == "signature_mismatch"
        print("Verified OpenSSL release authority; rejected wrong channel and signer")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--erpctl", required=True, type=Path)
    rehearse(parser.parse_args().erpctl.resolve())
