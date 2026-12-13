use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const REVIEWED_SHA256: &str =
    "2a1d0ad7b8ab85dd26e00d6f8123eedf2fedf7f39501bc9f2298a64be491e65f";
const MANIFEST: &str = "examples/article-observer/manifest.json";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Submission {
    pub publisher_id: String,
    pub bundle_sha256: String,
    pub bundle_index: String,
    files: Vec<Member>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    path: String,
    contents: String,
}

#[derive(Deserialize)]
struct ReviewedIndex {
    files: BTreeMap<String, String>,
}

fn sha256(bytes: &str) -> String {
    hex::encode(Sha256::digest(bytes.as_bytes()))
}

impl Submission {
    /// Validate the complete byte set reviewed against the SDK's offline verifier.
    /// The fixed index covers compatibility, inventory and containment of the
    /// reference graph. Never interpret a submitted filename or reference as I/O.
    pub fn verify(&self, approved_digest: &str) -> Option<Value> {
        if self.bundle_sha256 != approved_digest || sha256(&self.bundle_index) != approved_digest {
            return None;
        }
        let mut index: ReviewedIndex = serde_json::from_str(&self.bundle_index).ok()?;
        if index.files.len() != self.files.len() {
            return None;
        }
        let mut manifest = None;
        for member in &self.files {
            let expected = index.files.remove(&member.path)?;
            if sha256(&member.contents) != expected {
                return None;
            }
            if member.path == MANIFEST {
                manifest = serde_json::from_str(&member.contents).ok();
            }
        }
        manifest
    }
}
