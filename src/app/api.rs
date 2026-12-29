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
    db::Db,
    search::SearchQuery,
    types::{Category, Reel, truncate},
};

use super::{App, blocking, commands::MAX_QUERY_BYTES, export, files, server::secrets_match};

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

pub(super) type ApiResult<T> = Result<T, ApiError>;
type Params = Result<Query<Filter>, QueryRejection>;
pub(super) type Id = Result<Path<i64>, PathRejection>;

#[derive(Debug, Default, Deserialize)]
pub struct Filter {
    q: Option<String>,
    category: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

impl Filter {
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

/// The category of that name, or one of the folders in this library.
pub(super) async fn folder(app: &Arc<App>, db: &Db, name: &str) -> ApiResult<Category> {
    if let Some(category) = Category::parse(name) {
        return Ok(category);
    }
    let db = db.clone();
    let folders = blocking(app, move |_| db.own_folders()).await?;
    let found = folders.into_iter().find(|f| f.as_str() == name);
    found.ok_or(ApiError::BadRequest("unknown category"))
}

/// The one to keep to, if any is named.
pub(super) async fn filed(
    app: &Arc<App>,
    db: &Db,
    name: Option<&str>,
) -> ApiResult<Option<Category>> {
    match name.filter(|name| !name.is_empty()) {
        None => Ok(None),
        Some(name) => folder(app, db, name).await.map(Some),
    }
}

async fn list(State(app): State<Arc<App>>, params: Params) -> ApiResult<Json<serde_json::Value>> {
    let Query(filter) = params?;
    let (limit, offset) = (filter.limit(), filter.offset.unwrap_or(0).min(MAX_OFFSET));
    let category = filed(&app, &app.db, filter.category.as_deref()).await?;
    let reels = blocking(&app, move |app| match category {
        None => app.db.recent(limit, offset),
        Some(category) => app.db.category_page(category, limit, offset),
    })
    .await?;
    Ok(Json(json!({ "reels": reels })))
}

async fn search(State(app): State<Arc<App>>, params: Params) -> ApiResult<Json<serde_json::Value>> {
    let Query(filter) = params?;
    let category = filed(&app, &app.db, filter.category.as_deref()).await?;
    let limit = filter.limit();
    let text = truncate(
        filter.q.as_deref().unwrap_or_default().trim(),
        MAX_QUERY_BYTES,
    )
    .to_string();
    if text.is_empty() && category.is_none() {
        return Err(ApiError::BadRequest("give q or category"));
    }
    let reels: Vec<Reel> = blocking(&app, move |app| match category {
        Some(category) if text.is_empty() => app.db.by_category(category, limit),
        category => app.db.search(
            &SearchQuery {
                text: &text,
                category,
            },
            limit,
        ),
    })
    .await?;
    Ok(Json(json!({ "reels": reels })))
}

async fn show(State(app): State<Arc<App>>, id: Id) -> ApiResult<Json<Reel>> {
    let Path(id) = id?;
    blocking(&app, move |app| app.db.get_reel(id))
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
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
    let category = folder(&app, &app.db, &body.category).await?;
    blocking(&app, move |app| {
        if !app.db.set_category(id, category)? {
            return Ok(None);
        }
        app.db.get_reel(id)
    })
    .await?
    .map(Json)
    .ok_or(ApiError::NotFound)
}

async fn remove(State(app): State<Arc<App>>, id: Id) -> ApiResult<StatusCode> {
    let db = app.db.clone();
    delete(app, db, id).await
}

/// Deletes a reel that `db` can see, with its files.
pub(super) async fn delete(app: Arc<App>, db: Db, id: Id) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    let found = blocking(&app, move |app| {
        let deleted = db.delete_reel(id)?;
        files::remove_deleted(&app.config.data_dir, &deleted);
        Ok(deleted.count > 0)
    })
    .await?;
    if !found {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn stats(State(app): State<Arc<App>>) -> ApiResult<Response> {
    Ok(Json(blocking(&app, |app| app.db.stats()).await?).into_response())
}

async fn geojson(State(app): State<Arc<App>>, params: Params) -> ApiResult<Response> {
    let Query(filter) = params?;
    let category = filed(&app, &app.db, filter.category.as_deref()).await?;
    let body = blocking(&app, move |app| {
        Ok(export::geojson(&app.db.map_places(category)?).to_string())
    })
    .await?;
    Ok(([(header::CONTENT_TYPE, "application/geo+json")], body).into_response())
}

async fn kml(State(app): State<Arc<App>>, params: Params) -> ApiResult<Response> {
    let Query(filter) = params?;
    let category = filed(&app, &app.db, filter.category.as_deref()).await?;
    let body = blocking(&app, move |app| {
        Ok(export::kml(&app.db.map_places(category)?))
    })
    .await?;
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
        body,
    )
        .into_response())
}
