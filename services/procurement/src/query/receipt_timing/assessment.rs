use super::{EffectiveCompleteness, Timing, pieces, utc};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use mongodb::bson::DateTime;
use serde::Serialize;

pub(in crate::query) fn business_zone(value: &str) -> Option<TimeZone> {
    if value.is_empty() || value.len() > 64 {
        return None;
    }
    let zone = TimeZone::get(value).ok()?;
    // Exclude the unknown-zone sentinel as well as fixed offsets.
    zone.iana_name()?;
    Some(zone)
}

#[derive(Serialize)]
pub(in crate::query) struct Assessment {
    definition: &'static str,
    business_zone: String,
    exclusive_deadline_utc: Option<String>,
    business_observation_date: Option<String>,
    promise_window: PromiseWindow,
    posting_fulfillment: PostingFulfillment,
    posted_fulfillment_ratio: Option<EaRatio>,
    on_time_observed_ratio: Option<EaRatio>,
    late_observed_ea: Option<u32>,
    timing_evidence: TimingEvidence,
}

#[derive(Serialize)]
struct EaRatio {
    numerator_ea: u32,
    denominator_ea: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum PromiseWindow {
    Unknown,
    NotYetDue,
    DeadlinePassed,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum PostingFulfillment {
    Unknown,
    NoPostings,
    Partial,
    Full,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum TimingEvidence {
    ReceiptSourceUnavailable,
    OriginalPromiseUnrecorded,
    BusinessBoundaryUnavailable,
    NoReceipts,
    Incomplete,
    Complete,
}

fn exclusive_deadline(date: &str, zone: &TimeZone) -> Option<Timestamp> {
    let following_midnight = date.parse::<Date>().ok()?.tomorrow().ok()?.at(0, 0, 0, 0);
    // Do not move an ambiguous or nonexistent midnight to another instant.
    zone.to_ambiguous_zoned_datetime(following_midnight)
        .unambiguous()
        .ok()
        .map(|deadline| deadline.timestamp())
}

impl Assessment {
    // The only live caller passes Timing returned by the scoped, reconciled owner read.
    pub(in crate::query) fn observe(
        timing: Option<&Timing>,
        ordered_pieces: &str,
        original_promise: Option<&str>,
        zone_name: String,
        zone: &TimeZone,
    ) -> Self {
        let mut result = Self {
            definition: "observed-purchase-line-delivery/1-proposal",
            business_zone: zone_name,
            exclusive_deadline_utc: None,
            business_observation_date: None,
            promise_window: PromiseWindow::Unknown,
            posting_fulfillment: PostingFulfillment::Unknown,
            posted_fulfillment_ratio: None,
            on_time_observed_ratio: None,
            late_observed_ea: None,
            timing_evidence: TimingEvidence::ReceiptSourceUnavailable,
        };
        let Some((timing, ordered, accepted, observed)) = timing.and_then(|timing| {
            Some((
                timing,
                pieces(ordered_pieces)?,
                pieces(&timing.checkpoint.accepted_pieces)?,
                Timestamp::from_millisecond(
                    utc(&timing.checkpoint.observed_at)?.timestamp_millis(),
                )
                .ok()?,
            ))
        }) else {
            return result;
        };

        result.posted_fulfillment_ratio = Some(EaRatio {
            numerator_ea: accepted,
            denominator_ea: ordered,
        });
        result.posting_fulfillment = match accepted {
            0 => PostingFulfillment::NoPostings,
            amount if amount == ordered => PostingFulfillment::Full,
            _ => PostingFulfillment::Partial,
        };
        let Some(original_promise) = original_promise else {
            result.timing_evidence = TimingEvidence::OriginalPromiseUnrecorded;
            return result;
        };
        let Some(deadline) = exclusive_deadline(original_promise, zone) else {
            result.timing_evidence = TimingEvidence::BusinessBoundaryUnavailable;
            return result;
        };
        result.exclusive_deadline_utc = Some(deadline.to_string());
        result.business_observation_date =
            Some(observed.to_zoned_datetime(zone.clone()).date().to_string());
        result.promise_window = if observed < deadline {
            PromiseWindow::NotYetDue
        } else {
            PromiseWindow::DeadlinePassed
        };
        result.timing_evidence = match timing.effective_time_completeness {
            EffectiveCompleteness::NoReceipts => TimingEvidence::NoReceipts,
            EffectiveCompleteness::Incomplete => TimingEvidence::Incomplete,
            EffectiveCompleteness::Complete => {
                let deadline = DateTime::from_millis(deadline.as_millisecond());
                let on_time = timing.receipts.iter().try_fold(0u32, |total, lot| {
                    if utc(lot.effective_accepted_at.as_deref()?)? < deadline {
                        total.checked_add(pieces(&lot.pieces)?)
                    } else {
                        Some(total)
                    }
                });
                if let Some((on_time, late)) =
                    on_time.and_then(|on_time| Some((on_time, accepted.checked_sub(on_time)?)))
                {
                    result.on_time_observed_ratio = Some(EaRatio {
                        numerator_ea: on_time,
                        denominator_ea: ordered,
                    });
                    result.late_observed_ea = Some(late);
                    TimingEvidence::Complete
                } else {
                    TimingEvidence::Incomplete
                }
            }
        };
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_exclusive_cutoff_using_iana_rules_without_shifting_gaps_or_folds() {
        let berlin = business_zone("Europe/Berlin").unwrap();
        assert_eq!(
            exclusive_deadline("2026-03-29", &berlin)
                .unwrap()
                .to_string(),
            "2026-03-29T22:00:00Z",
        );
        for (zone, promise) in [
            ("Pacific/Apia", "2011-12-29"),
            ("America/Havana", "2020-10-31"),
        ] {
            assert!(exclusive_deadline(promise, &business_zone(zone).unwrap()).is_none());
        }
        for unsupported in ["", "+01:00", "Etc/Unknown", "missing/zone"] {
            assert!(business_zone(unsupported).is_none());
        }
    }
}
