use super::{
    Channel, Manifest, ReleaseError, VerifiedManifest, identifier, lower_hex, parse_public_key,
    read_manifest_bytes,
};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, io::Read};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

const POLICY_LIMIT: u64 = 64 * 1024;
const STATEMENT_LIMIT: u64 = 8 * 1024;
const SIGNING_CONTEXT: &[u8] = b"erp4us-release-authority-v1\0";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyDocument {
    schema_version: u32,
    valid_from: String,
    expires_at: String,
    signers: Vec<SignerRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignerRule {
    id: String,
    public_key: String,
    channel: Channel,
    workflow: String,
    revoked: bool,
}

pub struct TrustPolicy {
    valid_from: OffsetDateTime,
    expires_at: OffsetDateTime,
    signers: Vec<(SignerRule, VerifyingKey)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Statement {
    schema_version: u32,
    signer: String,
    workflow: String,
    channel: Channel,
    manifest_sha256: String,
    signature: String,
}

impl TrustPolicy {
    /// Authenticate this policy against a pin obtained independently of the release.
    pub fn read(reader: impl Read, pin: &str) -> Result<Self, ReleaseError> {
        if !lower_hex(pin, 64) {
            return Err(ReleaseError::InvalidTrust);
        }
        let bytes = read_bounded(reader, POLICY_LIMIT, ReleaseError::ReadPolicy)?;
        if hex::encode(Sha256::digest(&bytes)) != pin {
            return Err(ReleaseError::PolicyMismatch);
        }
        let document: PolicyDocument =
            serde_json::from_slice(&bytes).map_err(|_| ReleaseError::InvalidTrust)?;
        let valid_from = utc_time(&document.valid_from)?;
        let expires_at = utc_time(&document.expires_at)?;
        if document.schema_version != 1 || valid_from >= expires_at || document.signers.is_empty() {
            return Err(ReleaseError::InvalidTrust);
        }
        let mut ids = BTreeSet::new();
        let mut keys = BTreeSet::new();
        let mut signers = Vec::new();
        for rule in document.signers {
            if !identifier(&rule.id)
                || rule.workflow.is_empty()
                || !rule.workflow.bytes().all(|byte| byte.is_ascii_graphic())
                || !ids.insert(rule.id.clone())
                || !keys.insert(rule.public_key.clone())
            {
                return Err(ReleaseError::InvalidTrust);
            }
            let key = parse_public_key(&rule.public_key).map_err(|_| ReleaseError::InvalidTrust)?;
            signers.push((rule, key));
        }
        Ok(Self {
            valid_from,
            expires_at,
            signers,
        })
    }

    fn manifest_digest(
        &self,
        statement: impl Read,
        channel: Channel,
    ) -> Result<[u8; 32], ReleaseError> {
        let bytes = read_bounded(statement, STATEMENT_LIMIT, ReleaseError::ReadSignature)?;
        let now = OffsetDateTime::now_utc();
        if now < self.valid_from || now >= self.expires_at {
            return Err(ReleaseError::InactivePolicy);
        }
        let statement: Statement =
            serde_json::from_slice(&bytes).map_err(|_| ReleaseError::InvalidTrust)?;
        if statement.schema_version != 1 {
            return Err(ReleaseError::InvalidTrust);
        }
        let (_, key) = self
            .signers
            .iter()
            .find(|(rule, _)| {
                !rule.revoked
                    && rule.id == statement.signer
                    && rule.workflow == statement.workflow
                    && rule.channel == statement.channel
                    && rule.channel == channel
            })
            .ok_or(ReleaseError::UnauthorizedSigner)?;
        let mut digest = [0; 32];
        if !lower_hex(&statement.manifest_sha256, 64)
            || hex::decode_to_slice(&statement.manifest_sha256, &mut digest).is_err()
            || !lower_hex(&statement.signature, 128)
        {
            return Err(ReleaseError::InvalidTrust);
        }
        let signature =
            hex::decode(&statement.signature).map_err(|_| ReleaseError::InvalidTrust)?;
        let signature =
            Signature::from_slice(&signature).map_err(|_| ReleaseError::InvalidTrust)?;
        let message = [
            SIGNING_CONTEXT,
            statement.signer.as_bytes(),
            b"\0",
            statement.workflow.as_bytes(),
            b"\0",
            channel.as_str().as_bytes(),
            b"\0",
            &digest,
        ]
        .concat();
        key.verify_strict(&message, &signature)
            .map_err(|_| ReleaseError::SignatureMismatch)?;
        Ok(digest)
    }
}

impl VerifiedManifest {
    pub fn read(
        reader: impl Read,
        statement: impl Read,
        policy: &TrustPolicy,
        channel: Channel,
    ) -> Result<Self, ReleaseError> {
        let bytes = read_manifest_bytes(reader)?;
        let expected = policy.manifest_digest(statement, channel)?;
        if Sha256::digest(&bytes).as_slice() != expected {
            return Err(ReleaseError::DigestMismatch);
        }
        let manifest = Manifest::parse(&bytes)?;
        if manifest.channel != channel {
            return Err(ReleaseError::ChannelMismatch);
        }
        Ok(Self {
            manifest,
            digest: hex::encode(expected),
        })
    }
}

fn read_bounded(
    reader: impl Read,
    max: u64,
    on_error: fn(std::io::ErrorKind) -> ReleaseError,
) -> Result<Vec<u8>, ReleaseError> {
    let mut bytes = Vec::new();
    reader
        .take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| on_error(error.kind()))?;
    if bytes.len() as u64 > max {
        return Err(ReleaseError::InvalidTrust);
    }
    Ok(bytes)
}

fn utc_time(value: &str) -> Result<OffsetDateTime, ReleaseError> {
    OffsetDateTime::parse(value, &Rfc3339)
        .ok()
        .filter(|value| value.offset() == UtcOffset::UTC)
        .ok_or(ReleaseError::InvalidTrust)
}
