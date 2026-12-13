//! Quantity accounting for a confirmed partial-delivery line.

use super::{Commitment, Reject};
use crate::netting::positive;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Progress {
    revision: i32,
    shipped: i32,
    commitments: Vec<Commitment>,
}

impl Progress {
    fn held(&self) -> Result<i32, Reject> {
        self.commitments.iter().try_fold(0_i32, |sum, bin| {
            sum.checked_add(positive(&bin.quantity).ok_or(Reject::Conflict)?)
                .ok_or(Reject::Conflict)
        })
    }

    fn backordered(&self, ordered: i32) -> Result<i32, Reject> {
        ordered
            .checked_sub(self.shipped)
            .and_then(|open| open.checked_sub(self.held().ok()?))
            .filter(|missing| *missing >= 0)
            .ok_or(Reject::Conflict)
    }

    fn allocate(&mut self, ordered: i32, added: Vec<Commitment>) -> Result<(), Reject> {
        let revision = self.revision.checked_add(1).ok_or(Reject::Conflict)?;
        let mut next = self.clone();
        for bin in added {
            if let Some(held) = next
                .commitments
                .iter_mut()
                .find(|held| held.location_id == bin.location_id)
            {
                let quantity = positive(&held.quantity)
                    .zip(positive(&bin.quantity))
                    .and_then(|(held, added)| held.checked_add(added))
                    .ok_or(Reject::Conflict)?;
                held.quantity = quantity.to_string();
            } else {
                next.commitments.push(bin);
            }
        }
        next.backordered(ordered)?;
        next.revision = revision;
        *self = next;
        Ok(())
    }

    fn dispatch(&mut self, quantity: i32) -> Result<Vec<Commitment>, Reject> {
        if quantity <= 0 || quantity > self.held()? {
            return Err(Reject::Conflict);
        }
        let revision = self.revision.checked_add(1).ok_or(Reject::Conflict)?;
        let shipped = self.shipped.checked_add(quantity).ok_or(Reject::Conflict)?;
        let mut remaining = quantity;
        let mut consumed = Vec::new();
        for bin in &mut self.commitments {
            if remaining == 0 {
                break;
            }
            let held = positive(&bin.quantity).ok_or(Reject::Conflict)?;
            let take = remaining.min(held);
            consumed.push(Commitment {
                location_id: bin.location_id,
                quantity: take.to_string(),
            });
            bin.quantity = (held - take).to_string();
            remaining -= take;
        }
        self.commitments.retain(|bin| bin.quantity != "0");
        self.revision = revision;
        self.shipped = shipped;
        Ok(consumed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn bin(id: u128, quantity: i32) -> Commitment {
        Commitment {
            location_id: Uuid::from_u128(id),
            quantity: quantity.to_string(),
        }
    }

    #[test]
    fn partial_dispatch_keeps_the_unshipped_hold_and_backorder_distinct() {
        let mut line = Progress::default();
        line.allocate(10, vec![bin(1, 4), bin(2, 2)]).unwrap();
        assert!(line.dispatch(7).is_err());
        assert_eq!(line.revision, 1);
        assert_eq!(line.dispatch(5).unwrap(), [bin(1, 4), bin(2, 1)]);
        assert_eq!(
            (
                line.shipped,
                line.held().unwrap(),
                line.backordered(10).unwrap()
            ),
            (5, 1, 4)
        );
        assert!(line.allocate(10, vec![bin(2, 5)]).is_err());
        line.allocate(10, vec![bin(2, 4)]).unwrap();
        assert_eq!(line.dispatch(5).unwrap(), [bin(2, 5)]);
        assert_eq!(
            (
                line.shipped,
                line.held().unwrap(),
                line.backordered(10).unwrap()
            ),
            (10, 0, 0)
        );
    }
}
