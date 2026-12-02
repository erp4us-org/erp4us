use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const WORKFLOW: &str =
    "https://github.com/example/test/.github/workflows/release.yml@refs/heads/main";

pub fn signer_rule(id: &str, key: &SigningKey) -> Value {
    json!({
        "id": id,
        "public_key": hex::encode(key.verifying_key().as_bytes()),
        "channel": "nightly",
        "workflow": WORKFLOW,
        "revoked": false,
    })
}

pub fn policy(signers: Vec<Value>) -> Value {
    json!({
        "schema_version": 1,
        "valid_from": "2026-01-01T00:00:00Z",
        "expires_at": "2099-01-01T00:00:00Z",
        "signers": signers,
    })
}

pub fn statement(
    manifest: &[u8],
    id: &str,
    workflow: &str,
    channel: &str,
    key: &SigningKey,
) -> Value {
    let digest = Sha256::digest(manifest);
    let message = [
        b"erp4us-release-authority-v1\0".as_slice(),
        id.as_bytes(),
        b"\0",
        workflow.as_bytes(),
        b"\0",
        channel.as_bytes(),
        b"\0",
        &digest,
    ]
    .concat();
    json!({
        "schema_version": 1,
        "signer": id,
        "workflow": workflow,
        "channel": channel,
        "manifest_sha256": hex::encode(digest),
        "signature": hex::encode(key.sign(&message).to_bytes()),
    })
}
