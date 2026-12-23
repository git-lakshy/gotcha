//! The bearer-token REST API under `/api`. Without `API_TOKEN` it does not exist.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    search::SearchQuery,
    types::{Category, Reel, truncate},
};

use super::{App, LIST_PAGE, commands::MAX_QUERY_BYTES, export, files, server::secrets_match};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;
const MAX_OFFSET: u32 = 10_000;

/// Errors as clients see them: never any internal detail.
pub enum ApiError {
    BadRequest(&'static str),
    NotFound,
    Internal(anyhow::Error),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            Self::NotFound => (StatusCode::NOT_FOUND, "not found"),
            Self::Internal(e) => {
                let error = crate::app::text::redact_queries(&format!("{e:#}"));
                tracing::error!(%error, "request failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal error")
            }
        };
        (status, Json(json!({ "error": message }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e)
    }
}

impl From<QueryRejection> for ApiError {
    fn from(_: QueryRejection) -> Self {
        Self::BadRequest("invalid query string")
    }
}

impl From<PathRejection> for ApiError {
    fn from(_: PathRejection) -> Self {
        Self::BadRequest("invalid id")
    }
}

impl From<JsonRejection> for ApiError {
    fn from(_: JsonRejection) -> Self {
        Self::BadRequest(r#"expected JSON such as {"category":"food"}"#)
    }
}

type ApiResult<T> = Result<T, ApiError>;
type Params = Result<Query<Filter>, QueryRejection>;
type Id = Result<Path<i64>, PathRejection>;

#[derive(Debug, Default, Deserialize)]
pub struct Filter {
    q: Option<String>,
    category: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

impl Filter {
    fn category(&self) -> ApiResult<Option<Category>> {
        match self.category.as_deref().filter(|c| !c.is_empty()) {
            None => Ok(None),
            Some(name) => Category::parse(name)
                .map(Some)
                .ok_or(ApiError::BadRequest("unknown category")),
        }
    }
    fn limit(&self) -> u32 {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
    }
}

pub fn router(app: &Arc<App>) -> Router<Arc<App>> {
    Router::new()
        .route("/reels", get(list))
        .route("/reels/{id}", get(show).patch(recategorize).delete(remove))
        .route("/search", get(search))
        .route("/stats", get(stats))
        .route("/places.geojson", get(geojson))
        .route("/places.kml", get(kml))
        .fallback(|| async { ApiError::NotFound })
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(
            Arc::clone(app),
            require_token,
        ))
}

async fn require_token(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let Some(token) = &app.config.api_token else {
        return ApiError::NotFound.into_response();
    };
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token);
    if given.is_some_and(|g| secrets_match(g, token.expose())) {
        return next.run(request).await;
    }
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "unauthorized" })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    response
}

async fn list(State(app): State<Arc<App>>, params: Params) -> ApiResult<Json<serde_json::Value>> {
    let Query(filter) = params?;
    let (limit, offset) = (filter.limit(), filter.offset.unwrap_or(0).min(MAX_OFFSET));
    let reels: Vec<Reel> = match filter.category()? {
        None => app.db.recent(limit, offset)?,
        Some(category) => in_category(&app, category, limit, offset)?,
    };
    Ok(Json(json!({ "reels": reels })))
}

/// A page of one category. The store has no offset for a category and caps how
/// many it returns, so later pages are filtered from the full listing.
fn in_category(app: &App, category: Category, limit: u32, offset: u32) -> ApiResult<Vec<Reel>> {
    let (skip, take) = (offset as usize, limit as usize);
    if offset + limit <= LIST_PAGE {
        let prefix = app.db.by_category(category, offset + limit)?;
        return Ok(prefix.into_iter().skip(skip).collect());
    }
    let mut found = Vec::new();
    for start in (0u32..).step_by(LIST_PAGE as usize) {
        let reels = app.db.recent(LIST_PAGE, start)?;
        let count = reels.len();
        found.extend(reels.into_iter().filter(|r| r.category == category));
        if count < LIST_PAGE as usize || found.len() >= skip + take {
            break;
        }
    }
    Ok(found.into_iter().skip(skip).take(take).collect())
}

async fn search(State(app): State<Arc<App>>, params: Params) -> ApiResult<Json<serde_json::Value>> {
    let Query(filter) = params?;
    let category = filter.category()?;
    let text = truncate(
        filter.q.as_deref().unwrap_or_default().trim(),
        MAX_QUERY_BYTES,
    );
    let reels = match (text.is_empty(), category) {
        (true, None) => return Err(ApiError::BadRequest("give q or category")),
        (true, Some(category)) => app.db.by_category(category, filter.limit())?,
        (false, category) => app
            .db
            .search(&SearchQuery { text, category }, filter.limit())?,
    };
    Ok(Json(json!({ "reels": reels })))
}

async fn show(State(app): State<Arc<App>>, id: Id) -> ApiResult<Json<Reel>> {
    let Path(id) = id?;
    app.db.get_reel(id)?.map(Json).ok_or(ApiError::NotFound)
}

#[derive(Deserialize)]
struct Recategorize {
    category: String,
}

async fn recategorize(
    State(app): State<Arc<App>>,
    id: Id,
    body: Result<Json<Recategorize>, JsonRejection>,
) -> ApiResult<Json<Reel>> {
    let Path(id) = id?;
    let Json(body) = body?;
    let category =
        Category::parse(&body.category).ok_or(ApiError::BadRequest("unknown category"))?;
    if !app.db.set_category(id, category)? {
        return Err(ApiError::NotFound);
    }
    app.db.get_reel(id)?.map(Json).ok_or(ApiError::NotFound)
}

async fn remove(State(app): State<Arc<App>>, id: Id) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    let found = tokio::task::spawn_blocking(move || {
        let deleted = app.db.delete_reel(id)?;
        files::remove_deleted(&app.config.data_dir, &deleted);
        anyhow::Ok(deleted.count > 0)
    })
    .await
    .map_err(anyhow::Error::new)??;
    if !found {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn stats(State(app): State<Arc<App>>) -> ApiResult<Response> {
    Ok(Json(app.db.stats()?).into_response())
}

async fn geojson(State(app): State<Arc<App>>, params: Params) -> ApiResult<Response> {
    let Query(filter) = params?;
    let places = app.db.map_places(filter.category()?)?;
    let body = export::geojson(&places).to_string();
    Ok(([(header::CONTENT_TYPE, "application/geo+json")], body).into_response())
}

async fn kml(State(app): State<Arc<App>>, params: Params) -> ApiResult<Response> {
    let Query(filter) = params?;
    let places = app.db.map_places(filter.category()?)?;
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.google-earth.kml+xml; charset=utf-8",
            ),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"reels.kml\"",
            ),
        ],
        export::kml(&places),
    )
        .into_response())
}
