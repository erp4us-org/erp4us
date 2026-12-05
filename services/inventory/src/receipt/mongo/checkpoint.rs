use super::{
    Binding, DateTime, Document, Failure, IssuedLine, LINES, Reject, Selection, Store, doc,
    primary, purchase_key, records, row_key, sales_key,
};
use crate::receipt::add;

#[derive(Debug)]
pub(in crate::receipt) struct Checkpoint {
    pub(in crate::receipt) binding: Binding,
    pub(in crate::receipt) accepted: i32,
    pub(in crate::receipt) sequence: i32,
    pub(in crate::receipt) observed_at: DateTime,
}

impl Store {
    pub(in crate::receipt) async fn receipt_checkpoint(
        &self,
        selection: Selection,
        issued: &IssuedLine<'_>,
    ) -> Result<Checkpoint, Failure> {
        let sales = selection.sales;
        if issued.scope != sales.scope
            || issued.purchase != selection.purchase
            || issued.actor != selection.actor
            || issued.unit != "EA"
            || !issued.item.valid()
        {
            return Err(Failure::Rejected(Reject::InvalidSource));
        }

        self.read_snapshot(async |session| {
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
                .find_one(
                    doc! {"purchaseKey": purchase_key(sales.scope, issued.plan, issued.purchase)},
                )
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
        })
        .await
    }
}
