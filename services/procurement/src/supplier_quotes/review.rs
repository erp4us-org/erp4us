use super::{Calculation, Failure};
use erp4us_identity::Scope;
use ring::hmac;
use serde::{Deserialize, Deserializer, de::Error};
use std::{env, fs::File, io, io::Read};
use uuid::Uuid;

const KEY_FILE: &str = "ERP4US_PROCUREMENT_SUPPLIER_QUOTE_REVIEW_KEY_FILE";
const KEY_BYTES: usize = 32;

pub(crate) type Token = [u8; KEY_BYTES];

pub(crate) struct ReviewKey(hmac::Key);

impl ReviewKey {
    pub(crate) fn load() -> io::Result<Option<Self>> {
        let Some(path) = env::var_os(KEY_FILE) else {
            return Ok(None);
        };
        let invalid = || io::Error::other("Cannot load Procurement supplier quote review key");
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|_| invalid())?
            .take((KEY_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        if bytes.len() != KEY_BYTES {
            return Err(invalid());
        }
        Ok(Some(Self(hmac::Key::new(hmac::HMAC_SHA256, &bytes))))
    }

    pub(crate) fn issue(
        &self,
        identity: Scope,
        draft_id: Uuid,
        calculation: &Calculation,
    ) -> Result<String, Failure> {
        let message = review_message(identity, draft_id, calculation)?;
        Ok(hex::encode(hmac::sign(&self.0, &message)))
    }

    pub(crate) fn verify(
        &self,
        identity: Scope,
        draft_id: Uuid,
        calculation: &Calculation,
        token: &Token,
    ) -> Result<(), Failure> {
        let message = review_message(identity, draft_id, calculation)?;
        hmac::verify(&self.0, &message, token).map_err(|_| Failure::Conflict)
    }
}

pub(super) fn deserialize_token<'de, D: Deserializer<'de>>(input: D) -> Result<Token, D::Error> {
    let text = String::deserialize(input)?;
    let mut token = [0; KEY_BYTES];
    if text.bytes().any(|byte| byte.is_ascii_uppercase())
        || hex::decode_to_slice(text, &mut token).is_err()
    {
        return Err(D::Error::custom(
            "Expected a lowercase hexadecimal review token",
        ));
    }
    Ok(token)
}

fn review_message(
    identity: Scope,
    draft_id: Uuid,
    calculation: &Calculation,
) -> Result<Vec<u8>, Failure> {
    // Domain and encoding version are independent of the business rounding policy.
    // Sign the typed, server-generated snapshot, never the client's raw JSON.
    serde_json::to_vec(&(
        "erp4us.procurement.supplier-quote-review.v1",
        identity.tenant,
        identity.organization,
        identity.actor,
        draft_id,
        calculation,
    ))
    .map_err(|_| Failure::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn token_binds_the_complete_owner_calculation_to_scope_actor_and_draft() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../contracts/examples/procurement/supplier-quote-reviewed-save.json"
        ))
        .unwrap();
        let snapshot = &fixture["review_response"]["calculation"];
        let calculation = serde_json::from_value(snapshot.clone()).unwrap();
        let key = ReviewKey(hmac::Key::new(hmac::HMAC_SHA256, &[0; KEY_BYTES]));
        let identity = Scope {
            tenant: Uuid::new_v4(),
            organization: Uuid::new_v4(),
            actor: Uuid::new_v4(),
        };
        let draft_id = Uuid::new_v4();
        let mut token = [0; KEY_BYTES];
        hex::decode_to_slice(
            key.issue(identity, draft_id, &calculation).unwrap(),
            &mut token,
        )
        .unwrap();
        assert_eq!(key.verify(identity, draft_id, &calculation, &token), Ok(()));
        for other_identity in [
            Scope {
                tenant: Uuid::new_v4(),
                ..identity
            },
            Scope {
                organization: Uuid::new_v4(),
                ..identity
            },
            Scope {
                actor: Uuid::new_v4(),
                ..identity
            },
        ] {
            assert_eq!(
                key.verify(other_identity, draft_id, &calculation, &token),
                Err(Failure::Conflict)
            );
        }
        assert_eq!(
            key.verify(identity, Uuid::new_v4(), &calculation, &token),
            Err(Failure::Conflict)
        );
        for (field, changed) in [
            ("/terms/quote_reference", json!("another quote")),
            ("/supplier/name", json!("another name")),
            ("/pack_rule/revision", json!(2)),
            ("/unrounded_net/numerator", json!("203")),
            ("/rounded_net/amount", json!("1.00")),
            ("/rounding/policy", json!("another-policy")),
            ("/rounding/revision", json!(1)),
            ("/rounding/mode", json!("half-even")),
            ("/rounding/scale", json!(3)),
        ] {
            let mut changed_snapshot = snapshot.clone();
            *changed_snapshot.pointer_mut(field).unwrap() = changed;
            let changed_calculation = serde_json::from_value(changed_snapshot).unwrap();
            assert_eq!(
                key.verify(identity, draft_id, &changed_calculation, &token),
                Err(Failure::Conflict),
                "{field}"
            );
        }
    }
}
