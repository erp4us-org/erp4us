use super::{
    Binding, ClientSession, DateTime, Document, Failure, IndexModel, IndexOptions, IssuedLine,
    LINES, RECEIPTS, Reject, Saved, Selection, Step, Store, doc, primary, purchase_key, records,
    row_key, sales_key,
};
use crate::receipt::add;
use crate::values::count_unit;
use mongodb::options::Hint;

const MAX_TIMING_RECEIPTS: i32 = 50;
const TIMING_INDEX: &str = "scoped_purchase_receipt_timing";
const PURCHASE_KEY: &str = "lineAtPosting.purchaseKey";
const SEQUENCE: &str = "lineAtPosting.allocation.sequence";

pub(super) fn timing_index() -> IndexModel {
    IndexModel::builder()
        .keys(doc! {PURCHASE_KEY: 1, SEQUENCE: 1})
        .options(
            IndexOptions::builder()
                .name(TIMING_INDEX.to_owned())
                .sparse(true)
                .build(),
        )
        .build()
}

#[derive(Debug)]
pub(in crate::receipt) struct Checkpoint {
    pub(in crate::receipt) binding: Binding,
    pub(in crate::receipt) accepted: i32,
    pub(in crate::receipt) sequence: i32,
    pub(in crate::receipt) observed_at: DateTime,
}

pub(in crate::receipt) struct Timing {
    pub(in crate::receipt) checkpoint: Checkpoint,
    pub(in crate::receipt) history: ReceiptHistory,
}

pub(in crate::receipt) enum ReceiptHistory {
    Complete(Vec<Saved>),
    LimitExceeded,
}

impl Store {
    pub(in crate::receipt) async fn receipt_checkpoint(
        &self,
        selection: Selection,
        issued: &IssuedLine<'_>,
    ) -> Result<Checkpoint, Failure> {
        self.read_snapshot(async |session| self.checkpoint(session, selection, issued).await)
            .await
    }

    pub(in crate::receipt) async fn receipt_timing(
        &self,
        selection: Selection,
        issued: &IssuedLine<'_>,
    ) -> Result<Timing, Failure> {
        self.read_snapshot(async |session| {
            let mut checkpoint = self.checkpoint(session, selection, issued).await?;
            let history = self
                .receipt_history(session, &checkpoint.binding, checkpoint.sequence)
                .await?;
            if let ReceiptHistory::Complete(receipts) = &history
                && receipts
                    .last()
                    .map_or(0, |saved| saved.effect.line.allocated)
                    != checkpoint.accepted
            {
                return Err(Reject::InvalidState.into());
            }
            checkpoint.observed_at = DateTime::now();
            Ok(Timing {
                checkpoint,
                history,
            })
        })
        .await
    }

    async fn checkpoint(
        &self,
        session: &mut ClientSession,
        selection: Selection,
        issued: &IssuedLine<'_>,
    ) -> Result<Checkpoint, Step> {
        let sales = selection.sales;
        if issued.scope != sales.scope
            || issued.purchase != selection.purchase
            || issued.actor != selection.actor
            || issued.unit != count_unit()
            || !issued.item.valid()
        {
            return Err(Reject::InvalidSource.into());
        }

        let plan = self
            .db
            .collection::<Document>("material_plans")
            .find_one(doc! {"_id": sales_key(sales)})
            .selection_criteria(primary())
            .session(&mut *session)
            .await?
            .ok_or(Reject::NotFound)?;
        let (row, _) = records::original(&plan, sales, issued.plan, issued.item)
            .map_err(|_| Reject::InvalidSource)?;
        if issued.ordered <= 0
            || row.original.buy != issued.ordered
            || add(row.original.held, row.original.buy) != Some(row.original.requested)
        {
            return Err(Reject::InvalidSource.into());
        }
        let binding = Binding {
            row,
            purchase: selection.purchase,
        };
        let lines = self.db.collection::<Document>(LINES);
        let exact = lines
            .find_one(doc! {"purchaseKey": purchase_key(sales.scope, issued.plan, issued.purchase)})
            .selection_criteria(primary())
            .session(&mut *session)
            .await?;
        let (accepted, sequence) = if let Some(record) = exact {
            let (line, _) = records::read_line(&record)?;
            if line.binding != binding {
                return Err(Reject::InvalidState.into());
            }
            (line.allocated, line.sequence)
        } else {
            if lines
                .find_one(doc! {"_id": row_key(&binding.row.key)})
                .projection(doc! {"_id": 1})
                .selection_criteria(primary())
                .session(session)
                .await?
                .is_some()
            {
                return Err(Reject::InvalidState.into());
            }
            // Every accepted lot advances the head in its own transaction;
            // preparation alone never creates a head.
            (0, 0)
        };
        Ok(Checkpoint {
            binding,
            accepted,
            sequence,
            observed_at: DateTime::now(),
        })
    }

    pub(super) async fn receipt_history(
        &self,
        session: &mut ClientSession,
        binding: &Binding,
        expected_sequence: i32,
    ) -> Result<ReceiptHistory, Step> {
        if expected_sequence > MAX_TIMING_RECEIPTS {
            return Ok(ReceiptHistory::LimitExceeded);
        }
        let row = &binding.row.key;
        let scope = row.sales.scope;
        let selector = purchase_key(scope, row.plan, binding.purchase);
        let mut cursor = self
            .db
            .collection::<Document>(RECEIPTS)
            .find(doc! {PURCHASE_KEY: selector})
            .hint(Hint::Name(TIMING_INDEX.to_owned()))
            .sort(doc! {SEQUENCE: 1})
            .limit(i64::from(MAX_TIMING_RECEIPTS) + 1)
            .selection_criteria(primary())
            .session(&mut *session)
            .await?;
        let mut receipts = Vec::new();
        let (mut sequence, mut accepted, mut located) = (0, 0, 0);
        while let Some(record) = cursor.next(session).await.transpose()? {
            sequence += 1;
            if sequence > expected_sequence {
                return Err(Reject::InvalidState.into());
            }
            let key = record
                .get_document("_id")
                .map_err(|_| Reject::InvalidState)?;
            let receipt = records::id(key, "receiptId")?;
            let actor = records::id(&record, "actorId")?;
            let saved = records::read_intent(scope, actor, receipt, &record)?
                .confirmed
                .ok_or(Reject::InvalidState)?;
            let effect = &saved.effect;
            accepted = add(accepted, effect.command.pieces).ok_or(Reject::InvalidState)?;
            if effect.command.bin.is_some() {
                located = add(located, effect.command.pieces).ok_or(Reject::InvalidState)?;
            }
            if effect.line.binding != *binding
                || effect.line.sequence != sequence
                || effect.line.allocated != accepted
                || effect.line.located != located
            {
                return Err(Reject::InvalidState.into());
            }
            receipts.push(*saved);
        }
        if sequence != expected_sequence {
            return Err(Reject::InvalidState.into());
        }
        Ok(ReceiptHistory::Complete(receipts))
    }
}
