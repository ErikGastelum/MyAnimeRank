//! The app's API: every route from main.py, same paths, same JSON shapes
//! (PRD §7), same status codes.
//!
//! In the desktop app this router never listens on a port: the `api` Tauri
//! command hands each request straight to it in-process. `--serve` mode binds
//! it to localhost for browser development, like `uvicorn main:app` did.
//!
//! No CORS layer, deliberately: several routes write to the user's real
//! AniList account, and nothing but the app's own page should reach them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::bulk_add::{self, Catalog, CatalogTitle, Found, Typed};
use crate::anilist::{self, AlError, FriendLookup, PickCheck, PickFilters, PickKind, PickPool, PickSize, PICK_BUDGET, PICK_DEPTH};
use crate::db::{self, AnchorError, Auth, Friend, FriendDuel, HistoryCause, Media, MediaFields, Rating, RestoreOutcome, Scores};
use crate::backlog;
use crate::duel::{self, Answer, Margin, Outcome};
use crate::friend_codes::{self, Code, CodeError, Pick, Question, Title};
use crate::group;
use crate::guess;
use crate::reorder;
use crate::limiter::Priority;
use crate::predict;
use crate::sync::{self, SyncError};
use crate::season::Season;
use crate::smart_list;
use crate::{oauth, past, upcoming, Shared};

const FRONTEND_HTML: &str = include_str!("../../frontend/index.html");
/// The tray mini-player's page, for `--serve`.
const MINI_HTML: &str = include_str!("../../frontend/mini.html");
/// Every theme's colors, loaded by both pages.
const THEMES_CSS: &str = include_str!("../../frontend/themes.css");
/// The themes you make yourself, loaded by both pages.
const THEMES_JS: &str = include_str!("../../frontend/themes.js");
/// FR-50: Discover shelves change slowly, so switching Anime/Manga or
/// coming back to the tab refetches nothing for 10 minutes; Feed moves faster.
pub const DISCOVER_TTL: Duration = Duration::from_secs(10 * 60);
const FEED_TTL: Duration = Duration::from_secs(60);
/// PRD 4.59: what's most popular of all time moves slowly.
const POPULAR_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// FR-84: AniList's genre and tag lists barely change.
const PICK_OPTIONS_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// FR-162: how a series is made up hardly ever changes.
const SERIES_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const SERIES_WAIT: Duration = Duration::from_secs(8);
const SERIES_LOOKUPS: usize = 3;

// ------------------------------------------------------------------- errors ----

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    detail: String,
}

impl ApiError {
    fn new(status: u16, detail: impl Into<String>) -> Self {
        ApiError { status: StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), detail: detail.into() }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

/// AniList failures that escape a route become clear HTTP errors instead of a
/// bare 500. Routes that need a different outcome catch them first.
impl From<AlError> for ApiError {
    fn from(e: AlError) -> Self {
        match e {
            AlError::NotFound(m) => ApiError::new(404, format!("not found on AniList: {m}")),
            AlError::Api { message, .. } => ApiError::new(502, format!("AniList error: {message}")),
            AlError::Network(_) | AlError::TurnLost => ApiError::new(502, "could not reach AniList, try again shortly"),
            AlError::Unexpected(m) => {
                log::error!("unexpected AniList data: {m}");
                ApiError::new(500, "Internal Server Error")
            }
        }
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        log::error!("database error: {e}");
        ApiError::new(500, "Internal Server Error")
    }
}

impl From<SyncError> for ApiError {
    fn from(e: SyncError) -> Self {
        match e {
            SyncError::NotConnected => ApiError::new(401, "not connected"),
            SyncError::NotFound(m) => ApiError::new(404, m),
            SyncError::AniList(e) => e.into(),
            SyncError::Db(e) => e.into(),
        }
    }
}

type ApiResult = Result<Json<Value>, ApiError>;

fn ok(v: Value) -> ApiResult {
    Ok(Json(v))
}

fn to_json<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

// --------------------------------------------------------------- extractors ----

/// The single integer path parameter every `{id}` route has. A non-integer
/// is a 422, same as FastAPI.
struct Id(i64);

impl<S: Send + Sync> FromRequestParts<S> for Id {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(raw) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::new(422, "invalid path parameter"))?;
        raw.parse().map(Id).map_err(|_| ApiError::new(422, "path parameter must be an integer"))
    }
}

/// JSON request body; anything malformed or missing a field is a 422.
struct Body<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = axum::body::Bytes::from_request(req, state)
            .await
            .map_err(|_| ApiError::new(422, "could not read request body"))?;
        serde_json::from_slice(&bytes)
            .map(Body)
            .map_err(|e| ApiError::new(422, format!("invalid request body: {e}")))
    }
}

type Params = Query<HashMap<String, String>>;

fn required<'a>(q: &'a Params, name: &str) -> Result<&'a str, ApiError> {
    q.get(name)
        .map(String::as_str)
        .ok_or_else(|| ApiError::new(422, format!("missing required query parameter '{name}'")))
}

fn optional_int(q: &Params, name: &str) -> Result<Option<i64>, ApiError> {
    q.get(name)
        .map(|v| v.parse().map_err(|_| ApiError::new(422, format!("query parameter '{name}' must be an integer"))))
        .transpose()
}

fn check_media_type(value: Option<&str>, field: &str) -> Result<(), ApiError> {
    match value {
        None | Some("anime") | Some("manga") => Ok(()),
        Some(_) => Err(ApiError::new(400, format!("{field} must be 'anime' or 'manga'"))),
    }
}

/// FR-17 / PRD §7: status must be valid for THIS media_type, checked before
/// anything is stored or pushed.
fn validate_status(media_type: &str, status: &str) -> Result<(), ApiError> {
    let valid = anilist::local_statuses(media_type);
    if valid.contains(&status) {
        return Ok(());
    }
    let list = valid.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ");
    Err(ApiError::new(422, format!("status must be one of [{list}] for {media_type}")))
}

fn is_half_step_in_range(v: f64) -> bool {
    v.is_finite() && (1.0..=10.0).contains(&v) && (v * 2.0).fract() == 0.0
}

/// FR-6: manga audio must be exactly 0.0; anime audio is a normal criterion.
/// Every criterion is 1.0-10.0 in 0.5 steps, except one left exactly as
/// stored: AniList's advanced scores come in unsnapped (8.3), and saving
/// them untouched must keep them, not fail.
fn validate_scores(media_type: &str, s: &Scores, stored: Option<&Rating>) -> Result<(), ApiError> {
    let ok = |name: &str, v: f64| is_half_step_in_range(v) || stored.and_then(|r| r.criterion(name)).is_some_and(|old| old == v);
    for (name, v) in [("story", s.story), ("characters", s.characters), ("animation", s.animation), ("enjoyment", s.enjoyment)] {
        if !ok(name, v) {
            return Err(ApiError::new(422, format!("{name} must be between 1.0 and 10.0 in 0.5 increments")));
        }
    }
    if media_type == "manga" {
        if s.audio != 0.0 {
            return Err(ApiError::new(422, "audio must be 0.0 for manga"));
        }
    } else if !ok("audio", s.audio) {
        return Err(ApiError::new(422, "audio must be between 1.0 and 10.0 in 0.5 increments for anime"));
    }
    Ok(())
}

// ------------------------------------------------------------------- router ----

pub fn router(st: Shared) -> Router {
    let protected = Router::new()
        .route("/auth/score-format/confirm", post(confirm_score_format))
        .route("/search", get(search_media))
        .route("/search/near", get(search_near))
        .route("/media", post(import_media))
        .route("/media/{id}", get(get_media).delete(delete_media))
        .route("/media/by-anilist/{id}", get(get_media_by_anilist))
        .route("/media/{id}/rating", put(put_rating))
        .route("/media/{id}/rating/history", get(get_rating_history))
        .route("/media/{id}/prediction", get(get_prediction))
        .route("/media/by-anilist/{id}/prediction", get(get_prediction_by_anilist))
        .route("/media/{id}/rating/undo", post(undo_rating))
        .route("/media/{id}/rating/restore", post(restore_rating))
        .route("/history/changes", get(get_score_changes))
        .route("/rerate", get(get_rerate_due))
        .route("/rerate/{id}/keep", post(keep_rerate))
        .route("/media/{id}/anchors", get(get_anchors))
        .route("/media/{id}/status", put(put_status))
        .route("/media/{id}/progress", put(put_progress))
        .route("/media/{id}/repeat", put(put_repeat))
        .route("/media/{id}/dates", put(put_dates))
        .route("/media/{id}/notes", put(put_notes))
        .route("/media/{id}/rewatches", get(get_rewatches).put(put_rewatch))
        .route("/duel/round", get(duel_round))
        .route("/duel/answers", post(duel_answers))
        .route("/duel/apply", post(duel_apply))
        .route("/daily", get(daily_get))
        .route("/daily/answer", post(daily_answer))
        .route("/achievements", get(achievements_get))
        .route("/guess/round", get(guess_round))
        .route("/backlog", get(backlog_get).delete(backlog_clear))
        .route("/backlog/round", get(backlog_round))
        .route("/backlog/answers", post(backlog_answers))
        .route("/reorder/suggest", post(reorder_suggest))
        .route("/reorder/apply", post(reorder_apply))
        .route("/sync/pull", post(sync_pull))
        .route("/sync/check", post(sync_check))
        .route("/sync/pending-conflicts", get(sync_pending_conflicts))
        .route("/sync/resolve/{id}", post(sync_resolve))
        .route("/sync/push/{id}", post(sync_push))
        .route("/sync/unsent", get(sync_unsent))
        .route("/sync/criteria-conflicts", get(sync_criteria_conflicts))
        .route("/sync/criteria-conflicts/{id}", post(sync_resolve_criteria))
        .route("/sync/scores", post(sync_settle_scores))
        .route("/discover", get(get_discover))
        .route("/feed", get(get_feed))
        .route("/characters/search", get(characters_search))
        .route("/staff/search", get(staff_search))
        .route("/characters/{id}", get(characters_detail))
        .route("/staff/{id}", get(staff_detail))
        .route("/studios/search", get(studios_search))
        .route("/studios/{id}", get(studios_detail))
        .route("/users/search", get(users_search))
        .route("/users/{id}", get(users_detail))
        .route("/favorites/toggle", post(favorites_toggle))
        .route("/favorites", get(favorites_get))
        .route("/media/{id}/community", get(media_community))
        .route("/media/by-anilist/{id}/community", get(media_community_by_anilist))
        .route("/media/{id}/series", get(media_series))
        .route("/media/{id}/franchise", get(media_franchise))
        .route("/media/by-anilist/{id}/franchise", get(media_franchise_by_anilist))
        .route("/library", get(get_library))
        .route("/library/status", put(put_statuses))
        .route("/edits", get(get_edits))
        .route("/edits/{id}", get(get_edit))
        .route("/edits/{id}/undo", post(undo_edit))
        .route("/edits/{id}/redo", post(redo_edit))
        .route("/library/add", post(add_titles))
        .route("/catalog/popular", get(catalog_popular))
        .route("/catalog/match", post(catalog_match))
        .route("/insights", get(get_insights))
        .route("/taste-map", get(get_taste_map))
        .route("/year-review", get(get_year_review))
        .route("/season", get(get_season))
        .route("/on-this-day", get(on_this_day))
        .route("/upcoming", get(get_upcoming))
        .route("/upcoming/airing", post(check_airing))
        .route("/upcoming/airing/{id}", post(check_one_airing))
        .route("/upcoming/sequels", post(check_sequels))
        .route("/upcoming/seen", post(sequels_seen))
        .route("/upcoming/sequels/{id}", put(hide_sequel))
        .route("/upcoming/stalled/{id}", put(keep_stalled))
        .route("/wrap", get(get_wrap))
        .route("/wrap/cover", get(get_wrap_cover))
        .route("/rankings", get(get_rankings))
        .route("/profile/stats", get(profile_stats))
        .route("/friends", get(friends_list).post(friends_add))
        .route("/friends/sync", post(friends_sync))
        .route("/friends/settings", put(friends_settings))
        .route("/friends/group", get(friends_group))
        .route("/friends/taste", get(friends_taste))
        .route("/friends/together", get(friends_together))
        .route("/friends/{id}", delete(friends_delete))
        .route("/friends/{id}/duel-round", get(friend_duel_round))
        .route("/friend-codes", get(friend_codes_get))
        .route("/friend-codes/open", post(friend_codes_open))
        .route("/friend-duels", post(friend_duel_create))
        .route("/friend-duels/{id}/answers", post(friend_duel_answer))
        .route("/friend-duels/{id}", delete(friend_duel_delete))
        .route("/recommendations", post(recommendation_create))
        .route("/recommendations/{id}", delete(recommendation_delete))
        .route("/smart-lists", get(smart_lists_get).post(smart_list_create))
        .route("/smart-lists/{id}", put(smart_list_update).delete(smart_list_delete))
        .route("/friends/{id}/refresh", post(friends_refresh))
        .route("/friends/{id}/unhide", post(friends_unhide))
        .route("/friends/{id}/compare", get(friends_compare))
        .route("/media/by-anilist/{id}/friend-scores", get(media_friend_scores))
        .route("/pick/options", get(pick_options))
        .route("/pick", post(pick))
        .route("/backups", get(backups_list).post(backups_create))
        .route("/backups/{name}/restore", post(backups_restore))
        .route("/export/rankings", get(export_rankings))
        .route("/debug/rate-limit", get(debug_rate_limit))
        // FR-47: nothing below is usable without a stored token.
        .route_layer(middleware::from_fn_with_state(st.clone(), require_auth));

    Router::new()
        .route("/", get(|| async { Html(FRONTEND_HTML) }))
        .route("/mini.html", get(|| async { Html(MINI_HTML) }))
        .route("/themes.css", get(|| async { ([(header::CONTENT_TYPE, "text/css")], THEMES_CSS) }))
        .route("/themes.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript")], THEMES_JS) }))
        .route("/auth/anilist/login", get(auth_login))
        .route("/auth/status", get(auth_status))
        .route("/auth/logout", post(auth_logout))
        // Idea 41: logs stay readable signed out, since a failed login is
        // one of the things a bug report is for. Neither holds the token.
        .route("/logs", get(logs_recent))
        .route("/logs/bundle", get(logs_bundle))
        .merge(protected)
        .fallback(|| async { ApiError::new(404, "Not Found") })
        .with_state(st)
}

async fn require_auth(State(st): State<Shared>, mut req: Request, next: Next) -> Result<Response, ApiError> {
    let auth = st.db.get_auth()?.ok_or_else(|| ApiError::new(401, "not connected"))?;
    req.extensions_mut().insert(auth);
    Ok(next.run(req).await)
}

// --------------------------------------------------------------------- auth ----

/// Starts the one-shot callback listener and returns AniList's authorize URL.
/// Shared by the browser route below and the desktop `start_login` command.
pub fn begin_login(st: &Shared) -> String {
    oauth::start_listener(st);
    anilist::authorize_url(&st.config.client_id)
}

async fn auth_login(State(st): State<Shared>) -> Redirect {
    Redirect::temporary(&begin_login(&st))
}

/// `token_expires_at` lets the page warn before the login runs out (FR-22).
async fn auth_status(State(st): State<Shared>) -> ApiResult {
    let auth = st.db.get_auth()?;
    let connected = auth.is_some();
    let (username, expires) = auth.map(|a| (a.anilist_username, a.token_expires_at)).unwrap_or_default();
    ok(json!({"connected": connected, "username": username, "token_expires_at": expires}))
}

async fn auth_logout(State(st): State<Shared>) -> ApiResult {
    st.db.clear_auth()?; // FR-27: token only, library data untouched
    ok(json!({"connected": false}))
}

/// FR-25/FR-28: only called after the frontend's explicit consent dialog.
async fn confirm_score_format(State(st): State<Shared>, Extension(auth): Extension<Auth>) -> ApiResult {
    let format = st.anilist.set_score_format(&auth.access_token).await?;
    st.db.update_score_format(Some(&format))?;
    ok(json!({"score_format": format}))
}

// ------------------------------------------------------------- search/media ----

async fn search_media(State(st): State<Shared>, q: Params) -> ApiResult {
    let query = required(&q, "q")?;
    let media_type = required(&q, "type")?;
    if !matches!(media_type, "anime" | "manga") {
        return Err(ApiError::new(400, "type must be 'anime' or 'manga'"));
    }
    let results = st.anilist.search(query, media_type).await?;
    ok(json!({"results": results, "q": query}))
}

/// GET /search/near: the titles most like a search that found nothing, the
/// nearest first. Three requests at most, one of them for the whole titles,
/// as adding one keeps what the page has of it. One more, once a day, when no
/// popular titles have been read yet: a name of one word has no halves.
async fn search_near(State(st): State<Shared>, q: Params) -> ApiResult {
    let query = required(&q, "q")?;
    let media_type = required(&q, "type")?;
    check_media_type(Some(media_type), "type")?;
    let mut catalog = Catalog::default();
    let mut known = known_titles(&st, media_type);
    if known.is_empty() {
        known = popular_titles(&st, media_type, 1).await?;
    }
    known.into_iter().for_each(|t| catalog.add(t));
    let near = nearest(&st, &mut catalog, query, media_type).await?;
    let ids: Vec<i64> = near.iter().flat_map(|f| [f.best].into_iter().chain(f.others.iter().copied())).map(|i| catalog.title(i).fields.anilist_id).collect();
    let mut results = if ids.is_empty() { vec![] } else { st.anilist.at(Priority::Normal).get_by_ids(&ids).await? };
    results.sort_by_key(|t| ids.iter().position(|id| *id == t.anilist_id));
    ok(json!({"results": results, "q": query}))
}

#[derive(Deserialize)]
struct MediaImport {
    #[serde(flatten)]
    fields: MediaFields,
    /// Required, like Python's MediaImport (`title: str`): missing or null is
    /// a 422. MediaFields keeps it optional (AniList titles can be null), so
    /// this takes the key and import_media puts it back into `fields`.
    title: String,
    #[serde(default = "planning")]
    status: String,
}

fn planning() -> String {
    "planning".into()
}

/// FR-3: media_type comes from AniList's own record for this anilist_id,
/// never from the client body. A disagreeing client value is logged, ignored.
async fn import_media(State(st): State<Shared>, Body(body): Body<MediaImport>) -> ApiResult {
    let remote = match st.anilist.get_by_id(body.fields.anilist_id).await {
        Ok(r) => r,
        Err(e) if e.is_network() => return Err(ApiError::new(502, "could not reach AniList to verify this title")),
        Err(e) => return Err(e.into()),
    };
    let Some(remote) = remote else {
        return Err(ApiError::new(404, "anilist_id not found"));
    };
    let mut fields = body.fields;
    fields.title = Some(body.title);
    if fields.media_type != remote.media_type {
        log::warn!(
            "import anilist_id={}: client sent media_type={:?}, AniList says {:?}; using AniList's",
            fields.anilist_id, fields.media_type, remote.media_type
        );
    }
    fields.media_type = remote.media_type;
    // PRD §5: from the same lookup, never from the client (FR-77's tie-break).
    fields.popularity = remote.popularity;
    validate_status(&fields.media_type, &body.status)?;
    let id = st.db.insert_or_update_media(&fields, Some(&body.status))?;
    if predict::STARTED.contains(&body.status.as_str()) {
        keep_prediction(&st, id);
    }
    // FR-24: adding a title sets its status, so it pushes like any other change.
    sync::spawn_push(&st, id);
    ok(json!({"id": id}))
}

async fn get_media(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let media = st.db.get_media_by_id(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    ok(to_json(&media))
}

async fn get_media_by_anilist(State(st): State<Shared>, Id(anilist_id): Id) -> ApiResult {
    let mut out = if let Some(media) = st.db.get_media_by_anilist_id(anilist_id)? {
        (to_json(&media), true)
    } else {
        let fields = st.anilist.get_by_id(anilist_id).await?.ok_or_else(|| ApiError::new(404, "anilist_id not found"))?;
        (to_json(&fields), false)
    };
    out.0["in_library"] = json!(out.1);
    ok(out.0)
}

async fn put_rating(State(st): State<Shared>, Id(id): Id, Body(scores): Body<Scores>) -> ApiResult {
    let media = st.db.get_media_by_id(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    validate_scores(&media.fields.media_type, &scores, media.rating.as_ref())?;
    // Idea 24: a first score kept before it's written, if starting didn't.
    keep_prediction(&st, id);
    let (overall, media_type) = st.db.upsert_rating(id, &scores)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    // FR-24/FR-25: local changes push automatically in the background.
    sync::spawn_push(&st, id);
    ok(json!({"overall": overall, "media_type": media_type}))
}

// --------------------------------------------------------- predicted score ----
// Backlog idea 24 (crate::predict). The live guess is shown until a title is
// scored; the one kept when you started it is shown with how close it got.

/// Keeps the title's prediction if it has none yet (Db::keep_prediction).
/// Never fails the request it rides on.
fn keep_prediction(st: &Shared, id: i64) {
    if let Err(e) = st.db.keep_prediction(id) {
        log::warn!("could not keep the prediction for media {id}: {e}");
    }
}

fn prediction_json(st: &Shared, fields: &MediaFields, rated: bool, media_id: Option<i64>) -> ApiResult {
    let kept = match media_id {
        Some(id) => st.db.kept_prediction(id)?,
        None => None,
    };
    let (live, reason) = if rated {
        (None, None)
    } else {
        match st.db.predict(fields)? {
            Ok(p) => (Some(p), None),
            Err(why) => (None, Some(why)),
        }
    };
    ok(json!({
        "prediction": live, "reason": reason, "kept": kept,
        "min_rated": predict::MIN_RATED, "media_type": fields.media_type,
    }))
}

/// GET /media/{id}/prediction
async fn get_prediction(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let media = st.db.get_media_by_id(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    prediction_json(&st, &media.fields, media.rating.is_some(), Some(id))
}

/// GET /media/by-anilist/{id}/prediction: a title in the library or not
/// (Discover), the latter looked up on AniList for its genres and tags.
async fn get_prediction_by_anilist(State(st): State<Shared>, Id(anilist_id): Id) -> ApiResult {
    if let Some(media) = st.db.get_media_by_anilist_id(anilist_id)? {
        return prediction_json(&st, &media.fields, media.rating.is_some(), Some(media.id));
    }
    let fields = st.anilist.get_by_id(anilist_id).await?.ok_or_else(|| ApiError::new(404, "anilist_id not found"))?;
    prediction_json(&st, &fields, false, None)
}

// ----------------------------------------------------------- score history ----
// Backlog idea 4. Every rating write records a snapshot (db::record_history);
// these read the timeline, and put an earlier snapshot back as a local edit
// that pushes like any other rating change.

async fn get_rating_history(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let history = st.db.rating_history(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    ok(json!({"history": history}))
}

fn restored(st: &Shared, id: i64, outcome: RestoreOutcome, none: &str) -> ApiResult {
    match outcome {
        RestoreOutcome::NoMedia => Err(ApiError::new(404, "media not found")),
        RestoreOutcome::NoSnapshot => Err(ApiError::new(409, none.to_string())),
        RestoreOutcome::Unchanged(rating) => ok(json!({"rating": rating, "changed": false})),
        RestoreOutcome::Restored(rating) => {
            sync::spawn_push(st, id);
            ok(json!({"rating": rating, "changed": true}))
        }
    }
}

/// POST /media/{id}/rating/undo: back to the snapshot before the latest.
async fn undo_rating(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let outcome = st.db.undo_rating(id)?;
    restored(&st, id, outcome, "nothing to undo")
}

#[derive(Deserialize)]
struct RestoreIn {
    history_id: i64,
}

/// POST /media/{id}/rating/restore {history_id}: back to any snapshot.
async fn restore_rating(State(st): State<Shared>, Id(id): Id, Body(body): Body<RestoreIn>) -> ApiResult {
    let outcome = st.db.restore_rating(id, body.history_id)?;
    restored(&st, id, outcome, "no such snapshot for this title")
}

/// GET /rerate: titles rewatched since their rating last changed (backlog
/// idea 5, db::Db::rerate_due). The app offers to re-rate them.
async fn get_rerate_due(State(st): State<Shared>) -> ApiResult {
    ok(json!({"items": st.db.rerate_due()?}))
}

#[derive(serde::Deserialize, Default)]
struct KeepRerateBody {
    /// The rewatch count the choice was made at; the title's current one when
    /// left out. Lets choices an earlier build saved on the device move over.
    #[serde(default)]
    repeat_count: Option<i64>,
}

/// POST /rerate/{id}/keep: "Keep my scores" (backlog idea 5), saved with the
/// library so every device, and every backup, remembers it.
async fn keep_rerate(State(st): State<Shared>, Id(id): Id, body: axum::body::Bytes) -> ApiResult {
    let body: KeepRerateBody = if body.iter().all(u8::is_ascii_whitespace) {
        KeepRerateBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|e| ApiError::new(422, format!("invalid request body: {e}")))?
    };
    if body.repeat_count.is_some_and(|n| n < 0) {
        return Err(ApiError::new(422, "repeat_count must be 0 or more"));
    }
    match st.db.keep_rerate(id, body.repeat_count)? {
        Some(n) => ok(json!({"id": id, "kept_repeat_count": n})),
        None => Err(ApiError::new(404, "no such title")),
    }
}

/// GET /history/changes?from=&to=[&media_type=]: how overalls moved in
/// [from, to) (db::Db::score_changes). Year in Review reads its risers here.
async fn get_score_changes(State(st): State<Shared>, q: Params) -> ApiResult {
    let from = required(&q, "from")?;
    let to = required(&q, "to")?;
    let media_type = q.get("media_type").map(String::as_str);
    check_media_type(media_type, "media_type")?;
    ok(json!({"changes": st.db.score_changes(from, to, media_type)?}))
}

async fn get_anchors(State(st): State<Shared>, Id(id): Id, q: Params) -> ApiResult {
    let criterion = required(&q, "criterion")?;
    let scope = q.get("scope").map(String::as_str).unwrap_or("genre");
    if !matches!(scope, "genre" | "all") {
        return Err(ApiError::new(400, "scope must be 'genre' or 'all'"));
    }
    // FR-140: with `value` (the score being placed), the genre scope gets the
    // cross-genre fallback (FR-139). Without it the route is as it always was.
    let value = match q.get("value") {
        None => None,
        Some(v) => match v.parse::<f64>() {
            Ok(x) if x.is_finite() && (1.0..=10.0).contains(&x) => Some(x),
            _ => return Err(ApiError::new(400, "value must be a number from 1.0 to 10.0")),
        },
    };
    let anchors = match st.db.get_anchors(id, criterion, scope) {
        Ok(Some(anchors)) => anchors,
        Ok(None) => return Err(ApiError::new(404, "media not found")),
        Err(AnchorError::InvalidCriterion(c)) => return Err(ApiError::new(400, format!("invalid criterion: '{c}'"))),
        Err(AnchorError::Db(e)) => return Err(e.into()),
    };
    match value {
        Some(value) if scope == "genre" => {
            let all = match st.db.get_anchors(id, criterion, "all") {
                Ok(all) => all.unwrap_or_default(),
                Err(AnchorError::InvalidCriterion(c)) => return Err(ApiError::new(400, format!("invalid criterion: '{c}'"))),
                Err(AnchorError::Db(e)) => return Err(e.into()),
            };
            let (anchors, added) = crate::calibration::anchor_fallback(anchors, all, value);
            ok(json!({"anchors": anchors, "fallback": added}))
        }
        _ => ok(json!({"anchors": anchors})),
    }
}

// ------------------------------------------------------------ this or that ----
// PRD 4.13. A round is picked here, answered in the page, then posted back
// whole: answers are stored and turned into suggestions, and only the
// changes you accept are written (through the normal rating upsert).

fn duel_title(m: &Media) -> Value {
    json!({
        "id": m.id, "title": m.fields.title, "title_english": m.fields.title_english,
        "cover_url": m.fields.cover_url, "year": m.fields.year, "format": m.fields.format,
        "genres": m.fields.genres,
    })
}

/// FR-87/FR-88: GET /duel/round?media_type=&scope=genre|all&size=
async fn duel_round(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    let scope = q.get("scope").map(String::as_str).unwrap_or("genre");
    if !matches!(scope, "genre" | "all") {
        return Err(ApiError::new(400, "scope must be 'genre' or 'all'"));
    }
    let size = optional_int(&q, "size")?.unwrap_or(duel::DEFAULT_ROUND as i64);
    if !(1..=duel::MAX_ROUND as i64).contains(&size) {
        return Err(ApiError::new(422, format!("size must be between 1 and {}", duel::MAX_ROUND)));
    }
    let titles = st.db.duel_titles(media_type)?;
    let since = (chrono::Utc::now() - chrono::Duration::days(duel::COOLDOWN_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    let cooldown = st.db.duel_recent_pairs(media_type, &since)?;
    let pairs = duel::pick_pairs(&titles, scope, &cooldown, size as usize);
    let by_id: HashMap<i64, &Media> = titles.iter().map(|m| (m.id, m)).collect();
    let pairs: Vec<Value> = pairs
        .iter()
        .map(|p| json!({"criterion": p.criterion, "a": duel_title(by_id[&p.a]), "b": duel_title(by_id[&p.b])}))
        .collect();
    ok(json!({"media_type": media_type, "scope": scope, "eligible": titles.len(), "pairs": pairs}))
}

#[derive(Deserialize)]
struct DuelAnswerIn {
    a_id: i64,
    b_id: i64,
    criterion: String,
    result: String,
    /// FR-95: "slightly" (default), "clearly" or "way"; only with "a" or "b".
    #[serde(default)]
    margin: Option<String>,
}

#[derive(Deserialize)]
struct DuelAnswersIn {
    media_type: String,
    answers: Vec<DuelAnswerIn>,
}

/// FR-90/FR-91: POST /duel/answers. Stores the round and returns what it
/// suggests changing. Scores are snapshotted here, so the suggestions and
/// the stored answers both use the scores as they are now.
async fn duel_answers(State(st): State<Shared>, Body(body): Body<DuelAnswersIn>) -> ApiResult {
    check_media_type(Some(&body.media_type), "media_type")?;
    if body.answers.is_empty() || body.answers.len() > duel::MAX_ROUND {
        return Err(ApiError::new(422, format!("answers must hold 1 to {} entries", duel::MAX_ROUND)));
    }
    ok(score_duel_answers(&st, &body.media_type, &body.answers, || Ok(()))?)
}

/// FR-89/FR-95: an answer as sent, with "slightly" when no margin came.
fn parse_pick(result: &str, margin: Option<&str>) -> Result<(Outcome, Margin), ApiError> {
    let outcome = Outcome::parse(result).ok_or_else(|| ApiError::new(422, "result must be 'a', 'b', 'tie' or 'skip'"))?;
    let margin = match (margin, outcome) {
        (None, _) => Margin::default(),
        (Some(m), Outcome::A | Outcome::B) => {
            Margin::parse(m).ok_or_else(|| ApiError::new(422, "margin must be 'slightly', 'clearly' or 'way'"))?
        }
        (Some(_), _) => return Err(ApiError::new(422, "margin only goes with a pick of 'a' or 'b'")),
    };
    Ok((outcome, margin))
}

/// FR-90/FR-91, shared by a round and the daily duel (FR-177): checks the
/// answers, runs `before_store` (which may refuse), stores them, and
/// returns the suggestions with how many picks agreed.
fn score_duel_answers(
    st: &Shared,
    media_type: &str,
    body_answers: &[DuelAnswerIn],
    before_store: impl FnOnce() -> Result<(), ApiError>,
) -> Result<Value, ApiError> {
    let titles = st.db.duel_titles(media_type)?;
    let by_id: HashMap<i64, &Media> = titles.iter().map(|m| (m.id, m)).collect();
    let criteria = db::criteria_for(media_type);
    let mut answers = Vec::new();
    let mut rows = Vec::new();
    for a in body_answers {
        let (outcome, margin) = parse_pick(&a.result, a.margin.as_deref())?;
        if !criteria.contains(&a.criterion.as_str()) {
            return Err(ApiError::new(422, format!("invalid criterion for {}: '{}'", media_type, a.criterion)));
        }
        let score = |id: i64| {
            by_id.get(&id).and_then(|m| m.rating.as_ref()).and_then(|r| r.criterion(&a.criterion))
        };
        let (Some(sa), Some(sb)) = (score(a.a_id), score(a.b_id)) else {
            return Err(ApiError::new(422, "both titles must be rated in this app and of this media type"));
        };
        if a.a_id == a.b_id {
            return Err(ApiError::new(422, "a title can't be compared with itself"));
        }
        let ans = Answer { a: a.a_id, b: a.b_id, criterion: a.criterion.clone(), outcome, margin };
        rows.push((ans.clone(), sa, sb));
        answers.push(ans);
    }
    let history = st.db.duel_wins(media_type)?;
    let suggestions = duel::suggest(&by_id, &history, &answers);
    before_store()?;
    st.db.record_comparisons(media_type, &rows)?;

    let (mut agreed, mut total) = (0, 0);
    for (ans, sa, sb) in &rows {
        if let Some(ok) = duel::agrees(ans.outcome, ans.margin, *sa, *sb) {
            total += 1;
            agreed += ok as i64;
        }
    }
    // Each suggestion with the title's overall before and after every
    // suggestion for it is accepted, so the review can show both.
    let out: Vec<Value> = suggestions
        .iter()
        .map(|s| {
            let m = by_id[&s.media_id];
            let r = m.rating.as_ref().expect("eligible titles are rated");
            let mut scores = Scores { story: r.story, characters: r.characters, animation: r.animation.unwrap_or(0.0), audio: r.audio, enjoyment: r.enjoyment };
            for x in suggestions.iter().filter(|x| x.media_id == s.media_id) {
                scores.set(&x.criterion, x.to);
            }
            let mut v = to_json(s);
            v["title"] = duel_title(m);
            v["overall_from"] = json!(r.overall);
            v["overall_to"] = json!(db::compute_overall(&m.fields.media_type, &scores));
            v["reasons"] = Value::Array(
                s.reasons
                    .iter()
                    .map(|reason| {
                        let mut rv = to_json(reason);
                        rv["other"] = by_id.get(&reason.other_id).map(|o| duel_title(o)).unwrap_or(Value::Null);
                        rv
                    })
                    .collect(),
            );
            v
        })
        .collect();
    Ok(json!({"suggestions": out, "agreed": agreed, "total": total}))
}

// ------------------------------------------------ daily duel, achievements ----
// PRD 4.28 (backlog ideas 42 and 45). One This or That? pick a day per media
// type, picked and scored like a round of one; and badges computed from the
// library's own counts.

/// FR-178: the streak as the page shows it.
fn daily_streak(st: &Shared, today: &str) -> Result<Value, ApiError> {
    Ok(to_json(&crate::daily::streak(&st.db.daily_answered_days()?, today)))
}

/// FR-179/FR-180: every badge, recording any newly earned.
fn achievements_payload(st: &Shared, today: &str) -> Result<Value, ApiError> {
    let counts = st.db.achievement_counts(today)?;
    let (earned, new) = st.db.achievements_update(&counts)?;
    Ok(crate::daily::list(&counts, &earned, &new))
}

/// FR-177: GET /daily?media_type= today's pair, picked on first view and
/// kept all day. Same-genre first, then any genre; `pair` is null when no
/// pair is left (too few titles rated here, or all on cooldown).
async fn daily_get(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    let today = crate::daily::today();
    let titles = st.db.duel_titles(media_type)?;
    let by_id: HashMap<i64, &Media> = titles.iter().map(|m| (m.id, m)).collect();
    let mut stored = st.db.daily_get(&today, media_type)?;
    // An unanswered pair whose titles were deleted or un-rated is picked again.
    if stored.as_ref().is_some_and(|(p, r)| r.is_none() && !(by_id.contains_key(&p.a) && by_id.contains_key(&p.b))) {
        stored = None;
    }
    if stored.is_none() {
        let since = (chrono::Utc::now() - chrono::Duration::days(duel::COOLDOWN_DAYS))
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
        let cooldown = st.db.duel_recent_pairs(media_type, &since)?;
        let pair = ["genre", "all"].iter().find_map(|scope| duel::pick_pairs(&titles, scope, &cooldown, 1).into_iter().next());
        if let Some(p) = pair {
            st.db.daily_set_pair(&today, media_type, &p)?;
            stored = st.db.daily_get(&today, media_type)?;
        }
    }
    let side = |id: i64| by_id.get(&id).map(|m| duel_title(m)).unwrap_or(Value::Null);
    let pair = stored.as_ref().map(|(p, _)| json!({"criterion": p.criterion, "a": side(p.a), "b": side(p.b)}));
    let result = stored.and_then(|(_, r)| r);
    ok(json!({
        "media_type": media_type, "day": today, "eligible": titles.len(),
        "pair": pair, "answered": result.is_some(), "result": result,
        "streak": daily_streak(&st, &today)?,
    }))
}

#[derive(Deserialize)]
struct DailyAnswerIn {
    media_type: String,
    result: String,
    #[serde(default)]
    margin: Option<String>,
}

/// FR-177/FR-178: POST /daily/answer. Answers today's pair once: stored as
/// a This or That? answer, with the same suggestions (applied through
/// /duel/apply), plus the streak and any badge it earned.
async fn daily_answer(State(st): State<Shared>, Body(body): Body<DailyAnswerIn>) -> ApiResult {
    check_media_type(Some(&body.media_type), "media_type")?;
    let today = crate::daily::today();
    let Some((pair, answered)) = st.db.daily_get(&today, &body.media_type)? else {
        return Err(ApiError::new(409, "there is no daily duel today yet: load it first"));
    };
    if answered.is_some() {
        return Err(ApiError::new(409, "today's daily duel is already answered"));
    }
    let answer = DuelAnswerIn { a_id: pair.a, b_id: pair.b, criterion: pair.criterion.clone(), result: body.result.clone(), margin: body.margin.clone() };
    let mut out = score_duel_answers(&st, &body.media_type, std::slice::from_ref(&answer), || {
        // Marked in the same step that stores the answer, so a double
        // submit can't store it twice.
        if st.db.daily_mark_answered(&today, &body.media_type, &body.result)? {
            Ok(())
        } else {
            Err(ApiError::new(409, "today's daily duel is already answered"))
        }
    })?;
    out["streak"] = daily_streak(&st, &today)?;
    let achievements = achievements_payload(&st, &today)?;
    out["unlocked"] = json!(achievements["badges"]
        .as_array()
        .map(|b| b.iter().filter(|x| achievements["new"].as_array().is_some_and(|n| n.contains(&x["id"]))).cloned().collect::<Vec<_>>())
        .unwrap_or_default());
    ok(out)
}

/// FR-179/FR-180: GET /achievements.
async fn achievements_get(State(st): State<Shared>) -> ApiResult {
    let today = crate::daily::today();
    let mut out = achievements_payload(&st, &today)?;
    out["streak"] = daily_streak(&st, &today)?;
    ok(out)
}

// ------------------------------------------- guess the community score ----
// PRD 4.33 (backlog idea 43). The page asks, scores and totals; this only
// picks the titles and their averages. Nothing is stored.

/// FR-193/FR-194: GET /guess/round?media_type=&source=library|catalog&roll=&exclude=1,2
async fn guess_round(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    let source = q.get("source").map(String::as_str).unwrap_or("library");
    let roll = required(&q, "roll")?
        .parse::<f64>()
        .ok()
        .filter(|r| (0.0..1.0).contains(r))
        .ok_or_else(|| ApiError::new(422, "roll must be at least 0 and less than 1"))?;
    let recent = q
        .get("exclude")
        .map(String::as_str)
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<i64>())
        .collect::<Result<HashSet<_>, _>>()
        .map_err(|_| ApiError::new(422, "exclude must be a comma-separated list of ids"))?;
    if recent.len() > guess::MAX_EXCLUDE {
        return Err(ApiError::new(422, format!("exclude takes at most {} ids", guess::MAX_EXCLUDE)));
    }
    let mut draws = anilist::Draws::new(roll);
    let library = st.db.get_library(Some(media_type), None, "title")?;
    let has_score = |f: &MediaFields| f.avg_score.is_some_and(|a| a > 0.0);

    let (mut pool, mut live) = (Vec::new(), true);
    match source {
        "library" => pool.extend(library.iter().map(|m| m.fields.clone()).filter(has_score)),
        "catalog" => {
            let mine: HashSet<i64> = library.iter().map(|m| m.fields.anilist_id).collect();
            // A second page only when the first is mostly on your list.
            for _ in 0..2 {
                let page = 1 + draws.below(guess::CATALOG_PAGES);
                let found = st.anilist.scored_page(media_type, page, guess::CATALOG_PER_PAGE).await;
                let found = match found {
                    Ok(f) => f,
                    Err(_) if !pool.is_empty() => break,
                    Err(e) => return Err(e.into()),
                };
                for f in found {
                    if has_score(&f) && !mine.contains(&f.anilist_id) && !pool.iter().any(|p: &MediaFields| p.anilist_id == f.anilist_id) {
                        pool.push(f);
                    }
                }
                if pool.len() >= guess::ROUND {
                    break;
                }
            }
        }
        _ => return Err(ApiError::new(400, "source must be 'library' or 'catalog'")),
    }
    let eligible = pool.len();
    let ids: Vec<i64> = pool.iter().map(|f| f.anilist_id).collect();
    let round = guess::pick(&ids, &recent, &mut draws);

    // FR-194: a library title's stored average dates from the last Pull,
    // so the round asks AniList for today's. The stored one is left alone,
    // and stands in when AniList can't be reached.
    let mut now = HashMap::new();
    if source == "library" && !round.is_empty() {
        match st.anilist.community_scores(&round).await {
            Ok(scores) => now = scores,
            Err(e) => {
                log::warn!("guess the score: using stored averages: {e}");
                live = false;
            }
        }
    }
    let by_id: HashMap<i64, &MediaFields> = pool.iter().map(|f| (f.anilist_id, f)).collect();
    let yours: HashMap<i64, f64> = library.iter().filter_map(|m| Some((m.fields.anilist_id, m.rating.as_ref()?.overall))).collect();
    let titles: Vec<Value> = round
        .iter()
        .map(|id| {
            let f = by_id[id];
            json!({
                "anilist_id": id, "title": f.title, "title_english": f.title_english, "cover_url": f.cover_url,
                "year": f.year, "format": f.format, "genres": f.genres, "episodes": f.episodes, "chapters": f.chapters,
                "avg_score": now.get(id).copied().flatten().or(f.avg_score), "your_score": yours.get(id),
            })
        })
        .collect();
    ok(json!({"media_type": media_type, "source": source, "eligible": eligible, "live": live, "titles": titles}))
}

// ------------------------------------------------------- rank your backlog ----
// PRD 4.22 (backlog idea 25). This or That for the Planning list: the order
// it builds is this app's own, and nothing here writes a score or a status
// or calls AniList.

/// FR-146: the backlog of one media type, ranked first, then the titles not
/// compared yet. Each ranked row carries its rank (from 1) and record.
fn backlog_payload(st: &Shared, media_type: &str) -> Result<Value, ApiError> {
    let titles = st.db.backlog_titles(media_type)?;
    let answers = st.db.backlog_answers(media_type)?;
    let standings = backlog::standings(&answers);
    let ids: Vec<i64> = titles.iter().map(|m| m.id).collect();
    let by_id: HashMap<i64, &Media> = titles.iter().map(|m| (m.id, m)).collect();
    let (ranked, unranked) = backlog::order(&ids, &standings);
    let ranked: Vec<Value> = ranked
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({
                "rank": i + 1, "title": duel_title(by_id[&s.media_id]), "elo": s.elo.round(),
                "wins": s.wins, "losses": s.losses, "ties": s.ties,
            })
        })
        .collect();
    let unranked: Vec<Value> = unranked.iter().map(|id| duel_title(by_id[id])).collect();
    Ok(json!({"media_type": media_type, "planning": titles.len(), "ranked": ranked, "unranked": unranked}))
}

fn backlog_media_type(q: &Params) -> Result<&str, ApiError> {
    let media_type = required(q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    Ok(media_type)
}

/// FR-146: GET /backlog?media_type=
async fn backlog_get(State(st): State<Shared>, q: Params) -> ApiResult {
    ok(backlog_payload(&st, backlog_media_type(&q)?)?)
}

/// FR-148: DELETE /backlog?media_type= forgets every answer of that media
/// type, so the order starts over. Titles stay on Planning.
async fn backlog_clear(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = backlog_media_type(&q)?;
    let cleared = st.db.clear_backlog(media_type)?;
    let mut out = backlog_payload(&st, media_type)?;
    out["cleared"] = json!(cleared);
    ok(out)
}

/// FR-143/FR-144: GET /backlog/round?media_type=&size=
async fn backlog_round(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = backlog_media_type(&q)?;
    let size = optional_int(&q, "size")?.unwrap_or(backlog::DEFAULT_ROUND as i64);
    if !(1..=backlog::MAX_ROUND as i64).contains(&size) {
        return Err(ApiError::new(422, format!("size must be between 1 and {}", backlog::MAX_ROUND)));
    }
    let titles = st.db.backlog_titles(media_type)?;
    let ids: Vec<i64> = titles.iter().map(|m| m.id).collect();
    let standings = backlog::standings(&st.db.backlog_answers(media_type)?);
    let since = (chrono::Utc::now() - chrono::Duration::days(backlog::COOLDOWN_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    let cooldown = st.db.backlog_recent_pairs(media_type, &since)?;
    let by_id: HashMap<i64, &Media> = titles.iter().map(|m| (m.id, m)).collect();
    let pairs: Vec<Value> = backlog::pick_pairs(&ids, &standings, &cooldown, size as usize)
        .iter()
        .map(|(a, b)| json!({"a": duel_title(by_id[a]), "b": duel_title(by_id[b])}))
        .collect();
    ok(json!({"media_type": media_type, "planning": titles.len(), "pairs": pairs}))
}

#[derive(Deserialize)]
struct BacklogAnswerIn {
    a_id: i64,
    b_id: i64,
    result: String,
}

#[derive(Deserialize)]
struct BacklogAnswersIn {
    media_type: String,
    answers: Vec<BacklogAnswerIn>,
}

/// FR-145: POST /backlog/answers. Stores the round, all or nothing, and
/// answers with the new order plus each ranked title's rank before it.
async fn backlog_answers(State(st): State<Shared>, Body(body): Body<BacklogAnswersIn>) -> ApiResult {
    check_media_type(Some(&body.media_type), "media_type")?;
    if body.answers.is_empty() || body.answers.len() > backlog::MAX_ROUND {
        return Err(ApiError::new(422, format!("answers must hold 1 to {} entries", backlog::MAX_ROUND)));
    }
    let titles = st.db.backlog_titles(&body.media_type)?;
    let planning: HashSet<i64> = titles.iter().map(|m| m.id).collect();
    let mut answers = Vec::new();
    for a in &body.answers {
        let result = backlog::Outcome::parse(&a.result).ok_or_else(|| ApiError::new(422, "result must be 'a', 'b', 'tie' or 'skip'"))?;
        if a.a_id == a.b_id {
            return Err(ApiError::new(422, "a title can't be compared with itself"));
        }
        if !planning.contains(&a.a_id) || !planning.contains(&a.b_id) {
            return Err(ApiError::new(422, format!("both titles must be on your {} Planning list", body.media_type)));
        }
        answers.push(backlog::Answer { a: a.a_id, b: a.b_id, result });
    }
    let before = backlog_payload(&st, &body.media_type)?;
    st.db.record_backlog_answers(&body.media_type, &answers)?;
    let mut out = backlog_payload(&st, &body.media_type)?;
    let old: HashMap<i64, i64> = before["ranked"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| Some((r["title"]["id"].as_i64()?, r["rank"].as_i64()?)))
        .collect();
    if let Some(rows) = out["ranked"].as_array_mut() {
        for r in rows {
            let id = r["title"]["id"].as_i64().unwrap_or_default();
            r["was"] = old.get(&id).map_or(Value::Null, |v| json!(v));
        }
    }
    ok(out)
}

#[derive(Deserialize)]
struct DuelChangeIn {
    media_id: i64,
    criterion: String,
    from: f64,
    to: f64,
}

#[derive(Deserialize)]
struct DuelApplyIn {
    changes: Vec<DuelChangeIn>,
}

/// FR-92/FR-93: POST /duel/apply. Applies the accepted changes, title by
/// title, through the same upsert as the rating stepper. A change whose
/// `from` no longer matches (the title was re-rated since the round) is
/// skipped, not forced. Only a title whose overall actually changed pushes
/// to AniList, in the background.
async fn duel_apply(State(st): State<Shared>, Body(body): Body<DuelApplyIn>) -> ApiResult {
    apply_changes(&st, &body.changes, HistoryCause::Duel)
}

/// FR-93's apply, shared by This or That and drag to reorder (FR-124):
/// title by title through the rating upsert, recorded under `cause`.
fn apply_changes(st: &Shared, all: &[DuelChangeIn], cause: HistoryCause) -> ApiResult {
    let mut by_media: Vec<(i64, Vec<&DuelChangeIn>)> = Vec::new();
    for c in all {
        match by_media.iter_mut().find(|(id, _)| *id == c.media_id) {
            Some((_, list)) => list.push(c),
            None => by_media.push((c.media_id, vec![c])),
        }
    }
    let mut applied = Vec::new();
    let mut skipped = Vec::new();
    let mut edit = None;
    for (id, changes) in by_media {
        let Some(media) = st.db.get_media_by_id(id)? else {
            skipped.push(json!({"media_id": id, "reason": "not found"}));
            continue;
        };
        let Some(r) = media.rating.as_ref().filter(|r| r.source == "app") else {
            skipped.push(json!({"media_id": id, "reason": "not rated in this app"}));
            continue;
        };
        let mt = &media.fields.media_type;
        let mut scores = Scores { story: r.story, characters: r.characters, animation: r.animation.unwrap_or(0.0), audio: r.audio, enjoyment: r.enjoyment };
        // One bad title is skipped and reported; the rest still apply.
        if changes.iter().any(|c| !is_half_step_in_range(c.to)) {
            skipped.push(json!({"media_id": id, "reason": "target score not on the 1.0-10.0 half-step scale"}));
            continue;
        }
        let tenths = |x: f64| (x * 10.0).round() as i64;
        let stale = changes.iter().any(|c| {
            !db::criteria_for(mt).contains(&c.criterion.as_str())
                || r.criterion(&c.criterion).map(tenths) != Some(tenths(c.from))
        });
        if stale {
            skipped.push(json!({"media_id": id, "reason": "score changed since the round"}));
            continue;
        }
        for c in &changes {
            scores.set(&c.criterion, c.to);
        }
        if let Err(e) = validate_scores(mt, &scores, Some(r)) {
            skipped.push(json!({"media_id": id, "reason": e.detail}));
            continue;
        }
        // AniList has this title's criteria as advanced scores once they've
        // been synced (criteria_synced): then a moved criterion is pushed even
        // when the overall stays, or a later Pull would read AniList's old
        // values as the only side unchanged and the two would never meet.
        let criteria_on_anilist = st.db.get_criteria_synced(id)?.is_some();
        let (overall, _) =
            st.db.upsert_rating_in(id, &scores, cause, &mut edit)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
        let push = overall != r.overall || criteria_on_anilist;
        if push {
            sync::spawn_push_at(st, id, Priority::Background);
        }
        let rating = st.db.get_media_by_id(id)?.and_then(|m| m.rating);
        applied.push(json!({"media_id": id, "rating": rating, "pushed": push}));
    }
    ok(json!({"applied": applied, "skipped": skipped}))
}

// ------------------------------------------------------- drag to reorder ----
// Backlog idea 1, PRD 4.18. The page sends the list as you dropped it; this
// suggests the score changes that make it hold, and the ones you keep are
// applied like This or That's (FR-93), recorded in history as 'reorder'.

#[derive(Deserialize)]
struct ReorderIn {
    media_type: String,
    /// "overall" (default) or one of the media type's criteria: what the
    /// list is sorted by.
    #[serde(default)]
    sort: Option<String>,
    /// The rated titles in the list, top first, after the drop.
    order: Vec<i64>,
    moved_id: i64,
}

/// FR-122/FR-123: POST /reorder/suggest. Writes nothing.
async fn reorder_suggest(State(st): State<Shared>, Body(body): Body<ReorderIn>) -> ApiResult {
    check_media_type(Some(&body.media_type), "media_type")?;
    let sort = body.sort.as_deref().unwrap_or("overall");
    let key = reorder::Key::parse(&body.media_type, sort)
        .ok_or_else(|| ApiError::new(422, format!("sort must be 'overall' or a {} criterion", body.media_type)))?;
    if body.order.len() < 2 || body.order.len() > reorder::MAX_LIST {
        return Err(ApiError::new(422, format!("order must hold 2 to {} titles", reorder::MAX_LIST)));
    }
    if body.order.iter().collect::<HashSet<_>>().len() != body.order.len() {
        return Err(ApiError::new(422, "order lists a title twice"));
    }
    let titles = st.db.get_rankings(Some(&body.media_type), None, None, "overall", None)?;
    let by_id: HashMap<i64, &Media> = titles.iter().map(|m| (m.id, m)).collect();
    let mut listed = Vec::with_capacity(body.order.len());
    for id in &body.order {
        let m = by_id.get(id).ok_or_else(|| ApiError::new(422, format!("title {id} isn't a rated {} in your library", body.media_type)))?;
        listed.push(*m);
    }
    let plan = match reorder::plan(&listed, &body.order, body.moved_id, key) {
        Ok(p) => p,
        Err(reorder::PlanError::NotInList) => return Err(ApiError::new(422, "moved_id must be in order")),
        Err(reorder::PlanError::NotMovable) => {
            return Err(ApiError::new(422, "That title's score came from AniList without category scores. Rate it here first to move it."))
        }
        Err(reorder::PlanError::NoRoom) => {
            return Err(ApiError::new(422, "There's no room to put it there on the 1 to 10 scale without moving a title rated only on AniList."))
        }
    };
    let out: Vec<Value> = plan
        .suggestions
        .iter()
        .map(|s| {
            let m = by_id[&s.media_id];
            let r = m.rating.as_ref().expect("ranked titles are rated");
            let mut scores = Scores { story: r.story, characters: r.characters, animation: r.animation.unwrap_or(0.0), audio: r.audio, enjoyment: r.enjoyment };
            for c in &s.changes {
                scores.set(&c.criterion, c.to);
            }
            let mut v = to_json(s);
            v["title"] = duel_title(m);
            v["overall_from"] = json!(r.overall);
            v["overall_to"] = json!(db::compute_overall(&m.fields.media_type, &scores));
            for side in ["above", "below"] {
                let id = s.media_id_of(side);
                v[side] = id.and_then(|id| by_id.get(&id)).map(|o| duel_title(o)).unwrap_or(Value::Null);
            }
            v
        })
        .collect();
    ok(json!({"sort": key.as_str(), "suggestions": out}))
}

/// FR-124: POST /reorder/apply, the same body and checks as /duel/apply.
async fn reorder_apply(State(st): State<Shared>, Body(body): Body<DuelApplyIn>) -> ApiResult {
    apply_changes(&st, &body.changes, HistoryCause::Reorder)
}

#[derive(Deserialize)]
struct StatusIn {
    status: String,
}

async fn put_status(State(st): State<Shared>, Id(id): Id, Body(body): Body<StatusIn>) -> ApiResult {
    let media = st.db.get_media_by_id(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    validate_status(&media.fields.media_type, &body.status)?;
    let status = st.db.update_status(id, &body.status)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    if predict::STARTED.contains(&status.as_str()) {
        keep_prediction(&st, id);
    }
    sync::spawn_push(&st, id);
    let mut out = json!({"status": status});
    with_dates(&st, id, &mut out)?;
    ok(out)
}

#[derive(Deserialize)]
struct StatusesIn {
    ids: Vec<i64>,
    status: String,
}

/// PUT /library/status (bulk edit, PRD 4.48): one status for many titles,
/// with the same checks and effects as PUT /media/{id}/status for each. A
/// status that isn't valid for every one of them changes none. Answers with
/// the titles that changed, as they are now, and with `edit`, their entry in
/// the undo history.
async fn put_statuses(State(st): State<Shared>, Body(body): Body<StatusesIn>) -> ApiResult {
    for &id in &body.ids {
        if let Some(m) = st.db.get_media_by_id(id)? {
            validate_status(&m.fields.media_type, &body.status)?;
        }
    }
    let (ids, edit) = st.db.update_statuses(&body.ids, &body.status)?;
    let mut changed = Vec::new();
    for &id in &ids {
        if predict::STARTED.contains(&body.status.as_str()) {
            keep_prediction(&st, id);
        }
        if let Some(m) = st.db.get_media_by_id(id)? {
            changed.push(json!({
                "id": id, "status": m.status, "progress": m.progress, "updated_at": m.updated_at,
                "started_at": m.dates.started_at, "completed_at": m.dates.completed_at,
            }));
        }
    }
    sync::spawn_pushes(&st, ids);
    ok(json!({"changed": changed, "edit": edit}))
}

// --------------------------------------------------- undo history (4.53) ----

const EDITS_PAGE: usize = 50;

/// GET /edits?before=: your changes, newest first, from the one before that id.
async fn get_edits(State(st): State<Shared>, q: Params) -> ApiResult {
    ok(st.db.edits(optional_int(&q, "before")?, EDITS_PAGE)?)
}

/// GET /edits/{id}: one of them with every title it changed.
async fn get_edit(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    found(st.db.edit(id)?, "change")
}

#[derive(Deserialize)]
struct RevertIn {
    /// Only these of its titles; all of them when left out.
    #[serde(default)]
    media_ids: Option<Vec<i64>>,
}

async fn undo_edit(State(st): State<Shared>, Id(id): Id, Body(body): Body<RevertIn>) -> ApiResult {
    revert_edit(&st, id, false, body.media_ids.as_deref())
}

async fn redo_edit(State(st): State<Shared>, Id(id): Id, Body(body): Body<RevertIn>) -> ApiResult {
    revert_edit(&st, id, true, body.media_ids.as_deref())
}

/// The old (or new) values as an edit made now: it goes to AniList as any
/// other does (FR-24), guarded by FR-58.
fn revert_edit(st: &Shared, id: i64, redo: bool, only: Option<&[i64]>) -> ApiResult {
    let done = st.db.revert_edit(id, redo, only)?.ok_or_else(|| ApiError::new(404, "that change isn't in the history any more"))?;
    match done.to_push[..] {
        [one] => sync::spawn_push(st, one),
        _ => sync::spawn_pushes(st, done.to_push.clone()),
    }
    let skipped: Vec<Value> = done.skipped.iter().map(|(id, why)| json!({"media_id": id, "why": why})).collect();
    ok(json!({"changed": done.changed, "pushed": done.to_push, "skipped": skipped, "edit": st.db.edit(id)?}))
}

// ------------------------------------------------- add many titles (4.59) ----

fn popular_key(media_type: &str, page: usize) -> String {
    format!("popular:{media_type}:{page}")
}

async fn popular_titles(st: &Shared, media_type: &str, page: usize) -> Result<Vec<CatalogTitle>, ApiError> {
    let key = popular_key(media_type, page);
    let found = st
        .cache
        .get_or_fetch(&key, POPULAR_TTL, || async { st.anilist.at(Priority::Normal).popular_page(media_type, page).await.map(|t| to_json(&t)) })
        .await?;
    serde_json::from_value(found).map_err(|e| ApiError::new(500, format!("popular titles could not be read: {e}")))
}

async fn catalog_popular(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    let page = optional_int(&q, "page")?.unwrap_or(1);
    // AniList has no pages past its 5000th entry.
    let last = (anilist::PICK_DEPTH / bulk_add::PER_PAGE) as i64;
    if !(1..=last).contains(&page) {
        return Err(ApiError::new(422, format!("page must be between 1 and {last}")));
    }
    let titles = popular_titles(&st, media_type, page as usize).await?;
    ok(json!({
        "results": titles.iter().map(CatalogTitle::brief).collect::<Vec<_>>(),
        "has_more": titles.len() == bulk_add::PER_PAGE && page < last,
    }))
}

#[derive(Deserialize)]
struct MatchIn {
    media_type: String,
    names: Vec<String>,
    /// False looks among AniList's most popular titles, which is most of a
    /// usual list for a few requests. True searches AniList for each name.
    #[serde(default)]
    search: bool,
}

/// POST /catalog/match: the AniList title each typed name means. `match` is
/// null for one that wasn't found.
async fn catalog_match(State(st): State<Shared>, Body(body): Body<MatchIn>) -> ApiResult {
    check_media_type(Some(&body.media_type), "media_type")?;
    let most = if body.search { 1 } else { bulk_add::MAX_TITLES };
    if body.names.len() > most {
        return Err(ApiError::new(422, format!("at most {most} names at a time")));
    }
    let mut catalog = Catalog::default();
    let mut searched = 0;
    let mut unchecked = HashSet::new();
    if body.search {
        for name in &body.names {
            let titles = st.anilist.at(Priority::Normal).search_catalog(&bulk_add::search_text(name), &body.media_type, false).await?;
            titles.into_iter().for_each(|t| catalog.add(t));
        }
        searched = catalog.len();
        // A search for "Evangelion" can leave the series out, so the popular
        // titles already here count too.
        known_titles(&st, &body.media_type).into_iter().for_each(|t| catalog.add(t));
        if let (0, Some(name)) = (searched, body.names.first()) {
            let near = nearest(&st, &mut catalog, name, &body.media_type).await?;
            return ok(json!({"results": [matched(&catalog, name, near, false)]}));
        }
    } else {
        // Never more requests than searching for each name would take.
        for page in 1..=body.names.len().min(bulk_add::KNOWN_PAGES) {
            let found = match popular_titles(&st, &body.media_type, page).await {
                Ok(found) => found,
                Err(e) if catalog.is_empty() => return Err(e),
                Err(_) => break, // the names on the pages it has needn't wait
            };
            let more = found.len() == bulk_add::PER_PAGE;
            found.into_iter().for_each(|t| catalog.add(t));
            if !more {
                break;
            }
        }
        (catalog, unchecked) = add_namesakes(&st, &body, catalog).await?;
    }
    let (catalog, found) = find_names(catalog, body.names.clone(), searched).await?;
    let results: Vec<Value> = body
        .names
        .iter()
        .zip(found)
        .map(|(name, found)| {
            let unchecked = found.as_ref().is_some_and(|f| f.sure && unchecked.contains(&catalog.title(f.best).fields.anilist_id));
            matched(&catalog, name, found, unchecked)
        })
        .collect();
    ok(json!({"results": results}))
}

/// The popular titles already read from AniList.
fn known_titles(st: &Shared, media_type: &str) -> Vec<CatalogTitle> {
    let pages = (1..=bulk_add::KNOWN_PAGES).filter_map(|page| st.cache.get(&popular_key(media_type, page)));
    pages.flat_map(|page| serde_json::from_value::<Vec<CatalogTitle>>(page).unwrap_or_default()).collect()
}

fn matched(catalog: &Catalog, name: &str, found: Option<Found>, unchecked: bool) -> Value {
    match found {
        Some(f) => json!({
            "name": name, "match": catalog.title(f.best).brief(), "sure": f.sure && !unchecked, "unchecked": unchecked,
            "others": f.others.iter().map(|&i| catalog.title(i).brief()).collect::<Vec<_>>(),
        }),
        None => json!({"name": name, "match": null, "sure": false, "unchecked": false, "others": []}),
    }
}

/// For a name AniList finds nothing for: what's most like it among the
/// popular titles in `catalog`, and else in a search for each half of it.
async fn nearest(st: &Shared, catalog: &mut Catalog, name: &str, media_type: &str) -> Result<Option<Found>, ApiError> {
    for part in bulk_add::parts(name) {
        if catalog.nearest(name).is_some_and(|(_, how)| how >= bulk_add::VERY_NEAR) {
            break;
        }
        let titles = st.anilist.at(Priority::Normal).search_catalog(&part, media_type, true).await?;
        titles.into_iter().for_each(|t| catalog.add(t));
    }
    Ok(catalog.nearest(name).map(|(found, _)| found))
}

/// Every name looked up in `catalog`, on a thread of its own: 500 of them
/// take long enough to hold up other requests.
async fn find_names(catalog: Catalog, names: Vec<String>, searched: usize) -> Result<(Catalog, Vec<Option<Found>>), ApiError> {
    let work = move || {
        let found = names.iter().map(|name| catalog.find(name, searched)).collect();
        (catalog, found)
    };
    tokio::task::spawn_blocking(work).await.map_err(|e| ApiError::new(500, format!("matching names failed: {e}")))
}

/// A popular title can share its name with one that isn't popular enough to be
/// in `catalog`: Hunter x Hunter of 1999 and of 2011. Those are looked for
/// around the titles that would pass as certain, 50 in one request, and put
/// with the rest, so the name is no longer certain. One request that fails is
/// tried again after the others. At the second failure the rest is given up:
/// the ids of the titles that weren't checked come back, and their matches
/// stand, only not as certain.
async fn add_namesakes(st: &Shared, body: &MatchIn, catalog: Catalog) -> Result<(Catalog, HashSet<i64>), ApiError> {
    let (mut catalog, found) = find_names(catalog, body.names.clone(), 0).await?;
    let mut certain: Vec<i64> = found.iter().flatten().filter(|f| f.sure).map(|f| catalog.title(f.best).fields.anilist_id).collect();
    let mut seen = HashSet::new();
    certain.retain(|id| seen.insert(*id));
    let typed = Typed::new(&body.names);
    let mut left: VecDeque<&[i64]> = certain.chunks(bulk_add::PER_PAGE).collect();
    let mut failed = false;
    while let Some(ids) = left.pop_front() {
        match st.anilist.at(Priority::Normal).related_catalog(ids).await {
            Ok(titles) => titles.into_iter().filter(|t| t.fields.media_type == body.media_type && typed.has(t)).for_each(|t| catalog.add(t)),
            Err(e) => {
                log::warn!("looking for titles of the same name failed: {e}");
                left.push_back(ids);
                if failed {
                    break;
                }
                failed = true;
            }
        }
    }
    Ok((catalog, left.into_iter().flatten().copied().collect()))
}

#[derive(Deserialize)]
struct AddIn {
    media_type: String,
    ids: Vec<i64>,
    status: String,
}

/// POST /library/add: many AniList titles into the library with one status.
/// Everything about them comes from AniList (FR-3). When it can't be reached,
/// none is added. Answers with the new titles; ones AniList doesn't have as
/// this media type are in `missing`, and ones you have already in neither.
async fn add_titles(State(st): State<Shared>, Body(body): Body<AddIn>) -> ApiResult {
    check_media_type(Some(&body.media_type), "media_type")?;
    validate_status(&body.media_type, &body.status)?;
    if matches!(body.status.as_str(), "rewatching" | "rereading") {
        return Err(ApiError::new(422, "a title is added before it is rewatched or reread"));
    }
    let account = st.db.sync_account()?;
    let mut wanted = Vec::new();
    for id in body.ids {
        if !wanted.contains(&id) && st.db.get_media_by_anilist_id(id)?.is_none() {
            wanted.push(id);
        }
    }
    if wanted.len() > bulk_add::MAX_TITLES {
        return Err(ApiError::new(422, format!("at most {} titles at a time", bulk_add::MAX_TITLES)));
    }
    let mut found: HashMap<i64, MediaFields> = HashMap::new();
    for ids in wanted.chunks(bulk_add::PER_PAGE) {
        let titles = st.anilist.get_by_ids(ids).await?;
        found.extend(titles.into_iter().filter(|t| t.media_type == body.media_type).map(|t| (t.anilist_id, t)));
    }
    let missing: Vec<i64> = wanted.iter().copied().filter(|id| !found.contains_key(id)).collect();
    // In the order they were picked, which is the order they're sent in.
    let titles: Vec<MediaFields> = wanted.iter().filter_map(|id| found.remove(id)).collect();
    let Some(ids) = st.db.add_titles(&titles, &body.status, account)? else {
        return Err(ApiError::new(409, "another AniList account signed in meanwhile, so nothing was added"));
    };
    let mut added = Vec::new();
    for &id in &ids {
        if predict::STARTED.contains(&body.status.as_str()) {
            keep_prediction(&st, id);
        }
        if let Some(m) = st.db.get_media_by_id(id)? {
            added.push(to_json(&m));
        }
    }
    sync::spawn_pushes(&st, ids);
    ok(json!({"added": added, "missing": missing}))
}

/// Backlog idea 36: a status or progress change can stamp a start or
/// finish date, so the response carries the title's dates as they are now.
fn with_dates(st: &Shared, id: i64, out: &mut Value) -> Result<(), ApiError> {
    if let Some(m) = st.db.get_media_by_id(id)? {
        out["started_at"] = json!(m.dates.started_at);
        out["completed_at"] = json!(m.dates.completed_at);
    }
    Ok(())
}

#[derive(Deserialize)]
struct ProgressIn {
    progress: i64,
}

async fn put_progress(State(st): State<Shared>, Id(id): Id, Body(body): Body<ProgressIn>) -> ApiResult {
    let progress = st.db.update_progress(id, body.progress)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    sync::spawn_push(&st, id);
    let mut out = json!({"progress": progress});
    with_dates(&st, id, &mut out)?;
    ok(out)
}

#[derive(Deserialize)]
struct RepeatIn {
    repeat_count: i64,
}

async fn put_repeat(State(st): State<Shared>, Id(id): Id, Body(body): Body<RepeatIn>) -> ApiResult {
    let repeat_count = st.db.update_repeat_count(id, body.repeat_count)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    sync::spawn_push(&st, id);
    ok(json!({"repeat_count": repeat_count}))
}

// ------------------------------------------ dates and rewatch log (36) ----

/// A start and finish pair from the page: each "YYYY-MM-DD" (or AniList's
/// partial "YYYY-MM" / "YYYY"), null or empty for none, and the start no
/// later than the finish.
fn validate_date_pair(start: Option<String>, end: Option<String>, end_name: &str) -> Result<(Option<String>, Option<String>), ApiError> {
    let clean = |d: Option<String>, name: &str| -> Result<Option<String>, ApiError> {
        match d.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()) {
            None => Ok(None),
            Some(d) if db::valid_list_date(&d) => Ok(Some(d)),
            Some(_) => Err(ApiError::new(422, format!("{name} must be a date like 2026-12-17"))),
        }
    };
    let (start, end) = (clean(start, "started_at")?, clean(end, end_name)?);
    if let (Some(s), Some(e)) = (&start, &end) {
        // Same-length dates compare as text; a partial date is only checked
        // against the same part of the other.
        let n = s.len().min(e.len());
        if s[..n] > e[..n] {
            return Err(ApiError::new(422, format!("started_at can't be after {end_name}")));
        }
    }
    Ok((start, end))
}

#[derive(Deserialize)]
struct DatesIn {
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
}

/// PUT /media/{id}/dates: the title's start and finish dates. A change
/// pushes to AniList like a status change (FR-24, guarded by FR-58).
async fn put_dates(State(st): State<Shared>, Id(id): Id, Body(body): Body<DatesIn>) -> ApiResult {
    let (started_at, completed_at) = validate_date_pair(body.started_at, body.completed_at, "completed_at")?;
    let dates = db::ListDates { started_at, completed_at };
    let changed = st.db.set_dates(id, &dates)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    if changed {
        sync::spawn_push(&st, id);
    }
    ok(json!({"started_at": dates.started_at, "completed_at": dates.completed_at, "changed": changed}))
}

#[derive(Deserialize)]
struct NotesIn {
    notes: String,
    /// The note the page was showing when the user started writing.
    expected: String,
}

/// PUT /media/{id}/notes (backlog idea 35): the title's note, empty to clear
/// it. A change pushes to AniList like a status change (FR-24, guarded by
/// FR-58). 409, with the note as it is now, when a sync changed it since
/// `expected`.
async fn put_notes(State(st): State<Shared>, Id(id): Id, Body(body): Body<NotesIn>) -> ApiResult {
    let notes = anilist::clean_notes(&body.notes);
    let length = anilist::notes_input(&notes).chars().count();
    if length > anilist::NOTES_MAX {
        return Err(ApiError::new(422, format!("notes can be at most {} characters, this is {length}", anilist::NOTES_MAX)));
    }
    let changed = match st.db.set_notes(id, &notes, &body.expected)? {
        db::NotesEdit::NoMedia => return Err(ApiError::new(404, "media not found")),
        db::NotesEdit::Changed(_) => return Err(ApiError::new(409, "the note changed on AniList since you started writing")),
        db::NotesEdit::Unchanged => false,
        db::NotesEdit::Saved => true,
    };
    if changed {
        sync::spawn_push(&st, id);
    }
    ok(json!({"notes": notes, "changed": changed}))
}

/// GET /media/{id}/rewatches: the rewatch log, newest first.
async fn get_rewatches(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let items = st.db.rewatch_log(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    ok(json!({"items": items}))
}

#[derive(Deserialize)]
struct RewatchIn {
    number: i64,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    finished_at: Option<String>,
}

/// PUT /media/{id}/rewatches: one rewatch's dates. Kept on this computer
/// only (AniList has no rewatch dates), so nothing is pushed.
async fn put_rewatch(State(st): State<Shared>, Id(id): Id, Body(body): Body<RewatchIn>) -> ApiResult {
    let (started_at, finished_at) = validate_date_pair(body.started_at, body.finished_at, "finished_at")?;
    match st.db.set_rewatch_dates(id, body.number, started_at.as_deref(), finished_at.as_deref())? {
        db::RewatchEdit::NoMedia => Err(ApiError::new(404, "media not found")),
        db::RewatchEdit::NoSuchRewatch => Err(ApiError::new(404, format!("no rewatch #{} for this title", body.number))),
        db::RewatchEdit::Saved(entry) => ok(json!(entry)),
    }
}

// --------------------------------------------------------------------- sync ----

/// FR-79: a friend sync follows every Pull, in the background.
async fn sync_pull(State(st): State<Shared>) -> ApiResult {
    let result = sync::pull(&st).await?;
    sync::sync_friends_later(&st);
    ok(result)
}

/// POST /sync/check: brings in what changed on AniList since the last Pull or
/// check, for one request. 204 when that's nothing.
async fn sync_check(State(st): State<Shared>) -> Result<Response, ApiError> {
    Ok(match sync::check(&st).await? {
        Some(changes) => Json(changes).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn sync_pending_conflicts(State(st): State<Shared>) -> ApiResult {
    ok(json!({"conflicts": sync::get_pending_conflicts(&st).await?}))
}

#[derive(Deserialize)]
struct ResolveIn {
    winner: String,
}

async fn sync_resolve(State(st): State<Shared>, Id(id): Id, Body(body): Body<ResolveIn>) -> ApiResult {
    if !matches!(body.winner.as_str(), "local" | "remote") {
        return Err(ApiError::new(400, "winner must be 'local' or 'remote'"));
    }
    ok(sync::resolve(&st, id, &body.winner).await?)
}

/// GET /sync/unsent: which titles AniList doesn't have yet, and why. Local
/// only, so the page can ask often.
async fn sync_unsent(State(st): State<Shared>) -> ApiResult {
    let mut unsent = st.db.unsent()?;
    unsent["sign_in_refused"] = json!(st.sign_in_refused.load(Ordering::SeqCst));
    ok(unsent)
}

async fn sync_criteria_conflicts(State(st): State<Shared>) -> ApiResult {
    ok(json!({"criteria_conflicts": st.db.get_criteria_conflicts()?}))
}

async fn sync_resolve_criteria(State(st): State<Shared>, Id(id): Id, Body(body): Body<ResolveIn>) -> ApiResult {
    if !matches!(body.winner.as_str(), "local" | "anilist") {
        return Err(ApiError::new(400, "winner must be 'local' or 'anilist'"));
    }
    match sync::resolve_criteria(&st, id, &body.winner).await {
        Ok(v) => ok(v),
        Err(SyncError::NotFound(m)) => Err(ApiError::new(404, m)),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
struct ScoreAsked {
    id: i64,
    /// AniList's overall, as it was shown.
    anilist: f64,
}

#[derive(Deserialize)]
struct SettleScoresIn {
    titles: Vec<ScoreAsked>,
    winner: String,
}

/// POST /sync/scores: for each of these titles, which overall is right
/// (PRD 4.54).
async fn sync_settle_scores(State(st): State<Shared>, Body(body): Body<SettleScoresIn>) -> ApiResult {
    if !matches!(body.winner.as_str(), "local" | "anilist") {
        return Err(ApiError::new(400, "winner must be 'local' or 'anilist'"));
    }
    let titles: Vec<(i64, f64)> = body.titles.iter().map(|t| (t.id, t.anilist)).collect();
    ok(sync::settle_scores(&st, &titles, &body.winner)?)
}

async fn sync_push(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    match sync::push_now(&st, id, None, Priority::Interactive).await {
        Ok(v) => ok(v),
        Err(SyncError::NotFound(m)) => Err(ApiError::new(404, m)),
        // FR-26: a hard rejection is not queued; the title is flagged instead.
        Err(SyncError::AniList(e)) if e.is_rejection() => Err(ApiError::new(502, format!("AniList refused this change: {e}"))),
        Err(e) => Err(ApiError::new(502, format!("push failed, queued for retry: {e}"))),
    }
}

// ------------------------------------------------------------ discover / feed ----

async fn get_discover(State(st): State<Shared>, q: Params) -> ApiResult {
    const SECTIONS: [&str; 6] = ["current_season", "popular", "top_ranked", "top_ranked_movies", "trending", "upcoming_season"];
    let section = required(&q, "section")?;
    let media_type = required(&q, "media_type")?;
    if !SECTIONS.contains(&section) {
        let list = SECTIONS.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(", ");
        return Err(ApiError::new(400, format!("section must be one of [{list}]")));
    }
    check_media_type(Some(media_type), "media_type")?;
    let key = format!("discover:{section}:{media_type}");
    let results = st
        .cache
        .get_or_fetch(&key, DISCOVER_TTL, || async { st.anilist.at(Priority::Normal).discover(section, media_type).await.map(|r| to_json(&r)) })
        .await?;
    // FR-33: annotate with local_status from the library, null if not imported.
    let mut annotated = Vec::new();
    for mut r in results.as_array().cloned().unwrap_or_default() {
        let local = r["anilist_id"].as_i64().map(|id| st.db.get_media_by_anilist_id(id)).transpose()?.flatten();
        r["local_status"] = json!(local.map(|m| m.status));
        annotated.push(r);
    }
    ok(json!({"count": annotated.len(), "results": annotated}))
}

async fn get_feed(State(st): State<Shared>, Extension(auth): Extension<Auth>, q: Params) -> ApiResult {
    let feed_type = required(&q, "type")?;
    let page = optional_int(&q, "page")?.unwrap_or(1);
    if !matches!(feed_type, "your" | "following" | "global") {
        return Err(ApiError::new(400, "type must be 'your', 'following', or 'global'"));
    }
    let key = format!("feed:{feed_type}:{page}");
    let value = st
        .cache
        .get_or_fetch(&key, FEED_TTL, || async { st.anilist.at(Priority::Normal).feed(feed_type, page, auth.anilist_user_id, &auth.access_token).await })
        .await?;
    ok(value)
}

// ------------------------------------------- characters / staff / studios / users ----

async fn characters_search(State(st): State<Shared>, q: Params) -> ApiResult {
    ok(json!({"results": st.anilist.search_characters(required(&q, "q")?).await?}))
}

async fn staff_search(State(st): State<Shared>, q: Params) -> ApiResult {
    ok(json!({"results": st.anilist.search_staff(required(&q, "q")?).await?}))
}

async fn studios_search(State(st): State<Shared>, q: Params) -> ApiResult {
    ok(json!({"results": st.anilist.search_studios(required(&q, "q")?).await?}))
}

async fn users_search(State(st): State<Shared>, q: Params) -> ApiResult {
    ok(json!({"results": st.anilist.search_users(required(&q, "q")?).await?}))
}

fn found(v: Option<Value>, what: &str) -> ApiResult {
    v.map(Json).ok_or_else(|| ApiError::new(404, format!("{what} not found")))
}

async fn characters_detail(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    found(st.anilist.get_character(id).await?, "character")
}

async fn staff_detail(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    found(st.anilist.get_staff(id).await?, "staff")
}

async fn studios_detail(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    found(st.anilist.get_studio(id).await?, "studio")
}

async fn users_detail(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    found(st.anilist.get_user(id).await?, "user")
}

// ---------------------------------------------------------------- favorites ----

#[derive(Deserialize)]
struct FavoriteToggleIn {
    #[serde(rename = "type")]
    fav_type: String,
    anilist_id: i64,
}

async fn favorites_toggle(State(st): State<Shared>, Extension(auth): Extension<Auth>, Body(body): Body<FavoriteToggleIn>) -> ApiResult {
    if !matches!(body.fav_type.as_str(), "anime" | "manga" | "character" | "staff" | "studio") {
        return Err(ApiError::new(400, "invalid favorite type"));
    }
    let favorited = st.anilist.toggle_favorite(&auth.access_token, &body.fav_type, body.anilist_id).await?;
    ok(json!({"favorited": favorited}))
}

/// FR-40: live every call, deliberately not cached.
async fn favorites_get(State(st): State<Shared>, Extension(auth): Extension<Auth>) -> ApiResult {
    ok(st.anilist.get_favorites(&auth.access_token).await?)
}

// ---------------------------------------------------------------- community ----

async fn media_community(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let local = st.db.get_media_by_id(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    // FR-55: query by the row's own stored anilist_id, never by title.
    found(st.anilist.get_community(local.fields.anilist_id).await?, "community data")
}

/// FR-52: Discover-sourced titles have no local row, only their anilist_id.
async fn media_community_by_anilist(State(st): State<Shared>, Id(anilist_id): Id) -> ApiResult {
    found(st.anilist.get_community(anilist_id).await?, "community data")
}

/// FR-44/FR-69: walked live every call (FR-49). A failed AniList request is
/// `partial` in a 200, with what was reached, not an error status.
async fn media_series(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let local = st.db.get_media_by_id(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    let series = st.anilist.get_series(local.fields.anilist_id, &local.fields.media_type).await;
    let mut entries = series.entries;
    for entry in &mut entries {
        let row = match entry["anilist_id"].as_i64() {
            Some(anilist_id) => st.db.get_media_by_anilist_id(anilist_id)?,
            None => None,
        };
        entry["media_id"] = json!(row.as_ref().map(|m| m.id));
        entry["in_library"] = json!(row.is_some());
        entry["score"] = json!(row.and_then(|m| m.rating).map(|r| r.overall));
    }
    ok(json!({
        "entries": entries,
        "side_anilist_ids": series.side_anilist_ids,
        "partial": series.error.is_some(),
        "error": series.error,
    }))
}

/// Ideas 16 and 10 (PRD 4.24, 4.25): the franchise ranked, and its
/// adaptations face to face. The same live walk as /series (FR-49), so a
/// failed AniList request is `partial` in a 200 too.
async fn media_franchise(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let local = st.db.get_media_by_id(id)?.ok_or_else(|| ApiError::new(404, "media not found"))?;
    franchise_json(&st, local.fields.anilist_id, &local.fields.media_type).await
}

/// FR-399: the same for a title that isn't in the library.
async fn media_franchise_by_anilist(State(st): State<Shared>, Id(anilist_id): Id, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    if !matches!(media_type, "anime" | "manga") {
        return Err(ApiError::new(400, "media_type must be 'anime' or 'manga'"));
    }
    franchise_json(&st, anilist_id, media_type).await
}

async fn franchise_json(st: &Shared, anilist_id: i64, media_type: &str) -> ApiResult {
    let series = st.anilist.get_series(anilist_id, media_type).await;
    // FR-396: a film or OVA beside a series gets that series' watch order, as
    // long as it's in it.
    let mut whole = None;
    if let Some(parent) = crate::watch_order::parent(&series).filter(|_| series.error.is_none()) {
        let found = st.anilist.get_series(parent, media_type).await;
        let has_it = found.entries.iter().chain(&found.side_entries).any(|e| e["anilist_id"] == anilist_id);
        whole = (has_it || found.error.is_some()).then_some(found);
    }
    let order_of = whole.as_ref().unwrap_or(&series);
    let mut rows = std::collections::HashMap::new();
    for entry in [&series, order_of].into_iter().flat_map(|s| s.entries.iter().chain(&s.side_entries).chain(&s.adaptations)) {
        if let Some(aid) = entry["anilist_id"].as_i64() {
            if let Some(m) = st.db.get_media_by_anilist_id(aid)? {
                rows.insert(aid, m);
            }
        }
    }
    let order = crate::watch_order::build(anilist_id, order_of, &rows);
    let error = series.error.clone().or_else(|| order_of.error.clone());
    let mut out = crate::franchise::build(media_type, anilist_id, series, &rows);
    out["watch_order"] = order;
    out["partial"] = json!(error.is_some());
    out["error"] = json!(error);
    ok(out)
}

// -------------------------------------------------- library / rankings / profile ----

async fn get_library(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = q.get("media_type").map(String::as_str);
    check_media_type(media_type, "media_type")?;
    let status = q.get("status").map(String::as_str).unwrap_or("all");
    let sort = q.get("sort").map(String::as_str).unwrap_or("overall");
    let results = st.db.get_library(media_type, Some(status), sort)?;
    ok(json!({"count": results.len(), "results": results}))
}

async fn delete_media(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    if st.db.get_media_by_id(id)?.is_none() {
        return Err(ApiError::new(404, "media not found"));
    }
    match sync::delete_remote_entry(&st, id).await {
        Err(SyncError::AniList(e)) if e.is_network() => {
            return Err(ApiError::new(502, "failed to delete from AniList; local entry not removed"))
        }
        Err(e) => return Err(e.into()),
        Ok(()) => {}
    }
    let deleted = st.db.delete_media(id)?;
    st.deletions.fetch_add(1, Ordering::SeqCst);
    ok(json!({"deleted": deleted}))
}

async fn get_insights(State(st): State<Shared>) -> ApiResult {
    ok(st.db.get_insights()?)
}

/// PRD 4.52: your titles of one media type, grouped by similarity.
async fn get_taste_map(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    if !["anime", "manga"].contains(&media_type) {
        return Err(ApiError::new(422, "media_type must be 'anime' or 'manga'"));
    }
    ok(st.db.taste_map(media_type)?)
}

/// Year in Review: `year` defaults to the current local year.
async fn get_year_review(State(st): State<Shared>, q: Params) -> ApiResult {
    let current = chrono::Datelike::year(&chrono::Local::now());
    let year = match optional_int(&q, "year")? {
        None => current,
        Some(y) if (1900..=9999).contains(&y) => y as i32,
        Some(_) => return Err(ApiError::new(422, "query parameter 'year' is out of range")),
    };
    ok(st.db.get_year_review(year, current)?)
}

/// Seasonal tracker (backlog idea 15): the season under way, or `season` and
/// `year` together for an earlier one. Stored data only.
async fn get_season(State(st): State<Shared>, q: Params) -> ApiResult {
    let today = chrono::Local::now().date_naive();
    let current = Season::of(today);
    let season = match (q.get("season"), optional_int(&q, "year")?) {
        (None, None) => current,
        (Some(name), Some(year)) => i32::try_from(year)
            .ok()
            .and_then(|year| Season::new(name, year))
            .ok_or_else(|| ApiError::new(422, format!("season must be one of {:?}, with a valid year", anilist::SEASONS)))?,
        _ => return Err(ApiError::new(422, "season and year go together")),
    };
    if season > current {
        return Err(ApiError::new(422, "that season hasn't started yet"));
    }
    ok(st.db.get_season(season, today)?)
}

// ------------------------------------------------------------ on this day ----

/// PRD 4.66: what you started and finished on a day in past years. `day` is
/// "MM-DD"; without it, today. Stored data only.
async fn on_this_day(State(st): State<Shared>, Query(q): Params) -> ApiResult {
    let day = q.get("day").map(String::as_str);
    if day.is_some_and(|d| !past::valid_day(d)) {
        return Err(ApiError::new(422, "day must be a month and a day, like 12-17"));
    }
    ok(st.db.on_this_day(chrono::Local::now().date_naive(), day)?)
}

// ---------------------------------------- sequel radar, airing calendar ----

/// PRD 4.43: both lists as last checked. Stored data only.
async fn get_upcoming(State(st): State<Shared>) -> ApiResult {
    ok(st.db.upcoming(chrono::Utc::now())?)
}

/// FR-225: asks AniList when the shows you're watching air next, if that's
/// due; answers like GET /upcoming either way.
async fn check_airing(State(st): State<Shared>) -> ApiResult {
    let due = st.db.airing_due(chrono::Utc::now())?;
    let anilist = st.anilist.at(Priority::Normal);
    for ids in due.chunks(upcoming::BATCH) {
        let shows = anilist.airing(ids).await?;
        st.db.save_airing(ids, &shows, chrono::Utc::now())?;
    }
    get_upcoming(State(st)).await
}

/// PRD 4.61. Asks AniList where one title's airing stands, whatever its status
/// in the library: the planner only plans a title you haven't started once
/// it's all out. The library doesn't store that itself.
async fn check_one_airing(State(st): State<Shared>, Id(anilist_id): Id) -> ApiResult {
    let found = st.anilist.airing(&[anilist_id]).await?;
    st.db.save_airing(&[anilist_id], &found, chrono::Utc::now())?;
    ok(json!({"airing_status": found.first().and_then(|s| s.status.as_deref())}))
}

/// FR-227: looks up the sequels of the next 50 rated titles that are due, at
/// background priority. The page asks again while `sequels_due` says there
/// are more.
async fn check_sequels(State(st): State<Shared>) -> ApiResult {
    let due = st.db.sequels_due(chrono::Utc::now())?;
    if !due.is_empty() {
        let found = st.anilist.at(Priority::Background).sequels(&due).await?;
        st.db.save_sequels(&due, &found, chrono::Utc::now())?;
    }
    get_upcoming(State(st)).await
}

#[derive(Deserialize)]
struct SeenBody {
    anilist_ids: Vec<i64>,
}

async fn sequels_seen(State(st): State<Shared>, Body(body): Body<SeenBody>) -> ApiResult {
    st.db.sequels_seen(&body.anilist_ids)?;
    get_upcoming(State(st)).await
}

#[derive(Deserialize)]
struct HideBody {
    hidden: bool,
}

async fn hide_sequel(State(st): State<Shared>, Id(anilist_id): Id, Body(body): Body<HideBody>) -> ApiResult {
    if !st.db.hide_sequel(anilist_id, body.hidden)? {
        return Err(ApiError::new(404, "not on the sequel radar"));
    }
    get_upcoming(State(st)).await
}

#[derive(Deserialize)]
struct KeepBody {
    kept: bool,
}

/// PRD 4.63: "Still watching" on a stalled show, and its Undo.
async fn keep_stalled(State(st): State<Shared>, Id(media_id): Id, Body(body): Body<KeepBody>) -> ApiResult {
    if !st.db.keep_stalled(media_id, body.kept)? {
        return Err(ApiError::new(404, "not a show you're watching"));
    }
    get_upcoming(State(st)).await
}

/// Anime Wrap (PRD 4.32): `year` defaults to the current local year;
/// `group` is the Group Consensus group's friend ids, comma-separated, as the
/// page keeps them (FR-189). Stored data only.
async fn get_wrap(State(st): State<Shared>, q: Params) -> ApiResult {
    let now = chrono::Local::now();
    let current = chrono::Datelike::year(&now);
    let year = match optional_int(&q, "year")? {
        None => current,
        Some(y) if (1900..=9999).contains(&y) => y as i32,
        Some(_) => return Err(ApiError::new(422, "query parameter 'year' is out of range")),
    };
    let mut ids: Vec<i64> = Vec::new();
    for part in q.get("group").map(String::as_str).unwrap_or("").split(',').map(str::trim).filter(|p| !p.is_empty()) {
        ids.push(part.parse().map_err(|_| ApiError::new(422, "group must be comma-separated integers"))?);
    }
    ids.truncate(group::MAX_FRIENDS);
    let current_month = (year == current).then(|| chrono::Datelike::month(&now));
    ok(st.db.get_wrap(year, current_month, &ids)?)
}

/// FR-190: a cover image as a data URL, so the share image can draw it
/// without tainting its canvas. AniList's image hosts only.
async fn get_wrap_cover(State(st): State<Shared>, q: Params) -> ApiResult {
    let url = required(&q, "url")?;
    if !crate::wrap::cover_url_allowed(url) {
        return Err(ApiError::new(400, "only AniList cover images can be fetched"));
    }
    let (kind, bytes) = st.anilist.fetch_image(url, crate::wrap::MAX_COVER_BYTES).await?;
    ok(json!({"data_url": format!("data:{kind};base64,{}", crate::wrap::base64(&bytes))}))
}

async fn get_rankings(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = q.get("media_type").map(String::as_str);
    check_media_type(media_type, "media_type")?;
    let year = optional_int(&q, "year")?;
    let sort = q.get("sort").map(String::as_str).unwrap_or("overall");
    let results = st.db.get_rankings(
        media_type,
        q.get("genre").map(String::as_str),
        year,
        sort,
        q.get("q").map(String::as_str),
    )?;
    ok(json!({"count": results.len(), "results": results}))
}

/// FR-42: all six stats live from AniList's viewer statistics.
async fn profile_stats(State(st): State<Shared>, Extension(auth): Extension<Auth>) -> ApiResult {
    ok(st.anilist.get_profile_stats(&auth.access_token, auth.anilist_user_id).await?)
}

// ------------------------------------------------------------------ friends ----
// PRD 4.12. Add, sync, refresh and a stale comparison call AniList (never
// with the token); everything else reads the stored lists.

const OWN_ACCOUNT: &str = "That's your own AniList account";

fn private_list(name: &str) -> ApiError {
    ApiError::new(403, format!("{name}'s list is private on AniList"))
}

/// GET /friends' shape, also POST /friends/sync's.
fn friends_json(st: &Shared) -> ApiResult {
    let fetching: HashSet<i64> = st.friend_fetching.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect();
    let mut friends = st.db.get_friends()?;
    for f in friends.iter_mut().filter(|f| fetching.contains(&f.anilist_user_id)) {
        f.list_status = "fetching".into();
    }
    let (mutual_only, synced_at) = st.db.friend_sync_state()?;
    ok(json!({"friends": friends, "hidden": st.db.get_hidden_friends()?, "synced_at": synced_at, "mutual_only": mutual_only}))
}

async fn friends_list(State(st): State<Shared>) -> ApiResult {
    friends_json(&st)
}

/// FR-79: nothing changes unless the whole following list arrived.
async fn friends_sync(State(st): State<Shared>) -> ApiResult {
    sync::sync_friends(&st).await?;
    friends_json(&st)
}

#[derive(Deserialize)]
struct FriendSettingsIn {
    mutual_only: bool,
}

async fn friends_settings(State(st): State<Shared>, Body(body): Body<FriendSettingsIn>) -> ApiResult {
    st.db.set_mutual_only(body.mutual_only)?;
    ok(json!({"mutual_only": body.mutual_only}))
}

#[derive(Deserialize)]
struct FriendIn {
    username: String,
}

/// FR-70: adding someone who's already a friend (from AniList, hidden or
/// manual) makes them a visible manual friend and refreshes them.
async fn friends_add(State(st): State<Shared>, Extension(auth): Extension<Auth>, Body(body): Body<FriendIn>) -> ApiResult {
    let username = body.username.trim();
    if username.is_empty() {
        return Err(ApiError::new(422, "username is required"));
    }
    if auth.anilist_username.as_deref().is_some_and(|me| me.eq_ignore_ascii_case(username)) {
        return Err(ApiError::new(400, OWN_ACCOUNT));
    }
    fetched_friend(&st, &auth, username, None).await
}

/// FR-71/FR-73: asks AniList even for a friend marked private.
async fn friends_refresh(State(st): State<Shared>, Extension(auth): Extension<Auth>, Id(id): Id) -> ApiResult {
    let friend = st.db.get_friend(id)?.ok_or_else(|| ApiError::new(404, "friend not found"))?;
    fetched_friend(&st, &auth, &friend.name, Some(id)).await
}

/// The lists are stored only once the whole fetch succeeded, so a failed
/// refresh keeps the previous copy and its fetched_at (FR-73).
async fn fetched_friend(st: &Shared, auth: &Auth, name: &str, id: Option<i64>) -> ApiResult {
    match sync::fetch_friend(st, name, id, Priority::Interactive).await? {
        FriendLookup::Found(list) if list.anilist_user_id == auth.anilist_user_id => Err(ApiError::new(400, OWN_ACCOUNT)),
        FriendLookup::Found(list) => found(st.db.get_friend(list.anilist_user_id)?.map(|f| to_json(&f)), "friend"),
        FriendLookup::NoSuchUser => Err(ApiError::new(404, format!("No AniList user named {name}"))),
        FriendLookup::Private(name) => Err(private_list(&name)),
    }
}

/// FR-70: whether you still follow them decides, so a sync follows right
/// away: still followed, they're back; not, the hidden record goes. If
/// AniList can't be reached they stay unhidden, and the next sync settles it.
async fn friends_unhide(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    if !st.db.unhide_friend(id)? {
        return Err(ApiError::new(404, "no hidden friend with that id"));
    }
    if let Err(e) = sync::sync_friends(&st).await {
        log::warn!("friend sync after unhiding {id} failed: {e}");
    }
    let Json(mut out) = friends_json(&st)?;
    out["unhidden"] = json!(st.db.get_friend(id)?.is_some());
    ok(out)
}

/// FR-70: a friend from AniList is hidden rather than deleted.
async fn friends_delete(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    let hidden = st.db.delete_friend(id)?.ok_or_else(|| ApiError::new(404, "friend not found"))?;
    ok(json!({"deleted": true, "hidden": hidden}))
}

async fn friends_compare(State(st): State<Shared>, Id(id): Id, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    friend_with_list(&st, id).await?;
    found(st.db.compare_with_friend(id, media_type)?, "friend")
}

/// FR-81: a missing or stale list is fetched first, ahead of the queue; if
/// that fails, the stored copy is used, and without one the fetch's error
/// is the answer.
async fn friend_with_list(st: &Shared, id: i64) -> Result<Friend, ApiError> {
    let friend = st.db.get_friend(id)?.ok_or_else(|| ApiError::new(404, "friend not found"))?;
    let refused = if friend.list_status == "private" {
        Some(private_list(&friend.name))
    } else if db::friend_list_is_stale(friend.fetched_at.as_deref()) {
        match sync::fetch_friend(st, &friend.name, Some(id), Priority::Interactive).await {
            Ok(FriendLookup::Found(_)) => None,
            Ok(FriendLookup::Private(name)) => Some(private_list(&name)),
            Ok(FriendLookup::NoSuchUser) => Some(ApiError::new(404, format!("No AniList user named {}", friend.name))),
            Err(e) => Some(e.into()),
        }
    } else {
        None
    };
    match refused.filter(|_| friend.fetched_at.is_none()) {
        Some(e) => Err(e),
        None => Ok(friend),
    }
}

/// PRD 4.20: you and 1 to 8 friends (`ids`, comma-separated, in the order
/// picked). As FR-81, each friend's list is fetched first, all at once, if
/// it's missing or stale and they aren't marked private; a failed fetch falls
/// back to the stored copy, and a friend with no stored copy fails the
/// request with that fetch's error.
async fn friends_group(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    let mut ids: Vec<i64> = Vec::new();
    for part in required(&q, "ids")?.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let id = part.parse().map_err(|_| ApiError::new(422, "ids must be comma-separated integers"))?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    if ids.is_empty() || ids.len() > group::MAX_FRIENDS {
        return Err(ApiError::new(400, format!("Pick 1 to {} friends", group::MAX_FRIENDS)));
    }
    let mut friends = Vec::new();
    for &id in &ids {
        friends.push(st.db.get_friend(id)?.ok_or_else(|| ApiError::new(404, "friend not found"))?);
    }
    let mut fetches = tokio::task::JoinSet::new();
    for f in friends.iter().filter(|f| f.list_status != "private" && db::friend_list_is_stale(f.fetched_at.as_deref())) {
        let (st, name, id) = (st.clone(), f.name.clone(), f.anilist_user_id);
        fetches.spawn(async move { (id, sync::fetch_friend(&st, &name, Some(id), Priority::Interactive).await) });
    }
    let mut refused: HashMap<i64, ApiError> = HashMap::new();
    while let Some(done) = fetches.join_next().await {
        let Ok((id, answer)) = done else { continue };
        let name = friends.iter().find(|f| f.anilist_user_id == id).map(|f| f.name.clone()).unwrap_or_default();
        match answer {
            Ok(FriendLookup::Found(_)) => {}
            Ok(FriendLookup::Private(name)) => {
                refused.insert(id, private_list(&name));
            }
            Ok(FriendLookup::NoSuchUser) => {
                refused.insert(id, ApiError::new(404, format!("No AniList user named {name}")));
            }
            Err(e) => {
                refused.insert(id, e.into());
            }
        }
    }
    for f in &friends {
        if f.fetched_at.is_some() || st.db.get_friend(f.anilist_user_id)?.is_some_and(|f| f.fetched_at.is_some()) {
            continue;
        }
        return Err(refused.remove(&f.anilist_user_id).unwrap_or_else(|| private_list(&f.name)));
    }
    found(st.db.group_consensus(&ids, media_type)?, "friend")
}

/// PRD 4.56: your Planning titles that friends plan too. Reads the stored
/// lists: no friend's list is fetched for it.
async fn friends_together(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    ok(st.db.watch_together(media_type)?)
}

/// FR-78: works whether or not the title is in the library.
async fn media_friend_scores(State(st): State<Shared>, Id(anilist_id): Id) -> ApiResult {
    ok(json!({"scores": st.db.friend_scores(anilist_id)?}))
}

// ------------------------------------------------------------ friend codes ----
// PRD 4.57 and 4.58: friend duels and recommendations, passed between two
// apps as codes (friend_codes.rs). Nothing here writes to AniList, and nothing
// here changes a score or the library.

/// Where a message sends whoever gets it.
const WHERE_TO_PASTE: &str = "in MyAnimeRank under Social, Duels & recs";

fn my_name(auth: &Auth) -> String {
    let name: String = auth.anilist_username.iter().flat_map(|n| n.trim().chars()).take(friend_codes::NAME_MAX).collect();
    if name.is_empty() { "A friend".into() } else { name }
}

/// The friend behind a name in a code, as far as the friends list knows them:
/// anyone can put any name in a code.
fn code_friend(friends: &[Friend], name: &str) -> Value {
    let known = friends.iter().find(|f| f.name.eq_ignore_ascii_case(name));
    json!({"name": name, "anilist_user_id": known.map(|f| f.anilist_user_id), "avatar_url": known.and_then(|f| f.avatar_url.clone())})
}

/// FR-319: a friend's picks stay out of it until you've answered.
fn friend_duel_json(d: &FriendDuel, me: &str, friends: &[Friend]) -> Value {
    let state = match (d.answered_at.is_some(), d.mine) {
        (true, _) => "done",
        (false, true) => "waiting",
        (false, false) => "to_answer",
    };
    let theirs = d.their_picks.as_ref().filter(|_| state != "to_answer");
    let pairs: Vec<Value> = d
        .questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let (mine, theirs) = (d.my_picks.as_ref().and_then(|p| p.get(i)), theirs.and_then(|p| p.get(i)));
            let same = mine.zip(theirs).and_then(|(m, t)| m.agrees(*t));
            json!({"criterion": q.criterion, "a": q.a, "b": q.b, "mine": mine, "theirs": theirs, "same": same})
        })
        .collect();
    let both: Vec<bool> = pairs.iter().filter_map(|p| p["same"].as_bool()).collect();
    let code = match (state, &d.my_picks) {
        ("waiting", Some(picks)) => Some((
            format!(
                "{me} challenges you to a friend duel: {} {} questions, which is better? Paste this whole message {WHERE_TO_PASTE}.",
                d.questions.len(),
                d.media_type
            ),
            Code::Duel {
                id: d.duel_id.clone(),
                from: me.into(),
                media_type: d.media_type.clone(),
                questions: d.questions.iter().map(|q| Question { criterion: q.criterion.clone(), a: q.a.anilist_id, b: q.b.anilist_id }).collect(),
                picks: picks.clone(),
            },
        )),
        ("done", Some(picks)) if !d.mine => Some((
            format!("{me} answered your friend duel. To compare, paste this whole message {WHERE_TO_PASTE}."),
            Code::Answers { id: d.duel_id.clone(), from: me.into(), picks: picks.clone() },
        )),
        _ => None,
    };
    json!({
        "id": d.id, "state": state, "mine": d.mine, "friend": code_friend(friends, &d.friend_name), "media_type": d.media_type,
        "pairs": pairs, "agreed": both.iter().filter(|same| **same).count(), "total": both.len(),
        "created_at": d.created_at, "answered_at": d.answered_at,
        "message": code.map(|(words, code)| message(&words, &code)),
    })
}

fn message(words: &str, code: &Code) -> String {
    format!("{words}\n\n{}", friend_codes::encode(code))
}

fn recommendation_json(r: &db::Recommendation, friends: &[Friend]) -> Value {
    let mut v = to_json(r);
    v["friend"] = code_friend(friends, &r.friend_name);
    v
}

/// GET /friend-codes: every duel and recommendation kept here. No AniList call.
async fn friend_codes_get(State(st): State<Shared>, Extension(auth): Extension<Auth>) -> ApiResult {
    let (friends, me) = (st.db.get_friends()?, my_name(&auth));
    ok(json!({
        "duels": st.db.friend_duels()?.iter().map(|d| friend_duel_json(d, &me, &friends)).collect::<Vec<_>>(),
        "recommendations": st.db.recommendations()?.iter().map(|r| recommendation_json(r, &friends)).collect::<Vec<_>>(),
    }))
}

/// FR-318: GET /friends/{id}/duel-round?media_type=: This or That pairs (FR-87,
/// your close calls first) among titles you rated here and the friend has
/// seen. Pairs from earlier duels with them are left out.
async fn friend_duel_round(State(st): State<Shared>, Id(id): Id, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    let friend = friend_with_list(&st, id).await?;
    let seen: HashSet<i64> = st
        .db
        .friend_entries(id, media_type)?
        .iter()
        .filter(|e| e.score.is_some() || db::FINISHED.contains(&e.status.as_str()))
        .map(|e| e.anilist_id)
        .collect();
    let mut titles = st.db.duel_titles(media_type)?;
    titles.retain(|m| seen.contains(&m.fields.anilist_id));
    let here: HashMap<i64, i64> = titles.iter().map(|m| (m.fields.anilist_id, m.id)).collect();
    let asked: HashSet<(i64, i64, String)> = st
        .db
        .friend_duels()?
        .iter()
        .filter(|d| d.friend_name.eq_ignore_ascii_case(&friend.name))
        .flat_map(|d| &d.questions)
        .filter_map(|q| Some(duel::pair_key(*here.get(&q.a.anilist_id)?, *here.get(&q.b.anilist_id)?, &q.criterion)))
        .collect();
    let mut pairs = duel::pick_pairs(&titles, "genre", &asked, friend_codes::DUEL_PAIRS);
    if pairs.len() < friend_codes::DUEL_PAIRS {
        let any = duel::pick_pairs(&titles, "all", &asked, friend_codes::DUEL_PAIRS);
        if any.len() > pairs.len() {
            pairs = any;
        }
    }
    let by_id: HashMap<i64, &Media> = titles.iter().map(|m| (m.id, m)).collect();
    let pairs: Vec<Value> = pairs
        .iter()
        .map(|p| json!({"criterion": p.criterion, "a": Title::from(&by_id[&p.a].fields), "b": Title::from(&by_id[&p.b].fields)}))
        .collect();
    ok(json!({"friend": code_friend(std::slice::from_ref(&friend), &friend.name), "media_type": media_type, "shared": titles.len(), "pairs": pairs}))
}

#[derive(Deserialize)]
struct FriendPickIn {
    result: String,
    #[serde(default)]
    margin: Option<String>,
}

impl FriendPickIn {
    fn pick(&self) -> Result<Pick, ApiError> {
        let (result, margin) = parse_pick(&self.result, self.margin.as_deref())?;
        Ok(Pick { result, margin: matches!(result, Outcome::A | Outcome::B).then_some(margin) })
    }
}

#[derive(Deserialize)]
struct FriendDuelIn {
    friend_id: i64,
    media_type: String,
    answers: Vec<FriendDuelAnswerIn>,
}

#[derive(Deserialize)]
struct FriendDuelAnswerIn {
    /// AniList ids, as the round gave them.
    a: i64,
    b: i64,
    criterion: String,
    #[serde(flatten)]
    pick: FriendPickIn,
}

/// FR-318: POST /friend-duels. Your answers, as a duel to send. Pairs you
/// skipped are left out: there would be nothing to compare.
async fn friend_duel_create(State(st): State<Shared>, Extension(auth): Extension<Auth>, Body(body): Body<FriendDuelIn>) -> ApiResult {
    check_media_type(Some(&body.media_type), "media_type")?;
    let friend = st.db.get_friend(body.friend_id)?.ok_or_else(|| ApiError::new(404, "friend not found"))?;
    if body.answers.is_empty() || body.answers.len() > friend_codes::MAX_PAIRS {
        return Err(ApiError::new(422, format!("answers must hold 1 to {} entries", friend_codes::MAX_PAIRS)));
    }
    let title = |id: i64| -> Result<Title, ApiError> {
        let m = st.db.get_media_by_anilist_id(id)?.filter(|m| m.fields.media_type == body.media_type);
        m.map(|m| Title::from(&m.fields)).ok_or_else(|| ApiError::new(422, format!("both titles must be {} in your library", body.media_type)))
    };
    let (mut questions, mut picks) = (Vec::new(), Vec::new());
    for a in &body.answers {
        if !db::criteria_for(&body.media_type).contains(&a.criterion.as_str()) {
            return Err(ApiError::new(422, format!("invalid criterion for {}: '{}'", body.media_type, a.criterion)));
        }
        if a.a == a.b {
            return Err(ApiError::new(422, "a title can't be compared with itself"));
        }
        let (pick, question) = (a.pick.pick()?, Question { criterion: a.criterion.clone(), a: title(a.a)?, b: title(a.b)? });
        if pick.result != Outcome::Skip {
            questions.push(question);
            picks.push(pick);
        }
    }
    if picks.is_empty() {
        return Err(ApiError::new(422, "You skipped every pair, so there's nothing to send."));
    }
    let duel = st.db.add_friend_duel(&FriendDuel {
        id: 0,
        duel_id: st.db.new_duel_id()?,
        mine: true,
        friend_name: friend.name.clone(),
        media_type: body.media_type.clone(),
        questions,
        my_picks: Some(picks),
        their_picks: None,
        created_at: db::now_iso(),
        answered_at: None,
    })?;
    ok(friend_duel_json(&duel, &my_name(&auth), &[friend]))
}

#[derive(Deserialize)]
struct FriendDuelAnswersIn {
    answers: Vec<FriendPickIn>,
}

/// FR-319: POST /friend-duels/{id}/answers. Yours to a friend's duel, one per
/// pair in its order. They stand once given: the friend's picks show now.
async fn friend_duel_answer(State(st): State<Shared>, Extension(auth): Extension<Auth>, Id(id): Id, Body(body): Body<FriendDuelAnswersIn>) -> ApiResult {
    let duel = st.db.friend_duel(id)?.ok_or_else(|| ApiError::new(404, "duel not found"))?;
    if duel.mine {
        return Err(ApiError::new(409, "This is your own duel. Your friend answers it."));
    }
    if body.answers.len() != duel.questions.len() {
        return Err(ApiError::new(422, format!("answers must hold {} entries", duel.questions.len())));
    }
    let picks = body.answers.iter().map(FriendPickIn::pick).collect::<Result<Vec<_>, _>>()?;
    if !st.db.answer_friend_duel(id, &picks)? {
        return Err(ApiError::new(409, "You've already answered this duel."));
    }
    let duel = st.db.friend_duel(id)?.ok_or_else(|| ApiError::new(404, "duel not found"))?;
    ok(friend_duel_json(&duel, &my_name(&auth), &st.db.get_friends()?))
}

async fn friend_duel_delete(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    if !st.db.delete_friend_duel(id)? {
        return Err(ApiError::new(404, "duel not found"));
    }
    ok(json!({"deleted": true}))
}

#[derive(Deserialize)]
struct FriendCodeIn {
    text: String,
}

/// FR-320/FR-324: POST /friend-codes/open. Reads whatever was pasted. The
/// answer says what it was: a duel to answer, answers to one of yours, or a
/// recommendation. It is kept here and changes nothing else.
async fn friend_codes_open(State(st): State<Shared>, Extension(auth): Extension<Auth>, Body(body): Body<FriendCodeIn>) -> ApiResult {
    if body.text.len() > friend_codes::MAX_TEXT {
        return Err(ApiError::new(422, "That's too long. Paste only the message with the code in it."));
    }
    let code = friend_codes::decode(&body.text).map_err(|e| {
        ApiError::new(422, match e {
            CodeError::Missing => "There's no code in that. Paste the whole message your friend sent, including the part that starts with MAR-.",
            CodeError::Damaged => "That code is incomplete or got changed on the way. Copy the whole message again, or ask your friend to send it again.",
            CodeError::Newer => "That code comes from a newer version of MyAnimeRank. Update the app, then paste it again.",
        })
    })?;
    let me = my_name(&auth);
    let own = |from: &str| from.eq_ignore_ascii_case(&me);
    match code {
        Code::Duel { id, from, media_type, questions, picks } => {
            if own(&from) {
                return Err(ApiError::new(409, "That's a duel you made. Send it to your friend, who pastes it into their app."));
            }
            let known = st.db.friend_duels()?.into_iter().find(|d| !d.mine && d.duel_id == id && d.friend_name.eq_ignore_ascii_case(&from));
            let duel = match known {
                Some(d) => d,
                None => st.db.add_friend_duel(&FriendDuel {
                    id: 0,
                    duel_id: id,
                    mine: false,
                    friend_name: from,
                    questions: with_titles(&st, &media_type, questions).await?,
                    media_type,
                    my_picks: None,
                    their_picks: Some(picks),
                    created_at: db::now_iso(),
                    answered_at: None,
                })?,
            };
            ok(json!({"kind": "duel", "duel": friend_duel_json(&duel, &me, &st.db.get_friends()?)}))
        }
        Code::Answers { id, from, picks } => {
            if own(&from) {
                return Err(ApiError::new(409, "Those are your own answers. Send them to your friend, who pastes them into their app."));
            }
            let duel = take_answers(&st, &id, &from, &picks)?;
            ok(json!({"kind": "answers", "duel": friend_duel_json(&duel, &me, &st.db.get_friends()?)}))
        }
        Code::Recommendation { from, anilist_id, note } => {
            if own(&from) {
                return Err(ApiError::new(409, "That's a recommendation you made. Send it to your friend, who pastes it into their app."));
            }
            let fields = match st.db.get_media_by_anilist_id(anilist_id)? {
                Some(m) => m.fields,
                None => st.anilist.get_by_id(anilist_id).await?.ok_or_else(|| ApiError::new(404, "AniList doesn't have that title any more."))?,
            };
            let rec = st.db.add_recommendation(&from, &fields.media_type, &Title::from(&fields), &note)?;
            ok(json!({"kind": "recommendation", "recommendation": recommendation_json(&rec, &st.db.get_friends()?)}))
        }
    }
}

/// FR-321: a friend's answers to a duel of yours. The first ones from each
/// friend stand. Someone else you sent the same duel to gets a row of their own.
fn take_answers(st: &Shared, duel_id: &str, from: &str, picks: &[Pick]) -> Result<FriendDuel, ApiError> {
    let sent: Vec<FriendDuel> = st.db.friend_duels()?.into_iter().filter(|d| d.mine && d.duel_id == duel_id).collect();
    let theirs = sent.iter().find(|d| d.friend_name.eq_ignore_ascii_case(from));
    let duel = theirs.or(sent.last()).ok_or_else(|| ApiError::new(404, "Those are answers to a duel that isn't in this library. It was removed here, or started on another computer."))?;
    if picks.len() != duel.questions.len() {
        return Err(ApiError::new(422, "Those answers don't fit the duel you sent. Ask your friend to send them again."));
    }
    let id = match theirs {
        Some(d) => d.id,
        None => st.db.add_friend_duel(&FriendDuel { friend_name: from.into(), their_picks: None, answered_at: None, ..duel.clone() })?.id,
    };
    st.db.answer_friend_duel(id, picks)?;
    st.db.friend_duel(id)?.ok_or_else(|| ApiError::new(404, "duel not found"))
}

/// The titles behind a duel's AniList ids: from your library, and the rest
/// from AniList in one request.
async fn with_titles(st: &Shared, media_type: &str, questions: Vec<Question<i64>>) -> Result<Vec<Question<Title>>, ApiError> {
    let mut titles: HashMap<i64, MediaFields> = HashMap::new();
    let mut missing = Vec::new();
    for id in questions.iter().flat_map(|q| [q.a, q.b]).collect::<HashSet<_>>() {
        match st.db.get_media_by_anilist_id(id)? {
            Some(m) => _ = titles.insert(id, m.fields),
            None => missing.push(id),
        }
    }
    if !missing.is_empty() {
        titles.extend(st.anilist.get_by_ids(&missing).await?.into_iter().map(|f| (f.anilist_id, f)));
    }
    let title = |id: i64| {
        let f = titles.get(&id).filter(|f| f.media_type == media_type);
        f.map(Title::from).ok_or_else(|| ApiError::new(404, "AniList doesn't have every title in that duel any more. Ask your friend for a new one."))
    };
    questions.into_iter().map(|q| Ok(Question { a: title(q.a)?, b: title(q.b)?, criterion: q.criterion })).collect()
}

#[derive(Deserialize)]
struct RecommendIn {
    anilist_id: i64,
    #[serde(default)]
    note: String,
}

/// FR-322/FR-323: POST /recommendations. Only makes the message to send;
/// nothing is stored, or posted anywhere.
async fn recommendation_create(State(st): State<Shared>, Extension(auth): Extension<Auth>, Body(body): Body<RecommendIn>) -> ApiResult {
    let note = friend_codes::clean_note(&body.note);
    if note.chars().count() > friend_codes::NOTE_MAX {
        return Err(ApiError::new(422, format!("A note can be up to {} characters.", friend_codes::NOTE_MAX)));
    }
    if !(1..=i64::from(i32::MAX)).contains(&body.anilist_id) {
        return Err(ApiError::new(422, "anilist_id must be a positive 32-bit integer"));
    }
    let fields = match st.db.get_media_by_anilist_id(body.anilist_id)? {
        Some(m) => m.fields,
        None => st.anilist.get_by_id(body.anilist_id).await?.ok_or_else(|| ApiError::new(404, "anilist_id not found"))?,
    };
    let me = my_name(&auth);
    let title = fields.title_english.or(fields.title).unwrap_or_else(|| format!("a {}", fields.media_type));
    let why = if note.is_empty() { "To add it, paste" } else { "To read why, paste" };
    let words = format!("{me} recommends the {} {title}. {why} this whole message {WHERE_TO_PASTE}.", fields.media_type);
    ok(json!({"message": message(&words, &Code::Recommendation { from: me, anilist_id: body.anilist_id, note })}))
}

async fn recommendation_delete(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    if !st.db.delete_recommendation(id)? {
        return Err(ApiError::new(404, "recommendation not found"));
    }
    ok(json!({"deleted": true}))
}

// ------------------------------------------------- smart lists (PRD 4.55) ----
// A name and rules, kept here only: AniList is never called, and no title is
// read or changed. The page finds the matches itself.

#[derive(Deserialize)]
struct SmartListIn {
    media_type: String,
    #[serde(default)]
    name: String,
    rules: smart_list::Rules,
}

impl SmartListIn {
    /// The name as it's kept, once everything is in order.
    fn checked_name(&self) -> Result<&str, ApiError> {
        check_media_type(Some(&self.media_type), "media_type")?;
        let name = self.name.trim();
        if name.chars().count() > smart_list::NAME_MAX {
            return Err(ApiError::new(422, format!("A name can be up to {} characters.", smart_list::NAME_MAX)));
        }
        match self.rules.problem(&self.media_type) {
            Some(problem) => Err(ApiError::new(422, problem)),
            None => Ok(name),
        }
    }
}

async fn smart_lists_get(State(st): State<Shared>) -> ApiResult {
    ok(json!({"lists": st.db.smart_lists()?}))
}

async fn smart_list_create(State(st): State<Shared>, Body(body): Body<SmartListIn>) -> ApiResult {
    ok(to_json(&st.db.add_smart_list(&body.media_type, body.checked_name()?, &body.rules)?))
}

async fn smart_list_update(State(st): State<Shared>, Id(id): Id, Body(body): Body<SmartListIn>) -> ApiResult {
    let list = st.db.update_smart_list(id, &body.media_type, body.checked_name()?, &body.rules)?;
    ok(to_json(&list.ok_or_else(|| ApiError::new(404, "smart list not found"))?))
}

async fn smart_list_delete(State(st): State<Shared>, Id(id): Id) -> ApiResult {
    if !st.db.delete_smart_list(id)? {
        return Err(ApiError::new(404, "smart list not found"));
    }
    ok(json!({"deleted": true}))
}

// ------------------------------------------------------------ pick (FR-84) ----

async fn pick_options(State(st): State<Shared>) -> ApiResult {
    ok(st.cache.get_or_fetch("pick:options", PICK_OPTIONS_TTL, || st.anilist.pick_options()).await?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PickIn {
    /// PRD 4.28: "anime" (the default, FR-84) or "manga" (Pick a manga).
    #[serde(default = "default_pick_media_type")]
    media_type: String,
    source: String,
    roll: f64,
    /// Titles already shown for this source and filters.
    #[serde(default)]
    exclude: Vec<i64>,
    #[serde(default)]
    filters: PickFilters,
    /// The previous response's `size` for this source and filters.
    size: Option<SizeHint>,
    /// FR-147: with source "planning", only the top of your ranked backlog.
    #[serde(default)]
    backlog_top: bool,
}

fn default_pick_media_type() -> String {
    "anime".into()
}

/// A pool's measured size, and how many titles `exclude` held then.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SizeHint {
    lo: usize,
    hi: usize,
    shown: usize,
}

fn validate_pick(p: &PickIn) -> Result<PickKind, ApiError> {
    let fail = |detail: String| Err(ApiError::new(422, detail));
    let Some(kind) = PickKind::parse(&p.media_type) else {
        return fail("media_type must be 'anime' or 'manga'".into());
    };
    if !matches!(p.source.as_str(), "planning" | "not_planning") {
        return fail("source must be 'planning' or 'not_planning'".into());
    }
    if p.backlog_top && p.source != "planning" {
        return fail("backlog_top only goes with source 'planning'".into());
    }
    if !(0.0..1.0).contains(&p.roll) {
        return fail("roll must be at least 0 and less than 1".into());
    }
    let f = &p.filters;
    // PRD 4.28: seasons and episodes are anime-only, chapters manga-only.
    let wrong_type = match kind {
        PickKind::Anime => [("chapters_min", f.chapters_min.is_some()), ("chapters_max", f.chapters_max.is_some())].into_iter().find(|(_, set)| *set),
        PickKind::Manga => [
            ("season", f.season.is_some()), ("episodes_min", f.episodes_min.is_some()),
            ("episodes_max", f.episodes_max.is_some()), ("runtime_max", f.runtime_max.is_some()),
        ]
        .into_iter()
        .find(|(_, set)| *set),
    };
    if let Some((field, _)) = wrong_type {
        return fail(format!("{field} doesn't apply to {}", kind.as_str()));
    }
    if f.runtime_max.is_some_and(|m| m < 1) {
        return fail("runtime_max must be at least 1 minute".into());
    }
    for (field, values, allowed) in [("formats", &f.formats, kind.formats()), ("statuses", &f.statuses, &anilist::PICK_STATUSES[..])] {
        if let Some(v) = values.iter().find(|v| !allowed.contains(&v.as_str())) {
            return fail(format!("{field} can't include {v:?}; use {allowed:?}"));
        }
    }
    if let Some(season) = f.season.as_deref().filter(|s| !anilist::SEASONS.contains(s)) {
        return fail(format!("season can't be {season:?}; use {:?}", anilist::SEASONS));
    }
    if f.score_min.is_some_and(|s| !(1.0..=10.0).contains(&s)) {
        return fail("score_min must be between 1 and 10".into());
    }
    let ranges = [
        ("popularity", f.popularity_min, f.popularity_max), ("episodes", f.episodes_min, f.episodes_max),
        ("chapters", f.chapters_min, f.chapters_max), ("year", f.year_min, f.year_max),
    ];
    for (name, min, max) in ranges {
        if min.into_iter().chain(max).any(|n| n < 0) {
            return fail(format!("{name} can't be negative"));
        }
        if let (Some(min), Some(max)) = (min, max) {
            if min > max {
                return fail(format!("{name}_min can't be more than {name}_max"));
            }
        }
    }
    if f.year_min.into_iter().chain(f.year_max).any(|y| !(1900..=2100).contains(&y)) {
        return fail("years must be between 1900 and 2100".into());
    }
    Ok(kind)
}

fn millis(d: Duration) -> u64 {
    d.as_millis().try_into().unwrap_or(u64::MAX)
}

/// FR-84, and Pick a manga (PRD 4.28) with media_type "manga". Either
/// source; nothing here writes anything.
/// FR-86: a pick starts only when all PICK_BUDGET of its requests could go
/// now, and every answer says how long until the next one could.
async fn pick(State(st): State<Shared>, Body(body): Body<PickIn>) -> Result<Response, ApiError> {
    let kind = validate_pick(&body)?;
    let media_type = kind.as_str();
    let shown: HashSet<i64> = body.exclude.iter().copied().collect();
    let library = st.db.get_library(Some(media_type), None, "overall")?;
    let pool = if body.source == "planning" {
        let mut planning: Vec<i64> = library.iter().filter(|m| m.status == "planning").map(|m| m.fields.anilist_id).collect();
        if body.backlog_top {
            // FR-147: the PICK_TOP best-ranked Planning titles, by AniList id.
            let ids: Vec<i64> = st.db.backlog_titles(media_type)?.iter().map(|m| m.id).collect();
            let (ranked, _) = backlog::order(&ids, &backlog::standings(&st.db.backlog_answers(media_type)?));
            let anilist: HashMap<i64, i64> = library.iter().map(|m| (m.id, m.fields.anilist_id)).collect();
            planning = ranked.iter().take(backlog::PICK_TOP).filter_map(|s| anilist.get(&s.media_id).copied()).collect();
        }
        let left: Vec<i64> = planning.iter().copied().filter(|id| !shown.contains(id)).collect();
        if left.is_empty() {
            // No AniList call: there's nothing to ask about.
            let wait_ms = millis(st.anilist.limiter().wait_for(PICK_BUDGET));
            return Ok(Json(json!({"result": null, "pool": 0, "pool_exact": true, "exhausted": !planning.is_empty(), "size": null, "next_up_for": null, "blocked": false, "requests": 0, "wait_ms": wait_ms})).into_response());
        }
        PickPool::Only(left)
    } else {
        PickPool::Except(library.iter().map(|m| m.fields.anilist_id).chain(shown.iter().copied()).collect())
    };
    // Every title shown since the size was measured came from this pool, so
    // the pool is that many smaller (a capped pool still fills the limit).
    let known = body.size.filter(|s| s.shown <= body.exclude.len()).map(|s| {
        let since = if s.lo >= PICK_DEPTH { 0 } else { body.exclude.len() - s.shown };
        PickSize { lo: s.lo.saturating_sub(since), hi: s.hi.saturating_sub(since) }
    });
    // FR-85: a prequel counts as seen when it's Completed or Rewatching
    // (Rereading for manga, PRD 4.28).
    let check = (!body.filters.include_unwatched_sequels).then(|| PickCheck {
        watched: library.iter().filter(|m| kind.seen_statuses().contains(&m.status.as_str())).map(|m| m.fields.anilist_id).collect(),
        shown: shown.clone(),
    });
    let wait = st.anilist.limiter().wait_for(PICK_BUDGET);
    if !wait.is_zero() {
        let detail = "Waiting so AniList's request limit isn't exceeded";
        let retry_after = [(axum::http::header::RETRY_AFTER, wait.as_secs_f64().ceil().to_string())];
        return Ok((StatusCode::TOO_MANY_REQUESTS, retry_after, Json(json!({"detail": detail, "wait_ms": millis(wait)}))).into_response());
    }
    let picked = st.anilist.pick(kind, &body.filters, &pool, body.roll, known, check.as_ref()).await?;
    // Nothing, with titles already shown: the client clears `exclude` and
    // tries once more, which tells "seen them all" from "nothing usable".
    let exhausted = picked.result.is_none() && !shown.is_empty();
    let size = picked.size.map(|s| json!({"lo": s.lo, "hi": s.hi, "shown": body.exclude.len()}));
    Ok(Json(json!({
        "result": picked.result, "pool": picked.pool, "pool_exact": picked.pool_exact, "exhausted": exhausted,
        "size": size, "next_up_for": picked.next_up_for, "blocked": picked.blocked, "requests": picked.requests,
        "wait_ms": millis(st.anilist.limiter().wait_for(PICK_BUDGET)),
    }))
    .into_response())
}

// -------------------------------------------------------- debug (FR-86) ----

/// The shared AniList limiter's state, for testing. Read-only.
async fn debug_rate_limit(State(st): State<Shared>) -> ApiResult {
    ok(st.anilist.limiter().snapshot())
}

// ------------------------------------------------------ backups (idea 38) ----

impl From<crate::backup::BackupError> for ApiError {
    fn from(e: crate::backup::BackupError) -> Self {
        use crate::backup::BackupError;
        match e {
            BackupError::NotFound => ApiError::new(404, "no such backup"),
            BackupError::NoFolder => ApiError::new(409, e.to_string()),
            other => {
                log::error!("backup error: {other}");
                ApiError::new(500, other.to_string())
            }
        }
    }
}

fn backups_payload(st: &Shared) -> ApiResult {
    let folder = st.db.backups_folder().map(|p| p.display().to_string());
    let backups = if folder.is_some() { st.db.list_backups()? } else { Vec::new() };
    ok(json!({ "folder": folder, "keep_per_kind": crate::backup::KEEP_PER_KIND, "backups": to_json(&backups) }))
}

async fn backups_list(State(st): State<Shared>) -> ApiResult {
    backups_payload(&st)
}

/// "Back up now". Answers with the refreshed list.
async fn backups_create(State(st): State<Shared>) -> ApiResult {
    st.db.backup(crate::backup::Kind::Manual)?;
    backups_payload(&st)
}

/// Replaces the library with a snapshot (the current one is snapshotted
/// first). Pushes still queued belong to the library being replaced, so
/// they're dropped rather than sent from under the restored one.
async fn backups_restore(State(st): State<Shared>, Path(name): Path<String>) -> ApiResult {
    // The restore itself empties the saved retry queue (FR-26).
    st.db.restore_backup(&name)?;
    backups_payload(&st)
}

// ------------------------------------------------------- export (idea 39) ----

/// `?format=csv|json` (default csv) and an optional `media_type`. Answers
/// with the file itself; the desktop app saves the same content through the
/// `export_rankings` command and a save dialog instead.
async fn export_rankings(State(st): State<Shared>, q: Params) -> Result<Response, ApiError> {
    let format = crate::export::Format::parse(q.get("format").map(String::as_str).unwrap_or("csv"))
        .ok_or_else(|| ApiError::new(400, "format must be 'csv' or 'json'"))?;
    let media_type = q.get("media_type").map(String::as_str).filter(|m| !m.is_empty() && *m != "all");
    check_media_type(media_type, "media_type")?;
    let export = crate::export::rankings(&st.db, format, media_type)?;
    Ok(file_response(format.content_type(), &export.file_name, export.content.into_bytes()))
}

fn file_response(content_type: &str, file_name: &str, bytes: Vec<u8>) -> Response {
    (
        [
            (axum::http::header::CONTENT_TYPE, content_type.to_string()),
            (axum::http::header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file_name}\"")),
        ],
        bytes,
    )
        .into_response()
}

// ------------------------------------------------------ app logs (idea 41) ----

/// `?level=warn|error` (default: info and up) and `limit` (default and
/// most: the whole ring). Oldest first.
async fn logs_recent(q: Params) -> ApiResult {
    let level = match q.get("level").map(String::as_str).unwrap_or("info") {
        "info" | "all" | "" => log::Level::Info,
        "warn" => log::Level::Warn,
        "error" => log::Level::Error,
        _ => return Err(ApiError::new(400, "level must be 'info', 'warn' or 'error'")),
    };
    let limit = optional_int(&q, "limit")?.unwrap_or(crate::applog::CAPACITY as i64).clamp(1, crate::applog::CAPACITY as i64);
    let entries = crate::applog::recent(level, limit as usize);
    let folder = crate::applog::file_dir().map(|p| p.display().to_string());
    ok(json!({ "entries": entries, "capacity": crate::applog::CAPACITY, "folder": folder }))
}

/// What a bug report says about the app, before redaction.
pub fn about_text() -> String {
    format!(
        "MyAnimeRank {}\nOS: {} ({})\nLibrary schema: {}\nReport made: {}\n\n\
         This report holds the app's recent logs and nothing else: no library,\n\
         no settings, and never the AniList login.\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        db::SCHEMA_VERSION,
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    )
}

/// The bug-report zip, redacted again with the stored token (if any).
pub fn bug_report(st: &Shared) -> Vec<u8> {
    let token = st.db.get_auth().ok().flatten().map(|a| a.access_token);
    let secrets: Vec<&str> = token.as_deref().into_iter().collect();
    crate::applog::bug_report(&about_text(), &secrets)
}

async fn logs_bundle(State(st): State<Shared>) -> Response {
    file_response("application/zip", &crate::applog::bug_report_name(), bug_report(&st))
}

/// PRD 4.26: every visible friend ranked by taste match and, with
/// `recs=true`, their favorites that you haven't seen. Reads the stored lists:
/// no friend's list is fetched for it, so a list not fetched yet is just
/// counted. Only the picks ask AniList anything: which of them share a series.
async fn friends_taste(State(st): State<Shared>, q: Params) -> ApiResult {
    let media_type = required(&q, "media_type")?;
    check_media_type(Some(media_type), "media_type")?;
    let links = if q.get("recs").is_some_and(|r| r == "true") { Some(series_links(&st, media_type).await?) } else { None };
    ok(st.db.friend_circle(media_type, links.as_ref())?)
}

/// FR-162: the series of the best `SERIES_LOOKUPS` x 50 picks, a request per
/// 50, kept for a day. A lookup that fails or takes too long is left out, and
/// those picks go by their titles instead.
async fn series_links(st: &Shared, media_type: &str) -> Result<crate::circle::SeriesLinks, ApiError> {
    let mut links = crate::circle::SeriesLinks::new();
    let picks = st.db.friend_pick_ids(media_type)?;
    let lookups = async {
        for ids in picks.chunks(50).take(SERIES_LOOKUPS) {
            let key = format!("series:{}", ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","));
            let found = st.cache.get_or_fetch(&key, SERIES_TTL, || async { st.anilist.series_links(ids).await.map(|l| to_json(&l)) }).await;
            match found.map(serde_json::from_value::<crate::circle::SeriesLinks>) {
                Ok(Ok(found)) => links.extend(found),
                Ok(Err(e)) => log::warn!("couldn't read the friend picks' series: {e}"),
                Err(e) => {
                    log::warn!("couldn't look up the friend picks' series: {e}");
                    break;
                }
            }
        }
    };
    if tokio::time::timeout(SERIES_WAIT, lookups).await.is_err() {
        log::warn!("looking up the friend picks' series took too long");
    }
    Ok(links)
}
