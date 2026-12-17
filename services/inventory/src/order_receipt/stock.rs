//! One guarded warehouse balance per SKU. Releases have separate quantities; the
//! warehouse totals are checked against them before any stock is used.
use super::{ArticleVersion, Rejected, reject};
use crate::legacy_stock;
use mongodb::{
    bson::{self, Document},
    error::Result,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod holds;
pub(crate) use holds::Hold;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Layer {
    pub version: Option<ArticleVersion>,
    pub available: i32,
    pub on_hand: Option<i32>,
}

pub(crate) struct Pool(Vec<Layer>);

impl Pool {
    pub(crate) fn read(row: &Document) -> Result<Self> {
        let invalid = || reject(Rejected::Inconsistent);
        let available = legacy_stock::aggregate(row).map_err(|_| invalid())?;
        let on_hand = row
            .get("onHand")
            .map(|v| v.as_i32().filter(|n| *n >= available).ok_or_else(invalid))
            .transpose()?;
        let Some(stored) = row.get("versionBalances") else {
            let version = ArticleVersion::read(row, "articleVersion")?;
            return Ok(Self(vec![Layer {
                version,
                available,
                on_hand,
            }]));
        };
        let mut layers: Vec<Layer> = bson::from_bson(stored.clone()).map_err(|_| invalid())?;
        if layers.len() < 2 || row.contains_key("articleVersion") {
            return Err(invalid());
        }
        let mut ids = BTreeSet::new();
        let mut labels = BTreeSet::new();
        let mut article = None;
        let mut free = 0_i32;
        let mut physical = 0_i32;
        for layer in &layers {
            let version = layer.version.as_ref().ok_or_else(invalid)?;
            if !version.valid()
                || !ids.insert(version.version_id)
                || !labels.insert(&version.label)
                || *article.get_or_insert(version.article_id) != version.article_id
                || layer.available < 0
                || layer.on_hand.is_some() != on_hand.is_some()
                || layer.on_hand.is_some_and(|n| n < layer.available)
            {
                return Err(invalid());
            }
            free = free.checked_add(layer.available).ok_or_else(invalid)?;
            physical = physical
                .checked_add(layer.on_hand.unwrap_or_default())
                .ok_or_else(invalid)?;
        }
        if free != available || on_hand.is_some_and(|n| n != physical) {
            return Err(invalid());
        }
        layers.sort_by_key(|layer| layer.version.as_ref().and_then(ArticleVersion::numbers));
        Ok(Self(layers))
    }

    pub(crate) fn layers(&self) -> &[Layer] {
        &self.0
    }

    pub(crate) fn totals(&self) -> (Option<i32>, i32) {
        self.sum(|_| true)
    }

    fn sum(&self, include: impl Fn(&Layer) -> bool) -> (Option<i32>, i32) {
        let mut available = 0;
        let mut physical = self.0.first().and_then(|layer| layer.on_hand).map(|_| 0);
        for layer in self.0.iter().filter(|layer| include(layer)) {
            available += layer.available;
            physical = physical.zip(layer.on_hand).map(|(sum, n)| sum + n);
        }
        (physical, available)
    }

    pub(crate) fn compatible(&self, offered: Option<&ArticleVersion>) -> (Option<i32>, i32) {
        self.sum(|layer| ArticleVersion::satisfies(layer.version.as_ref(), offered))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;
    use uuid::Uuid;

    fn layer(id: u128, label: &str, available: i32) -> Document {
        doc! {
            "version": {"articleId": Uuid::from_u128(1).to_string(),
                "versionId": Uuid::from_u128(id).to_string(), "label": label},
            "available": available, "onHand": available + 1,
        }
    }

    #[test]
    fn coverage_counts_only_replacements_and_sorts_minors_numerically() {
        let row = doc! {"available": 17, "onHand": 21, "versionBalances": [
            layer(4,"v1.10",4), layer(2,"v1.0",2), layer(5,"v2.0",8), layer(3,"v1.2",3)
        ]};
        let pool = Pool::read(&row).unwrap();
        let minimum = pool.layers()[1].version.as_ref().unwrap();
        assert_eq!(minimum.label, "v1.2");
        assert_eq!(pool.compatible(Some(minimum)), (Some(9), 7));
        assert_eq!(pool.compatible(None), (Some(12), 9));
        assert_eq!(pool.totals(), (Some(21), 17));
        assert!(legacy_stock::available(&row).is_err());
    }

    #[test]
    fn split_hold_ships_oldest_first_and_releases_only_the_remainder() {
        let row = doc! {"available": 16, "onHand": 19, "versionBalances": [
            layer(4,"v1.10",5), layer(5,"v2.0",8), layer(3,"v1.2",3)
        ]};
        let mut pool = Pool::read(&row).unwrap();
        let mut line = doc! {"offeredVersion": layer(3,"v1.2",3).get_document("version").unwrap(), "reserved": 0};
        let hold = pool.resize(&line, 10).unwrap();
        assert_eq!(hold.reserved, 8);
        hold.write(&mut line).unwrap();
        assert_eq!(pool.totals(), (Some(19), 8));
        let (rest, shipped) = pool.ship(&line, 4).unwrap();
        assert_eq!(
            shipped
                .iter()
                .map(|p| (p.article_version.label.as_str(), p.quantity))
                .collect::<Vec<_>>(),
            [("v1.2", 3), ("v1.10", 1)]
        );
        assert_eq!(pool.totals(), (Some(15), 8));
        let update = rest.update(doc! {}).unwrap();
        assert!(
            update
                .get_document("$unset")
                .unwrap()
                .contains_key("reservedVersions")
        );
        let remaining = update.get_document("$set").unwrap();
        assert_eq!(remaining.get_i32("reserved"), Ok(4));
        assert!(pool.ship(remaining, 5).is_err());
        pool.resize(remaining, 0).unwrap();
        assert_eq!(pool.totals(), (Some(15), 12));
        assert_eq!(pool.compatible(None), (Some(6), 4));
    }

    #[test]
    fn refuses_ambiguous_release_or_inconsistent_totals() {
        for other in [
            layer(2, "v1.1", 2),
            layer(3, "v1.0", 2),
            layer(3, "v1.1", 3),
        ] {
            assert!(
                Pool::read(&doc! {"available": 4, "onHand": 6,
                "versionBalances": [layer(2,"v1.0",2), other]})
                .is_err()
            );
        }
    }
}
