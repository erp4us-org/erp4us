//! Provider-neutral AI usage admission: a hard monthly cost ledger plus bounded
//! per-session token accounting.
//!
//! Every model call reserves its worst-case charge *before* it starts. The
//! reservation is persisted first, so a crash, a dropped request or a provider
//! that reports no usage can never lower the recorded spend. Only a provider
//! response with known, in-bound usage refunds the unused part.
//!
//! [`Metered`] applies the ledger at the provider boundary, so intent routing,
//! assistant chat, embeddings and any later route are admitted by the same code.
use erp4us_model_adapter::v1::{
    CallBudget, ModelDescriptor, ModelProvider, ModelRequest, ProviderError, ProviderResponse,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

/// The public demonstration environment may never exceed EUR 20 per month.
pub(super) const PUBLIC_DEMO_CEILING_MICRO_EUR: u64 = 20_000_000;
const MAX_SESSIONS: usize = 4096;
const SESSION_IDLE: Duration = Duration::from_secs(3600);
const LEDGER_FILE_LIMIT: u64 = 1024;

/// Price per million tokens in micro-EUR. Unknown prices are not representable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Cost {
    /// The operator asserts that calls have no marginal charge (local models).
    Free,
    Metered {
        input_micro_eur_per_million: u32,
        output_micro_eur_per_million: u32,
    },
}

impl Cost {
    /// Upper bound for a call, rounded up. `None` only on overflow.
    pub(super) fn charge(self, input_tokens: u32, output_tokens: u32) -> Option<u64> {
        match self {
            Self::Free => Some(0),
            Self::Metered {
                input_micro_eur_per_million: input,
                output_micro_eur_per_million: output,
            } => {
                let micro = u128::from(input_tokens) * u128::from(input)
                    + u128::from(output_tokens) * u128::from(output);
                u64::try_from(micro.div_ceil(1_000_000)).ok()
            }
        }
    }

    pub(super) fn is_metered(self) -> bool {
        matches!(self, Self::Metered { .. })
    }

    /// A metered price must be positive so a typo cannot make paid calls look free.
    /// Embedding models have no completion tokens and may declare a zero output price.
    pub(super) fn priced(self, embedding: bool) -> bool {
        match self {
            Self::Free => true,
            Self::Metered {
                input_micro_eur_per_million: input,
                output_micro_eur_per_million: output,
            } => input > 0 && (embedding || output > 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Denied {
    /// The monthly or session limit would be exceeded.
    Budget,
    /// The ledger cannot be read or persisted; metered calls fail closed.
    LedgerUnavailable,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    month: String,
    reserved_micro_eur: u64,
}

struct Month {
    label: String,
    reserved: u64,
}

pub(super) struct Ledger {
    limit: u64,
    path: Option<PathBuf>,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
    state: Mutex<Month>,
}

/// Dropping a reservation without `settle` keeps the worst case charged.
#[must_use]
pub(super) struct Reservation {
    micro_eur: u64,
    month: String,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Calendar month in UTC, `YYYY-MM` (civil-from-days).
pub(super) fn month_label(unix_seconds: u64) -> String {
    let days = i64::try_from(unix_seconds / 86_400).unwrap_or(0) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

impl Ledger {
    pub(super) fn open(limit: u64, path: Option<&Path>) -> Result<Self, Denied> {
        Self::open_with_clock(limit, path, unix_now)
    }

    pub(super) fn open_with_clock(
        limit: u64,
        path: Option<&Path>,
        clock: impl Fn() -> u64 + Send + Sync + 'static,
    ) -> Result<Self, Denied> {
        let mut month = Month {
            label: month_label(clock()),
            reserved: 0,
        };
        let ledger = |month| Self {
            limit,
            path: path.map(Path::to_path_buf),
            clock: Box::new(clock),
            state: Mutex::new(month),
        };
        let Some(path) = path else {
            return Ok(ledger(month));
        };
        if path.exists() {
            let stored = read_ledger(path)?;
            // A stored month that is not in the past means the clock moved back;
            // keep that month so spend is never forgotten.
            if stored.month >= month.label {
                month = Month {
                    label: stored.month,
                    reserved: stored.reserved_micro_eur,
                };
            }
        } else {
            // First start: prove the file is writable now, not at the first paid call.
            write_ledger(path, &month.label, 0)?;
        }
        Ok(ledger(month))
    }

    pub(super) fn limit(&self) -> u64 {
        self.limit
    }

    pub(super) fn is_persistent(&self) -> bool {
        self.path.is_some()
    }

    /// Reserve `micro_eur` against the current UTC month.
    pub(super) fn reserve(&self, micro_eur: u64) -> Result<Reservation, Denied> {
        let mut month = self.state.lock().map_err(|_| Denied::LedgerUnavailable)?;
        let label = month_label((self.clock)());
        // Only move forward: a clock that steps back must not reset the month's spend.
        if label > month.label {
            *month = Month { label, reserved: 0 };
        }
        let total = month
            .reserved
            .checked_add(micro_eur)
            .filter(|total| *total <= self.limit)
            .ok_or(Denied::Budget)?;
        if micro_eur > 0 {
            self.persist(&month.label, total)?;
        }
        month.reserved = total;
        Ok(Reservation {
            micro_eur,
            month: month.label.clone(),
        })
    }

    /// Refund the unused part when the provider reported usage within the reserved
    /// bound. Usage above the reservation is charged in addition, even past the limit,
    /// so the next admission fails closed. Unknown usage keeps the worst case.
    pub(super) fn settle(&self, reservation: Reservation, actual: Option<u64>) {
        let Some(actual) = actual.filter(|actual| *actual != reservation.micro_eur) else {
            return;
        };
        let Ok(mut month) = self.state.lock() else {
            return;
        };
        if month.label != reservation.month {
            return;
        }
        month.reserved = if actual < reservation.micro_eur {
            month
                .reserved
                .saturating_sub(reservation.micro_eur - actual)
        } else {
            month
                .reserved
                .saturating_add(actual - reservation.micro_eur)
        };
        // A failed refund write leaves the file at the higher, safer amount.
        let _ = self.persist(&month.label, month.reserved);
    }

    pub(super) fn reserved(&self) -> u64 {
        self.state.lock().map_or(self.limit, |month| month.reserved)
    }

    fn persist(&self, label: &str, reserved: u64) -> Result<(), Denied> {
        self.path
            .as_deref()
            .map_or(Ok(()), |path| write_ledger(path, label, reserved))
    }
}

/// Write through a synced temporary file and an atomic rename, so a crash leaves
/// either the previous or the new amount and never a partial file.
fn write_ledger(path: &Path, label: &str, reserved: u64) -> Result<(), Denied> {
    let bytes = serde_json::to_vec(&Stored {
        month: label.to_owned(),
        reserved_micro_eur: reserved,
    })
    .map_err(|_| Denied::LedgerUnavailable)?;
    let mut temporary = path.to_path_buf().into_os_string();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    std::fs::File::create(&temporary)
        .and_then(|mut file| {
            file.write_all(&bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, path))
        .map_err(|_| Denied::LedgerUnavailable)?;
    // Best effort: persist the rename itself where the platform allows opening a directory.
    if let Some(directory) = path.parent().and_then(|dir| std::fs::File::open(dir).ok()) {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn read_ledger(path: &Path) -> Result<Stored, Denied> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|_| Denied::LedgerUnavailable)?;
    let mut bytes = Vec::new();
    file.take(LEDGER_FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Denied::LedgerUnavailable)?;
    if bytes.len() as u64 > LEDGER_FILE_LIMIT {
        return Err(Denied::LedgerUnavailable);
    }
    let stored: Stored = serde_json::from_slice(&bytes).map_err(|_| Denied::LedgerUnavailable)?;
    let valid = stored.month.len() == 7
        && stored.month.bytes().enumerate().all(|(index, byte)| {
            if index == 4 {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        });
    valid.then_some(stored).ok_or(Denied::LedgerUnavailable)
}

/// Wraps a provider so that every call, whatever the request kind, reserves its
/// worst-case price in the shared ledger before the provider is contacted.
/// There is no way to build an enabled route without it.
pub(super) struct Metered<P> {
    inner: P,
    ledger: Arc<Ledger>,
    cost: Cost,
}

impl<P> Metered<P> {
    pub(super) fn new(inner: P, ledger: Arc<Ledger>, cost: Cost) -> Self {
        Self {
            inner,
            ledger,
            cost,
        }
    }
}

impl<P: ModelProvider + Sync> ModelProvider for Metered<P> {
    fn descriptor(&self) -> ModelDescriptor<'_> {
        self.inner.descriptor()
    }

    async fn invoke(
        &self,
        request: ModelRequest<'_>,
        budget: CallBudget,
    ) -> Result<ProviderResponse, ProviderError> {
        // An embedding has no completion tokens.
        let output_tokens = match request {
            ModelRequest::Embed { .. } => 0,
            _ => budget.max_output_tokens,
        };
        let worst = self
            .cost
            .charge(budget.max_input_tokens, output_tokens)
            .ok_or(ProviderError::BudgetExceeded)?;
        let reservation = self
            .ledger
            .reserve(worst)
            .map_err(|_| ProviderError::BudgetExceeded)?;
        // Dropping this future, a provider error or a timeout keeps the worst case charged.
        let response = self.inner.invoke(request, budget).await?;
        let actual = response
            .usage
            .and_then(|used| self.cost.charge(used.input_tokens, used.output_tokens));
        self.ledger.settle(reservation, actual);
        Ok(response)
    }
}

/// Token accounting per verified actor and client-chosen session ID. Sessions
/// are never evicted while active, so a limit cannot be reset by creating
/// sessions; a full table rejects new sessions instead.
pub(super) struct Sessions {
    limit: u64,
    table: Mutex<HashMap<(Uuid, Uuid), Entry>>,
}

struct Entry {
    tokens: u64,
    touched: std::time::Instant,
}

impl Sessions {
    pub(super) fn new(limit: u64) -> Self {
        Self {
            limit,
            table: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn reserve(&self, actor: Uuid, session: Uuid, tokens: u64) -> Result<(), Denied> {
        let mut table = self.table.lock().map_err(|_| Denied::Budget)?;
        let now = std::time::Instant::now();
        if table.len() >= MAX_SESSIONS {
            table.retain(|_, entry| now.duration_since(entry.touched) < SESSION_IDLE);
        }
        if table.len() >= MAX_SESSIONS && !table.contains_key(&(actor, session)) {
            return Err(Denied::Budget);
        }
        let entry = table.entry((actor, session)).or_insert(Entry {
            tokens: 0,
            touched: now,
        });
        if now.duration_since(entry.touched) >= SESSION_IDLE {
            entry.tokens = 0;
        }
        let total = entry
            .tokens
            .checked_add(tokens)
            .filter(|total| *total <= self.limit)
            .ok_or(Denied::Budget)?;
        entry.tokens = total;
        entry.touched = now;
        Ok(())
    }

    pub(super) fn refund(&self, actor: Uuid, session: Uuid, tokens: u64) {
        if let Ok(mut table) = self.table.lock()
            && let Some(entry) = table.get_mut(&(actor, session))
        {
            entry.tokens = entry.tokens.saturating_sub(tokens);
        }
    }
}

#[cfg(test)]
mod tests;
