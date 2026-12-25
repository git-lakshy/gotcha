//! The web pages, and the API behind the private one.
//!
//! The pages are built into the binary. `/app` is an empty shell until its
//! script calls `/app/api` with the token from the link the bot sent. The token
//! travels in the URL fragment, which browsers never send to a server, so it
//! stays out of access logs.
//!
//! Each sender has a library of their own: the token names them, and every
//! request here is answered from their reels only, as in the chat.

use std::sync::{Arc, Mutex, PoisonError};

use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    db::Db,
    search::SearchQuery,
    types::{Category, Reel, ReelStatus, now, truncate},
};

use super::{
    App,
    api::{self, ApiError, ApiResult, Id},
    blocking,
    commands::MAX_QUERY_BYTES,
    files, links, replies,
    text::reply_line,
};

/// Only our own scripts run. Fonts are the one thing fetched from elsewhere.
const PAGE_POLICY: &str = "default-src 'none'; script-src 'self'; \
style-src 'self' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; \
img-src 'self' blob:; connect-src 'self'; base-uri 'none'; form-action 'none'; \
frame-ancestors 'none'";

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const SVG: &str = "image/svg+xml";
const PNG: &str = "image/png";

const ASSETS: [(&str, &str, &[u8]); 16] = [
    ("/", HTML, include_bytes!("../../web/index.html")),
    ("/app", HTML, include_bytes!("../../web/app.html")),
    ("/join", HTML, include_bytes!("../../web/join.html")),
    ("/assets/join.js", JS, include_bytes!("../../web/join.js")),
    (
        "/assets/base.css",
        CSS,
        include_bytes!("../../web/base.css"),
    ),
    (
        "/assets/site.css",
        CSS,
        include_bytes!("../../web/site.css"),
    ),
    ("/assets/app.css", CSS, include_bytes!("../../web/app.css")),
    ("/assets/map.js", JS, include_bytes!("../../web/map.js")),
    (
        "/assets/scenes.js",
        JS,
        include_bytes!("../../web/scenes.js"),
    ),
    ("/assets/field.js", JS, include_bytes!("../../web/field.js")),
    (
        "/assets/landing.js",
        JS,
        include_bytes!("../../web/landing.js"),
    ),
    ("/assets/app.js", JS, include_bytes!("../../web/app.js")),
    (
        "/assets/mark.svg",
        SVG,
        include_bytes!("../../web/mark.svg"),
    ),
    (
        "/assets/icon.svg",
        SVG,
        include_bytes!("../../web/icon.svg"),
    ),
    (
        "/assets/icon-32.png",
        PNG,
        include_bytes!("../../web/icon-32.png"),
    ),
    (
        "/assets/apple-touch-icon.png",
        PNG,
        include_bytes!("../../web/apple-touch-icon.png"),
    ),
];

const PAGE: usize = 24;
const MAX_OFFSET: u32 = 10_000;
const MAX_PINS: usize = 2000;
const MAX_THUMB_BYTES: u64 = 5 * 1024 * 1024;

pub fn pages() -> Router<Arc<App>> {
    ASSETS
        .iter()
        .fold(Router::new(), |router, &(path, kind, body)| {
            let headers = [
                (header::CONTENT_TYPE, kind),
                (header::CACHE_CONTROL, "no-cache"),
                (header::CONTENT_SECURITY_POLICY, PAGE_POLICY),
            ];
            router.route(path, get(move || async move { (headers, body) }))
        })
}

/// The one thing a stranger may write, so it is kept small and slow.
const JOINS_PER_MINUTE: u32 = 30;

pub fn waitlist() -> Router<Arc<App>> {
    let window = Arc::new(Mutex::new((0_i64, 0_u32)));
    Router::new()
        .route(
            "/waitlist",
            post(move |State(app): State<Arc<App>>, body| join(app, body, Arc::clone(&window))),
        )
        .layer(DefaultBodyLimit::max(1024))
}

#[derive(Debug, Deserialize)]
struct Join {
    contact: String,
}

/// JSON only, so another site cannot post here without the browser asking first.
async fn join(
    app: Arc<App>,
    body: Result<Json<Join>, JsonRejection>,
    window: Arc<Mutex<(i64, u32)>>,
) -> ApiResult<Response> {
    let refuse = |status: StatusCode, error: &str| {
        Ok((status, Json(json!({ "error": error }))).into_response())
    };
    {
        let mut window = window.lock().unwrap_or_else(PoisonError::into_inner);
        let minute = now() / 60;
        if window.0 != minute {
            *window = (minute, 0);
        }
        window.1 = window.1.saturating_add(1);
        if window.1 > JOINS_PER_MINUTE {
            return refuse(StatusCode::TOO_MANY_REQUESTS, "too many at once");
        }
    }
    let Json(Join { contact: raw }) = body?;
    let Some(contact) = contact(&raw) else {
        return Err(ApiError::BadRequest("not an email or a handle"));
    };
    if !blocking(&app, move |app| app.db.join_waitlist(&contact, now())).await? {
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "the list is full");
    }
    // The same answer whether or not they were already on it.
    Ok(Json(json!({ "joined": true })).into_response())
}

/// An email address or an Instagram handle (kept as `@name`), lowercased.
pub fn contact(raw: &str) -> Option<String> {
    let text = raw.trim().to_ascii_lowercase();
    let made_of = |s: &str, extra: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    let handle = |name: &str| (name.len() <= 30 && made_of(name, "._")).then(|| format!("@{name}"));
    match text.split_once('@') {
        None => handle(&text),
        Some(("", name)) => handle(name),
        Some((local, domain)) => (text.len() <= 254
            && made_of(local, "._%+-")
            && made_of(domain, ".-")
            && domain.contains('.')
            && !domain.starts_with(['.', '-'])
            && !domain.ends_with(['.', '-']))
        .then_some(text),
    }
}

pub fn api(app: &Arc<App>) -> Router<Arc<App>> {
    Router::new()
        .route("/me", get(me))
        .route("/reels", get(reels))
        .route("/reels/{id}", patch(recategorize).delete(remove))
        .route("/reels/{id}/thumb", get(thumb))
        .route("/places", get(places))
        .fallback(|| async { ApiError::NotFound })
        .layer(DefaultBodyLimit::max(4 * 1024))
        .layer(middleware::from_fn_with_state(
            Arc::clone(app),
            require_session,
        ))
}

#[derive(Debug, Clone)]
struct Viewer {
    sender: Arc<str>,
    expires: i64,
}

impl Viewer {
    fn library(&self, app: &App) -> Db {
        app.db.library(&self.sender)
    }
}

async fn require_session(
    State(app): State<Arc<App>>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(sessions) = &app.sessions else {
        return ApiError::NotFound.into_response();
    };
    let viewer = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .and_then(|token| sessions.verify(token, now()))
        // Leaving the allowlist ends the session at once.
        .filter(|(sender, _)| app.config.allowed_senders.contains(*sender))
        .map(|(sender, expires)| Viewer {
            sender: sender.into(),
            expires,
        });
    let Some(viewer) = viewer else {
        let body = json!({ "error": "this link has expired or is not valid" });
        return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
    };
    request.extensions_mut().insert(viewer);
    next.run(request).await
}

async fn me(
    State(app): State<Arc<App>>,
    Extension(viewer): Extension<Viewer>,
) -> ApiResult<Json<Value>> {
    let db = viewer.library(&app);
    let stats = blocking(&app, move |_| db.stats()).await?;
    Ok(Json(json!({
        "total": stats.total,
        "pending": stats.pending,
        "categories": Category::ALL,
        "expires_at": viewer.expires,
    })))
}

#[derive(Debug, Deserialize)]
struct Ask {
    q: Option<String>,
    category: Option<String>,
    offset: Option<u32>,
}

impl Ask {
    fn category(&self) -> ApiResult<Option<Category>> {
        match self.category.as_deref().filter(|c| !c.is_empty()) {
            None => Ok(None),
            Some(name) => Category::parse(name)
                .map(Some)
                .ok_or(ApiError::BadRequest("unknown category")),
        }
    }
}

/// A reel as the page sees it: no ids of people or messages, no file paths, and
/// only links that are safe to open.
#[derive(Debug, Serialize)]
struct Card {
    id: i64,
    title: String,
    category: Category,
    status: ReelStatus,
    saved_at: i64,
    places: Vec<Spot>,
    link: Option<String>,
    thumb: bool,
}

#[derive(Debug, Serialize)]
struct Spot {
    name: String,
    city: Option<String>,
}

fn card(reel: Reel) -> Card {
    Card {
        id: reel.id,
        title: replies::describe(&reel, 140),
        category: reel.category,
        status: reel.status,
        saved_at: reel.created_at,
        link: reel.source_url.as_deref().and_then(links::lasting),
        thumb: reel.thumbnail_path.is_some(),
        places: reel
            .places
            .into_iter()
            .map(|p| Spot {
                name: reply_line(&p.name, 80),
                city: p.city.map(|c| reply_line(&c, 60)),
            })
            .collect(),
    }
}

/// Newest first, or best matches first when there are words. Matches are not
/// paged: `more` then means the words should be narrowed.
async fn reels(
    State(app): State<Arc<App>>,
    Extension(viewer): Extension<Viewer>,
    ask: Result<Query<Ask>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let Query(ask) = ask?;
    let category = ask.category()?;
    let offset = ask.offset.unwrap_or(0).min(MAX_OFFSET);
    let text = truncate(ask.q.as_deref().unwrap_or_default().trim(), MAX_QUERY_BYTES).to_string();
    let db = viewer.library(&app);
    let mut found = blocking(&app, move |_| {
        // One extra tells whether there are more.
        let limit = PAGE as u32 + 1;
        if !text.is_empty() {
            let query = SearchQuery {
                text: &text,
                category,
            };
            return db.search(&query, limit);
        }
        match category {
            Some(category) => db.category_page(category, limit, offset),
            None => db.recent(limit, offset),
        }
    })
    .await?;
    let more = found.len() > PAGE;
    found.truncate(PAGE);
    let cards: Vec<Card> = found.into_iter().map(card).collect();
    Ok(Json(json!({ "reels": cards, "more": more })))
}

async fn places(
    State(app): State<Arc<App>>,
    Extension(viewer): Extension<Viewer>,
    ask: Result<Query<Ask>, QueryRejection>,
) -> ApiResult<Json<Value>> {
    let Query(ask) = ask?;
    let category = ask.category()?;
    let db = viewer.library(&app);
    let found = blocking(&app, move |_| db.map_places(category)).await?;
    let pins: Vec<Value> = found
        .into_iter()
        .take(MAX_PINS)
        .map(|p| {
            json!({
                "reel_id": p.reel_id,
                "name": reply_line(&p.name, 80),
                "city": p.city.map(|c| reply_line(&c, 60)),
                "title": reply_line(&p.summary, 100),
                "link": p.source_url.as_deref().and_then(links::lasting),
                "lat": p.lat,
                "lon": p.lon,
            })
        })
        .collect();
    Ok(Json(json!({ "places": pins })))
}

#[derive(Debug, Deserialize)]
struct Move {
    category: String,
}

async fn remove(
    State(app): State<Arc<App>>,
    Extension(viewer): Extension<Viewer>,
    id: Id,
) -> ApiResult<StatusCode> {
    let db = viewer.library(&app);
    api::delete(app, db, id).await
}

async fn recategorize(
    State(app): State<Arc<App>>,
    Extension(viewer): Extension<Viewer>,
    id: Id,
    body: Result<Json<Move>, JsonRejection>,
) -> ApiResult<StatusCode> {
    let Path(id) = id?;
    let Json(body) = body?;
    let category =
        Category::parse(&body.category).ok_or(ApiError::BadRequest("unknown category"))?;
    let db = viewer.library(&app);
    if !blocking(&app, move |_| db.set_category(id, category)).await? {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn thumb(
    State(app): State<Arc<App>>,
    Extension(viewer): Extension<Viewer>,
    id: Id,
) -> ApiResult<Response> {
    let Path(id) = id?;
    let db = viewer.library(&app);
    let found = blocking(&app, move |app| {
        let Some(recorded) = db.get_reel(id)?.and_then(|r| r.thumbnail_path) else {
            return Ok(None);
        };
        let Some(path) = files::resolve(&app.config.data_dir, &recorded) else {
            return Ok(None);
        };
        let kind = files::content_type(&path).filter(|k| k.starts_with("image/"));
        let Some(kind) = kind else {
            return Ok(None);
        };
        if std::fs::metadata(&path)?.len() > MAX_THUMB_BYTES {
            return Ok(None);
        }
        Ok(Some((kind, std::fs::read(&path)?)))
    })
    .await?;
    let (kind, bytes) = found.ok_or(ApiError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, kind)], bytes).into_response())
}
