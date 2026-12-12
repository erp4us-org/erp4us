//! Serialize stock writers even when there is no balance document to lock.

use crate::stock_identity::canonical_id;
use futures_util::future::BoxFuture;
use mongodb::{
    ClientSession, Collection, Database,
    bson::{Document, doc},
    error::{Error, ErrorKind, Result, WriteFailure},
    options::ReturnDocument,
};
use uuid::Uuid;

const LEGACY: &str = "legacy-whole-ea";

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Denied {
    InvalidIdentity,
    IncompatibleRepresentation,
    ConcurrentFirstWrite,
    #[cfg(test)]
    HistoricalStock,
}

pub(crate) fn guards(db: &Database) -> Collection<Document> {
    db.collection("stock_admissions")
}

pub(crate) async fn legacy(
    db: &Database,
    balance_id: &Document,
    session: &mut ClientSession,
) -> Result<()> {
    let key = canonical_id(balance_id).ok_or_else(|| Error::custom(Denied::InvalidIdentity))?;
    crate::warehouse::lock_for_stock(db, &key, session).await?;
    touch(&guards(db), &key, LEGACY, session).await.map(|_| ())
}

async fn touch(
    guards: &Collection<Document>,
    key: &Document,
    representation: &str,
    session: &mut ClientSession,
) -> Result<bool> {
    let guard = guards
        .find_one_and_update(
            doc! {"_id": key},
            doc! {
                "$setOnInsert": {"representation": representation},
                // Force a real write, including for a zero-allocation result.
                "$set": {"writeToken": Uuid::new_v4().to_string()},
            },
        )
        .upsert(true)
        .return_document(ReturnDocument::Before)
        .session(session)
        .await
        .map_err(|error| {
            let duplicate = match &*error.kind {
                ErrorKind::Command(error) => error.code == 11000,
                ErrorKind::Write(WriteFailure::WriteError(error)) => error.code == 11000,
                _ => false,
            };
            if duplicate && !error.contains_label("TransientTransactionError") {
                Error::custom(Denied::ConcurrentFirstWrite)
            } else {
                error
            }
        })?;
    match guard {
        None => Ok(true),
        Some(row) if row.get_str("representation") == Ok(representation) => Ok(false),
        Some(_) => Err(Error::custom(Denied::IncompatibleRepresentation)),
    }
}

pub(crate) fn concurrent_first_write(error: &Error) -> bool {
    error.get_custom::<Denied>() == Some(&Denied::ConcurrentFirstWrite)
}

pub(crate) async fn transaction<T, C>(
    db: &Database,
    context: C,
    operation: impl for<'a> Fn(&'a mut ClientSession, &'a C) -> BoxFuture<'a, Result<T>>,
) -> Result<T> {
    let mut session = db.client().start_session().await?;
    // The driver handles transient transactions and uncertain commits.
    // Retry an unlabelled duplicate only from the guard's first upsert,
    // after and_run has aborted the attempt. No commit was attempted.
    for _ in 0..2 {
        match session
            .start_transaction()
            .and_run(&context, |session, ctx| operation(session, *ctx))
            .await
        {
            Err(error) if concurrent_first_write(&error) => (),
            result => return result,
        }
    }
    session
        .start_transaction()
        .and_run(&context, |session, ctx| operation(session, *ctx))
        .await
}

#[cfg(test)]
pub(crate) mod exact;
#[cfg(test)]
mod tests;
