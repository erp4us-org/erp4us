use super::{
    Rejection, Result,
    catalog::{Criterion, Match, criteria_filter, summaries, validate_filters},
    discovery::page_position,
    exact_path,
    model::Object,
    repository::{list_assigned, matching_assignment},
};
use crate::{
    article_search::{Query, Rank},
    domain::{Scope, validate_article_name, validate_sku},
    store::Store,
};
use axum::{
    Extension, Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};

const CANDIDATE_LIMIT: u16 = 128;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    query: String,
    #[serde(default)]
    criteria: Vec<Object<Criterion>>,
    #[serde(default)]
    sort: Sort,
    limit: Option<u8>,
    after: Option<Object<Position>>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Sort {
    #[default]
    Relevance,
    Name,
    Sku,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Position {
    sku: String,
    name: String,
}

type SortKey<'a> = (bool, Option<Rank>, Option<&'a str>, &'a str);

impl Sort {
    fn key<'a>(self, rank: Rank, sku: &'a str, name: &'a str) -> SortKey<'a> {
        (
            rank != Rank::ExactSku,
            matches!(self, Self::Relevance).then_some(rank),
            matches!(self, Self::Name).then_some(name),
            sku,
        )
    }

    fn position<'a>(self, query: &Query, position: &'a Position) -> Result<SortKey<'a>> {
        validate_sku(&position.sku).map_err(|_| Rejection::BadQuery)?;
        validate_article_name(&position.name).map_err(|_| Rejection::BadQuery)?;
        let rank = query
            .rank_fields(&position.sku, &position.name)
            .ok_or(Rejection::BadQuery)?;
        Ok(self.key(rank, &position.sku, &position.name))
    }
}

#[derive(Serialize)]
pub(super) struct SearchPage {
    items: Vec<Match>,
    next_after: Option<Position>,
    truncated: bool,
}

pub(super) async fn search(
    State(store): State<Store>,
    Extension(scope): Extension<Scope>,
    Path(path): Path<(String, String)>,
    headers: HeaderMap,
    body: std::result::Result<Json<Object<Search>>, JsonRejection>,
) -> Result<Json<SearchPage>> {
    let class = exact_path(path)?;
    let Json(Object(request)) = body.map_err(|error| {
        Rejection::Body(match error.status() {
            status @ (StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNSUPPORTED_MEDIA_TYPE) => status,
            _ => StatusCode::BAD_REQUEST,
        })
    })?;
    let (_, limit) = page_position(None, request.limit)?;
    let query = Query::classified(&request.query)
        .ok_or(Rejection::Invalid("Invalid Article search query"))?;
    let position = request
        .after
        .as_ref()
        .map(|Object(after)| request.sort.position(&query, after))
        .transpose()?;
    let filters = criteria_filter(
        request
            .criteria
            .into_iter()
            .map(|Object(item)| item)
            .collect(),
    )?;
    validate_filters(&store, scope, class, &filters, &headers).await?;

    let (mut rows, beyond_bound) =
        list_assigned(&store, scope, class, &filters, None, CANDIDATE_LIMIT).await?;
    let truncated = beyond_bound.is_some();
    // The candidate window must not suppress an exact SKU that satisfies the facets.
    if truncated
        && let Some(sku) = query.exact_sku()
        && let Some(article) = store.find_by_sku(scope, &sku).await?
        && !rows.iter().any(|row| row.id == article.id)
        && let Some(row) = matching_assignment(&store, scope, class, article.id, &filters).await?
    {
        rows.push(row);
    }

    let matches = summaries(&store, scope, rows).await?;
    let sort = request.sort;
    let mut ranked: Vec<_> = matches
        .into_iter()
        .filter_map(|row| query.rank(&row.article).map(|rank| (rank, row)))
        .filter(|(rank, row)| {
            position
                .is_none_or(|after| sort.key(*rank, &row.article.sku, &row.article.name) > after)
        })
        .collect();
    ranked.sort_unstable_by(|(left_rank, left), (right_rank, right)| {
        sort.key(*left_rank, &left.article.sku, &left.article.name)
            .cmp(&sort.key(*right_rank, &right.article.sku, &right.article.name))
    });

    let has_more = ranked.len() > usize::from(limit);
    ranked.truncate(usize::from(limit));
    let next_after = if has_more {
        ranked.last().map(|(_, row)| Position {
            sku: row.article.sku.clone(),
            name: row.article.name.clone(),
        })
    } else {
        None
    };
    let items = ranked.into_iter().map(|(_, row)| row).collect();
    Ok(Json(SearchPage {
        items,
        next_after,
        truncated,
    }))
}
