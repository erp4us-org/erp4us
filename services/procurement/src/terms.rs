use crate::{
    delivery_date::DeliveryDate,
    drafts::{Draft, Status},
    material_plan::{BuyRow, canonical_id, required_revision, revision, sku},
};
use erp4us_values::Money;
use mongodb::bson::DateTime;
use procurement::values;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{
    collections::{BTreeSet, HashMap},
    fmt,
};
use uuid::Uuid;

pub(super) mod configured_quote;

const MAX_UNIT_CENTS: u64 = 999_999_999; // Same EUR unit price cap as Sales.
pub(super) const MAX_LINES: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    Invalid,
    Conflict,
    Unavailable,
}

/// A nonnegative EUR amount. The v1 terms wire carries it as text with two decimals.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Eur(Money);

impl Eur {
    pub(super) fn zero() -> Result<Self, Failure> {
        Money::zero(erp4us_values::Currency::EUR)
            .map(Self)
            .map_err(|_| Failure::Invalid)
    }

    fn parse(value: &str) -> Option<Self> {
        values::eur(value).and_then(Self::bounded)
    }

    /// Budget approvals count EUR cents in `u64`; larger amounts are rejected.
    fn bounded(money: Money) -> Option<Self> {
        u64::try_from(money.minor_units()).ok().map(|_| Self(money))
    }

    pub(super) fn checked_mul(self, pieces: u64) -> Result<Self, Failure> {
        values::eur_line(&self.0, pieces)
            .ok()
            .and_then(Self::bounded)
            .ok_or(Failure::Invalid)
    }

    pub(super) fn checked_add(self, other: Self) -> Result<Self, Failure> {
        self.0
            .checked_add(&other.0)
            .ok()
            .and_then(Self::bounded)
            .ok_or(Failure::Invalid)
    }

    pub(super) fn as_u64(self) -> u64 {
        // `bounded` admits only amounts whose minor units fit.
        u64::try_from(self.0.minor_units()).unwrap_or(u64::MAX)
    }

    pub(super) fn money(self) -> Money {
        self.0
    }
}

impl fmt::Display for Eur {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0.amount())
    }
}

impl Serialize for Eur {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        output.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Eur {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(input)?)
            .ok_or_else(|| de::Error::custom("expected canonical EUR cents"))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(super) struct UnitPrice(pub(super) Eur);

impl<'de> Deserialize<'de> for UnitPrice {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let cents = Eur::deserialize(input)?;
        (cents.as_u64() <= MAX_UNIT_CENTS)
            .then_some(Self(cents))
            .ok_or_else(|| de::Error::custom("EUR unit price exceeds limit"))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    #[serde(with = "canonical_id")]
    pub command_id: Uuid,
    expected_revision: i32,
    lines: Vec<Choice>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    sku: String,
    #[serde(deserialize_with = "required_revision")]
    revision: Option<String>,
    #[serde(with = "canonical_id")]
    supplier_id: Uuid,
    unit_price: UnitPrice,
    #[serde(default, deserialize_with = "present_delivery_date")]
    requested_delivery_date: Option<DeliveryDate>,
}

// Omission is a valid legacy command; an explicit value must be a date.
fn present_delivery_date<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<DeliveryDate>, D::Error> {
    DeliveryDate::deserialize(input).map(Some)
}

impl Choice {
    fn key(&self) -> (&str, Option<&str>) {
        (&self.sku, self.revision.as_deref())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Supplier {
    #[serde(with = "canonical_id")]
    pub id: Uuid,
    pub code: String,
    pub name: String,
}

impl Supplier {
    pub(super) fn valid_code(code: &str) -> bool {
        (1..=32).contains(&code.len())
            && code
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum Currency {
    #[serde(rename = "EUR")]
    Eur,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Line {
    #[serde(flatten)]
    pub(super) original: BuyRow,
    pub(super) supplier: Supplier,
    pub(super) unit_price: UnitPrice,
    pub(super) line_total: Eur,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct RequestedDelivery {
    pub(super) date: DeliveryDate,
    pub(super) terms_revision: i32,
    #[serde(with = "canonical_id")]
    pub(super) actor_id: Uuid,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct StoredLine {
    #[serde(flatten)]
    pub(super) line: Line,
    #[serde(
        default,
        deserialize_with = "present_requested_delivery",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) requested_delivery: Option<RequestedDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) configured_quote: Option<crate::supplier_quotes::Draft>,
}

// Legacy rows omit the snapshot. A present but empty snapshot is invalid evidence.
fn present_requested_delivery<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<RequestedDelivery>, D::Error> {
    RequestedDelivery::deserialize(input).map(Some)
}

#[derive(Serialize)]
pub(super) struct ReviewedLine {
    #[serde(flatten)]
    line: Line,
    requested_delivery: Option<RequestedDelivery>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Terms<L = Line> {
    #[serde(with = "canonical_id")]
    pub proposal_id: Uuid,
    #[serde(with = "canonical_id")]
    pub plan_id: Uuid,
    status: Status,
    pub revision: i32,
    currency: Currency,
    lines: Vec<L>,
    total: Eur,
}

impl Terms {
    /// The suppliers these terms buy from.
    pub(super) fn supplier_ids(&self) -> std::collections::BTreeSet<Uuid> {
        self.lines.iter().map(|line| line.supplier.id).collect()
    }
}

impl Terms<StoredLine> {
    pub(super) fn into_response(self) -> Terms {
        self.map_lines(|stored| stored.line)
    }

    fn map_lines<L>(self, map: impl FnMut(StoredLine) -> L) -> Terms<L> {
        Terms {
            proposal_id: self.proposal_id,
            plan_id: self.plan_id,
            status: self.status,
            revision: self.revision,
            currency: self.currency,
            lines: self.lines.into_iter().map(map).collect(),
            total: self.total,
        }
    }

    pub(super) fn budget_amount(&self) -> (&'static str, u64, String) {
        let currency = match self.currency {
            Currency::Eur => "EUR",
        };
        (currency, self.total.as_u64(), self.total.to_string())
    }

    pub(super) fn issuance_lines(&self) -> &[StoredLine] {
        &self.lines
    }

    pub(super) fn total(&self) -> Eur {
        self.total
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Saved {
    #[serde(with = "canonical_id")]
    command_id: Uuid,
    expected_revision: i32,
    #[serde(with = "canonical_id")]
    pub actor_id: Uuid,
    saved_at: DateTime,
    schema_version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection_command: Option<configured_quote::Command>,
    pub terms: Terms<StoredLine>,
}

impl Saved {
    pub(super) fn has_valid_revision(&self) -> bool {
        self.schema_version == self.quote_schema_version()
            && self.expected_revision >= 0
            && self.expected_revision.checked_add(1) == Some(self.terms.revision)
            && self.terms.lines.iter().all(|stored| {
                stored.requested_delivery.as_ref().is_none_or(|request| {
                    (1..=self.terms.revision).contains(&request.terms_revision)
                        && !request.actor_id.is_nil()
                        && (request.terms_revision != self.terms.revision
                            || request.actor_id == self.actor_id)
                })
            })
    }

    fn matches_draft(&self, draft: &Draft) -> bool {
        self.has_valid_revision()
            && self.terms.plan_id == draft.plan.plan_id
            && self.terms.proposal_id == draft.proposal_id
            && self.terms.status == draft.status
            && (1..=MAX_LINES).contains(&self.terms.lines.len())
            && self.terms.lines.len() == draft.plan.buy_rows.len()
            && self
                .terms
                .lines
                .iter()
                .zip(&draft.plan.buy_rows)
                .all(|(stored, row)| stored.line.original == *row)
            && self
                .terms
                .lines
                .windows(2)
                .all(|rows| rows[0].line.original.key() < rows[1].line.original.key())
    }

    pub(super) fn delivery_evidence_revisions(
        &self,
        draft: &Draft,
    ) -> Result<BTreeSet<i32>, Failure> {
        if !self.matches_draft(draft) {
            return Err(Failure::Unavailable);
        }
        Ok(self
            .terms
            .lines
            .iter()
            .filter_map(|line| line.requested_delivery.as_ref().map(|r| r.terms_revision))
            .chain(std::iter::once(self.expected_revision))
            .filter(|&revision| (1..self.terms.revision).contains(&revision))
            .collect())
    }

    pub(super) fn review_delivery(
        self,
        draft: &Draft,
        history: HashMap<i32, Self>,
    ) -> Result<Terms<ReviewedLine>, Failure> {
        let revision = self.terms.revision;
        if !history.values().all(|saved| saved.matches_draft(draft)) {
            return Err(Failure::Unavailable);
        }
        let previous = if self.expected_revision == 0 {
            None
        } else {
            Some(
                history
                    .get(&self.expected_revision)
                    .ok_or(Failure::Unavailable)?,
            )
        };
        // All snapshots contain the same sorted, immutable rows. Compare by
        // position only after proving that alignment against the draft.
        for (index, line) in self.terms.lines.iter().enumerate() {
            let request = line.requested_delivery.as_ref();
            if request.is_some_and(|request| request.terms_revision == revision) {
                continue;
            }
            let preceding_request = previous
                .and_then(|saved| saved.terms.lines.get(index))
                .and_then(|line| line.requested_delivery.as_ref());
            if request != preceding_request {
                return Err(Failure::Unavailable);
            }
            if let Some(request) = request {
                let source = history
                    .get(&request.terms_revision)
                    .and_then(|saved| saved.terms.lines.get(index))
                    .and_then(|line| line.requested_delivery.as_ref());
                if source != Some(request) {
                    return Err(Failure::Unavailable);
                }
            }
        }
        Ok(self.terms.map_lines(|stored| ReviewedLine {
            line: stored.line,
            requested_delivery: stored.requested_delivery,
        }))
    }

    pub(super) fn preserve_omitted_requests(&mut self, previous: &Self) {
        let requests: HashMap<_, _> = previous
            .terms
            .lines
            .iter()
            .filter_map(|stored| {
                let request = stored.requested_delivery.as_ref()?;
                Some((stored.line.original.key(), request))
            })
            .collect();
        for stored in &mut self.terms.lines {
            if stored.requested_delivery.is_none() {
                stored.requested_delivery =
                    requests.get(&stored.line.original.key()).copied().cloned();
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Decision {
    Replay(Terms),
    Create(i32),
}

impl Command {
    pub(super) fn normalize(mut self) -> Result<Self, Failure> {
        if self.expected_revision < 0
            || !(1..=MAX_LINES).contains(&self.lines.len())
            || !self
                .lines
                .iter()
                .all(|line| sku(&line.sku) && line.revision.as_deref().is_none_or(revision))
        {
            return Err(Failure::Invalid);
        }
        self.lines.sort_unstable_by(|a, b| a.key().cmp(&b.key()));
        if self
            .lines
            .windows(2)
            .any(|pair| pair[0].key() == pair[1].key())
        {
            return Err(Failure::Invalid);
        }
        Ok(self)
    }

    pub(super) fn decide(&self, latest: i32, saved: Option<Saved>) -> Result<Decision, Failure> {
        if let Some(saved) = saved {
            // The stored snapshot is already the canonical per-line intent.
            // Compare before checking the current revision or resolving suppliers.
            let same = saved.selection_command.is_none()
                && saved.command_id == self.command_id
                && saved.expected_revision == self.expected_revision
                && saved.terms.lines.len() == self.lines.len()
                && saved.terms.lines.iter().zip(&self.lines).all(|(old, new)| {
                    // Carried requests came from an earlier command and do not
                    // turn an omitted field into an explicit value on replay.
                    let explicit_date = old
                        .requested_delivery
                        .as_ref()
                        .filter(|request| request.terms_revision == saved.terms.revision)
                        .map(|request| &request.date);
                    old.line.original.key() == new.key()
                        && old.line.supplier.id == new.supplier_id
                        && old.line.unit_price == new.unit_price
                        && explicit_date == new.requested_delivery_date.as_ref()
                });
            return if same {
                Ok(Decision::Replay(saved.terms.into_response()))
            } else {
                Err(Failure::Conflict)
            };
        }
        if latest != self.expected_revision {
            return Err(Failure::Conflict);
        }
        latest
            .checked_add(1)
            .map(Decision::Create)
            .ok_or(Failure::Conflict)
    }

    pub(super) fn bind<'a>(&'a self, draft: &'a Draft) -> Result<BoundCommand<'a>, Failure> {
        if self.lines.len() != draft.plan.buy_rows.len() {
            return Err(Failure::Invalid);
        }
        let lines = draft
            .plan
            .buy_rows
            .iter()
            .zip(&self.lines)
            .map(|(row, choice)| {
                if row.key() != choice.key() {
                    return Err(Failure::Invalid);
                }
                let pieces = row.whole_pieces().ok_or(Failure::Invalid)?;
                Ok((row, choice, pieces))
            })
            .collect::<Result<_, _>>()?;
        Ok(BoundCommand {
            command: self,
            draft,
            lines,
        })
    }
}

pub(super) struct BoundCommand<'a> {
    command: &'a Command,
    draft: &'a Draft,
    lines: Vec<(&'a BuyRow, &'a Choice, u64)>,
}

impl BoundCommand<'_> {
    pub(super) fn supplier_ids(&self) -> impl Iterator<Item = Uuid> {
        self.lines.iter().map(|(_, choice, _)| choice.supplier_id)
    }

    pub(super) fn snapshot(
        self,
        revision: i32,
        suppliers: &HashMap<Uuid, Supplier>,
        actor_id: Uuid,
    ) -> Result<Saved, Failure> {
        let mut lines = Vec::with_capacity(self.lines.len());
        let mut total = Eur::zero()?;
        for (row, choice, pieces) in self.lines {
            let supplier = suppliers
                .get(&choice.supplier_id)
                .filter(|supplier| supplier.id == choice.supplier_id)
                .ok_or(Failure::Unavailable)?;
            let line_total = choice.unit_price.0.checked_mul(pieces)?;
            total = total.checked_add(line_total)?;
            lines.push(StoredLine {
                line: Line {
                    original: row.clone(),
                    supplier: supplier.clone(),
                    unit_price: choice.unit_price,
                    line_total,
                },
                requested_delivery: choice.requested_delivery_date.clone().map(|date| {
                    RequestedDelivery {
                        date,
                        terms_revision: revision,
                        actor_id,
                    }
                }),
                configured_quote: None,
            });
        }
        Ok(Saved {
            command_id: self.command.command_id,
            expected_revision: self.command.expected_revision,
            actor_id,
            saved_at: DateTime::now(),
            schema_version: 1,
            selection_command: None,
            terms: Terms {
                proposal_id: self.draft.proposal_id,
                plan_id: self.draft.plan.plan_id,
                status: Status::Draft,
                revision,
                currency: Currency::Eur,
                lines,
                total,
            },
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        Scope,
        material_plan::tests::{read, sample},
    };
    use serde_json::{Value, json};

    pub(crate) fn command(value: &Value) -> Result<Command, Failure> {
        serde_json::from_value::<Command>(value.clone())
            .map_err(|_| Failure::Invalid)?
            .normalize()
    }

    pub(crate) fn fixture() -> (Scope, Draft, Value, Supplier) {
        let input = read(&sample()).unwrap();
        let supplier = Supplier {
            id: Uuid::new_v4(),
            code: "SUP-1".into(),
            name: "Supplier One".into(),
        };
        let command = json!({
            "command_id": Uuid::new_v4(),
            "expected_revision": 0,
            "lines": [
                {"sku": "NM-SPINDLE", "revision": "B", "supplier_id": supplier.id, "unit_price": "1.23"},
                {"sku": "NM-MOTOR", "revision": null, "supplier_id": supplier.id, "unit_price": "10.01"},
                {"sku": "NM-SPINDLE", "revision": null, "supplier_id": supplier.id, "unit_price": "9.99"}
            ]
        });
        (input.scope, Draft::new(&input), command, supplier)
    }

    #[test]
    fn cents_preserve_canonical_exact_prices_and_check_arithmetic() {
        for (value, expected) in [("0.00", 0), ("0.07", 7), ("9999999.99", 999_999_999)] {
            let unit: UnitPrice = serde_json::from_value(json!(value)).unwrap();
            assert_eq!(unit.0.as_u64(), expected);
            assert_eq!(serde_json::to_value(unit).unwrap(), json!(value));
        }
        for invalid in [
            json!(1.01),
            json!("1"),
            json!("1.1"),
            json!("1.234"),
            json!("001.23"),
            json!("+1.23"),
            json!("-1.23"),
            json!("1.23 "),
            json!("１.２３"),
            json!("10000000.00"),
            json!("184467440737095516.16"),
        ] {
            assert!(serde_json::from_value::<UnitPrice>(invalid).is_err());
        }
        let eur = |text| Eur::parse(text).unwrap();
        let line = eur("9999999.99").checked_mul(1_000_000).unwrap();
        assert_eq!(line.to_string(), "9999999990000.00");
        let total = (0..MAX_LINES)
            .try_fold(Eur::zero().unwrap(), |total, _| total.checked_add(line))
            .unwrap();
        assert_eq!(total.to_string(), "319999999680000.00");
        let largest = eur("184467440737095516.15");
        assert_eq!(largest.as_u64(), u64::MAX);
        assert_eq!(largest.checked_add(eur("0.01")), Err(Failure::Invalid));
        assert_eq!(largest.checked_mul(2), Err(Failure::Invalid));
        assert!(Eur::parse("184467440737095516.16").is_none());
    }

    #[test]
    fn command_binds_every_immutable_shortage_and_requires_exact_keys() {
        let (_, draft, body, supplier) = fixture();
        let valid = command(&body).unwrap();
        let terms = valid
            .bind(&draft)
            .unwrap()
            .snapshot(
                1,
                &HashMap::from([(supplier.id, supplier.clone())]),
                Uuid::new_v4(),
            )
            .unwrap()
            .terms;
        assert_eq!(
            serde_json::to_value(terms).unwrap(),
            json!({
                "proposal_id": draft.proposal_id, "plan_id": draft.plan.plan_id,
                "status": "draft", "revision": 1, "currency": "EUR", "total": "162.42",
                "lines": [
                    {"sku":"NM-MOTOR","revision":null,"unit":"EA","pieces":"6",
                     "supplier":supplier,"unit_price":"10.01","line_total":"60.06"},
                    {"sku":"NM-SPINDLE","revision":null,"unit":"EA","pieces":"10",
                     "supplier":supplier,"unit_price":"9.99","line_total":"99.90"},
                    {"sku":"NM-SPINDLE","revision":"B","unit":"EA","pieces":"2",
                     "supplier":supplier,"unit_price":"1.23","line_total":"2.46"}
                ]
            })
        );

        let mut unknown = body.clone();
        unknown["lines"][0]["revision"] = json!("C");
        assert!(matches!(
            command(&unknown).unwrap().bind(&draft),
            Err(Failure::Invalid)
        ));
        let mut omitted = body.clone();
        omitted["lines"].as_array_mut().unwrap().pop();
        assert!(matches!(
            command(&omitted).unwrap().bind(&draft),
            Err(Failure::Invalid)
        ));
        let mut duplicate = body.clone();
        duplicate["lines"][0]["revision"] = Value::Null;
        assert!(matches!(command(&duplicate), Err(Failure::Invalid)));
        let mut missing = body.clone();
        missing["lines"][0]
            .as_object_mut()
            .unwrap()
            .remove("revision");
        assert!(matches!(command(&missing), Err(Failure::Invalid)));
        for key in ["unit", "pieces", "scope", "currency", "line_total"] {
            let mut extra = body.clone();
            extra["lines"][0][key] = json!("not editable");
            assert!(matches!(command(&extra), Err(Failure::Invalid)));
        }
        let mut extra = body.clone();
        extra["total"] = json!("167.13");
        assert!(matches!(command(&extra), Err(Failure::Invalid)));
        let mut zero = sample();
        zero["payload"]["buyRows"][0]["pieces"] = json!("0");
        assert!(read(&zero).is_none());
    }

    #[test]
    fn replay_compares_intent_before_latest_revision_and_conflicts_on_changes() {
        let (_, draft, body, supplier) = fixture();
        let first = command(&body).unwrap();
        let actor = Uuid::new_v4();
        let save = || {
            first
                .bind(&draft)
                .unwrap()
                .snapshot(1, &HashMap::from([(supplier.id, supplier.clone())]), actor)
                .unwrap()
        };
        assert_eq!(first.decide(0, None), Ok(Decision::Create(1)));
        assert_eq!(first.decide(1, None), Err(Failure::Conflict));

        let mut retry = body.clone();
        retry["lines"].as_array_mut().unwrap().reverse();
        assert_eq!(
            command(&retry).unwrap().decide(8, Some(save())),
            Ok(Decision::Replay(save().terms.into_response()))
        );
        for (key, change) in [
            ("revision", json!("C")),
            ("unit_price", json!("1.24")),
            ("supplier_id", json!(Uuid::new_v4())),
        ] {
            let mut changed = body.clone();
            changed["lines"][0][key] = change;
            assert_eq!(
                command(&changed).unwrap().decide(1, Some(save())),
                Err(Failure::Conflict)
            );
        }
        let mut edit = body.clone();
        edit["expected_revision"] = json!(1);
        assert_eq!(
            command(&edit).unwrap().decide(1, Some(save())),
            Err(Failure::Conflict)
        );
        edit["command_id"] = json!(Uuid::new_v4());
        assert_eq!(
            command(&edit).unwrap().decide(1, None),
            Ok(Decision::Create(2))
        );
        edit["expected_revision"] = json!(i32::MAX);
        assert_eq!(
            command(&edit).unwrap().decide(i32::MAX, None),
            Err(Failure::Conflict)
        );
        for invalid in [json!(-1), json!(0.5), json!(i64::from(i32::MAX) + 1)] {
            edit["expected_revision"] = invalid;
            assert!(matches!(command(&edit), Err(Failure::Invalid)));
        }
    }

    #[test]
    fn optional_date_rejects_null_and_non_calendar_input() {
        let (_, draft, mut input, _) = fixture();
        for invalid in [
            json!(null),
            json!(20270312),
            json!("2027-02-29"),
            json!("2027-3-12"),
        ] {
            input["lines"][0]["requested_delivery_date"] = invalid;
            assert!(matches!(command(&input), Err(Failure::Invalid)));
        }
        input["lines"][0]["requested_delivery_date"] = json!("2028-02-29");
        assert!(command(&input).unwrap().bind(&draft).is_ok());
    }

    #[test]
    fn omitted_dates_carry_the_exact_row_and_original_provenance_without_changing_replay_intent() {
        let (_, draft, legacy, supplier) = fixture();
        let suppliers = HashMap::from([(supplier.id, supplier)]);
        let original_buyer = Uuid::new_v4();
        let later_editor = Uuid::new_v4();
        let mut dated = legacy.clone();
        // The other NM-SPINDLE line has no material revision.
        dated["lines"][0]["requested_delivery_date"] = json!("2028-02-29");
        let first = command(&dated)
            .unwrap()
            .bind(&draft)
            .unwrap()
            .snapshot(1, &suppliers, original_buyer)
            .unwrap();
        let first_bson = mongodb::bson::to_document(&first).unwrap();
        assert_eq!(
            mongodb::bson::from_document::<Saved>(first_bson).unwrap(),
            first
        );
        assert_eq!(
            command(&legacy).unwrap().decide(2, Some(first.clone())),
            Err(Failure::Conflict)
        );

        let mut omitted = legacy;
        omitted["expected_revision"] = json!(1);
        omitted["command_id"] = json!(Uuid::new_v4());
        let retry = command(&omitted).unwrap();
        let mut carried = retry
            .bind(&draft)
            .unwrap()
            .snapshot(2, &suppliers, later_editor)
            .unwrap();
        carried.preserve_omitted_requests(&first);
        let requests: Vec<_> = carried
            .terms
            .lines
            .iter()
            .filter_map(|line| {
                line.requested_delivery
                    .as_ref()
                    .map(|request| (line.line.original.key(), request))
            })
            .collect();
        assert_eq!(
            requests,
            vec![(
                ("NM-SPINDLE", Some("B")),
                &RequestedDelivery {
                    date: DeliveryDate::parse("2028-02-29").unwrap(),
                    terms_revision: 1,
                    actor_id: original_buyer,
                }
            )]
        );
        assert!(carried.has_valid_revision());
        assert_eq!(
            carried.delivery_evidence_revisions(&draft),
            Ok(BTreeSet::from([1]))
        );
        let history = || HashMap::from([(1, first.clone())]);
        let reviewed = carried.clone().review_delivery(&draft, history()).unwrap();
        let rows = serde_json::to_value(reviewed).unwrap();
        assert_eq!(rows["lines"][1]["sku"], "NM-SPINDLE");
        assert_eq!(rows["lines"][1]["revision"], Value::Null);
        assert_eq!(rows["lines"][1]["requested_delivery"], Value::Null);
        assert_eq!(rows["lines"][2]["revision"], "B");
        assert_eq!(
            rows["lines"][2]["requested_delivery"],
            json!({"date": "2028-02-29", "terms_revision": 1, "actor_id": original_buyer})
        );
        let mut missing_request = carried.clone();
        missing_request.terms.lines[2].requested_delivery = None;
        assert!(matches!(
            missing_request.review_delivery(&draft, history()),
            Err(Failure::Unavailable)
        ));
        let mut incomplete = carried.clone();
        incomplete.terms.lines.remove(1);
        assert_eq!(
            incomplete.delivery_evidence_revisions(&draft),
            Err(Failure::Unavailable)
        );
        let mut null_request = serde_json::to_value(&carried).unwrap();
        null_request["terms"]["lines"][2]["requested_delivery"] = Value::Null;
        assert!(serde_json::from_value::<Saved>(null_request).is_err());
        assert_eq!(
            retry.decide(7, Some(carried.clone())),
            Ok(Decision::Replay(carried.terms.clone().into_response()))
        );
        omitted["lines"][0]["requested_delivery_date"] = json!("2028-02-29");
        assert_eq!(
            command(&omitted).unwrap().decide(7, Some(carried)),
            Err(Failure::Conflict)
        );
    }
}
