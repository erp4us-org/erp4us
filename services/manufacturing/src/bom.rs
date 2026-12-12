pub(crate) mod article;

use crate::{
    App, PLAN_READ, authorize,
    domain::{Authored, Component, Recipe},
    load_catalog, scope_filter,
};
use axum::{
    Json, Router,
    extract::{FromRequest, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    routing::{get, post},
};
use erp4us_identity::Scope;
use mongodb::{
    bson::{self, DateTime, Uuid as BsonUuid, doc},
    error::{ErrorKind, WriteFailure},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, time::Duration};
use uuid::Uuid;

const CREATE: &str = "manufacturing.bom-revision.create";

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/v1/manufacturing/bom-revisions", post(create))
        .route(
            "/v1/manufacturing/bom-revisions/{sku}/{revision}",
            get(read),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    sku: String,
    revision: String,
    components: Vec<Pin>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    sku: String,
    revision: Option<String>,
    pieces: u32,
}

#[derive(Serialize)]
struct Revision {
    sku: String,
    revision: String,
    article_id: Uuid,
    name: String,
    components: Vec<RevisionComponent>,
}

#[derive(Serialize)]
struct RevisionComponent {
    #[serde(flatten)]
    pin: Pin,
    article_id: Uuid,
    name: String,
}

impl Revision {
    fn from_recipe(recipe: &Recipe) -> Result<Self, StatusCode> {
        let authored = recipe.authored.as_ref().ok_or(StatusCode::NOT_FOUND)?;
        let components = recipe
            .components
            .iter()
            .map(|component| {
                Ok(RevisionComponent {
                    pin: Pin {
                        sku: component.sku.clone(),
                        revision: component.revision.clone(),
                        pieces: component.pieces,
                    },
                    article_id: component
                        .article_id
                        .map(|id| Uuid::from_bytes(id.bytes()))
                        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
                    name: component.name.clone(),
                })
            })
            .collect::<Result<_, StatusCode>>()?;
        Ok(Self {
            sku: recipe.sku.clone(),
            revision: recipe.revision.clone(),
            article_id: Uuid::from_bytes(authored.article_id.bytes()),
            name: authored.name.clone(),
            components,
        })
    }
}

pub(crate) fn valid_sku(sku: &str) -> bool {
    (1..=32).contains(&sku.len())
        && sku
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn valid_revision(revision: &str) -> bool {
    (1..=32).contains(&revision.len())
        && !matches!(revision, "." | "..")
        && revision
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

impl Command {
    fn validate(&self) -> Result<(), StatusCode> {
        let mut skus = BTreeSet::new();
        if !valid_sku(&self.sku)
            || !valid_revision(&self.revision)
            || !(1..=32).contains(&self.components.len())
            || self.components.iter().any(|pin| {
                !valid_sku(&pin.sku)
                    || pin.sku == self.sku
                    || !skus.insert(&pin.sku)
                    || !pin.revision.as_deref().is_none_or(valid_revision)
                    || !(1..=1_000_000).contains(&pin.pieces)
            })
        {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        Ok(())
    }

    async fn resolve(self, bearer: &HeaderValue, scope: Scope) -> Result<Recipe, StatusCode> {
        let output = article::lookup(bearer, scope, &self.sku).await?;
        let mut components = Vec::with_capacity(self.components.len());
        for pin in self.components {
            let article = article::lookup(bearer, scope, &pin.sku).await?;
            components.push(Component {
                sku: pin.sku,
                revision: pin.revision,
                pieces: pin.pieces,
                name: article.name,
                article_id: Some(BsonUuid::from_bytes(*article.id.as_bytes())),
            });
        }
        Ok(Recipe {
            sku: self.sku,
            revision: self.revision,
            components,
            authored: Some(Authored {
                article_id: BsonUuid::from_bytes(*output.id.as_bytes()),
                name: output.name,
                created_by: BsonUuid::from_bytes(*scope.actor.as_bytes()),
                created_at: DateTime::now(),
            }),
        })
    }
}

async fn create(
    State(app): State<App>,
    request: Request,
) -> Result<(StatusCode, Json<Revision>), StatusCode> {
    let scope = authorize(&app.auth, request.headers(), CREATE)?;
    authorize(&app.auth, request.headers(), "master-data.article.read")?;
    let bearer = request
        .headers()
        .get(header::AUTHORIZATION)
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let Json(command) = Json::<Command>::from_request(request, &app)
        .await
        .map_err(|error| error.status())?;
    command.validate()?;
    let roots = command
        .components
        .iter()
        .filter_map(|pin| Some((pin.sku.clone(), pin.revision.clone()?)))
        .collect();
    let mut catalog = load_catalog(&app, scope, roots).await?.unwrap_or_default();
    if catalog.has_pin(&command.sku, &command.revision)
        || crate::structure::store::get(&app.boms, scope, &command.sku, &command.revision)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .is_some()
    {
        return Err(StatusCode::CONFLICT);
    }
    let recipe = tokio::time::timeout(Duration::from_secs(3), command.resolve(&bearer, scope))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    let recipe = catalog
        .append(recipe)
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    let response = Revision::from_recipe(recipe)?;
    let key = (recipe.sku.clone(), recipe.revision.clone());
    // One claim per scoped pin is shared with the draft API; it decides a concurrent create.
    if !crate::structure::claim_pin(&app, scope, &key)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    {
        return Err(StatusCode::CONFLICT);
    }
    if let Err(status) = save(&app, scope, recipe).await {
        crate::structure::store::release(&app.claims, scope, &key).await;
        return Err(status);
    }
    Ok((StatusCode::CREATED, Json(response)))
}

async fn save(app: &App, scope: Scope, recipe: &Recipe) -> Result<(), StatusCode> {
    let pin = doc! { "sku": &recipe.sku, "revision": &recipe.revision };
    let mut filter = scope_filter(scope.tenant, scope.organization);
    for field in ["catalog.recipes", "catalog.products", "authoredRecipes"] {
        filter.insert(field, doc! { "$not": { "$elemMatch": pin.clone() } });
    }
    let payload = bson::to_document(recipe).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let update = doc! {
        "$push": { "authoredRecipes": payload },
        "$setOnInsert": { "catalog": { "products": [], "recipes": [] }, "schemaVersion": 1 },
    };
    match app
        .catalogs
        .update_one(filter.clone(), update.clone())
        .upsert(true)
        .await
    {
        Ok(_) => Ok(()),
        Err(error) if matches!(&*error.kind, ErrorKind::Write(WriteFailure::WriteError(write)) if write.code == 11000) =>
        {
            // A concurrent first write may have initialized this scope. Append only if
            // the pin is still free. Validated dependencies cannot change or disappear.
            let result = app
                .catalogs
                .update_one(filter, update)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            if result.matched_count == 0 {
                return Err(StatusCode::CONFLICT);
            }
            Ok(())
        }
        Err(_) => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    Path((sku, revision)): Path<(String, String)>,
) -> Result<Json<Revision>, StatusCode> {
    let scope = authorize(&app.auth, &headers, PLAN_READ)?;
    if !valid_sku(&sku) || !valid_revision(&revision) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let catalog = load_catalog(&app, scope, vec![(sku.clone(), revision.clone())])
        .await?
        .ok_or(StatusCode::NOT_FOUND)?;
    let recipe = catalog
        .recipes
        .iter()
        .find(|r| r.sku == sku && r.revision == revision)
        .ok_or(StatusCode::NOT_FOUND)?;
    Revision::from_recipe(recipe).map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authored_snapshot_round_trips_from_written_bson() {
        let output = Uuid::new_v4();
        let component = Uuid::new_v4();
        let recipe = Recipe {
            sku: "KIT".into(),
            revision: "A".into(),
            components: vec![Component {
                sku: "CLIP".into(),
                pieces: 4,
                revision: None,
                name: "Clip".into(),
                article_id: Some(BsonUuid::from_bytes(*component.as_bytes())),
            }],
            authored: Some(Authored {
                article_id: BsonUuid::from_bytes(*output.as_bytes()),
                name: "Kit".into(),
                created_by: BsonUuid::from_bytes(*Uuid::new_v4().as_bytes()),
                created_at: DateTime::now(),
            }),
        };
        let document = bson::to_document(&recipe).unwrap();
        let stored: Recipe = bson::from_slice(&bson::to_vec(&document).unwrap()).unwrap();
        let revision = Revision::from_recipe(&stored).unwrap();
        assert_eq!(revision.article_id, output);
        assert_eq!(revision.components[0].article_id, component);
    }
}
