use crate::{
    domain::{Article, RegisterArticle, Scope},
    store::{InsertError, Store},
};
use serde::Deserialize;
use std::{env, io};
use time::OffsetDateTime;
use uuid::Uuid;

mod v2;

#[derive(Deserialize)]
struct Fixture {
    scope: FixtureScope,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    articles: Vec<SeedArticle>,
}

#[derive(Deserialize)]
struct FixtureScope {
    tenant: Uuid,
    organization: Uuid,
    actor: Uuid,
}

#[derive(Deserialize)]
struct SeedArticle {
    id: Uuid,
    sku: String,
    name: String,
}

pub(crate) async fn seed(store: &Store) -> io::Result<()> {
    match env::var("ERP4US_NOVAMOTION_PROFILE").as_deref() {
        Ok("v1") | Err(env::VarError::NotPresent) => seed_v1(store).await,
        Ok("v2") => v2::seed(store, v2::Totals::configured()?).await,
        _ => Err(io::Error::other(
            "ERP4US_NOVAMOTION_PROFILE must be v1 or v2",
        )),
    }
}

async fn seed_v1(store: &Store) -> io::Result<()> {
    let fixture: Fixture = serde_json::from_str(include_str!("novamotion-articles-v1.json"))
        .map_err(|_| io::Error::other("Invalid NovaMotion Article fixture"))?;
    let scope = Scope {
        tenant: fixture.scope.tenant,
        organization: fixture.scope.organization,
        actor: fixture.scope.actor,
    };
    let articles = fixture
        .articles
        .into_iter()
        .map(|row| {
            Ok(Article {
                id: row.id,
                created_at: fixture.created_at,
                ..Article::register(
                    scope,
                    RegisterArticle {
                        sku: row.sku,
                        name: row.name,
                    },
                )
                .map_err(io::Error::other)?
            })
        })
        .collect::<io::Result<Vec<_>>>()?;

    for article in &articles {
        insert_article(store, scope, article).await?;
    }
    tracing::info!("NovaMotion Article seed v1 applied");
    Ok(())
}

async fn insert_article(store: &Store, scope: Scope, article: &Article) -> io::Result<()> {
    let trace_id = article.id.simple().to_string();
    let traceparent = format!("00-{trace_id}-{}-00", &trace_id[16..]);
    match store.insert(article, &traceparent).await {
        Ok(()) => Ok(()),
        Err(InsertError::Conflict) => {
            // A replay of this identity preserves any later owner-side edits.
            let existing = store
                .find_by_sku(scope, &article.sku)
                .await
                .map_err(|_| io::Error::other("Cannot verify NovaMotion Article replay"))?;
            if existing.is_some_and(|existing| existing.id == article.id) {
                Ok(())
            } else {
                Err(io::Error::other(
                    "NovaMotion Article seed identity conflict",
                ))
            }
        }
        Err(InsertError::Database(_)) => {
            Err(io::Error::other("Cannot persist NovaMotion Article seed"))
        }
    }
}
