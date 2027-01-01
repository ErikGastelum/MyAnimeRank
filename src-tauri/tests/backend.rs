//! Backend tests, ported from the old Python suite and extended. Every test
//! gets its own in-memory (or temp-file) database, and AniList is always a
//! local fake server: nothing here touches library.db or the network.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use myanimerank_lib::anilist::{self, AlError, AniList, EntryState};
use myanimerank_lib::config::{self, Config};
use myanimerank_lib::db::{self, Db, FriendEntry, FriendList, MediaFields, Scores, SyncOutcome};
use myanimerank_lib::friend_codes::{self, Code, Pick, Question};
use myanimerank_lib::limiter::{self, Priority};
use myanimerank_lib::season::Season;
use myanimerank_lib::{api, oauth, sync, AppState, Shared};
use serde_json::{json, Value};
use tower::ServiceExt;

// ---------------------------------------------------------------- fake AniList ----

type Reply = (u16, Value, Option<&'static str>);
/// A reply with any response headers, not just Retry-After.
type FullReply = (u16, Value, Vec<(&'static str, String)>);
/// (query, variables, Authorization header) -> reply.
type Handler = Arc<dyn Fn(&str, &Value, Option<&str>) -> FullReply + Send + Sync>;

struct Fake {
    url: String,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    auths: Arc<Mutex<Vec<Option<String>>>>,
    times: Arc<Mutex<Vec<Instant>>>,
}

impl Fake {
    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
    /// When each request arrived, in order.
    fn times(&self) -> Vec<Instant> {
        self.times.lock().unwrap().clone()
    }
    fn calls_containing(&self, needle: &str) -> Vec<Value> {
        self.calls().into_iter().filter(|(q, _)| q.contains(needle)).map(|(_, v)| v).collect()
    }
    /// Each request's Authorization header, in order.
    fn auths(&self) -> Vec<Option<String>> {
        self.auths.lock().unwrap().clone()
    }
}

async fn fake_anilist(handler: impl Fn(&str, &Value) -> Reply + Send + Sync + 'static) -> Fake {
    fake_anilist_seeing_auth(move |q, v, _| handler(q, v)).await
}

/// `fake_anilist` for a handler that answers by who's asking, as AniList
/// does for viewer-relative fields like `isFollower`.
async fn fake_anilist_seeing_auth(handler: impl Fn(&str, &Value, Option<&str>) -> Reply + Send + Sync + 'static) -> Fake {
    fake_anilist_with_headers(move |q, v, auth| {
        let (status, body, retry_after) = handler(q, v, auth);
        (status, body, retry_after.map(|ra| vec![("Retry-After", ra.to_string())]).unwrap_or_default())
    })
    .await
}

/// `fake_anilist_seeing_auth` for a handler that sets its own response
/// headers, like AniList's X-RateLimit-* ones.
async fn fake_anilist_with_headers(handler: impl Fn(&str, &Value, Option<&str>) -> FullReply + Send + Sync + 'static) -> Fake {
    let handler: Handler = Arc::new(handler);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let auths = Arc::new(Mutex::new(Vec::new()));
    let times = Arc::new(Mutex::new(Vec::new()));
    let (calls2, auths2, times2) = (calls.clone(), auths.clone(), times.clone());
    let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap, body: String| {
        let handler = handler.clone();
        let calls = calls2.clone();
        let auths = auths2.clone();
        let times = times2.clone();
        async move {
            times.lock().unwrap().push(Instant::now());
            let auth = headers.get("authorization").and_then(|h| h.to_str().ok()).map(str::to_string);
            auths.lock().unwrap().push(auth.clone());
            let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let query = body["query"].as_str().unwrap_or_default().to_string();
            let vars = body["variables"].clone();
            calls.lock().unwrap().push((query.clone(), vars.clone()));
            let (status, json, headers) = handler(&query, &vars, auth.as_deref());
            let mut resp = (axum::http::StatusCode::from_u16(status).unwrap(), axum::Json(json)).into_response();
            for (name, value) in headers {
                resp.headers_mut().insert(name, value.parse().unwrap());
            }
            resp
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Fake { url, calls, auths, times }
}

fn state_with(fake: &Fake) -> Shared {
    let config = Config { client_id: "1".into() };
    AppState::new(Db::open_in_memory().unwrap(), AniList::with_url(&fake.url), config)
}

fn login(st: &Shared) {
    st.db.save_auth("test-token", None, 1, "tester", Some("POINT_10_DECIMAL")).unwrap();
}

async fn offline_state() -> Shared {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    state_with(&fake)
}

async fn call(st: &Shared, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let resp = api::router(st.clone()).oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Background pushes (FR-24) aren't awaited by the request: poll until
/// `done`, for up to two seconds.
async fn wait_for(done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `wait_for` that fails when it never happens, with time to spare for a busy
/// computer.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn media_node(id: i64, al_type: &str) -> Value {
    json!({
        "id": id, "type": al_type,
        "title": {"romaji": format!("Title {id}"), "english": null, "native": null},
        "coverImage": {"large": null}, "genres": ["Action"], "tags": [], "studios": {"nodes": []},
        "seasonYear": 2020, "season": null, "format": "TV",
        "episodes": if al_type == "ANIME" { json!(12) } else { Value::Null },
        "chapters": if al_type == "MANGA" { json!(100) } else { Value::Null },
        "volumes": null, "duration": null, "description": null, "averageScore": 75,
    })
}

/// AniList's `Media(id:)` lookup: 7 and 11 are manga, 9 is an anime, and any
/// other id gets AniList's real 404 shape.
fn media_lookup(q: &str, v: &Value) -> Reply {
    let al_type = match (q.contains("Media(id"), v["id"].as_i64()) {
        (true, Some(7 | 11)) => "MANGA",
        (true, Some(9)) => "ANIME",
        _ => return (404, json!({"data": {"Media": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None),
    };
    (200, json!({"data": {"Media": media_node(v["id"].as_i64().unwrap(), al_type)}}), None)
}

fn fields(anilist_id: i64, media_type: &str) -> MediaFields {
    MediaFields {
        anilist_id,
        media_type: media_type.into(),
        title: Some(format!("Title {anilist_id}")),
        genres: vec!["Action".into()],
        episodes: (media_type == "anime").then_some(12),
        chapters: (media_type == "manga").then_some(100),
        ..Default::default()
    }
}

fn scores(v: f64) -> Scores {
    Scores { story: v, characters: v, animation: v, audio: v, enjoyment: v }
}

// ------------------------------------------------------------------ ratings ----

#[test]
fn overall_is_an_unweighted_average_of_the_active_criteria() {
    let s = Scores { story: 8.0, characters: 7.0, animation: 9.0, audio: 6.0, enjoyment: 10.0 };
    assert_eq!(db::compute_overall("anime", &s), 8.0);
    // Manga: audio excluded entirely, not averaged in as a zero.
    assert_eq!(db::compute_overall("manga", &s), 8.5);
}

#[test]
fn overall_rounds_half_to_even_like_python() {
    // (7 + 7 + 7.5 + 7.5) / 4 = 7.25 -> Python's round() gives 7.2
    let s = Scores { story: 7.0, characters: 7.0, animation: 7.5, audio: 0.0, enjoyment: 7.5 };
    assert_eq!(db::compute_overall("manga", &s), 7.2);
    // (8 + 8 + 8 + 8.5) / 4 = 8.125 -> 8.1
    let s = Scores { story: 8.0, characters: 8.0, animation: 8.0, audio: 10.0, enjoyment: 8.5 };
    assert_eq!(db::compute_overall("manga", &s), 8.1);
}

#[test]
fn manga_rating_forces_stored_audio_to_zero() {
    let db = Db::open_in_memory().unwrap();
    let id = db.insert_or_update_media(&fields(1, "manga"), None).unwrap();
    assert_eq!(db.upsert_rating(id, &scores(8.0)).unwrap(), Some((8.0, "manga".to_string())));
    assert_eq!(db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().audio, 0.0);
}

#[test]
fn duplicate_import_updates_in_place_and_never_changes_media_type() {
    let db = Db::open_in_memory().unwrap();
    let id = db.insert_or_update_media(&fields(5, "anime"), Some("watching")).unwrap();
    let mut again = fields(5, "manga");
    again.title = Some("Renamed".into());
    assert_eq!(db.insert_or_update_media(&again, Some("planning")).unwrap(), id);
    let m = db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!(m.fields.media_type, "anime");
    assert_eq!(m.fields.title.as_deref(), Some("Renamed"));
}

#[test]
fn anchors_never_cross_media_types_and_respect_genre_scope() {
    let db = Db::open_in_memory().unwrap();
    let mut subject = fields(1, "anime");
    subject.genres = vec!["Action".into(), "Drama".into()];
    let target = db.insert_or_update_media(&subject, None).unwrap();
    let mut shares_one = fields(2, "anime");
    shares_one.genres = vec!["Drama".into()];
    let same = db.insert_or_update_media(&shares_one, None).unwrap();
    let manga = db.insert_or_update_media(&fields(3, "manga"), None).unwrap();
    let mut other_genre = fields(4, "anime");
    other_genre.genres = vec!["Romance".into()];
    let other = db.insert_or_update_media(&other_genre, None).unwrap();
    for id in [same, manga, other] {
        db.upsert_rating(id, &scores(7.0)).unwrap();
    }
    let ids = |subject: i64, scope: &str| -> Vec<i64> {
        let mut ids: Vec<i64> =
            db.get_anchors(subject, "story", scope).unwrap().unwrap().iter().map(|a| a["id"].as_i64().unwrap()).collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(target, "genre"), vec![same]);
    assert_eq!(ids(target, "all"), vec![same, other]);
    // The other way round: a manga subject only ever sees manga.
    let manga_subject = db.insert_or_update_media(&fields(5, "manga"), None).unwrap();
    assert_eq!(ids(manga_subject, "all"), vec![manga]);
    assert!(matches!(db.get_anchors(target, "overall; DROP TABLE media", "all"), Err(db::AnchorError::InvalidCriterion(_))));
}

#[tokio::test]
async fn anchors_skip_legacy_rows_with_a_null_criterion() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let st = AppState::new(Db::open(&path).unwrap(), AniList::with_url(&fake.url), Config { client_id: "1".into() });
    login(&st);
    let subject = st.db.insert_or_update_media(&fields(1, "anime"), None).unwrap();
    let rated = st.db.insert_or_update_media(&fields(2, "anime"), None).unwrap();
    let legacy = st.db.insert_or_update_media(&fields(3, "anime"), None).unwrap();
    st.db.upsert_rating(rated, &scores(7.0)).unwrap();
    st.db.upsert_rating(legacy, &scores(8.0)).unwrap();
    // The schema allows a NULL rating.animation, and old rows can have one.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE rating SET animation = NULL WHERE media_id = ?", [legacy])
        .unwrap();

    let (s, b) = call(&st, "GET", &format!("/media/{subject}/anchors?criterion=animation&scope=all"), None).await;
    assert_eq!(s, 200);
    let ids: Vec<i64> = b["anchors"].as_array().unwrap().iter().map(|a| a["id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![rated]);
    // The legacy row itself still loads.
    let (s, b) = call(&st, "GET", &format!("/media/{legacy}"), None).await;
    assert_eq!((s, &b["rating"]["animation"]), (200, &Value::Null));
}

// ----------------------------------------------------------------- progress ----

#[test]
fn reaching_total_auto_completes_and_counts_a_rewatch_once() {
    let db = Db::open_in_memory().unwrap();
    let total = |media_type: &str| -> i64 { if media_type == "anime" { 12 } else { 100 } };
    for (anilist_id, media_type, status) in [(1, "anime", "watching"), (2, "manga", "reading")] {
        let id = db.insert_or_update_media(&fields(anilist_id, media_type), Some(status)).unwrap();
        assert_eq!(db.update_progress(id, 999).unwrap(), Some(total(media_type))); // clamped to total
        let m = db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.status.as_str(), m.repeat_count), ("completed", 0), "{media_type}");
    }
    for (anilist_id, media_type, status) in [(3, "anime", "rewatching"), (4, "manga", "rereading")] {
        let id = db.insert_or_update_media(&fields(anilist_id, media_type), Some(status)).unwrap();
        db.update_repeat_count(id, 2).unwrap();
        db.update_progress(id, total(media_type)).unwrap();
        db.update_progress(id, total(media_type) + 1).unwrap(); // +1 again at the cap: no double count
        let m = db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.status.as_str(), m.progress, m.repeat_count), ("completed", total(media_type), 3), "{media_type}");
    }
}

#[test]
fn reaching_total_leaves_paused_dropped_and_planning_alone() {
    let db = Db::open_in_memory().unwrap();
    for (anilist_id, status) in [(1, "paused"), (2, "dropped"), (3, "planning")] {
        let id = db.insert_or_update_media(&fields(anilist_id, "anime"), Some(status)).unwrap();
        db.update_progress(id, 12).unwrap();
        assert_eq!(db.get_media_by_id(id).unwrap().unwrap().status, status);
    }
}

#[test]
fn null_total_never_clamps_or_auto_completes_and_progress_floors_at_zero() {
    let db = Db::open_in_memory().unwrap();
    let mut f = fields(1, "anime");
    f.episodes = None;
    let id = db.insert_or_update_media(&f, Some("watching")).unwrap();
    assert_eq!(db.update_progress(id, 500).unwrap(), Some(500));
    assert_eq!(db.get_media_by_id(id).unwrap().unwrap().status, "watching");
    assert_eq!(db.update_progress(id, -3).unwrap(), Some(0));
}

// ------------------------------------------------------------ sync helpers ----

#[test]
fn detect_conflict_matches_the_python_rules() {
    let t = |m: i64| format!("2026-01-01T00:{m:02}:00+00:00");
    use SyncOutcome as O;
    let cases = [
        (Some(t(5)), Some(t(5)), None, O::Conflict), // never synced: no baseline, always ask
        (None, None, None, O::Conflict),
        (Some(t(5)), Some(t(5)), Some(t(2)), O::Conflict), // both changed since the sync
        (Some(t(1)), Some(t(5)), Some(t(2)), O::Remote),
        (None, Some(t(5)), Some(t(2)), O::Remote),
        (Some(t(5)), Some(t(1)), Some(t(2)), O::Local),
        (Some(t(5)), None, Some(t(2)), O::Local),
        (Some(t(1)), Some(t(1)), Some(t(2)), O::None),
        (Some(t(2)), Some(t(2)), Some(t(2)), O::None), // equal to the sync time is not "changed"
        (None, None, Some(t(2)), O::None),
    ];
    for (l, r, s, expected) in cases {
        assert_eq!(db::detect_conflict(l.as_deref(), r.as_deref(), s.as_deref()), expected, "{l:?} {r:?} {s:?}");
    }
    // Python-written micro-second stamps still compare against AniList's.
    assert_eq!(
        db::detect_conflict(Some("2026-01-01T00:02:00.500000+00:00"), Some("2026-01-01T00:02:00+00:00"), Some("2026-01-01T00:02:00.100000+00:00")),
        O::Local
    );
}

#[test]
fn apply_remote_entry_seeds_snapped_criteria_but_keeps_exact_overall() {
    let db = Db::open_in_memory().unwrap();
    let mut anilist_id = 0;
    for media_type in ["anime", "manga"] {
        for (score, snapped) in [(7.3, 7.5), (7.2, 7.0), (7.25, 7.5), (7.75, 8.0), (9.9, 10.0), (0.2, 1.0)] {
            anilist_id += 1;
            let id = db.insert_or_update_media(&fields(anilist_id, media_type), None).unwrap();
            db.apply_remote_entry(id, "completed", 12, 0, &Default::default(), Some(score), None, "2026-01-01T00:00:00+00:00").unwrap();
            let r = db.get_media_by_id(id).unwrap().unwrap().rating.unwrap();
            let audio = if media_type == "anime" { snapped } else { 0.0 };
            assert_eq!(
                (r.story, r.characters, r.animation, r.audio, r.enjoyment),
                (snapped, snapped, Some(snapped), audio, snapped),
                "{media_type} {score}"
            );
            // Overall keeps AniList's exact score, so the next push doesn't rewrite it.
            assert_eq!(r.overall, score, "{media_type} {score}");
        }
    }
}

#[test]
fn apply_remote_entry_overwrites_overall_but_keeps_the_criteria() {
    let db = Db::open_in_memory().unwrap();
    let id = db.insert_or_update_media(&fields(1, "anime"), Some("watching")).unwrap();
    db.upsert_rating(id, &Scores { story: 6.0, characters: 7.0, animation: 8.0, audio: 9.0, enjoyment: 10.0 }).unwrap();
    let ts = "2026-01-01T00:20:00+00:00";
    db.apply_remote_entry(id, "completed", 12, 1, &Default::default(), Some(9.5), None, ts).unwrap();
    let m = db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.status.as_str(), m.progress, m.repeat_count), ("completed", 12, 1));
    assert_eq!((m.updated_at.as_deref(), m.last_synced_at.as_deref()), (Some(ts), Some(ts)));
    let r = m.rating.unwrap();
    assert_eq!((r.story, r.characters, r.animation, r.audio, r.enjoyment, r.overall), (6.0, 7.0, Some(8.0), 9.0, 10.0, 9.5));
}

#[test]
fn apply_remote_entry_ignores_an_empty_score() {
    // AniList's 0 (or no score at all) means "not scored": no rating is
    // invented, and an existing one is left alone.
    let db = Db::open_in_memory().unwrap();
    for (n, score) in [Some(0.0), None].into_iter().enumerate() {
        let unrated = db.insert_or_update_media(&fields(10 + n as i64, "anime"), None).unwrap();
        let rated = db.insert_or_update_media(&fields(20 + n as i64, "anime"), None).unwrap();
        db.upsert_rating(rated, &scores(6.5)).unwrap();
        db.apply_remote_entry(unrated, "watching", 4, 0, &Default::default(), score, None, "2026-01-01T00:00:00+00:00").unwrap();
        db.apply_remote_entry(rated, "watching", 4, 0, &Default::default(), score, None, "2026-01-01T00:00:00+00:00").unwrap();
        assert!(db.get_media_by_id(unrated).unwrap().unwrap().rating.is_none(), "{score:?}");
        assert_eq!(db.get_media_by_id(rated).unwrap().unwrap().rating.unwrap().overall, 6.5, "{score:?}");
    }
}

#[test]
fn opens_an_older_library_db_and_adds_missing_columns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE media (id INTEGER PRIMARY KEY AUTOINCREMENT, anilist_id INTEGER UNIQUE NOT NULL,
               media_type TEXT NOT NULL, title TEXT, title_native TEXT, title_english TEXT, cover_url TEXT,
               genres TEXT, tags TEXT, producers TEXT, runtime_minutes INTEGER, year INTEGER, season TEXT,
               format TEXT, episodes INTEGER, chapters INTEGER, volumes INTEGER, synopsis TEXT, avg_score REAL,
               status TEXT NOT NULL DEFAULT 'planning', progress INTEGER NOT NULL DEFAULT 0,
               repeat_count INTEGER NOT NULL DEFAULT 0, anilist_list_entry_id INTEGER);
             INSERT INTO media (anilist_id, media_type, title, genres) VALUES (9, 'manga', 'Old', '[\"Drama\"]');",
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    let m = db.get_media_by_anilist_id(9).unwrap().unwrap();
    assert_eq!((m.fields.media_type.as_str(), m.fields.genres.clone(), m.pending_conflict), ("manga", vec!["Drama".to_string()], false));
}

#[test]
fn opening_a_database_in_a_missing_folder_creates_the_folder() {
    // e.g. MYANIMERANK_DB under %TEMP% after Windows cleaned it out
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cleaned").join("out").join("library.db");
    Db::open(&path).unwrap();
    assert!(path.is_file());
}

// --------------------------------------------------------------------- routes ----

/// Reachable before login by design (FR-47): the page itself, the login flow,
/// the status check the page polls, and logout (which only clears the token).
const PUBLIC: [(&str, &str); 9] = [
    ("GET", "/"),
    ("GET", "/mini.html"),
    ("GET", "/themes.css"),
    ("GET", "/themes.js"),
    ("GET", "/auth/anilist/login"),
    ("GET", "/auth/status"),
    ("POST", "/auth/logout"),
    // Idea 41: a failed login is worth a bug report too.
    ("GET", "/logs"),
    ("GET", "/logs/bundle"),
];

/// Every (method, path) api.rs declares, read from its source, so a route
/// added later is covered without editing a list here.
fn declared_routes() -> Vec<(String, String)> {
    let src = include_str!("../src/api.rs");
    let mut routes = Vec::new();
    for (start, _) in src.match_indices(".route(\"") {
        // The .route(...) call's own text, up to its matching paren.
        let rest = &src[start + ".route(".len()..];
        let mut depth = 1;
        let end = rest
            .char_indices()
            .find_map(|(i, c)| {
                depth += match c {
                    '(' => 1,
                    ')' => -1,
                    _ => 0,
                };
                (depth == 0).then_some(i)
            })
            .expect("unbalanced .route( call in api.rs");
        let args = &rest[..end];
        let path = args[1..].split('"').next().unwrap();
        for method in ["get", "post", "put", "patch", "delete"] {
            let declared = args
                .match_indices(&format!("{method}("))
                .any(|(i, _)| !args[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_'));
            if declared {
                routes.push((method.to_uppercase(), path.to_string()));
            }
        }
    }
    routes
}

#[tokio::test]
async fn every_route_but_the_login_flow_is_401_without_login() {
    let routes = declared_routes();
    for (method, path) in PUBLIC {
        assert!(routes.contains(&(method.to_string(), path.to_string())), "{method} {path} not found in api.rs");
    }
    let protected: Vec<_> = routes.iter().filter(|(m, p)| !PUBLIC.contains(&(m.as_str(), p.as_str()))).collect();
    assert!(protected.len() > 30, "only found {protected:?}");
    let st = offline_state().await;
    for (method, path) in protected {
        // Any path parameter will do: the auth check runs before it's parsed.
        let url = path.split('/').map(|s| if s.starts_with('{') { "1" } else { s }).collect::<Vec<_>>().join("/");
        let (status, body) = call(&st, method, &url, None).await;
        assert_eq!((status, body["detail"].as_str()), (401, Some("not connected")), "{method} {path}");
    }
}

#[tokio::test]
async fn public_routes_work_without_login() {
    let st = offline_state().await;
    assert_eq!(call(&st, "GET", "/auth/status", None).await, (200, json!({"connected": false, "username": null, "token_expires_at": null})));
    assert_eq!(call(&st, "POST", "/auth/logout", None).await, (200, json!({"connected": false})));
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let resp = api::router(st.clone()).oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers().get("access-control-allow-origin").is_none());
    let page = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&page).to_lowercase().contains("<html"));
}

#[tokio::test]
async fn api_sends_no_cors_headers_to_other_origins() {
    // Several routes write to the user's real AniList account: no other site
    // may be cleared to call them (and read the reply) from a browser.
    let st = offline_state().await;
    login(&st);
    let simple = Request::builder().uri("/auth/status").header("origin", "https://evil.example").body(Body::empty()).unwrap();
    let preflight = Request::builder()
        .method("OPTIONS")
        .uri("/media/1")
        .header("origin", "https://evil.example")
        .header("access-control-request-method", "DELETE")
        .body(Body::empty())
        .unwrap();
    for req in [simple, preflight] {
        let resp = api::router(st.clone()).oneshot(req).await.unwrap();
        assert!(resp.headers().get("access-control-allow-origin").is_none());
    }
}

#[tokio::test]
async fn rating_route_validates_scores_per_media_type_and_computes_overall() {
    let st = offline_state().await;
    login(&st);
    let manga = st.db.insert_or_update_media(&fields(1, "manga"), None).unwrap();
    let anime = st.db.insert_or_update_media(&fields(2, "anime"), None).unwrap();
    let body = |audio: f64| json!({"story": 8.0, "characters": 8.0, "animation": 8.0, "audio": audio, "enjoyment": 9.0, "overall": 1.0});

    let (s, b) = call(&st, "PUT", &format!("/media/{manga}/rating"), Some(body(0.0))).await;
    assert_eq!((s, b), (200, json!({"overall": 8.2, "media_type": "manga"}))); // 8.25, half-even like Python; client overall ignored
    // FR-6: manga audio must be exactly 0.0; anime audio is a normal criterion.
    let audio_cases = [
        (manga, 0.5, 422), (manga, 8.0, 422),
        (anime, 1.0, 200), (anime, 7.5, 200), (anime, 10.0, 200),
        (anime, 0.0, 422), (anime, 0.5, 422), (anime, 7.3, 422), (anime, 10.5, 422),
    ];
    for (id, audio, expected) in audio_cases {
        assert_eq!(call(&st, "PUT", &format!("/media/{id}/rating"), Some(body(audio))).await.0, expected, "media {id} audio {audio}");
    }
    // Every criterion: 1.0 to 10.0 in 0.5 steps.
    for criterion in ["story", "characters", "animation", "enjoyment"] {
        for bad in [0.5, 10.5, 1.1, 7.3, 9.9] {
            let mut b = body(8.0);
            b[criterion] = json!(bad);
            assert_eq!(call(&st, "PUT", &format!("/media/{anime}/rating"), Some(b)).await.0, 422, "{criterion} {bad}");
        }
    }
    assert_eq!(call(&st, "PUT", "/media/999/rating", Some(body(8.0))).await.0, 404);
    assert_eq!(call(&st, "PUT", "/media/abc/rating", Some(body(8.0))).await.0, 422);
}

const ANIME_STATUSES: [&str; 6] = ["watching", "rewatching", "completed", "paused", "dropped", "planning"];
const MANGA_STATUSES: [&str; 6] = ["reading", "rereading", "completed", "paused", "dropped", "planning"];

#[tokio::test]
async fn status_must_be_valid_for_the_titles_media_type_and_only_valid_changes_push() {
    let st = offline_state().await;
    login(&st);
    let mut next_anilist_id = 0;
    let mut add = |media_type: &str| -> i64 {
        next_anilist_id += 1;
        st.db.insert_or_update_media(&fields(next_anilist_id, media_type), None).unwrap()
    };
    let invalid = [
        ("anime", "reading"), ("anime", "rereading"),    // manga-only wording
        ("manga", "watching"), ("manga", "rewatching"),  // anime-only wording
        ("anime", "finished"), ("anime", ""), ("anime", "WATCHING"), ("manga", "CURRENT"),
    ];
    for (media_type, status) in invalid {
        let id = add(media_type);
        let (s, b) = call(&st, "PUT", &format!("/media/{id}/status"), Some(json!({"status": status}))).await;
        assert_eq!(s, 422, "{media_type} {status:?}");
        let listed = if media_type == "anime" { "'watching'" } else { "'reading'" };
        assert!(b["detail"].as_str().unwrap().contains(listed), "{b}");
        assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().status, "planning");
    }
    assert_eq!(call(&st, "PUT", "/media/999/status", Some(json!({"status": "watching"}))).await.0, 404);

    let mut accepted = Vec::new();
    for (media_type, statuses) in [("anime", ANIME_STATUSES), ("manga", MANGA_STATUSES)] {
        for status in statuses {
            let id = add(media_type);
            let (code, body) = call(&st, "PUT", &format!("/media/{id}/status"), Some(json!({"status": status}))).await;
            assert_eq!((code, &body["status"]), (200, &json!(status)));
            assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().status, status);
            accepted.push(id);
        }
    }
    // Only accepted changes push (FR-24). AniList is unreachable here, so
    // every push that runs lands in the retry queue (FR-26).
    wait_for(|| st.db.queued_pushes().unwrap().len() >= accepted.len()).await;
    assert_eq!(st.db.queued_pushes().unwrap(), accepted);

    let (mut anime, mut manga) = (ANIME_STATUSES.to_vec(), MANGA_STATUSES.to_vec());
    anime.sort_unstable();
    manga.sort_unstable();
    assert_eq!((anilist::local_statuses("anime"), anilist::local_statuses("manga")), (anime, manga));
}

#[tokio::test]
async fn import_takes_media_type_from_anilist_not_the_client() {
    let fake = fake_anilist(media_lookup).await;
    let st = state_with(&fake);
    login(&st);
    for (anilist_id, client_type, expected) in [(7, "anime", "manga"), (9, "manga", "anime"), (11, "manga", "manga")] {
        let (s, b) = call(&st, "POST", "/media", Some(json!({"anilist_id": anilist_id, "media_type": client_type, "title": "x"}))).await;
        assert_eq!(s, 200);
        let m = st.db.get_media_by_id(b["id"].as_i64().unwrap()).unwrap().unwrap();
        assert_eq!(m.fields.media_type, expected, "client said {client_type}");
    }
    // One AniList lookup per import, by the id the client sent.
    let looked_up: Vec<i64> = fake.calls_containing("Media(id").iter().map(|v| v["id"].as_i64().unwrap()).collect();
    assert_eq!(looked_up, vec![7, 9, 11]);

    let (s, b) = call(&st, "POST", "/media", Some(json!({"anilist_id": 8, "media_type": "anime", "title": "x"}))).await;
    assert_eq!((s, b["detail"].as_str()), (404, Some("anilist_id not found")));
    assert!(st.db.get_media_by_anilist_id(8).unwrap().is_none());
    let (s, _) = call(&st, "GET", "/media/by-anilist/8", None).await;
    assert_eq!(s, 404);
}

#[tokio::test]
async fn import_stores_anilists_popularity_not_the_clients() {
    // PRD §5: popularity comes from AniList at import, the same request that
    // checks media_type, so a title added from Search can break FR-77 ties.
    let fake = fake_anilist(|_, _| {
        let mut node = media_node(7, "ANIME");
        node["popularity"] = json!(4321);
        (200, json!({"data": {"Media": node}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let (s, b) = call(&st, "POST", "/media", Some(json!({"anilist_id": 7, "media_type": "anime", "title": "x", "popularity": 1}))).await;
    assert_eq!(s, 200);
    let m = st.db.get_media_by_id(b["id"].as_i64().unwrap()).unwrap().unwrap();
    assert_eq!(m.fields.popularity, Some(4321));
    assert_eq!(fake.calls().len(), 1, "no extra request for it");
}

#[tokio::test]
async fn import_checks_status_against_anilists_media_type_not_the_clients() {
    let fake = fake_anilist(media_lookup).await;
    let st = state_with(&fake);
    login(&st);
    // The client claims "anime" every time; on AniList 7 is a manga, 9 an anime.
    for (anilist_id, status) in [(7, "watching"), (9, "reading"), (9, "done")] {
        let body = json!({"anilist_id": anilist_id, "media_type": "anime", "title": "T", "status": status});
        assert_eq!(call(&st, "POST", "/media", Some(body)).await.0, 422, "{anilist_id} {status}");
        assert!(st.db.get_media_by_anilist_id(anilist_id).unwrap().is_none());
    }
    for (anilist_id, status) in [(7, "reading"), (9, "rewatching")] {
        let body = json!({"anilist_id": anilist_id, "media_type": "anime", "title": "T", "status": status});
        let (s, b) = call(&st, "POST", "/media", Some(body)).await;
        assert_eq!(s, 200);
        assert_eq!(st.db.get_media_by_id(b["id"].as_i64().unwrap()).unwrap().unwrap().status, status);
    }
}

#[tokio::test]
async fn import_requires_a_title_like_pythons_media_import() {
    let fake = fake_anilist(|_, _| (200, json!({"data": {"Media": media_node(7, "ANIME")}}), None)).await;
    let st = state_with(&fake);
    login(&st);
    for body in [json!({"anilist_id": 7, "media_type": "anime"}), json!({"anilist_id": 7, "media_type": "anime", "title": null})] {
        let (s, _) = call(&st, "POST", "/media", Some(body.clone())).await;
        assert_eq!(s, 422, "{body}");
    }
    assert!(fake.calls().is_empty());
    assert!(st.db.get_media_by_anilist_id(7).unwrap().is_none());

    let (s, b) = call(&st, "POST", "/media", Some(json!({"anilist_id": 7, "media_type": "anime", "title": "x"}))).await;
    assert_eq!(s, 200);
    let m = st.db.get_media_by_id(b["id"].as_i64().unwrap()).unwrap().unwrap();
    assert_eq!(m.fields.title.as_deref(), Some("x"));
}

#[tokio::test]
async fn import_pushes_the_new_title_to_anilist_in_the_background() {
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            (404, json!({"data": {"Viewer": null, "MediaList": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)
        } else if q.contains("Media(id") {
            (200, json!({"data": {"Media": media_node(7, "ANIME")}}), None)
        } else if q.contains("Viewer") {
            (200, json!({"data": {"Viewer": {"id": 1, "name": "tester", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}}}), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let (s, b) = call(&st, "POST", "/media", Some(json!({"anilist_id": 7, "media_type": "anime", "title": "x", "status": "planning"}))).await;
    assert_eq!(s, 200);
    let id = b["id"].as_i64().unwrap();

    // FR-24: the push runs in the background, so wait for it to land.
    wait_for(|| st.db.get_media_by_id(id).unwrap().unwrap().anilist_list_entry_id.is_some()).await;
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().anilist_list_entry_id, Some(555));
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    assert_eq!((saves[0]["mediaId"].as_i64(), saves[0]["status"].as_str()), (Some(7), Some("PLANNING")));
}

#[tokio::test]
async fn a_status_change_keeps_a_seeded_score_exactly_locally_and_on_anilist() {
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            (404, json!({"data": {"Viewer": null, "MediaList": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)
        } else if q.contains("Viewer") {
            (200, json!({"data": {"Viewer": {"id": 1, "name": "tester", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}}}), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    for (anilist_id, media_type, from, to) in [(7, "anime", "dropped", "completed"), (8, "manga", "dropped", "completed")] {
        let id = st.db.insert_or_update_media(&fields(anilist_id, media_type), None).unwrap();
        st.db.apply_remote_entry(id, from, 12, 0, &Default::default(), Some(7.8), None, "2026-01-01T00:00:00.000000+00:00").unwrap();

        let (s, _) = call(&st, "PUT", &format!("/media/{id}/status"), Some(json!({"status": to}))).await;
        assert_eq!(s, 200);
        wait_for(|| fake.calls_containing("SaveMediaListEntry").iter().any(|v| v["mediaId"].as_i64() == Some(anilist_id))).await;

        // AniList is sent the score it already had, not the snapped criterion.
        let saves = fake.calls_containing("SaveMediaListEntry");
        let save = saves.iter().find(|v| v["mediaId"].as_i64() == Some(anilist_id)).unwrap();
        assert_eq!((save["status"].as_str(), save["score"].as_f64()), (Some("COMPLETED"), Some(7.8)));

        let (_, row) = call(&st, "GET", &format!("/media/{id}"), None).await;
        assert_eq!(row["status"], "completed");
        assert_eq!(row["rating"]["overall"], json!(7.8));
        assert_eq!(row["rating"]["story"], json!(8.0));
        assert_eq!(row["rating"]["source"], "anilist");
    }
}

// The stepper needs this to tell seeded criteria from ones the user set.
#[tokio::test]
async fn the_rating_says_whether_its_criteria_are_seeded_or_rated_here() {
    let st = offline_state().await;
    login(&st);
    for (anilist_id, media_type, audio) in [(7, "anime", 6.0), (8, "manga", 0.0)] {
        let id = st.db.insert_or_update_media(&fields(anilist_id, media_type), None).unwrap();
        st.db.apply_remote_entry(id, "completed", 12, 0, &Default::default(), Some(7.8), None, "2026-01-01T00:00:00.000000+00:00").unwrap();
        let (_, seeded) = call(&st, "GET", &format!("/media/{id}"), None).await;
        assert_eq!(seeded["rating"]["source"], "anilist");

        let scores = json!({"story": 9.0, "characters": 8.0, "animation": 7.0, "audio": audio, "enjoyment": 6.0});
        assert_eq!(call(&st, "PUT", &format!("/media/{id}/rating"), Some(scores)).await.0, 200);
        let (_, rated) = call(&st, "GET", &format!("/media/{id}"), None).await;
        assert_eq!(rated["rating"]["source"], "app");
    }
    let (_, listed) = call(&st, "GET", "/library", None).await;
    assert!(listed["results"].as_array().unwrap().iter().all(|m| m["rating"]["source"] == "app"), "{listed}");
}

#[tokio::test]
async fn import_502s_when_anilist_is_unreachable() {
    let st = offline_state().await;
    login(&st);
    let (s, b) = call(&st, "POST", "/media", Some(json!({"anilist_id": 7, "media_type": "anime", "title": "x"}))).await;
    assert_eq!((s, b["detail"].as_str()), (502, Some("could not reach AniList to verify this title")));
    assert!(st.db.get_media_by_anilist_id(7).unwrap().is_none());
}

#[tokio::test]
async fn anilist_errors_become_clear_502s() {
    let fake = fake_anilist(|_, _| (400, json!({"data": null, "errors": [{"message": "Invalid token", "status": 400}]}), None)).await;
    let st = state_with(&fake);
    login(&st);
    let (s, b) = call(&st, "GET", "/favorites", None).await;
    assert_eq!((s, b["detail"].as_str()), (502, Some("AniList error: Invalid token")));
}

#[tokio::test]
async fn graphql_errors_are_api_errors_404s_are_not_found_and_5xx_stays_transient() {
    for status in [200, 400] {
        let fake = fake_anilist(move |_, _| (status, json!({"data": null, "errors": [{"message": "Cannot query field \"nope\"", "status": status}]}), None)).await;
        let err = AniList::with_url(&fake.url).search_studios("b").await.unwrap_err();
        assert_eq!(err, AlError::Api { message: "Cannot query field \"nope\"".into(), status });
    }

    // AniList's real shape for a missing Media: HTTP 404, root field nulled.
    let missing = fake_anilist(|_, _| (404, json!({"data": {"Media": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)).await;
    let al = AniList::with_url(&missing.url);
    assert!(matches!(al.search_studios("b").await, Err(AlError::NotFound(_))));
    assert_eq!(al.get_by_id(999_999_999).await.unwrap(), None);

    for status in [500, 502, 503] {
        let fake = fake_anilist(move |_, _| (status, json!({"errors": [{"message": "Internal Server Error", "status": status}]}), None)).await;
        // Transient, so a push that fails this way is queued for retry (FR-26).
        assert!(AniList::with_url(&fake.url).search_studios("b").await.unwrap_err().is_network(), "{status}");
    }
}

#[tokio::test]
async fn http_429_honors_retry_after_and_is_bounded() {
    let hits = Arc::new(Mutex::new(0));
    let h = hits.clone();
    let fake = fake_anilist(move |_, _| {
        let mut n = h.lock().unwrap();
        *n += 1;
        if *n == 1 { (429, json!({}), Some("0.01")) } else { (200, json!({"data": {"Page": {"studios": [{"id": 1, "name": "Bones"}]}}}), None) }
    })
    .await;
    let al = AniList::with_url(&fake.url);
    assert_eq!(al.search_studios("b").await.unwrap(), json!([{"anilist_id": 1, "name": "Bones"}]));
    assert_eq!(*hits.lock().unwrap(), 2);

    let always = fake_anilist(|_, _| (429, json!({}), Some("0.01"))).await;
    let al = AniList::with_url(&always.url);
    assert!(matches!(al.search_studios("b").await, Err(AlError::Network(_))));
    assert_eq!(always.calls().len(), 3); // 1 try + 2 retries

    let too_long = fake_anilist(|_, _| (429, json!({}), Some("120"))).await;
    let al = AniList::with_url(&too_long.url);
    assert!(matches!(al.search_studios("b").await, Err(AlError::Network(_))));
    assert_eq!(too_long.calls().len(), 1); // fails fast instead of blocking
}

/// One 429 carrying `retry_after`, then success: how many requests it took.
async fn requests_after_one_429(retry_after: Option<&'static str>) -> usize {
    let hits = Arc::new(Mutex::new(0));
    let fake = fake_anilist(move |_, _| {
        let mut n = hits.lock().unwrap();
        *n += 1;
        if *n == 1 { (429, json!({}), retry_after) } else { (200, json!({"data": {"Page": {"studios": []}}}), None) }
    })
    .await;
    AniList::with_url(&fake.url).search_studios("b").await.unwrap();
    fake.calls().len()
}

#[tokio::test]
async fn http_429_without_a_usable_retry_after_waits_the_default_then_retries() {
    let started = Instant::now();
    let tries = tokio::join!(requests_after_one_429(None), requests_after_one_429(Some("soon")), requests_after_one_429(Some("-5")));
    assert_eq!(tries, (2, 2, 2));
    assert!(started.elapsed() >= Duration::from_secs(2)); // the 2s default, not an immediate retry
}

#[tokio::test]
async fn get_list_entry_returns_the_entry_and_score_format_in_one_request() {
    let fake = fake_anilist(|_, _| {
        (200, json!({"data": {
            "Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL",
                "animeList": {"advancedScoring": ["Story", "Visuals"], "advancedScoringEnabled": true},
                "mangaList": {"advancedScoring": ["Story", "Art"], "advancedScoringEnabled": false}}},
            "MediaList": {"id": 77, "status": "REPEATING", "progress": 4, "repeat": 1, "score": 8.5,
                "advancedScores": {"Story": 9, "Art": 7.5}, "updatedAt": 1_767_225_600},
        }}), None)
    })
    .await;
    let (entry, options) = AniList::with_url(&fake.url).get_list_entry("token", 1, 42, "manga").await.unwrap();
    assert_eq!(fake.calls().iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(), vec![json!({"userId": 1, "mediaId": 42})]);
    assert!(fake.calls()[0].0.contains("advancedScores"));
    assert_eq!(fake.auths(), vec![Some("Bearer token".to_string())]);
    let options = options.unwrap();
    assert_eq!(options.score_format.as_deref(), Some("POINT_10_DECIMAL"));
    assert_eq!((options.anime.enabled, options.anime.categories.clone()), (true, vec!["Story".to_string(), "Visuals".to_string()]));
    assert_eq!((options.manga.enabled, options.manga.categories.clone()), (false, vec!["Story".to_string(), "Art".to_string()]));
    let expected = EntryState {
        list_entry_id: 77,
        status: "rereading".into(),
        progress: 4,
        repeat_count: 1,
        dates: Default::default(),
        notes: String::new(),
        score: Some(8.5),
        updated_at: Some("2026-01-01T00:00:00+00:00".into()),
        advanced_scores: Some([("Art".to_string(), 7.5), ("Story".to_string(), 9.0)].into()),
    };
    assert_eq!(entry, Some(expected));

    // Not on the list: AniList 404s the whole query, Viewer included.
    let missing = fake_anilist(|_, _| {
        (404, json!({"data": {"Viewer": null, "MediaList": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)
    })
    .await;
    assert_eq!(AniList::with_url(&missing.url).get_list_entry("token", 1, 42, "anime").await.unwrap(), (None, None));
}

#[test]
fn unknown_media_types_are_errors_never_defaults() {
    assert_eq!(anilist::to_media_type(&json!("ANIME")).unwrap(), "anime");
    assert_eq!(anilist::to_media_type(&json!("MANGA")).unwrap(), "manga");
    for other in [json!("NOVEL"), json!("anime"), json!(""), Value::Null] {
        assert!(anilist::to_media_type(&other).is_err(), "{other}");
    }
}

// ----------------------------------------------------------------------- sync ----

fn collection(entries: Vec<Value>) -> Value {
    json!({"data": {"MediaListCollection": {"lists": [{"entries": entries}]}}})
}

fn list_node(anilist_id: i64, al_type: &str, updated_at: i64, score: f64) -> Value {
    json!({"id": 1000 + anilist_id, "status": "CURRENT", "progress": 3, "repeat": 0, "score": score,
           "updatedAt": updated_at, "media": media_node(anilist_id, al_type)})
}

#[tokio::test]
async fn pull_imports_both_media_types_and_seeds_ratings_from_anilist_scores() {
    let fake = fake_anilist(|q, v| {
        let ts = 1_700_000_000;
        match (q.contains("MediaListCollection"), v["type"].as_str()) {
            (true, Some("ANIME")) => (200, collection(vec![list_node(1, "ANIME", ts, 8.5), list_node(3, "ANIME", ts, 0.0)]), None),
            (true, Some("MANGA")) => (200, collection(vec![list_node(2, "MANGA", ts, 8.5)]), None),
            _ => (500, json!({}), None),
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);

    // New entries import without prompting.
    assert_eq!(sync::pull(&st).await.unwrap(), json!({"imported": 3, "updated": 0, "finished": [], "conflicts": [], "criteria_conflicts": []}));
    let anime = st.db.get_media_by_anilist_id(1).unwrap().unwrap();
    let manga = st.db.get_media_by_anilist_id(2).unwrap().unwrap();
    assert_eq!((anime.fields.media_type.as_str(), anime.status.as_str(), anime.anilist_list_entry_id), ("anime", "watching", Some(1001)));
    assert_eq!((manga.fields.media_type.as_str(), manga.status.as_str(), manga.anilist_list_entry_id), ("manga", "reading", Some(1002)));
    assert!(anime.last_synced_at.is_some() && manga.last_synced_at.is_some());
    let (a, m) = (anime.rating.unwrap(), manga.rating.unwrap());
    assert_eq!((a.story, a.characters, a.animation, a.audio, a.enjoyment, a.overall), (8.5, 8.5, Some(8.5), 8.5, 8.5, 8.5));
    assert_eq!((m.story, m.characters, m.animation, m.audio, m.enjoyment, m.overall), (8.5, 8.5, Some(8.5), 0.0, 8.5, 8.5));
    // AniList's 0 means no score: no rating is invented.
    assert!(st.db.get_media_by_anilist_id(3).unwrap().unwrap().rating.is_none());
}

#[tokio::test]
async fn a_pull_that_only_changes_the_overall_keeps_the_ratings_source() {
    // (updatedAt, title 1's score, title 2's score) on the AniList list.
    let remote = Arc::new(Mutex::new((1_700_000_000_i64, 8.5, 8.5)));
    let r = remote.clone();
    let fake = fake_anilist(move |q, v| {
        let (ts, one, two) = *r.lock().unwrap();
        match (q.contains("MediaListCollection"), v["type"].as_str()) {
            (true, Some("ANIME")) => (200, collection(vec![list_node(1, "ANIME", ts, one), list_node(2, "ANIME", ts, two)]), None),
            (true, _) => (200, collection(vec![]), None),
            _ => (500, json!({}), None),
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    // Title 2 was rated in the stepper and is in sync; title 1 comes from Pull.
    let two = st.db.insert_or_update_media(&fields(2, "anime"), Some("watching")).unwrap();
    st.db.upsert_rating(two, &Scores { story: 9.0, characters: 8.0, animation: 7.0, audio: 8.5, enjoyment: 9.5 }).unwrap();
    st.db.set_last_synced(two, &myanimerank_lib::db::now_iso()).unwrap();
    sync::pull(&st).await.unwrap();
    let rating = |anilist_id| st.db.get_media_by_anilist_id(anilist_id).unwrap().unwrap().rating.unwrap();
    assert_eq!((rating(1).source.as_str(), rating(2).source.as_str()), ("anilist", "app"));

    // Both scores change on AniList later; Pull overwrites the overall only.
    *remote.lock().unwrap() = (1_900_000_000, 6.0, 7.0);
    assert_eq!(sync::pull(&st).await.unwrap(), json!({"imported": 0, "updated": 2, "finished": [], "conflicts": [], "criteria_conflicts": []}));
    let (one, two) = (rating(1), rating(2));
    assert_eq!((one.overall, one.source.as_str(), one.story, one.enjoyment), (6.0, "anilist", 8.5, 8.5));
    assert_eq!((two.overall, two.source.as_str(), two.story, two.animation, two.enjoyment), (7.0, "app", 9.0, Some(7.0), 9.5));
}

#[tokio::test]
async fn pull_imports_anilist_values_as_is_without_auto_completing() {
    // A rewatch sitting at the final episode imports as-is: FR-53's
    // auto-complete is for local edits, not for rewriting AniList's data.
    let fake = fake_anilist(|q, v| {
        if q.contains("MediaListCollection") && v["type"] == "ANIME" {
            let mut node = list_node(1, "ANIME", 1_700_000_000, 0.0);
            node["status"] = json!("REPEATING");
            node["progress"] = json!(12);
            node["repeat"] = json!(2);
            (200, collection(vec![node]), None)
        } else {
            (200, collection(vec![]), None)
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    let m = st.db.get_media_by_anilist_id(1).unwrap().unwrap();
    assert_eq!((m.status.as_str(), m.progress, m.repeat_count), ("rewatching", 12, 2));
    assert_eq!(m.updated_at, m.last_synced_at);
}

#[tokio::test]
async fn pull_leaves_local_only_rows_alone() {
    // A local row with no AniList counterpart isn't a conflict: it just
    // hasn't been pushed yet.
    let fake = fake_anilist(|_, _| (200, collection(vec![]), None)).await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(1, "anime"), Some("watching")).unwrap();
    st.db.update_progress(id, 3).unwrap();
    let before = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!(sync::pull(&st).await.unwrap(), json!({"imported": 0, "updated": 0, "finished": [], "conflicts": [], "criteria_conflicts": []}));
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap(), before);
}

#[tokio::test]
async fn pull_imports_then_applies_a_later_remote_change_without_a_false_conflict() {
    // (updatedAt, status, progress) of the one entry on the AniList list.
    let remote = Arc::new(Mutex::new((1_700_000_000_i64, "CURRENT", 3_i64)));
    let r = remote.clone();
    let fake = fake_anilist(move |q, v| {
        if q.contains("MediaListCollection") && v["type"] == "MANGA" {
            let (ts, status, progress) = *r.lock().unwrap();
            let mut node = list_node(42, "MANGA", ts, 8.0);
            node["status"] = json!(status);
            node["progress"] = json!(progress);
            (200, collection(vec![node]), None)
        } else {
            (200, collection(vec![]), None)
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);

    let first = sync::pull(&st).await.unwrap();
    assert_eq!((first["imported"].as_i64(), first["updated"].as_i64()), (Some(1), Some(0)));
    let m = st.db.get_media_by_anilist_id(42).unwrap().unwrap();
    assert_eq!((m.fields.media_type.as_str(), m.status.as_str(), m.progress), ("manga", "reading", 3));
    assert_eq!(m.anilist_list_entry_id, Some(1042));
    assert_eq!(m.rating.as_ref().unwrap().overall, 8.0);
    assert_eq!(m.updated_at, m.last_synced_at);

    // AniList changes later, with no local edit: a one-sided remote change,
    // applied, not a conflict.
    *remote.lock().unwrap() = (chrono::Utc::now().timestamp() + 3600, "COMPLETED", 100);
    let second = sync::pull(&st).await.unwrap();
    assert_eq!((second["updated"].as_i64(), second["conflicts"].as_array().unwrap().len()), (Some(1), 0));
    let m = st.db.get_media_by_anilist_id(42).unwrap().unwrap();
    assert_eq!((m.status.as_str(), m.progress, m.pending_conflict), ("completed", 100, false));
}

#[tokio::test]
async fn pull_flags_both_sides_changed_as_a_conflict_and_keeps_local_values() {
    let future = chrono::Utc::now().timestamp() + 3600;
    let fake = fake_anilist(move |q, v| {
        if q.contains("MediaListCollection") && v["type"] == "ANIME" {
            (200, collection(vec![list_node(5, "ANIME", future, 0.0)]), None)
        } else {
            (200, collection(vec![]), None)
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(5, "anime"), Some("paused")).unwrap();
    st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.update_progress(id, 7).unwrap(); // local edit after the last sync

    let result = sync::pull(&st).await.unwrap();
    let conflicts = result["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0]["local"]["progress"], 7);
    assert_eq!(conflicts[0]["remote"]["status"], "watching");
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.progress, m.pending_conflict), (7, true));
}

#[tokio::test]
async fn one_failing_entry_is_skipped_and_imported_cleanly_on_the_next_pull() {
    let fake = fake_anilist(|q, v| {
        if q.contains("MediaListCollection") && v["type"] == "MANGA" {
            let ts = 1_700_000_000;
            (200, collection(vec![list_node(1, "MANGA", ts, 0.0), list_node(2, "MANGA", ts, 0.0), list_node(3, "MANGA", ts, 0.0)]), None)
        } else {
            (200, collection(vec![]), None)
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let st = AppState::new(Db::open(&path).unwrap(), AniList::with_url(&fake.url), Config { client_id: "1".into() });
    login(&st);
    // Entry 2's write fails after its row is inserted, as one did in a real pull.
    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute_batch(
        "CREATE TRIGGER fail_two BEFORE UPDATE OF last_synced_at ON media WHEN NEW.anilist_id = 2
         BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
    )
    .unwrap();

    let first = sync::pull(&st).await.unwrap();
    assert_eq!(first["imported"], 2);
    assert!(st.db.get_media_by_anilist_id(3).unwrap().is_some()); // the import kept going
    assert!(st.db.get_media_by_anilist_id(2).unwrap().is_none()); // and left no half-imported row

    // Next pull: entry 2 imports as new, not as a "never synced" false conflict.
    side.execute_batch("DROP TRIGGER fail_two;").unwrap();
    let second = sync::pull(&st).await.unwrap();
    assert_eq!((second["imported"].as_i64(), second["conflicts"].as_array().unwrap().len()), (Some(1), 0));
    let m = st.db.get_media_by_anilist_id(2).unwrap().unwrap();
    assert_eq!((m.status.as_str(), m.anilist_list_entry_id, m.pending_conflict), ("reading", Some(1002), false));
}

fn save_ok() -> Reply {
    (200, json!({"data": {"SaveMediaListEntry": {"id": 555, "status": "CURRENT", "progress": 1, "updatedAt": 1}}}), None)
}

/// get_list_entry's reply for a title that IS on the list: the entry, last
/// changed on AniList at `updated_at`, plus the account's current scoreFormat.
fn on_list(score_format: &str, updated_at: i64) -> Reply {
    (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": score_format}},
        "MediaList": {"id": 1009, "status": "CURRENT", "progress": 3, "repeat": 0, "score": 0, "updatedAt": updated_at}}}), None)
}

/// An anime on the list, synced at the start of 2026 and finished locally since.
fn synced_then_edited(st: &Shared, anilist_id: i64) -> i64 {
    let id = st.db.insert_or_update_media(&fields(anilist_id, "anime"), Some("watching")).unwrap();
    st.db.set_anilist_list_entry_id(id, 1009).unwrap();
    st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.update_progress(id, 12).unwrap();
    id
}

#[tokio::test]
async fn guarded_push_sends_a_clean_local_change_in_two_requests() {
    // AniList's copy last changed in 2023, before the sync: only local changed.
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    st.db.upsert_rating(id, &scores(7.5)).unwrap();

    let out = sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(out["score_format_drift"], false);
    // Started and finished here today (backlog idea 36); AniList has no dates.
    let today = anilist::fuzzy_date_input(Some(&db::today()));
    assert_eq!(
        fake.calls_containing("SaveMediaListEntry"),
        vec![json!({"mediaId": 9, "status": "COMPLETED", "progress": 12, "repeat": 0, "score": 7.5,
            "startedAt": today, "completedAt": today})]
    );
    // One combined entry + scoreFormat lookup, then the mutation: no separate Viewer call.
    assert_eq!(fake.calls().len(), 2);
    assert_eq!(fake.auths(), vec![Some("Bearer test-token".to_string()); 2]);
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!(m.last_synced_at.as_deref(), out["synced_at"].as_str());
}

#[tokio::test]
async fn guarded_push_creates_the_entry_when_not_on_the_list_and_never_sends_a_null_score() {
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            (404, json!({"data": {"Viewer": null, "MediaList": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)
        } else if q.contains("Viewer") {
            (200, json!({"data": {"Viewer": {"id": 1, "name": "tester", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}}}), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, "anime"), Some("watching")).unwrap();

    let out = sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(out["score_format_drift"], false);
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    assert!(saves[0].get("score").is_none(), "unrated title must omit score, got {}", saves[0]);
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.anilist_list_entry_id, m.pending_conflict), (Some(555), false));
    // AniList nulls Viewer on the 404, so scoreFormat takes its own call here.
    assert_eq!(fake.calls().len(), 3);
}

#[tokio::test]
async fn guarded_push_refuses_on_conflict_and_never_writes_to_anilist() {
    let future = chrono::Utc::now().timestamp() + 3600;
    let fake = fake_anilist(move |q, _| {
        if q.contains("MediaList(userId") {
            (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}},
                "MediaList": {"id": 1, "status": "COMPLETED", "progress": 12, "repeat": 0, "score": 9.0, "updatedAt": future}}}), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, "anime"), Some("watching")).unwrap();
    st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.update_status(id, "paused").unwrap();
    st.db.queue_push(id).unwrap();

    let out = sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(out["conflict"], true);
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
    assert!(st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);
    // Only an explicit resolve settles it, so it leaves the retry queue.
    assert!(!st.db.queued_pushes().unwrap().contains(&id));
}

// The page's "not synced" warning relies on this: the edit returns before its
// background push runs, then GET /media/{id} shows the flag and
// GET /sync/pending-conflicts has what the conflict dialog needs.
#[tokio::test]
async fn a_push_skipped_after_an_edit_is_visible_to_the_page() {
    let future = chrono::Utc::now().timestamp() + 3600;
    let fake = fake_anilist(move |q, v| {
        if q.contains("MediaList(userId") {
            (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}},
                "MediaList": {"id": 1, "status": "CURRENT", "progress": 3, "repeat": 0, "score": 7.8, "updatedAt": future}}}), None)
        } else if q.contains("MediaListCollection") {
            let (id, al_type) = if v["type"] == "ANIME" { (9, "ANIME") } else { (10, "MANGA") };
            (200, collection(vec![list_node(id, al_type, future, 7.8)]), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    for (anilist_id, media_type, remote_status) in [(9, "anime", "watching"), (10, "manga", "reading")] {
        let id = st.db.insert_or_update_media(&fields(anilist_id, media_type), Some("paused")).unwrap();
        st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();

        let (s, _) = call(&st, "PUT", &format!("/media/{id}/status"), Some(json!({"status": "completed"}))).await;
        assert_eq!(s, 200);
        wait_for(|| st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict).await;

        let (_, row) = call(&st, "GET", &format!("/media/{id}"), None).await;
        assert_eq!(row["pending_conflict"], true);

        let (s, body) = call(&st, "GET", "/sync/pending-conflicts", None).await;
        assert_eq!(s, 200);
        let entry = body["conflicts"].as_array().unwrap().iter().find(|c| c["media_id"] == id).unwrap().clone();
        assert_eq!(entry["local"]["status"], "completed");
        assert_eq!(entry["remote"]["status"], remote_status);
    }
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
}

#[tokio::test]
async fn guarded_push_rechecks_score_format_from_the_entry_lookup() {
    // FR-28: a format changed on the AniList website to one with no
    // explicit conversion is caught before any score is written.
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_5", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);

    let out = sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(out, json!({"synced_at": null, "score_format_drift": true}));
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
    assert_eq!(st.db.get_auth().unwrap().unwrap().score_format.as_deref(), Some("POINT_5"));
}

#[tokio::test]
async fn push_skips_and_reports_drift_when_score_format_has_no_conversion() {
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            (404, json!({"data": {"Viewer": null, "MediaList": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)
        } else if q.contains("Viewer") {
            (200, json!({"data": {"Viewer": {"id": 1, "name": "t", "mediaListOptions": {"scoreFormat": "POINT_3"}}}}), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, "anime"), None).unwrap();
    let (s, b) = call(&st, "POST", &format!("/sync/push/{id}"), None).await;
    assert_eq!((s, b), (200, json!({"synced_at": null, "score_format_drift": true})));
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
    assert_eq!(st.db.get_auth().unwrap().unwrap().score_format.as_deref(), Some("POINT_3"));
}

// ------------------------------------------------- advanced scores (push) ----

/// The Promised Neverland as rated in the stepper: overall 7.9.
fn neverland() -> Scores {
    Scores { story: 8.5, characters: 8.0, animation: 8.0, audio: 7.0, enjoyment: 8.0 }
}

/// get_list_entry's reply for an entry on the list, with the account's
/// format, one list's advanced-scoring categories, and the entry's current
/// advanced scores.
fn on_list_advanced(format: &str, list: &str, categories: Value, enabled: bool, advanced: Value) -> Reply {
    let mut options = json!({"scoreFormat": format,
        "animeList": {"advancedScoring": [], "advancedScoringEnabled": false},
        "mangaList": {"advancedScoring": [], "advancedScoringEnabled": false}});
    options[list] = json!({"advancedScoring": categories, "advancedScoringEnabled": enabled});
    (200, json!({"data": {"Viewer": {"mediaListOptions": options},
        "MediaList": {"id": 1009, "status": "CURRENT", "progress": 3, "repeat": 0, "score": 7.5,
            "advancedScores": advanced, "updatedAt": 1_700_000_000}}}), None)
}

/// Rates a synced title and runs the guarded push against `reply`; returns
/// the one SaveMediaListEntry's variables and the media id.
async fn push_rated(media_type: &str, s: Scores, reply: Reply) -> (Value, i64, Shared) {
    let fake = fake_anilist(move |q, _| if q.contains("MediaList(userId") { reply.clone() } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, media_type), None).unwrap();
    st.db.set_anilist_list_entry_id(id, 1009).unwrap();
    st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.upsert_rating(id, &s).unwrap();
    let out = sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(out["score_format_drift"], false, "{out}");
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    let q = fake.calls().into_iter().find(|(q, _)| q.contains("SaveMediaListEntry")).unwrap().0;
    assert!(q.contains("advancedScores: $advancedScores") && q.contains("$advancedScores: [Float]"), "{q}");
    (saves[0].clone(), id, st)
}

const DEFAULT_CATEGORIES: [&str; 5] = ["Story", "Characters", "Visuals", "Audio", "Enjoyment"];

#[tokio::test]
async fn rating_save_sends_advanced_scores_mapped_by_name() {
    let reply = on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), true, json!({"Story": 0, "Enjoyment": 7.5}));
    let (save, id, st) = push_rated("anime", neverland(), reply).await;
    assert_eq!(save["score"], json!(7.9));
    // Animation lands in Visuals.
    assert_eq!(save["advancedScores"], json!([8.5, 8.0, 8.0, 7.0, 8.0]));
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().overall, 7.9);
}

#[tokio::test]
async fn advanced_scores_follow_the_accounts_order_and_keep_unknown_categories() {
    // Reordered, differently cased, plus a category the app has no criterion for.
    let cats = json!(["enjoyment", "Visuals", "Pacing", "Story", "Characters", "Audio"]);
    let reply = on_list_advanced("POINT_10_DECIMAL", "animeList", cats, true, json!({"Pacing": 6.5}));
    let (save, ..) = push_rated("anime", neverland(), reply).await;
    assert_eq!(save["advancedScores"], json!([8.0, 8.0, 6.5, 8.5, 8.0, 7.0]));
}

#[tokio::test]
async fn manga_advanced_scores_put_art_in_visuals_and_leave_audio_as_it_was() {
    let s = Scores { story: 9.0, characters: 8.5, animation: 7.5, audio: 0.0, enjoyment: 9.5 };
    let reply = on_list_advanced("POINT_10_DECIMAL", "mangaList", json!(DEFAULT_CATEGORIES), true, json!({"Audio": 3}));
    let (save, ..) = push_rated("manga", s, reply).await;
    assert_eq!(save["advancedScores"], json!([9.0, 8.5, 7.5, 3.0, 9.5]));
    // An account that names it Art gets the same value there.
    let reply = on_list_advanced("POINT_10_DECIMAL", "mangaList", json!(["Art", "Story"]), true, json!(null));
    let (save, ..) = push_rated("manga", s, reply).await;
    assert_eq!(save["advancedScores"], json!([7.5, 9.0]));
}

#[tokio::test]
async fn overall_converts_explicitly_for_each_score_format_and_stays_decimal_locally() {
    let cases = [
        ("POINT_10_DECIMAL", json!(7.9), json!([8.5, 8.0, 8.0, 7.0, 8.0])),
        ("POINT_100", json!(79.0), json!([85.0, 80.0, 80.0, 70.0, 80.0])),
        // POINT_10 has no advanced scoring on AniList, so none are sent.
        ("POINT_10", json!(8.0), Value::Null),
    ];
    for (format, score, advanced) in cases {
        let reply = on_list_advanced(format, "animeList", json!(DEFAULT_CATEGORIES), true, json!({}));
        let (save, id, st) = push_rated("anime", neverland(), reply).await;
        assert_eq!(save["score"], score, "{format}");
        assert_eq!(save.get("advancedScores").cloned().unwrap_or(Value::Null), advanced, "{format}");
        assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().overall, 7.9, "{format}");
    }
}

#[tokio::test]
async fn no_advanced_scores_when_disabled_or_when_the_rating_is_only_anilists_seed() {
    let reply = on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), false, json!({}));
    let (save, ..) = push_rated("anime", neverland(), reply).await;
    assert!(save.get("advancedScores").is_none(), "{save}");

    // FR-82: a rating seeded from AniList's overall has no real criteria.
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), true, json!({"Story": 9}))
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.import_remote_entry(&fields(9, "anime"), 1009, "completed", 12, 0, &Default::default(), Some(8.0), None, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.update_progress(id, 11).unwrap();
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0]["score"], json!(8.0));
    assert!(saves[0].get("advancedScores").is_none(), "{}", saves[0]);
}

#[tokio::test]
async fn pull_keeps_the_local_decimal_when_anilist_holds_its_rounded_copy() {
    // Pushed 7.9 as POINT_10 = 8; AniList reads back 8.0 later. Local stays 7.9.
    let later = Arc::new(Mutex::new(chrono::Utc::now().timestamp() + 3600));
    let stamp = later.clone();
    let fake = fake_anilist(move |q, v| {
        if q.contains("MediaListCollection") && v["type"] == "ANIME" {
            (200, collection(vec![list_node(9, "ANIME", *stamp.lock().unwrap(), 8.0)]), None)
        } else {
            (200, collection(vec![]), None)
        }
    })
    .await;
    let st = state_with(&fake);
    st.db.save_auth("test-token", None, 1, "tester", Some("POINT_10")).unwrap();
    let id = st.db.insert_or_update_media(&fields(9, "anime"), None).unwrap();
    st.db.upsert_rating(id, &neverland()).unwrap();
    st.db.set_last_synced(id, &chrono::Utc::now().to_rfc3339()).unwrap();
    sync::pull(&st).await.unwrap();
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().overall, 7.9);

    // A real change on AniList (8.0 vs local 7.2 -> 7) still lands. It
    // stamps the entry anew, on AniList's clock.
    st.db.upsert_rating(id, &scores(7.2)).unwrap();
    st.db.set_last_synced(id, &chrono::Utc::now().to_rfc3339()).unwrap();
    *later.lock().unwrap() += 60;
    sync::pull(&st).await.unwrap();
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().overall, 8.0);
}

#[test]
fn score_conversion_and_category_names_live_in_one_table() {
    use myanimerank_lib::scoring::{criterion_for_category, same_on_anilist, to_anilist_score};
    assert_eq!(to_anilist_score(7.9, "POINT_10_DECIMAL"), Some(7.9));
    assert_eq!(to_anilist_score(7.9, "POINT_10"), Some(8.0));
    assert_eq!(to_anilist_score(7.5, "POINT_10"), Some(8.0));
    assert_eq!(to_anilist_score(7.9, "POINT_100"), Some(79.0));
    assert_eq!(to_anilist_score(7.25, "POINT_10_DECIMAL"), Some(7.2));
    assert_eq!(to_anilist_score(7.9, "POINT_5"), None);
    assert_eq!(to_anilist_score(7.9, "POINT_3"), None);
    assert!(same_on_anilist(7.9, 8.0, Some("POINT_10")));
    assert!(same_on_anilist(7.9, 7.9, Some("POINT_100")));
    assert!(!same_on_anilist(7.9, 8.0, Some("POINT_10_DECIMAL")));
    assert!(!same_on_anilist(7.9, 8.0, None));

    assert_eq!(criterion_for_category("anime", "Visuals"), Some("animation"));
    assert_eq!(criterion_for_category("anime", " audio "), Some("audio"));
    assert_eq!(criterion_for_category("manga", "Visuals"), Some("animation"));
    assert_eq!(criterion_for_category("manga", "Art"), Some("animation"));
    assert_eq!(criterion_for_category("manga", "Audio"), None);
    assert_eq!(criterion_for_category("anime", "Pacing"), None);
    // Renamed categories that mean the same thing.
    for name in ["Sound/Music", "sound / music", "Sound", "Music", "Soundtrack", "OST"] {
        assert_eq!(criterion_for_category("anime", name), Some("audio"), "{name}");
    }
    assert_eq!(criterion_for_category("anime", "Art"), Some("animation"));
    assert_eq!(criterion_for_category("anime", "Plot"), Some("story"));
    assert_eq!(criterion_for_category("manga", "Sound/Music"), None);
}

#[tokio::test]
async fn offline_push_is_queued_for_retry() {
    let st = offline_state().await;
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, "anime"), None).unwrap();
    assert!(sync::push_now_guarded(&st, id, Priority::Interactive).await.is_err());
    assert!(st.db.queued_pushes().unwrap().contains(&id));
}

/// Backlog 46: a push queued offline is saved in the library, so closing the
/// app before it goes through no longer loses the edit. The next run's retry
/// sends it and empties the queue.
#[tokio::test]
async fn a_queued_push_survives_a_restart_and_is_sent_by_the_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let offline = fake_anilist(|_, _| (500, json!({}), None)).await;
    let id = {
        let st = state_at(&offline, &path);
        login(&st);
        let id = synced_then_edited(&st, 9);
        assert!(sync::push_now_guarded(&st, id, Priority::Interactive).await.is_err());
        assert_eq!(st.db.queued_pushes().unwrap(), vec![id]);
        id
    }; // the app closes

    let online = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_at(&online, &path);
    assert_eq!(st.db.queued_pushes().unwrap(), vec![id], "the queue is still there after reopening");
    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 1);
    let saves = online.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0]["progress"], json!(12));
    assert!(st.db.queued_pushes().unwrap().is_empty());
    assert!(st.db.get_media_by_id(id).unwrap().unwrap().last_synced_at.is_some_and(|t| !t.starts_with("2026-01-01")));
}

/// An applied round's pushes go out slowly in the background. Stopping the
/// app before any of them did used to lose them all: they're saved as queued
/// before the apply answers, and the next run sends them.
#[test]
fn an_applied_rounds_pushes_survive_the_app_closing_before_they_go_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let servers = tokio::runtime::Runtime::new().unwrap();
    let silent = servers.block_on(fake_anilist(|_, _| {
        tokio::task::block_in_place(|| std::thread::sleep(Duration::from_secs(1)));
        (500, json!({}), None)
    }));

    let first_run = tokio::runtime::Runtime::new().unwrap();
    let ids = first_run.block_on(async {
        let st = state_at(&silent, &path);
        login(&st);
        let ids: Vec<i64> = (1..=5).map(|n| synced_then_edited(&st, n)).collect();
        for &id in &ids {
            st.db.upsert_rating(id, &scores(7.0)).unwrap();
        }
        let changes: Vec<Value> = ids.iter().map(|id| json!({"media_id": id, "criterion": "story", "from": 7.0, "to": 8.0})).collect();
        let (s, b) = call(&st, "POST", "/duel/apply", Some(json!({"changes": changes}))).await;
        assert_eq!((s, b["applied"].as_array().unwrap().len()), (200, 5), "{b}");
        assert_eq!(st.db.queued_pushes().unwrap(), ids, "queued by the time the apply answers");
        ids
    });
    first_run.shutdown_background(); // the app is closed

    servers.block_on(async {
        let online = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
        let st = state_at(&online, &path);
        assert_eq!(st.db.queued_pushes().unwrap(), ids);
        assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 5);
        let saves = online.calls_containing("SaveMediaListEntry");
        assert_eq!(saves.len(), 5);
        assert!(saves.iter().all(|v| v["score"] == json!(7.2)), "{saves:?}");
        assert!(st.db.queued_pushes().unwrap().is_empty());
    });
}

/// An edit made while the title's previous push is on its way isn't in that
/// push, so that push going through must not take it off the queue.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_edit_made_during_a_push_stays_queued_until_its_own_push() {
    let fake = slow_stamping_anilist(Duration::from_millis(200), 0).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    st.db.queue_push(id).unwrap();
    let first = tokio::spawn({
        let st = st.clone();
        async move { sync::push_now_guarded(&st, id, Priority::Interactive).await }
    });
    wait_for(|| !fake.calls_containing("SaveMediaListEntry").is_empty()).await;
    st.db.update_progress(id, 5).unwrap();
    st.db.queue_push(id).unwrap();
    first.await.unwrap().unwrap();
    assert_eq!(st.db.queued_pushes().unwrap(), vec![id], "the newer edit still has to go out");

    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 1);
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!((saves.len(), &saves[1]["progress"]), (2, &json!(5)));
    assert!(st.db.queued_pushes().unwrap().is_empty());
}

/// Edits already covered by a push that went out aren't sent a second time.
#[tokio::test]
async fn edits_waiting_together_go_out_as_one_push() {
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    for progress in [3, 4, 5] {
        st.db.update_progress(id, progress).unwrap();
        sync::spawn_push(&st, id);
    }
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!((saves.len(), &saves[0]["progress"]), (1, &json!(5)));
}

/// The app closed after AniList took a push, before the sync was recorded:
/// the retry sees an entry changed on both sides. When AniList already has
/// exactly what would be sent it's our own save, not a conflict; any
/// difference still is one.
#[tokio::test]
async fn a_push_anilist_took_just_before_the_app_closed_is_no_conflict() {
    let entry = json!({"id": 1009, "status": "COMPLETED", "progress": 12, "repeat": 0, "score": 7.5,
        "advancedScores": {"Story": 7.5, "Characters": 7.5, "Animation": 7.5, "Audio": 7.5, "Enjoyment": 7.5, "Pacing": 3.0},
        "updatedAt": 1_900_000_000});
    let differ = |key: &str, value: Value| {
        let mut e = entry.clone();
        e[key] = value;
        e
    };
    let mut other_story = entry.clone();
    other_story["advancedScores"]["Story"] = json!(9.0);
    let cases = [
        (entry.clone(), false),
        (differ("progress", json!(11)), true),
        (differ("status", json!("CURRENT")), true),
        (differ("repeat", json!(1)), true),
        (differ("score", json!(8.0)), true),
        (differ("completedAt", json!({"year": 2020, "month": 1, "day": 2})), true),
        (other_story, true),
    ];
    for (remote, conflict) in cases {
        let answer = remote.clone();
        let fake = fake_anilist(move |q, _| {
            if !q.contains("MediaList(userId") {
                return save_ok();
            }
            (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL",
                "animeList": {"advancedScoring": ["Story", "Characters", "Animation", "Audio", "Enjoyment", "Pacing"], "advancedScoringEnabled": true},
                "mangaList": {"advancedScoring": [], "advancedScoringEnabled": false}}}, "MediaList": answer}}), None)
        })
        .await;
        let st = state_with(&fake);
        login(&st);
        let id = synced_then_edited(&st, 9);
        st.db.update_status(id, "completed").unwrap();
        st.db.set_dates(id, &db::ListDates::default()).unwrap();
        st.db.upsert_rating(id, &scores(7.5)).unwrap();
        st.db.queue_push(id).unwrap();
        sync::retry_pushes(&st, Duration::from_millis(10)).await;
        assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict, conflict, "{remote}");
        assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), usize::from(!conflict), "{remote}");
        assert!(st.db.queued_pushes().unwrap().is_empty());
    }
}

/// The same, when the Pull at startup gets there before the retry does.
#[tokio::test]
async fn a_pull_finding_our_own_unrecorded_save_is_no_conflict() {
    // (AniList's progress, still queued here) -> a conflict?
    for (progress, queued, conflict) in [(12, true, false), (11, true, true), (12, false, true)] {
        let fake = fake_anilist(move |_, v| {
            let mut media = media_node(9, "ANIME");
            media["id"] = json!(9);
            let entries = if v["type"] == "ANIME" {
                json!([{"id": 1009, "status": "CURRENT", "progress": progress, "repeat": 0, "score": 7.5, "updatedAt": 1_900_000_000, "media": media}])
            } else {
                json!([])
            };
            (200, json!({"data": {"MediaListCollection": {"user": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}},
                "lists": [{"entries": entries}]}}}), None)
        })
        .await;
        let st = state_with(&fake);
        login(&st);
        let id = synced_then_edited(&st, 9);
        st.db.update_status(id, "watching").unwrap();
        st.db.set_dates(id, &db::ListDates::default()).unwrap();
        st.db.upsert_rating(id, &scores(7.5)).unwrap();
        if queued {
            st.db.queue_push(id).unwrap();
        }
        let pulled = sync::pull(&st).await.unwrap();
        let case = format!("progress {progress}, queued {queued}: {pulled}");
        assert_eq!(pulled["conflicts"].as_array().unwrap().len(), usize::from(conflict), "{case}");
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.pending_conflict, m.progress), (conflict, 12), "{case}");
        // A conflict waits for the user, not for the queue.
        assert_eq!(!st.db.queued_pushes().unwrap().is_empty(), queued && !conflict, "{case}");
    }
}

/// An AniList account with one anime (AniList id 9) whose progress and
/// updatedAt a test can change; saves are counted, not applied.
async fn one_title_anilist(entry: Arc<Mutex<(i64, i64)>>) -> Fake {
    fake_anilist(move |q, v| {
        if q.contains("SaveMediaListEntry") {
            return save_ok();
        }
        let (progress, updated_at) = *entry.lock().unwrap();
        let mut e = json!({"id": 1009, "status": "CURRENT", "progress": progress, "repeat": 0, "score": 0, "updatedAt": updated_at});
        if q.contains("MediaList(userId") {
            return (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}, "MediaList": e}}), None);
        }
        e["media"] = media_node(9, "ANIME");
        let entries = if v["type"] == "ANIME" { json!([e]) } else { json!([]) };
        (200, json!({"data": {"MediaListCollection": {"user": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}},
            "lists": [{"entries": entries}]}}}), None)
    })
    .await
}

/// Tester follow-up (PR #34): the Pull at launch recorded a queued edit as
/// synced before it was sent. A change made on AniList after that Pull was
/// then overwritten by the queue (A), or undid the edit on the next Pull (B),
/// both without asking.
#[tokio::test]
async fn a_pull_leaves_a_queued_edit_unsynced_so_a_later_anilist_change_is_a_conflict() {
    for next_is_a_pull in [false, true] {
        let entry = Arc::new(Mutex::new((3, 1_700_000_000)));
        let fake = one_title_anilist(entry.clone()).await;
        let st = state_with(&fake);
        login(&st);
        let id = synced_then_edited(&st, 9);
        st.db.queue_push(id).unwrap(); // left over from the last run

        let pulled = sync::pull(&st).await.unwrap();
        assert_eq!(pulled["conflicts"], json!([]), "only this app changed it so far");
        assert_eq!(st.db.queued_pushes().unwrap(), vec![id]);

        *entry.lock().unwrap() = (5, 1_900_000_000); // changed on AniList
        if next_is_a_pull {
            let pulled = sync::pull(&st).await.unwrap();
            assert_eq!(pulled["conflicts"].as_array().unwrap().len(), 1, "{pulled}");
        } else {
            sync::retry_pushes(&st, Duration::from_millis(10)).await;
        }
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.pending_conflict, m.progress), (true, 12), "next is a pull: {next_is_a_pull}");
        assert!(fake.calls_containing("SaveMediaListEntry").is_empty(), "AniList's change was overwritten");
        assert!(st.db.queued_pushes().unwrap().is_empty());
    }
}

/// With nothing changed on AniList meanwhile, the queued edit still goes out
/// once after any number of Pulls, and is recorded as synced then.
#[tokio::test]
async fn a_queued_edit_still_goes_out_after_a_pull() {
    let entry = Arc::new(Mutex::new((3, 1_700_000_000)));
    let fake = one_title_anilist(entry.clone()).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    st.db.queue_push(id).unwrap();
    for _ in 0..2 {
        sync::pull(&st).await.unwrap();
    }
    sync::retry_pushes(&st, Duration::from_millis(10)).await;
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!((saves.len(), &saves[0]["progress"]), (1, &json!(12)));
    assert!(st.db.queued_pushes().unwrap().is_empty());
    // Synced now: a later AniList change alone is simply taken.
    *entry.lock().unwrap() = (5, 1_900_000_000);
    assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().progress, 5);
}

/// "Keep mine" on a conflict marks the title synced before its push goes out.
/// If the app closes in between, every later Pull asks again, instead of
/// quietly taking AniList's side: the second one used to, once the first had
/// taken the title off the queue.
#[tokio::test]
async fn pulls_never_undo_a_kept_local_side_that_was_not_sent_yet() {
    let entry = Arc::new(Mutex::new((5, 1_900_000_000)));
    let offline = fake_anilist(|_, _| (500, json!({}), None)).await;
    let online = one_title_anilist(entry.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let id = {
        let st = state_at(&offline, &path);
        login(&st);
        let id = synced_then_edited(&st, 9);
        st.db.set_pending_conflict(id, true).unwrap();
        assert!(sync::resolve(&st, id, "local").await.is_err());
        assert!(!st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);
        assert_eq!(st.db.queued_pushes().unwrap(), vec![id]);
        id
    }; // the app closes

    let st = state_at(&online, &path);
    for pull in 1..=3 {
        let pulled = sync::pull(&st).await.unwrap();
        assert_eq!(pulled["conflicts"].as_array().unwrap().len(), 1, "pull {pull}: {pulled}");
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.pending_conflict, m.progress), (true, 12), "pull {pull}");
    }
    // Nor does a push that isn't the user's answer go over AniList's side.
    st.db.queue_push(id).unwrap();
    sync::retry_pushes(&st, Duration::from_millis(10)).await;
    assert!(online.calls_containing("SaveMediaListEntry").is_empty());
    assert!(st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);

    // Answered again, online this time: sent once, and settled.
    sync::resolve(&st, id, "local").await.unwrap();
    let saves = online.calls_containing("SaveMediaListEntry");
    assert_eq!((saves.len(), &saves[0]["progress"]), (1, &json!(12)));
    *entry.lock().unwrap() = (12, 1); // what save_ok() stamps
    assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
    assert!(!st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);
}

/// A flagged title whose two sides have come to match has nothing left to
/// ask: the next Pull clears it, and later AniList changes are taken again.
#[tokio::test]
async fn a_flagged_title_clears_once_both_sides_match() {
    for keep_mine_first in [false, true] {
        let entry = Arc::new(Mutex::new((5, 1_900_000_000)));
        let fake = one_title_anilist(entry.clone()).await;
        let st = state_with(&fake);
        login(&st);
        let id = synced_then_edited(&st, 9);
        st.db.update_status(id, "watching").unwrap();
        st.db.set_dates(id, &db::ListDates::default()).unwrap();
        if keep_mine_first {
            st.db.set_last_synced(id, &db::now_iso()).unwrap();
            st.db.queue_push(id).unwrap();
        }
        sync::pull(&st).await.unwrap();
        assert!(st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);

        *entry.lock().unwrap() = (12, 1_900_000_100); // set to the same on AniList
        assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
        assert!(!st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);

        *entry.lock().unwrap() = (7, 1_900_000_200);
        assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
        assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().progress, 7, "keep mine first: {keep_mine_first}");
    }
}

/// A sign-in AniList won't take, or a score format this app can't write, is
/// the same for every title: the round asks once and keeps them all queued.
#[tokio::test]
async fn a_retry_round_stops_when_every_title_would_get_the_same_answer() {
    for reply in [(401, json!({"data": null, "errors": [{"message": "Unauthorized.", "status": 401}]}), None), on_list("POINT_5", 1_700_000_000)] {
        let answer = reply.clone();
        let fake = fake_anilist(move |_, _| answer.clone()).await;
        let st = state_with(&fake);
        login(&st);
        let ids: Vec<i64> = (1..=3).map(|n| synced_then_edited(&st, n)).collect();
        for &id in &ids {
            st.db.queue_push(id).unwrap();
        }
        assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 1, "{reply:?}");
        assert_eq!(st.db.queued_pushes().unwrap(), ids, "{reply:?}");
        assert_eq!(fake.calls().len(), 1, "{reply:?}");
    }
}

/// Tester follow-up to backlog 46: a push AniList flatly refuses (HTTP 400)
/// leaves the queue instead of being retried every round forever, and the
/// title is flagged with AniList's reason. The local edit is kept.
#[tokio::test]
async fn a_push_anilist_refuses_leaves_the_queue_and_flags_the_title() {
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            on_list("POINT_10_DECIMAL", 1_700_000_000)
        } else {
            (400, json!({"data": null, "errors": [{"message": "Validation error: progress is too high", "status": 400}]}), None)
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    st.db.queue_push(id).unwrap(); // queued earlier while offline
    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 1);
    assert!(st.db.queued_pushes().unwrap().is_empty(), "a hard rejection is not retried");
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!(m.push_rejected.as_deref(), Some("Validation error: progress is too high"));
    assert_eq!(m.progress, 12, "the local edit stays");
    // The next round has nothing left to send.
    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 0);
    assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 1);
    let (_, b) = call(&st, "GET", &format!("/media/{id}"), None).await;
    assert_eq!(b["push_rejected"], json!("Validation error: progress is too high"));
    // Pushing it by hand says AniList refused it, not that it was queued.
    let (s, b) = call(&st, "POST", &format!("/sync/push/{id}"), None).await;
    assert_eq!(s, 502);
    assert!(b["detail"].as_str().unwrap().starts_with("AniList refused this change"), "{b}");
    assert!(st.db.queued_pushes().unwrap().is_empty());
}

/// A 4xx with no GraphQL body is a refusal too, but sign-in trouble (an
/// invalid token, 401) is not: that push stays queued for after reconnecting.
#[tokio::test]
async fn only_hard_rejections_drop_a_queued_push() {
    let bare_400 = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { (400, json!("nope"), None) }).await;
    let st = state_with(&bare_400);
    login(&st);
    let id = synced_then_edited(&st, 9);
    st.db.queue_push(id).unwrap();
    sync::retry_pushes(&st, Duration::from_millis(10)).await;
    assert!(st.db.queued_pushes().unwrap().is_empty());
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().push_rejected.as_deref(), Some("AniList HTTP 400"));

    for reply in [
        (400, json!({"data": null, "errors": [{"message": "Invalid token", "status": 400}]})),
        (401, json!({"data": null, "errors": [{"message": "Unauthorized.", "status": 401}]})),
        (401, json!("")),
    ] {
        let r = reply.clone();
        let fake = fake_anilist(move |_, _| (r.0, r.1.clone(), None)).await;
        let st = state_with(&fake);
        login(&st);
        let id = synced_then_edited(&st, 9);
        st.db.queue_push(id).unwrap();
        sync::retry_pushes(&st, Duration::from_millis(10)).await;
        assert_eq!(st.db.queued_pushes().unwrap(), vec![id], "{reply:?}");
        assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().push_rejected, None, "{reply:?}");
    }
}

/// A push that goes through clears the flag.
#[tokio::test]
async fn a_later_push_that_goes_through_clears_the_refusal() {
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    st.db.set_push_rejected(id, Some("AniList HTTP 400")).unwrap();
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().push_rejected, None);
}

/// A schema 4 library (before refusals and kept re-rates were saved) gains
/// both, with its migration backup, on first open.
#[test]
fn a_schema_4_library_gains_push_refusals_and_kept_rerates() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let id = {
        let db = Db::open(&path).unwrap();
        db.insert_or_update_media(&fields(1, "anime"), None).unwrap()
    };
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE rerate_kept; ALTER TABLE media DROP COLUMN push_rejected; PRAGMA user_version = 4;")
        .unwrap();
    let db = Db::open(&path).unwrap();
    assert_eq!(db.get_media_by_id(id).unwrap().unwrap().push_rejected, None);
    db.set_push_rejected(id, Some("x")).unwrap();
    assert_eq!(db.keep_rerate(id, None).unwrap(), Some(0));
    assert_eq!(db.list_backups().unwrap().len(), 1, "a migration backup was taken first");
}

#[test]
fn the_saved_push_queue_holds_each_title_once_and_forgets_deleted_ones() {
    let db = Db::open_in_memory().unwrap();
    let a = db.insert_or_update_media(&fields(1, "anime"), None).unwrap();
    let b = db.insert_or_update_media(&fields(2, "manga"), None).unwrap();
    db.queue_push(b).unwrap();
    db.queue_push(a).unwrap();
    db.queue_push(b).unwrap();
    // A title that doesn't exist is never queued.
    db.queue_push(9999).unwrap();
    assert_eq!(db.queued_pushes().unwrap(), vec![a, b]);
    db.unqueue_push(a).unwrap();
    db.unqueue_push(a).unwrap();
    assert_eq!(db.queued_pushes().unwrap(), vec![b]);
    // Deleting a title takes its queued push with it.
    db.delete_media(b).unwrap();
    assert!(db.queued_pushes().unwrap().is_empty());
    db.queue_push(a).unwrap();
    db.clear_push_queue().unwrap();
    assert!(db.queued_pushes().unwrap().is_empty());
}

/// A library from before the queue was saved (schema 2) gets the table, and
/// its migration backup, on first open.
#[test]
fn a_schema_2_library_gains_the_saved_push_queue() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let id = {
        let db = Db::open(&path).unwrap();
        db.insert_or_update_media(&fields(1, "anime"), None).unwrap()
    };
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE push_queue; PRAGMA user_version = 2;")
        .unwrap();
    let db = Db::open(&path).unwrap();
    db.queue_push(id).unwrap();
    assert_eq!(db.queued_pushes().unwrap(), vec![id]);
    assert_eq!(db.list_backups().unwrap().len(), 1, "a migration backup was taken first");
}

#[tokio::test]
async fn delete_removes_the_anilist_entry_first_and_keeps_the_row_if_that_fails() {
    let st = offline_state().await;
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, "anime"), None).unwrap();
    st.db.set_anilist_list_entry_id(id, 77).unwrap();
    let (s, _) = call(&st, "DELETE", &format!("/media/{id}"), None).await;
    assert_eq!(s, 502);
    assert!(st.db.get_media_by_id(id).unwrap().is_some());

    let never_synced = st.db.insert_or_update_media(&fields(10, "anime"), None).unwrap();
    assert_eq!(call(&st, "DELETE", &format!("/media/{never_synced}"), None).await, (200, json!({"deleted": true})));
}

#[tokio::test]
async fn library_rankings_and_insights_return_prd_shapes() {
    let st = offline_state().await;
    login(&st);
    let a = st.db.insert_or_update_media(&fields(1, "anime"), Some("watching")).unwrap();
    st.db.insert_or_update_media(&fields(2, "manga"), None).unwrap();
    st.db.upsert_rating(a, &scores(8.0)).unwrap();

    let (s, lib) = call(&st, "GET", "/library?media_type=anime", None).await;
    assert_eq!((s, lib["count"].as_i64()), (200, Some(1)));
    let row = &lib["results"][0];
    for key in ["id", "anilist_id", "media_type", "status", "progress", "repeat_count", "pending_conflict", "genres", "rating"] {
        assert!(row.get(key).is_some(), "missing {key}");
    }
    assert!(row["rating"].get("media_id").is_none());
    assert_eq!(call(&st, "GET", "/library?media_type=novel", None).await.0, 400);

    let (_, rankings) = call(&st, "GET", "/rankings?genre=Action", None).await;
    assert_eq!(rankings["count"], 1); // unrated manga excluded
    let (_, insights) = call(&st, "GET", "/insights", None).await;
    assert_eq!(insights["top_criterion"]["anime"]["avg_score"], 8.0);
    assert_eq!(insights["top_criterion"]["manga"], Value::Null);
    assert_eq!(insights["distribution"]["anime"].as_array().unwrap().len(), 18);
}

#[tokio::test]
async fn year_review_defaults_to_this_year_and_validates_the_year() {
    let st = offline_state().await;
    login(&st);
    let a = st.db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    let m = st.db.insert_or_update_media(&fields(2, "manga"), Some("completed")).unwrap();
    st.db.upsert_rating(a, &scores(8.0)).unwrap();
    st.db.upsert_rating(m, &scores(6.0)).unwrap();
    let this_year = chrono::Datelike::year(&chrono::Local::now());

    let (s, r) = call(&st, "GET", "/year-review", None).await;
    assert_eq!(s, 200);
    assert_eq!(r["year"], this_year);
    assert_eq!(r["years"], json!([this_year]));
    assert_eq!(r["total"], 2);
    assert_eq!(r["anime"]["top"][0]["media_id"], a);
    assert_eq!(r["manga"]["top"][0]["your_score"], 6.0);
    assert_eq!(r["anime"]["genres"][0]["genre"], "Action");
    assert_eq!(r["risers"], json!([]));

    let (s, r) = call(&st, "GET", &format!("/year-review?year={}", this_year - 1), None).await;
    assert_eq!((s, r["total"].as_i64()), (200, Some(0)));
    assert_eq!(call(&st, "GET", "/year-review?year=abc", None).await.0, 422);
    assert_eq!(call(&st, "GET", "/year-review?year=99999", None).await.0, 422);
}

#[tokio::test]
async fn season_ranks_the_shows_airing_now_and_validates_its_season() {
    let st = offline_state().await;
    login(&st);
    let now = Season::of(chrono::Local::now().date_naive());
    let airing = |n: i64| MediaFields { season: Some(now.name().into()), year: Some(now.year as i64), format: Some("TV".into()), ..fields(n, "anime") };
    let low = st.db.insert_or_update_media(&airing(1), Some("watching")).unwrap();
    let top = st.db.insert_or_update_media(&airing(2), Some("watching")).unwrap();
    let unrated = st.db.insert_or_update_media(&airing(3), Some("watching")).unwrap();
    st.db.insert_or_update_media(&airing(4), Some("planning")).unwrap();
    st.db.upsert_rating(low, &scores(6.0)).unwrap();
    st.db.upsert_rating(top, &scores(7.0)).unwrap();
    st.db.upsert_rating(top, &scores(8.0)).unwrap();

    let (s, r) = call(&st, "GET", "/season", None).await;
    assert_eq!(s, 200, "{r}");
    assert_eq!((r["season"].as_str(), r["year"].as_i64(), r["current"].as_bool()), (Some(now.name()), Some(now.year as i64), Some(true)));
    let ids: Vec<i64> = r["ranking"].as_array().unwrap().iter().map(|x| x["media_id"].as_i64().unwrap()).collect();
    assert_eq!(ids, vec![top, low]);
    let last = r["ranking"][0]["points"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last, json!({"rank": 1, "score": 8.0}));
    assert_eq!(r["unrated"][0]["media_id"], unrated);
    assert_eq!(r["unrated"].as_array().unwrap().len(), 1);

    // An earlier season is empty, but still answers with every week and "now".
    let (s, r) = call(&st, "GET", "/season?season=SPRING&year=2020", None).await;
    assert_eq!((s, r["columns"].as_array().unwrap().len(), r["ranking"].clone()), (200, 14, json!([])));

    for bad in ["season=SPRING", "year=2020", "season=AUTUMN&year=2020", "season=FALL&year=abc", "season=FALL&year=99999999999", "season=FALL&year=9000"] {
        assert_eq!(call(&st, "GET", &format!("/season?{bad}"), None).await.0, 422, "{bad}");
    }
}

#[tokio::test]
async fn year_review_risers_are_the_titles_whose_score_rose_that_year() {
    let st = offline_state().await;
    login(&st);
    let rated = |n: i64| {
        let id = st.db.insert_or_update_media(&fields(n, "anime"), Some("completed")).unwrap();
        st.db.apply_remote_entry(id, "completed", 1, 0, &Default::default(), Some(6.0), None, "2025-06-01T12:00:00+00:00").unwrap();
        id
    };
    let (small, big, faller) = (rated(1), rated(2), rated(3));
    st.db.apply_remote_entry(small, "completed", 1, 0, &Default::default(), Some(6.5), None, "2026-03-01T12:00:00+00:00").unwrap();
    st.db.apply_remote_entry(big, "completed", 1, 0, &Default::default(), Some(9.0), None, "2026-06-01T12:00:00+00:00").unwrap();
    st.db.apply_remote_entry(faller, "completed", 1, 0, &Default::default(), Some(4.0), None, "2026-06-01T12:00:00+00:00").unwrap();
    // First rated in 2026: nothing to rise from.
    let new = st.db.insert_or_update_media(&fields(4, "anime"), Some("completed")).unwrap();
    st.db.apply_remote_entry(new, "completed", 1, 0, &Default::default(), Some(9.5), None, "2026-07-01T12:00:00+00:00").unwrap();

    let (s, r) = call(&st, "GET", "/year-review?year=2026", None).await;
    assert_eq!(s, 200, "{r}");
    let risers = r["risers"].as_array().unwrap();
    let got: Vec<(i64, f64, f64, f64)> = risers
        .iter()
        .map(|x| (x["media_id"].as_i64().unwrap(), x["before"].as_f64().unwrap(), x["your_score"].as_f64().unwrap(), x["delta"].as_f64().unwrap()))
        .collect();
    assert_eq!(got, vec![(big, 6.0, 9.0, 3.0), (small, 6.0, 6.5, 0.5)]);
    assert_eq!(risers[0]["title"], "Title 2");

    let (_, r) = call(&st, "GET", "/year-review?year=2025", None).await;
    assert_eq!(r["risers"], json!([]));
}

#[tokio::test]
async fn profile_stats_carry_the_viewers_avatar_and_banner_or_null() {
    let cases = [
        (json!({"large": "https://img/avatar.png"}), json!("https://img/banner.jpg"), json!("https://img/avatar.png"), json!("https://img/banner.jpg")),
        (json!({"large": null}), Value::Null, Value::Null, Value::Null),
        (Value::Null, Value::Null, Value::Null, Value::Null),
    ];
    for (avatar, banner, want_avatar, want_banner) in cases {
        let fake = fake_anilist(move |_, _| {
            let viewer = json!({
                "avatar": avatar, "bannerImage": banner,
                "statistics": {"anime": {"count": 3, "minutesWatched": 2880}, "manga": {"count": 2, "chaptersRead": 40}},
            });
            (200, json!({"data": {"Viewer": viewer, "followersPage": {"pageInfo": {"total": 5}}, "followingPage": {"pageInfo": {"total": 6}}}}), None)
        })
        .await;
        let st = state_with(&fake);
        login(&st);

        let (s, body) = call(&st, "GET", "/profile/stats", None).await;
        assert_eq!(s, 200);
        assert_eq!(
            body,
            json!({
                "total_anime": 3, "total_manga": 2, "days_watched": 2.0, "chapters_read": 40,
                "followers": 5, "following": 6, "avatar_url": want_avatar, "banner_url": want_banner,
            })
        );
        // Avatar and banner ride along on the stats query, not a request of their own.
        assert_eq!(fake.calls().len(), 1);
    }
}

// -------------------------------------------------------------------- friends ----

fn friend_media(anilist_id: i64, al_type: &str) -> Value {
    json!({
        "id": anilist_id, "type": al_type,
        "title": {"romaji": format!("Title {anilist_id}"), "english": format!("English {anilist_id}"), "native": null},
        "coverImage": {"large": format!("https://img/{anilist_id}.jpg")}, "genres": ["Action"], "popularity": anilist_id * 100,
    })
}

/// `score` as AniList sends it: a whole converted score is a JSON integer
/// (`9`, `0`), not `9.0`.
fn friend_node(anilist_id: i64, al_type: &str, status: &str, score: Value) -> Value {
    json!({"status": status, "score": score, "progress": anilist_id + 2, "media": friend_media(anilist_id, al_type)})
}

/// AniList's `score(format:)` for an entry stored as POINT_100 `p`, as
/// recorded from real POINT_5 and POINT_3 lists (60 and 85 are entries scored
/// before the user switched format).
fn al_score(p: i64, format: &str) -> Value {
    match (format, p) {
        (_, 0) => json!(0),
        ("POINT_5", 10) => json!(1),
        ("POINT_5", 30) => json!(2),
        ("POINT_5", 50 | 60) => json!(3),
        ("POINT_5", 70 | 85) => json!(4),
        ("POINT_5", 90) => json!(5),
        ("POINT_3", 35) => json!(1),
        ("POINT_3", 60) => json!(2),
        ("POINT_3", 85) => json!(3),
        ("POINT_10_DECIMAL", p) if p % 10 == 0 => json!(p / 10),
        ("POINT_10_DECIMAL", p) => json!(p as f64 / 10.0),
        other => panic!("no recorded conversion for {other:?}"),
    }
}

/// Public friends besides Pal (id 42, POINT_10_DECIMAL): (id, name, scoreFormat).
/// "shy" (48) is private and "gone" (49) no longer exists: only their names
/// ever show, in a following list.
const FRIEND_USERS: [(i64, &str, &str); 7] = [
    (1, "tester", "POINT_10_DECIMAL"),
    (43, "hidden", "POINT_100"),
    (44, "empty", "POINT_10"),
    (45, "stars", "POINT_5"),
    (46, "faces", "POINT_3"),
    (48, "shy", "POINT_10_DECIMAL"),
    (49, "gone", "POINT_10_DECIMAL"),
];

/// Who a `User(id:, name:)` lookup finds: FRIEND_USERS, "u<id>" for any id
/// from 100 up (by id, or by that name), otherwise Pal.
fn friend_user(v: &Value) -> (i64, String, &'static str) {
    if let Some(&(id, name, format)) = FRIEND_USERS.iter().find(|(id, name, _)| v["id"] == *id || v["name"] == *name) {
        return (id, name.to_string(), format);
    }
    let numbered = v["id"].as_i64().filter(|id| *id >= 100).or_else(|| v["name"].as_str()?.strip_prefix('u')?.parse().ok());
    match numbered {
        Some(id) => (id, format!("u{id}"), "POINT_10_DECIMAL"),
        None => (42, "Pal".into(), "POINT_10_DECIMAL"),
    }
}

/// AniList as seen for friends, answering with the shapes recorded from the
/// live API: `User` by name or id (with the user's score format), then both
/// lists in one aliased query, scores in the requested `$format`. The `User`
/// lookup says "Not Found." for a private user exactly as for a missing one;
/// only `MediaListCollection` tells them apart ("Private User" vs "User not
/// found"). "ghost" doesn't exist; "locked" and "shy" are private; "hidden"
/// is found but its lists come back private; "empty" is public with nothing
/// listed; "stars" and "faces" score in POINT_5 and POINT_3; "tester" is the
/// logged-in account; everyone else (Pal, "u<id>") has Pal's lists. The
/// first request gets a 429, and `private_lists` makes Pal private.
async fn friend_anilist(private_lists: Arc<std::sync::atomic::AtomicBool>) -> Fake {
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    fake_anilist(move |q, v| {
        if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return (429, json!({}), Some("0.01"));
        }
        friend_reply(q, v, private_lists.load(std::sync::atomic::Ordering::SeqCst))
    })
    .await
}

/// The user lookups and lists behind `friend_anilist` and `follow_anilist`.
fn friend_reply(q: &str, v: &Value, pal_private: bool) -> Reply {
    let pal_private = pal_private && (v["id"] == 42 || v["userId"] == 42);
    let private = v["name"] == "locked" || pal_private || v["id"] == 48 || v["userId"] == 48;
    let error = |message: &str, data: Value| (404, json!({"data": data, "errors": [{"message": message, "status": 404}]}), None);
    if q.contains("User(") {
        if private || v["name"] == "ghost" || v["id"] == 49 {
            return error("Not Found.", json!({"User": null}));
        }
        let (id, name, format) = friend_user(v);
        let user = json!({"id": id, "name": name, "avatar": {"large": "https://img/u.png"}, "mediaListOptions": {"scoreFormat": format}});
        return (200, json!({"data": {"User": user}}), None);
    }
    if !q.contains("anime:") {
        return error(if private { "Private User" } else { "User not found" }, json!({"MediaListCollection": null}));
    }
    if private || v["userId"] == 43 {
        // One error per aliased list.
        let e = json!({"message": "Private User", "status": 404});
        return (404, json!({"data": {"anime": null, "manga": null}, "errors": [e, e]}), None);
    }
    if v["userId"] == 44 {
        return (200, json!({"data": {"anime": {"lists": []}, "manga": {"lists": []}}}), None);
    }
    // stars and faces: each entry stored as POINT_100, sent in `$format`.
    let stored: Option<([i64; 6], [i64; 2])> = match v["userId"].as_i64() {
        Some(45) => Some(([90, 70, 50, 30, 10, 0], [85, 60])),
        Some(46) => Some(([85, 60, 35, 0, 0, 0], [60, 35])),
        _ => None,
    };
    if let Some((anime, manga)) = stored {
        let format = v["format"].as_str().unwrap_or_default();
        let list = |al_type: &str, first: i64, p100: &[i64]| {
            let entries: Vec<Value> = p100.iter().zip(first..).map(|(p, id)| friend_node(id, al_type, "COMPLETED", al_score(*p, format))).collect();
            json!({"lists": [{"entries": entries}]})
        };
        return (200, json!({"data": {"anime": list("ANIME", 100, &anime), "manga": list("MANGA", 200, &manga)}}), None);
    }
    let anime = json!({"lists": [
        {"entries": [friend_node(1, "ANIME", "CURRENT", json!(8.5)), friend_node(2, "ANIME", "REPEATING", json!(0)), friend_node(3, "ANIME", "PLANNING", json!(0))]},
        // A custom list repeats an entry that's already in a status list.
        {"entries": [friend_node(1, "ANIME", "CURRENT", json!(8.5))]},
    ]});
    let manga = json!({"lists": [
        {"entries": [friend_node(10, "MANGA", "CURRENT", json!(0.4)), friend_node(11, "MANGA", "REPEATING", json!(10))]},
    ]});
    (200, json!({"data": {"anime": anime, "manga": manga}}), None)
}

/// The logged-in account's (tester, id 1) follow graph, plus switches for
/// AniList's moods: the next request gets a 429, every request fails, follow
/// pages from this one on fail, Discover doesn't answer until released, the
/// token is rejected, or a request with the token is answered as if logged
/// out (no Viewer, `isFollower` false).
#[derive(Default)]
struct Follows {
    following: Vec<i64>,
    followers: Vec<i64>,
    throttle_next: bool,
    down: bool,
    failing_page: Option<usize>,
    hold_discover: bool,
    reject_token: bool,
    token_ignored: bool,
}

/// `friend_anilist`'s users and lists, plus `Page.following` / `Page.followers`
/// two users per page (so even a short list spans pages), the Viewer lookup
/// behind login, Pull's own (empty) lists, Discover, and Pick an anime's pages
/// (a pool of three; held with Discover's switch). As recorded live,
/// `isFollower` is relative to whoever the token says is asking, and false
/// for everyone when nobody is.
async fn follow_anilist(graph: Arc<Mutex<Follows>>) -> Fake {
    fake_anilist_seeing_auth(move |q, v, auth| follow_reply(&graph, q, v, auth)).await
}

fn follow_reply(graph: &Mutex<Follows>, q: &str, v: &Value, auth: Option<&str>) -> Reply {
    {
        let mut g = graph.lock().unwrap();
        if std::mem::take(&mut g.throttle_next) {
            return (429, json!({}), Some("0.01"));
        }
        if g.down {
            return (500, json!({}), None);
        }
        if q.contains("Viewer { id name") {
            return (200, json!({"data": {"Viewer": {"id": 1, "name": "tester", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}}}), None);
        }
        if q.contains("media(type:") {
            let hold = g.hold_discover;
            drop(g);
            if hold {
                // Blocks this worker only: the runtime's timers move to
                // another one (multi-thread tests only).
                tokio::task::block_in_place(|| {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while graph.lock().unwrap().hold_discover && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                });
            }
            if q.contains(": Page(page: ") {
                return pool_reply(3, q, v);
            }
            return (200, json!({"data": {"Page": {"media": []}}}), None);
        }
        if q.contains("MediaListCollection(userId: $userId, type: $type)") {
            return (200, json!({"data": {"MediaListCollection": {"lists": []}}}), None);
        }
        for (field, ids) in [("following", &g.following), ("followers", &g.followers)] {
            if q.contains(&format!("{field}(")) {
                let page = v["page"].as_u64().unwrap_or(1) as usize;
                if g.failing_page.is_some_and(|p| page >= p) {
                    return (500, json!({}), None);
                }
                if auth.is_some() && g.reject_token {
                    return (400, json!({"data": null, "errors": [{"message": "Invalid token", "status": 400}]}), None);
                }
                let viewer = (auth == Some("Bearer test-token") && !g.token_ignored).then_some(1);
                let users: Vec<Value> = ids
                    .iter()
                    .skip((page - 1) * 2)
                    .take(2)
                    .map(|id| {
                        let (id, name, _) = friend_user(&json!({"id": id}));
                        let mut u = json!({"id": id, "name": name, "avatar": {"large": format!("https://img/{id}.png")}});
                        if q.contains("isFollower") {
                            u["isFollower"] = json!(viewer.is_some() && g.followers.contains(&id));
                        }
                        u
                    })
                    .collect();
                let mut data = json!({"Page": {"pageInfo": {"hasNextPage": page * 2 < ids.len()}, field: users}});
                if q.contains("Viewer") {
                    data["viewer"] = viewer.map_or(Value::Null, |id| json!({"id": id}));
                }
                return (200, json!({"data": data}), None);
            }
        }
        drop(g);
        friend_reply(q, v, false)
    }
}

#[test]
fn friend_scores_normalize_to_the_one_to_ten_scale_and_zero_means_unscored() {
    // FR-72: POINT_10_DECIMAL is what AniList converts every other format to.
    let decimal = [(None, None), (Some(0.0), None), (Some(0.4), Some(1.0)), (Some(1.0), Some(1.0)), (Some(7.3), Some(7.3)), (Some(10.0), Some(10.0))];
    // POINT_5 and POINT_3 arrive in the friend's own format: stars x 2, and
    // 1/2/3 -> 4/7/10, so the top score is 10 in every format.
    let stars = [(Some(0.0), None), (Some(1.0), Some(2.0)), (Some(2.0), Some(4.0)), (Some(3.0), Some(6.0)), (Some(4.0), Some(8.0)), (Some(5.0), Some(10.0))];
    let faces = [(None, None), (Some(0.0), None), (Some(1.0), Some(4.0)), (Some(2.0), Some(7.0)), (Some(3.0), Some(10.0))];
    for (format, cases) in [("POINT_10_DECIMAL", &decimal[..]), ("POINT_5", &stars[..]), ("POINT_3", &faces[..])] {
        for (raw, want) in cases {
            assert_eq!(db::normalize_score(*raw, format), *want, "{format} {raw:?}");
        }
    }
}

#[tokio::test]
async fn point_5_and_point_3_friends_are_read_in_their_own_format_and_reach_ten() {
    let fake = friend_anilist(Arc::default()).await;
    let st = state_with(&fake);
    login(&st);
    // (username, id, format, anime scores, manga scores) as stored
    let cases = [
        ("stars", 45, "POINT_5", vec![Some(10.0), Some(8.0), Some(6.0), Some(4.0), Some(2.0), None], vec![Some(8.0), Some(6.0)]),
        ("faces", 46, "POINT_3", vec![Some(10.0), Some(7.0), Some(4.0), None, None, None], vec![Some(7.0), Some(4.0)]),
    ];
    for (username, id, format, anime, manga) in cases {
        for (method, path, body) in [("POST", "/friends".to_string(), Some(json!({"username": username}))), ("POST", format!("/friends/{id}/refresh"), None)] {
            let before = fake.calls().len();
            let (s, b) = call(&st, method, &path, body).await;
            assert_eq!(s, 200, "{path}: {b}");
            // Still two requests: the lookup brings the format, the lists come in it.
            let calls = &fake.calls()[before..];
            let n = calls.len();
            assert!(n == 2 || (n == 3 && before == 0), "{path}: {n} requests");
            assert_eq!(calls[n - 1].1, json!({"userId": id, "format": format}), "{path}");
            assert!(calls[n - 1].0.contains("score(format: $format)"), "{path}");
            let scores = |t| st.db.friend_entries(id, t).unwrap().into_iter().map(|e| e.score).collect::<Vec<_>>();
            assert_eq!((scores("anime"), scores("manga")), (anime.clone(), manga.clone()), "{path}");
        }
    }
    assert!(fake.auths().iter().all(Option::is_none));
}

#[tokio::test]
async fn adding_a_friend_reads_their_public_lists_without_the_token_and_writes_nothing() {
    let fake = friend_anilist(Arc::default()).await;
    let st = state_with(&fake);
    login(&st);

    let (s, b) = call(&st, "POST", "/friends", Some(json!({"username": "pal"}))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        (&b["anilist_user_id"], &b["name"], &b["avatar_url"], &b["anime_count"], &b["manga_count"]),
        (&json!(42), &json!("Pal"), &json!("https://img/u.png"), &json!(3), &json!(2))
    );
    assert!(b["fetched_at"].as_str().is_some_and(|t| t.starts_with("20")), "{b}");

    // One 429 (retried after Retry-After), the user lookup, then both lists in one query.
    let calls = fake.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1].1, json!({"name": "pal"}));
    assert_eq!(calls[2].1, json!({"userId": 42, "format": "POINT_10_DECIMAL"}));
    assert!(calls[2].0.contains("score(format: $format)"));
    // Public data only: never the token, never a mutation.
    assert!(fake.auths().iter().all(Option::is_none), "{:?}", fake.auths());
    assert!(calls.iter().all(|(q, _)| !q.contains("mutation")));

    // Statuses in this app's vocabulary per media type; 0 = unscored; the
    // custom-list duplicate stored once.
    let anime: Vec<_> = st.db.friend_entries(42, "anime").unwrap().into_iter().map(|e| (e.anilist_id, e.status, e.score)).collect();
    assert_eq!(anime, vec![(1, "watching".into(), Some(8.5)), (2, "rewatching".into(), None), (3, "planning".into(), None)]);
    let manga: Vec<_> = st.db.friend_entries(42, "manga").unwrap().into_iter().map(|e| (e.anilist_id, e.media_type, e.status, e.score)).collect();
    assert_eq!(manga, vec![(10, "manga".into(), "reading".into(), Some(1.0)), (11, "manga".into(), "rereading".into(), Some(10.0))]);
    let first = st.db.friend_entries(42, "anime").unwrap().remove(0);
    assert_eq!(
        (first.title.as_deref(), first.title_english.as_deref(), first.cover_url.as_deref(), first.genres, first.popularity, first.progress),
        (Some("Title 1"), Some("English 1"), Some("https://img/1.jpg"), vec!["Action".to_string()], Some(100), Some(3))
    );
    assert!(calls[2].0.contains("popularity")); // in the same request, not a new one

    // A friend's list never becomes part of your library.
    assert!(st.db.get_library(None, None, "overall").unwrap().is_empty());

    // Refresh looks them up by id, since usernames can change.
    let (s, _) = call(&st, "POST", "/friends/42/refresh", None).await;
    assert_eq!(s, 200);
    assert_eq!(fake.calls()[3].1, json!({"id": 42}));
    assert_eq!(st.db.friend_entries(42, "anime").unwrap().len(), 3); // replaced, not appended
    assert_eq!(call(&st, "POST", "/friends/7/refresh", None).await.0, 404);
}

#[tokio::test]
async fn unknown_users_private_lists_and_your_own_account_are_refused_and_store_nothing() {
    let fake = friend_anilist(Arc::default()).await;
    let st = state_with(&fake);
    login(&st);
    // (username, status, detail, AniList requests)
    let cases = [
        ("ghost", 404, "No AniList user named ghost", 2),
        ("hidden", 403, "hidden's list is private on AniList", 2), // found, lists private
        ("locked", 403, "locked's list is private on AniList", 2), // the lookup says Not Found.
        ("Tester", 400, "That's your own AniList account", 0),
        ("", 422, "username is required", 0),
    ];
    let mut before = 1; // the first request is the fake's 429
    for (username, status, detail, requests) in cases {
        let (s, b) = call(&st, "POST", "/friends", Some(json!({"username": username}))).await;
        assert_eq!((s, b["detail"].as_str()), (status, Some(detail)), "{username}");
        assert_eq!(fake.calls().len() - before, requests, "{username}");
        before = fake.calls().len();
    }
    assert!(fake.auths().iter().all(Option::is_none), "{:?}", fake.auths());
    assert_eq!(call(&st, "GET", "/friends", None).await, (200, json!({"friends": [], "hidden": [], "synced_at": null, "mutual_only": false})));
    assert!(st.db.friend_entries(43, "anime").unwrap().is_empty());

    let offline = offline_state().await;
    login(&offline);
    assert_eq!(call(&offline, "POST", "/friends", Some(json!({"username": "pal"}))).await.0, 502);
    assert_eq!(call(&offline, "GET", "/friends", None).await, (200, json!({"friends": [], "hidden": [], "synced_at": null, "mutual_only": false})));
}

#[tokio::test]
async fn a_public_user_with_an_empty_list_is_a_friend_not_a_private_one() {
    let fake = friend_anilist(Arc::default()).await;
    let st = state_with(&fake);
    login(&st);
    let (s, b) = call(&st, "POST", "/friends", Some(json!({"username": "empty"}))).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!((&b["anilist_user_id"], &b["anime_count"], &b["manga_count"]), (&json!(44), &json!(0), &json!(0)));
    let (s, c) = call(&st, "GET", "/friends/44/compare?media_type=anime", None).await;
    assert_eq!((s, &c["overlap"], &c["taste_match"], &c["skew"]), (200, &json!(0), &Value::Null, &Value::Null));
}

#[tokio::test]
async fn a_refresh_that_finds_the_list_private_keeps_the_stored_copy() {
    let private_lists = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fake = friend_anilist(private_lists.clone()).await;
    let st = state_with(&fake);
    login(&st);
    let (_, added) = call(&st, "POST", "/friends", Some(json!({"username": "pal"}))).await;
    private_lists.store(true, std::sync::atomic::Ordering::SeqCst);

    let before = fake.calls().len();
    let (s, b) = call(&st, "POST", "/friends/42/refresh", None).await;
    assert_eq!((s, b["detail"].as_str()), (403, Some("Pal's list is private on AniList")));
    // The lookup by id, then the list query that says why it found no one.
    let calls = fake.calls();
    assert_eq!((calls.len() - before, &calls[before].1, &calls[before + 1].1), (2, &json!({"id": 42}), &json!({"id": 42})));
    let (_, friends) = call(&st, "GET", "/friends", None).await;
    let mut kept = added.clone();
    kept["list_status"] = json!("private"); // same entries, same fetched_at, now marked
    assert_eq!(friends["friends"][0], kept);
    assert_eq!(st.db.friend_entries(42, "anime").unwrap().len(), 3);
}

fn their(anilist_id: i64, media_type: &str, status: &str, score: Option<f64>, genres: &[&str]) -> FriendEntry {
    FriendEntry {
        anilist_id,
        media_type: media_type.into(),
        status: status.into(),
        score,
        title: Some(format!("Title {anilist_id}")),
        title_english: None,
        cover_url: Some(format!("https://img/{anilist_id}.jpg")),
        genres: genres.iter().map(|g| g.to_string()).collect(),
        popularity: None,
        progress: None,
        criteria: None,
    }
}

fn friend_list(anilist_user_id: i64, name: &str, entries: Vec<FriendEntry>) -> FriendList {
    FriendList { anilist_user_id, name: name.into(), avatar_url: None, entries }
}

/// A library title of yours; `overall` None leaves it unrated.
fn mine(st: &Shared, anilist_id: i64, media_type: &str, status: &str, overall: Option<f64>, genres: &[&str]) {
    let mut f = fields(anilist_id, media_type);
    f.genres = genres.iter().map(|g| g.to_string()).collect();
    let id = st.db.insert_or_update_media(&f, Some(status)).unwrap();
    if let Some(v) = overall {
        st.db.upsert_rating(id, &scores(v)).unwrap();
    }
}

fn ids(v: &Value) -> Vec<i64> {
    v.as_array().unwrap().iter().map(|x| x["anilist_id"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn comparison_matches_on_anilist_id_within_one_media_type() {
    let st = offline_state().await;
    login(&st);
    // Shared and rated by both (anime 1-7): deltas +1, 0, -3, -0.5, +3, 0, +2.5.
    for (id, status, score, genres) in [
        (1, "completed", 9.0, &["Action"][..]), (2, "completed", 8.0, &["Action", "Drama"]), (3, "completed", 6.0, &["Drama"]),
        (4, "completed", 7.0, &["Comedy"]), (5, "completed", 10.0, &["Action"]), (6, "completed", 5.0, &["Romance"]),
        (7, "watching", 8.5, &["Action"]),
        // Yours only, or only on their Planning list.
        (20, "completed", 9.0, &["Other"]), (21, "completed", 8.5, &["Other"]),
        (22, "completed", 7.5, &["Other"]), // under 8.0
        (23, "dropped", 9.0, &["Other"]),   // not completed
        (24, "rewatching", 8.0, &["Other"]), // they dropped it: on their list, not Planning
    ] {
        mine(&st, id, "anime", status, Some(score), genres);
    }
    mine(&st, 30, "anime", "planning", None, &["Other"]);
    mine(&st, 31, "anime", "dropped", None, &["Other"]);
    mine(&st, 40, "manga", "completed", Some(9.0), &["Action"]);
    let mut entries: Vec<FriendEntry> = [(1, "completed", 8.0, &["Action"][..]), (2, "completed", 8.0, &["Action", "Drama"]), (3, "completed", 9.0, &["Drama"]),
        (4, "completed", 7.5, &["Comedy"]), (5, "completed", 7.0, &["Action"]), (6, "completed", 5.0, &["Romance"]), (7, "watching", 6.0, &["Action"])]
        .into_iter()
        .map(|(id, status, score, genres)| their(id, "anime", status, Some(score), genres))
        .collect();
    entries.extend([
        their(21, "anime", "planning", None, &["Other"]),
        their(24, "anime", "dropped", None, &["Other"]),
        their(30, "anime", "completed", Some(9.0), &["Other"]),  // only on your Planning list
        their(31, "anime", "completed", Some(9.5), &["Other"]),  // you dropped it
        their(32, "anime", "completed", Some(8.0), &["Other"]),
        their(33, "anime", "rewatching", Some(10.0), &["Other", "Mecha"]),
        their(34, "anime", "completed", Some(7.5), &["Other"]),  // under 8.0
        their(35, "anime", "dropped", Some(9.0), &["Other"]),    // not completed
        their(36, "anime", "completed", None, &["Other"]),       // unscored
        their(41, "manga", "completed", Some(9.0), &["Horror"]), // the other media type
    ]);
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();

    let (s, b) = call(&st, "GET", "/friends/42/compare?media_type=anime", None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!((&b["media_type"], &b["friend"]["name"], &b["friend"]["anime_count"], &b["friend"]["manga_count"]), (&json!("anime"), &json!("Pal"), &json!(16), &json!(1)));
    assert_eq!(b["overlap"], 7);
    // Mean gap 10/7 -> 100 * (1 - (10/7) / 9) = 84.1 -> 84.
    assert_eq!(b["taste_match"], json!(84));
    assert!((b["skew"].as_f64().unwrap() - 3.0 / 7.0).abs() < 1e-9, "{}", b["skew"]);
    // FR-75: the 5 largest gaps, however small (4's is 0.5); the tie at 3.0
    // goes to the higher average (5: 8.5 over 3: 7.5).
    assert_eq!(ids(&b["disagreements"]), vec![5, 3, 7, 1, 4]);
    // The rest, smallest gap first; the tie at 0 goes to the higher average.
    assert_eq!(ids(&b["agreements"]), vec![2, 6]);
    assert_eq!(b["rarely_disagree"], json!(false));
    assert_eq!(ids(&b["shared"]), vec![5, 1, 7, 2, 4, 3, 6]);
    let row = &b["shared"][0];
    for key in ["anilist_id", "media_id", "media_type", "title", "title_english", "cover_url", "your_score", "their_score", "delta"] {
        assert!(row.get(key).is_some(), "shared row missing {key}");
    }
    assert_eq!((&row["your_score"], &row["their_score"], &row["delta"]), (&json!(10.0), &json!(7.0), &json!(3.0)));
    assert_eq!(b["disagreements"][1]["delta"], -3.0);

    assert_eq!(ids(&b["they_completed"]), vec![33, 30, 32]);
    assert_eq!((&b["they_completed"][1]["your_status"], &b["they_completed"][0]["your_status"]), (&json!("planning"), &Value::Null));
    assert_eq!(b["they_completed"][0]["their_score"], 10.0);
    assert_eq!(ids(&b["you_completed"]), vec![20, 21]);
    assert_eq!((&b["you_completed"][1]["their_status"], &b["you_completed"][0]["their_status"]), (&json!("planning"), &Value::Null));
    assert!(b["you_completed"][0]["media_id"].as_i64().is_some());

    let genres: Vec<(String, Value, i64, Value, i64)> = b["genres"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["genre"].as_str().unwrap().into(), g["your_avg"].clone(), g["your_count"].as_i64().unwrap(), g["their_avg"].clone(), g["their_count"].as_i64().unwrap()))
        .collect();
    let close = |v: &Value, want: f64| (v.as_f64().unwrap() - want).abs() < 1e-9;
    assert_eq!(genres.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(), vec!["Other", "Action", "Drama", "Comedy", "Romance", "Mecha"]);
    assert!(close(&genres[0].1, 8.4) && genres[0].2 == 5 && close(&genres[0].3, 53.0 / 6.0) && genres[0].4 == 6, "{:?}", genres[0]);
    assert!(close(&genres[1].1, 8.875) && genres[1].2 == 4 && close(&genres[1].3, 7.25) && genres[1].4 == 4, "{:?}", genres[1]);
    assert_eq!((&genres[5].1, genres[5].2, genres[5].4), (&Value::Null, 0, 1)); // only they have Mecha

    // Manga is its own comparison: one manga each, no overlap.
    let (_, m) = call(&st, "GET", "/friends/42/compare?media_type=manga", None).await;
    assert_eq!((&m["overlap"], &m["taste_match"], &m["skew"]), (&json!(0), &Value::Null, &Value::Null));
    assert_eq!((ids(&m["they_completed"]), ids(&m["you_completed"])), (vec![41], vec![40]));

    assert_eq!(call(&st, "GET", "/friends/42/compare?media_type=novel", None).await.0, 400);
    assert_eq!(call(&st, "GET", "/friends/42/compare", None).await.0, 422);
    assert_eq!(call(&st, "GET", "/friends/7/compare?media_type=anime", None).await.0, 404);
}

#[tokio::test]
async fn compare_rows_carry_your_criteria_and_whether_you_rated_in_the_app() {
    let st = offline_state().await;
    login(&st);
    // 1: rated here; 2: seeded by a Pull from AniList's 8.0; 3: a manga rated here.
    let one = st.db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(one, &Scores { story: 9.0, characters: 8.0, animation: 7.0, audio: 6.0, enjoyment: 10.0 }).unwrap();
    st.db.import_remote_entry(&fields(2, "anime"), 1002, "completed", 12, 0, &Default::default(), Some(8.0), None, "2026-01-01T00:00:00.000000+00:00").unwrap();
    let three = st.db.insert_or_update_media(&fields(3, "manga"), Some("reading")).unwrap();
    st.db.upsert_rating(three, &Scores { story: 6.0, characters: 7.0, animation: 9.0, audio: 0.0, enjoyment: 8.0 }).unwrap();
    let mut entries = vec![their(1, "anime", "watching", Some(7.0), &["Action"]), their(2, "anime", "completed", Some(8.0), &["Action"]), their(3, "manga", "reading", Some(7.5), &["Action"])];
    entries[0].progress = Some(5);
    entries[2].progress = Some(120);
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();

    let (_, b) = call(&st, "GET", "/friends/42/compare?media_type=anime", None).await;
    let row = |id: i64| b["shared"].as_array().unwrap().iter().find(|r| r["anilist_id"] == id).unwrap().clone();
    // PRD §7 Shared, with FR-82's fields.
    let keys: Vec<String> = row(1).as_object().unwrap().keys().cloned().collect();
    for key in ["anilist_id", "media_id", "media_type", "title", "title_english", "cover_url", "your_score", "their_score", "delta",
        "rated_in_app", "your_criteria", "their_criteria", "their_status", "their_progress"] {
        assert!(keys.contains(&key.to_string()), "shared row missing {key}: {keys:?}");
    }
    assert_eq!(
        (&row(1)["rated_in_app"], &row(1)["your_criteria"], &row(1)["their_status"], &row(1)["their_progress"]),
        (&json!(true), &json!({"story": 9.0, "characters": 8.0, "animation": 7.0, "audio": 6.0, "enjoyment": 10.0}), &json!("watching"), &json!(5))
    );
    // The Pull-seeded rating has no real criteria to show.
    assert_eq!((&row(2)["rated_in_app"], &row(2)["your_criteria"], &row(2)["their_progress"]), (&json!(false), &Value::Null, &Value::Null));
    // Disagreements and agreements carry the same fields.
    assert!(b["disagreements"].as_array().unwrap().iter().chain(b["agreements"].as_array().unwrap()).all(|r| r.get("rated_in_app").is_some()));

    // Manga: Art is the animation column, and there's no Audio.
    let (_, m) = call(&st, "GET", "/friends/42/compare?media_type=manga", None).await;
    assert_eq!(
        (&m["shared"][0]["your_criteria"], &m["shared"][0]["their_progress"]),
        (&json!({"story": 6.0, "characters": 7.0, "animation": 9.0, "enjoyment": 8.0}), &json!(120))
    );

    // A Pull that only updates the overall keeps a rating made here; rating
    // the seeded title here makes it real.
    st.db.apply_remote_entry(one, "completed", 12, 0, &Default::default(), Some(6.0), None, "2026-02-01T00:00:00.000000+00:00").unwrap();
    let two = st.db.get_media_by_anilist_id(2).unwrap().unwrap().id;
    st.db.upsert_rating(two, &Scores { story: 5.0, characters: 6.0, animation: 7.0, audio: 8.0, enjoyment: 9.0 }).unwrap();
    let (_, b) = call(&st, "GET", "/friends/42/compare?media_type=anime", None).await;
    let flags: Vec<(i64, bool)> = b["shared"].as_array().unwrap().iter().map(|r| (r["anilist_id"].as_i64().unwrap(), r["rated_in_app"].as_bool().unwrap())).collect();
    assert!(flags.contains(&(1, true)) && flags.contains(&(2, true)), "{flags:?}");
}

#[test]
fn a_library_from_before_rating_source_keeps_every_row_and_ratings_are_classified_by_rule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    drop(Db::open(&path).unwrap());
    // Back to the tables as the previous build left them: no media.popularity,
    // rating.source, friend_entry.popularity or friend_entry.progress.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "ALTER TABLE media DROP COLUMN popularity;
         ALTER TABLE friend_entry DROP COLUMN popularity;
         ALTER TABLE friend_entry DROP COLUMN progress;
         DROP TABLE rating;
         CREATE TABLE rating (media_id INTEGER PRIMARY KEY REFERENCES media(id), story REAL NOT NULL, characters REAL NOT NULL,
             animation REAL, audio REAL NOT NULL DEFAULT 0.0, enjoyment REAL NOT NULL, overall REAL NOT NULL, updated_at TEXT NOT NULL);
         INSERT INTO media (id, anilist_id, media_type, title, status) VALUES
             (1, 101, 'anime', 'Seeded anime', 'completed'), (2, 102, 'manga', 'Seeded manga', 'completed'),
             (3, 103, 'anime', 'Mixed', 'completed'), (4, 104, 'anime', 'Audio differs', 'completed'),
             (5, 105, 'anime', 'No animation', 'completed'), (6, 106, 'manga', 'Mixed manga', 'reading');
         INSERT INTO rating VALUES
             (1, 8.0, 8.0, 8.0, 8.0, 8.0, 8.0, '2026-01-01T00:00:00.000000+00:00'),
             (2, 7.0, 7.0, 7.0, 0.0, 7.0, 7.25, '2026-01-01T00:00:00.000000+00:00'),
             (3, 9.0, 8.0, 7.0, 6.0, 10.0, 8.0, '2026-01-01T00:00:00.000000+00:00'),
             (4, 8.0, 8.0, 8.0, 5.0, 8.0, 7.4, '2026-01-01T00:00:00.000000+00:00'),
             (5, 8.0, 8.0, NULL, 8.0, 8.0, 8.0, '2026-01-01T00:00:00.000000+00:00'),
             (6, 6.0, 7.0, 8.0, 0.0, 9.0, 7.5, '2026-01-01T00:00:00.000000+00:00');
         INSERT INTO friend (anilist_user_id, name, added_at, source, fetched_at) VALUES (42, 'Pal', '2026-01-01T00:00:00.000000+00:00', 'anilist', '2026-01-01T00:00:00.000000+00:00');
         INSERT INTO friend_entry (friend_id, anilist_id, media_type, status, score, title, genres) VALUES (42, 101, 'anime', 'completed', 9.0, 'Seeded anime', '[]');",
    )
    .unwrap();
    let tables = ["media", "rating", "friend", "friend_entry"];
    let before: Vec<Vec<String>> = tables.iter().map(|t| dump(&conn, t)).collect();
    drop(conn);

    for _ in 0..2 {
        // Opening migrates once; opening again changes nothing.
        drop(Db::open(&path).unwrap());
        let conn = rusqlite::Connection::open(&path).unwrap();
        let after: Vec<Vec<String>> = tables.iter().map(|t| dump(&conn, t)).collect();
        // Every old value where it was; only the new columns follow them.
        let with = |rows: &Vec<String>, extra: &dyn Fn(usize) -> String| rows.iter().enumerate().map(|(i, r)| format!("{r}|{}", extra(i))).collect::<Vec<_>>();
        assert_eq!(after[0], with(&before[0], &|_| "Null".into())); // media.popularity
        assert_eq!(after[2], before[2]); // friend: untouched
        assert_eq!(after[3], with(&before[3], &|_| "Null|Null".into())); // friend_entry.popularity, .progress
        // rating.source, by rule: all active criteria equal means AniList.
        let src = ["anilist", "anilist", "app", "app", "app", "app"];
        assert_eq!(after[1], with(&before[1], &|i| format!("{:?}", rusqlite::types::ValueRef::Text(src[i].as_bytes()))));
    }
}

#[tokio::test]
async fn completed_lists_break_score_ties_by_popularity_and_list_every_title() {
    let st = offline_state().await;
    login(&st);
    // They finished these, you don't have them: (id, score, popularity).
    let theirs = [(100, 9.0, Some(50)), (101, 9.0, Some(500)), (102, 9.0, None), (103, 10.0, Some(1)), (104, 8.0, Some(999)),
        (105, 9.0, Some(500)), (106, 8.5, Some(7)), (107, 8.5, None), (108, 8.5, Some(70)), (109, 8.5, Some(70)), (110, 8.5, Some(3)), (111, 8.5, Some(9))];
    let entries = theirs.iter().map(|&(id, score, pop)| {
        let mut e = their(id, "anime", "completed", Some(score), &["Action"]);
        e.popularity = pop;
        e
    }).collect();
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();
    // You finished these, they don't have them.
    for (id, score, pop) in [(200, 9.0, None), (201, 9.0, Some(10)), (202, 9.5, Some(1)), (203, 9.0, Some(10)), (204, 8.0, Some(5000))] {
        let mut f = fields(id, "anime");
        f.popularity = pop;
        let media_id = st.db.insert_or_update_media(&f, Some("completed")).unwrap();
        st.db.upsert_rating(media_id, &scores(score)).unwrap();
    }

    let (_, b) = call(&st, "GET", "/friends/42/compare?media_type=anime", None).await;
    // Score first, then more popular, unknown last, then id. Every title is
    // in the response (12 here); the page shows the first 10.
    assert_eq!(ids(&b["they_completed"]), vec![103, 101, 105, 100, 102, 108, 109, 111, 106, 110, 107, 104]);
    assert_eq!(ids(&b["you_completed"]), vec![202, 201, 203, 200, 204]);
}

#[tokio::test]
async fn pull_records_popularity_for_titles_already_in_the_library() {
    let fake = fake_anilist(|q, v| {
        let node = |id: i64, pop: i64| {
            let mut n = list_node(id, "ANIME", 1_700_000_000, 0.0);
            n["media"]["popularity"] = json!(pop);
            n
        };
        match (q.contains("MediaListCollection"), v["type"].as_str()) {
            (true, Some("ANIME")) => (200, collection(vec![node(1, 1234), node(5, 77)]), None),
            (true, Some("MANGA")) => (200, collection(vec![]), None),
            _ => (500, json!({}), None),
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    st.db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    assert_eq!(st.db.get_media_by_anilist_id(1).unwrap().unwrap().fields.popularity, None);

    sync::pull(&st).await.unwrap();
    let pop = |id| st.db.get_media_by_anilist_id(id).unwrap().unwrap().fields.popularity;
    assert_eq!((pop(1), pop(5)), (Some(1234), Some(77))); // already there, and newly imported
    assert!(fake.calls().iter().all(|(q, _)| !q.contains("Media(id")), "no extra lookups");
    // A re-import that doesn't know the popularity keeps the stored one.
    st.db.insert_or_update_media(&fields(1, "anime"), None).unwrap();
    assert_eq!(pop(1), Some(1234));
}

#[tokio::test]
async fn pull_refreshes_community_scores_without_extra_requests_or_edits() {
    let fake = fake_anilist(|q, v| {
        let node = |id: i64, avg: Value| {
            let mut n = list_node(id, "ANIME", 1_700_000_000, 0.0);
            n["media"]["averageScore"] = avg;
            n
        };
        match (q.contains("MediaListCollection"), v["type"].as_str()) {
            (true, Some("ANIME")) => (200, collection(vec![node(1, json!(82)), node(2, Value::Null)]), None),
            (true, Some("MANGA")) => (200, collection(vec![]), None),
            _ => (500, json!({}), None),
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    for id in [1, 2] {
        let local = st.db.insert_or_update_media(&MediaFields { avg_score: Some(6.0), ..fields(id, "anime") }, Some("completed")).unwrap();
        st.db.upsert_rating(local, &scores(9.0)).unwrap();
    }
    let get = |id| st.db.get_media_by_anilist_id(id).unwrap().unwrap();
    let before = get(1);

    sync::pull(&st).await.unwrap();
    assert_eq!(get(1).fields.avg_score, Some(8.2));
    assert_eq!(get(2).fields.avg_score, Some(6.0)); // no average right now: the last one stays
    // Not an edit of yours: nothing to push, and your rating is untouched.
    assert_eq!(get(1).updated_at, before.updated_at);
    assert_eq!(get(1).rating.unwrap().overall, 9.0);
    // One list request per media type, as before.
    assert_eq!(fake.calls().len(), 2);

    let (_, insights) = call(&st, "GET", "/insights", None).await;
    let above = &insights["community_divergence"]["by_type"]["anime"]["most_above"];
    let row = above.as_array().unwrap().iter().find(|e| e["media_id"] == get(1).id).unwrap();
    assert_eq!(row["avg_score"], json!(8.2));
}

#[tokio::test]
async fn disagreements_are_always_the_five_largest_gaps_and_close_friends_rarely_disagree() {
    let st = offline_state().await;
    login(&st);
    // Eight shared anime, every gap 0.5 or 0: a friend who scores like you.
    let pairs = [(1, 9.0, 8.5), (2, 8.5, 8.5), (3, 8.0, 7.5), (4, 7.5, 7.5), (5, 7.0, 6.5), (6, 6.5, 6.5), (7, 6.0, 5.5), (8, 5.5, 5.5)];
    let mut entries = Vec::new();
    for (id, yours, theirs) in pairs {
        mine(&st, id, "anime", "completed", Some(yours), &["Action"]);
        entries.push(their(id, "anime", "completed", Some(theirs), &["Action"]));
    }
    // Manga is its own pool: one big gap, one none.
    for (id, yours, theirs) in [(50, 9.0, 5.0), (51, 7.0, 7.0)] {
        mine(&st, id, "manga", "completed", Some(yours), &["Drama"]);
        entries.push(their(id, "manga", "completed", Some(theirs), &["Drama"]));
    }
    // A friend with no titles in common.
    mine(&st, 60, "anime", "completed", Some(8.0), &["Action"]);
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();
    st.db.replace_friend_list(&friend_list(43, "Amy", vec![their(61, "anime", "completed", Some(8.0), &["Action"])]), "2026-01-01T00:00:00+00:00").unwrap();

    let (_, b) = call(&st, "GET", "/friends/42/compare?media_type=anime", None).await;
    // Half-point gaps still fill the card: the four 0.5s (higher average
    // first), then the best-liked of the exact matches.
    assert_eq!(ids(&b["disagreements"]), vec![1, 3, 5, 7, 2]);
    assert_eq!(ids(&b["agreements"]), vec![4, 6, 8]);
    assert_eq!(b["rarely_disagree"], json!(true));
    let (dis, agr) = (ids(&b["disagreements"]), ids(&b["agreements"]));
    assert!(dis.iter().all(|id| !agr.contains(id)), "a title in both lists");

    let (_, m) = call(&st, "GET", "/friends/42/compare?media_type=manga", None).await;
    assert_eq!((ids(&m["disagreements"]), ids(&m["agreements"]), &m["rarely_disagree"]), (vec![50, 51], vec![], &json!(false)));

    let (_, none) = call(&st, "GET", "/friends/43/compare?media_type=anime", None).await;
    assert_eq!((&none["overlap"], ids(&none["disagreements"]), ids(&none["agreements"]), &none["rarely_disagree"]), (&json!(0), vec![], vec![], &json!(false)));
}

#[tokio::test]
async fn a_gap_under_a_point_is_a_disagreement_and_one_past_half_a_point_ends_rarely_disagree() {
    let st = offline_state().await;
    login(&st);
    // Half-point gaps from awkward decimals (7.1/6.6, 8.3/7.8) and exact
    // matches, plus title 9's 0.8: under the old 1.0 rule, not a disagreement.
    let pairs = [(1, 7.1, 6.6), (2, 8.3, 7.8), (3, 6.0, 6.0), (4, 9.0, 9.5), (5, 7.5, 7.5), (6, 6.5, 6.5), (9, 8.0, 7.2)];
    let mut with_9 = Vec::new();
    for (id, yours, theirs) in pairs {
        mine(&st, id, "anime", "completed", Some(yours), &["Action"]);
        with_9.push(their(id, "anime", "completed", Some(theirs), &["Action"]));
    }
    let without_9 = with_9.iter().filter(|e| e.anilist_id != 9).cloned().collect();
    st.db.replace_friend_list(&friend_list(42, "Pal", with_9), "2026-01-01T00:00:00+00:00").unwrap();
    st.db.replace_friend_list(&friend_list(43, "Amy", without_9), "2026-01-01T00:00:00+00:00").unwrap();

    let (_, b) = call(&st, "GET", "/friends/42/compare?media_type=anime", None).await;
    assert_eq!((ids(&b["disagreements"]), ids(&b["agreements"])), (vec![9, 4, 2, 1, 5], vec![6, 3]));
    assert_eq!(b["rarely_disagree"], json!(false), "0.8 is past half a point");

    let (_, b) = call(&st, "GET", "/friends/43/compare?media_type=anime", None).await;
    assert_eq!((ids(&b["disagreements"]), ids(&b["agreements"])), (vec![4, 2, 1, 5, 6], vec![3]));
    assert_eq!(b["rarely_disagree"], json!(true), "every gap is 0.5 or less");
}

#[tokio::test]
async fn taste_match_needs_five_shared_titles_and_your_side_is_your_local_overall() {
    let st = offline_state().await;
    login(&st);
    // Manga overall is the unweighted 4-criterion average, half-to-even: 7.25 -> 7.2.
    let id = st.db.insert_or_update_media(&fields(1, "manga"), Some("completed")).unwrap();
    st.db.upsert_rating(id, &Scores { story: 7.0, characters: 7.0, animation: 7.5, audio: 0.0, enjoyment: 7.5 }).unwrap();
    for anilist_id in 2..=4 {
        mine(&st, anilist_id, "manga", "completed", Some(6.0), &["Drama"]);
    }
    let entries = (1..=4).map(|anilist_id| their(anilist_id, "manga", "completed", Some(6.0), &["Drama"])).collect();
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();

    let (_, b) = call(&st, "GET", "/friends/42/compare?media_type=manga", None).await;
    assert_eq!((&b["overlap"], &b["taste_match"]), (&json!(4), &Value::Null));
    assert!((b["skew"].as_f64().unwrap() - 0.3).abs() < 1e-9); // (1.2 + 0 + 0 + 0) / 4
    assert_eq!((&b["shared"][0]["your_score"], &b["shared"][0]["delta"]), (&json!(7.2), &json!(1.2)));

    mine(&st, 5, "manga", "completed", Some(6.0), &["Drama"]);
    let entries = (1..=5).map(|anilist_id| their(anilist_id, "manga", "completed", Some(6.0), &["Drama"])).collect();
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();
    let (_, b) = call(&st, "GET", "/friends/42/compare?media_type=manga", None).await;
    // Mean gap 1.2 / 5 = 0.24 -> 100 * (1 - 0.24 / 9) = 97.3 -> 97.
    assert_eq!((&b["overlap"], &b["taste_match"]), (&json!(5), &json!(97)));
}

#[tokio::test]
async fn friend_routes_return_prd_shapes_and_remove_is_local_only() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    login(&st);
    st.db.replace_friend_list(
        &friend_list(42, "Pal", vec![their(3, "anime", "completed", Some(7.5), &[]), their(4, "anime", "planning", None, &[])]),
        "2026-01-01T00:00:00+00:00",
    ).unwrap();
    st.db.replace_friend_list(&friend_list(43, "amy", vec![their(3, "anime", "watching", Some(9.0), &[])]), "2026-01-02T00:00:00+00:00").unwrap();

    let (s, b) = call(&st, "GET", "/friends", None).await;
    assert_eq!(s, 200);
    // Alphabetical, ignoring case.
    assert_eq!(
        b["friends"],
        json!([
            {"anilist_user_id": 43, "name": "amy", "avatar_url": null, "source": "manual", "list_status": "fetched", "fetched_at": "2026-01-02T00:00:00+00:00", "anime_count": 1, "manga_count": 0},
            {"anilist_user_id": 42, "name": "Pal", "avatar_url": null, "source": "manual", "list_status": "fetched", "fetched_at": "2026-01-01T00:00:00+00:00", "anime_count": 2, "manga_count": 0},
        ])
    );

    // The detail view's friend scores: scored entries only, highest first.
    // Titles not in your library work too.
    let (s, b) = call(&st, "GET", "/media/by-anilist/3/friend-scores", None).await;
    assert_eq!(s, 200);
    assert_eq!(
        b,
        json!({"scores": [
            {"anilist_user_id": 43, "name": "amy", "avatar_url": null, "status": "watching", "score": 9.0},
            {"anilist_user_id": 42, "name": "Pal", "avatar_url": null, "status": "completed", "score": 7.5},
        ]})
    );
    assert_eq!(call(&st, "GET", "/media/by-anilist/4/friend-scores", None).await, (200, json!({"scores": []})));

    assert_eq!(call(&st, "DELETE", "/friends/42", None).await, (200, json!({"deleted": true, "hidden": false})));
    assert_eq!(call(&st, "DELETE", "/friends/42", None).await.0, 404);
    let (_, b) = call(&st, "GET", "/media/by-anilist/3/friend-scores", None).await;
    assert_eq!(b["scores"].as_array().unwrap().len(), 1);
    assert!(fake.calls().is_empty()); // none of this calls AniList
}

/// Every row of a table, as text, in rowid order.
fn dump(conn: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut stmt = conn.prepare(&format!("SELECT * FROM {table} ORDER BY rowid")).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("|")))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn friend_tables_are_added_to_an_existing_library_db_without_touching_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    {
        let db = Db::open(&path).unwrap();
        let anime = db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
        let manga = db.insert_or_update_media(&fields(2, "manga"), Some("reading")).unwrap();
        db.upsert_rating(anime, &scores(8.5)).unwrap();
        db.upsert_rating(manga, &scores(7.0)).unwrap();
        db.save_auth("token", None, 1, "tester", Some("POINT_10_DECIMAL")).unwrap();
    }
    // A library.db from before this change: no friend tables.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE friend_entry; DROP TABLE friend; DROP TABLE friend_sync;").unwrap();
    let before: Vec<_> = ["media", "rating", "anilist_auth"].iter().map(|t| dump(&conn, t)).collect();
    drop(conn);

    let db = Db::open(&path).unwrap();
    assert!(db.get_friends().unwrap().is_empty());
    db.replace_friend_list(&friend_list(42, "Pal", vec![their(1, "anime", "completed", Some(9.0), &[])]), "2026-01-01T00:00:00+00:00").unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let after: Vec<_> = ["media", "rating", "anilist_auth"].iter().map(|t| dump(&conn, t)).collect();
    assert_eq!(before, after);
    assert_eq!(before[0].len(), 2);

    // Opening again is a no-op, and removing a friend cascades to their entries.
    drop(db);
    let db = Db::open(&path).unwrap();
    assert_eq!(db.get_friends().unwrap().len(), 1);
    assert_eq!(db.delete_friend(42).unwrap(), Some(false)); // deleted, not hidden
    let left: i64 = conn.query_row("SELECT COUNT(*) FROM friend_entry", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[test]
fn a_friend_table_from_before_friend_sync_is_migrated_without_changing_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    {
        let db = Db::open(&path).unwrap();
        let anime = db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
        db.upsert_rating(anime, &scores(8.5)).unwrap();
        db.save_auth("token", None, 1, "tester", Some("POINT_10_DECIMAL")).unwrap();
    }
    // The friend tables as the first Friend Comparison build created them.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "DROP TABLE friend_entry; DROP TABLE friend; DROP TABLE friend_sync;
         CREATE TABLE friend (anilist_user_id INTEGER PRIMARY KEY, name TEXT NOT NULL, avatar_url TEXT, fetched_at TEXT NOT NULL);
         CREATE TABLE friend_entry (
             friend_id INTEGER NOT NULL REFERENCES friend(anilist_user_id) ON DELETE CASCADE,
             anilist_id INTEGER NOT NULL,
             media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
             status TEXT NOT NULL, score REAL, title TEXT, title_english TEXT, cover_url TEXT, genres TEXT,
             PRIMARY KEY (friend_id, anilist_id));
         INSERT INTO friend VALUES (42, 'Pal', 'https://img/u.png', '2026-01-01T00:00:00.000000+00:00'),
                                   (43, 'amy', NULL, '2026-02-01T00:00:00.000000+00:00');
         INSERT INTO friend_entry VALUES (42, 1, 'anime', 'completed', 9.0, 'Title 1', NULL, NULL, '[\"Action\"]'),
                                         (43, 2, 'manga', 'reading', NULL, 'Title 2', NULL, NULL, '[]');",
    )
    .unwrap();
    let tables = ["media", "rating", "anilist_auth", "friend_entry"];
    let mut before: Vec<_> = tables.iter().map(|t| dump(&conn, t)).collect();
    drop(conn);
    // friend_entry gains popularity and progress (FR-77, FR-82) and criteria
    // (criteria vs. friends): every old value stays, NULL after them.
    before[3] = before[3].iter().map(|r| format!("{r}|Null|Null|Null")).collect();

    type Row = (i64, String, Option<String>, String, String, Option<String>, Option<String>, i64, Option<String>);
    for _ in 0..2 {
        // Opening migrates once; opening again changes nothing.
        drop(Db::open(&path).unwrap());
        let conn = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(tables.iter().map(|t| dump(&conn, t)).collect::<Vec<_>>(), before);
        let cols: Vec<String> = conn.prepare("SELECT name FROM pragma_table_info('friend')").unwrap()
            .query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(cols, ["anilist_user_id", "name", "avatar_url", "added_at", "source", "fetched_at", "private_at", "hidden", "retry_at"]);
        // Every old value where it was; the old fetch time also fills the new fetched_at.
        let rows: Vec<Row> = conn.prepare("SELECT * FROM friend ORDER BY anilist_user_id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)))
            .unwrap().map(Result::unwrap).collect();
        let row = |id, name: &str, avatar: Option<&str>, at: &str| (id, name.into(), avatar.map(Into::into), at.into(), "manual".into(), Some(at.into()), None, 0, None);
        assert_eq!(rows, vec![
            row(42, "Pal", Some("https://img/u.png"), "2026-01-01T00:00:00.000000+00:00"),
            row(43, "amy", None, "2026-02-01T00:00:00.000000+00:00"),
        ]);
    }
    let friends = Db::open(&path).unwrap().get_friends().unwrap();
    let seen: Vec<_> = friends.iter().map(|f| (f.anilist_user_id, f.source.as_str(), f.list_status.as_str(), f.anime_count + f.manga_count)).collect();
    assert_eq!(seen, vec![(43, "manual", "fetched", 1), (42, "manual", "fetched", 1)]);
}

#[test]
fn a_friend_table_without_retry_at_only_gains_that_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    drop(Db::open(&path).unwrap());
    // `friend` as the first friend-sync build created it.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "DROP TABLE friend_entry; DROP TABLE friend;
         CREATE TABLE friend (anilist_user_id INTEGER PRIMARY KEY, name TEXT NOT NULL, avatar_url TEXT, added_at TEXT NOT NULL,
             source TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('anilist','manual')), fetched_at TEXT, private_at TEXT,
             hidden INTEGER NOT NULL DEFAULT 0);
         INSERT INTO friend VALUES (42, 'Pal', NULL, '2026-01-01T00:00:00.000000+00:00', 'anilist', NULL, '2026-01-02T00:00:00.000000+00:00', 1);",
    )
    .unwrap();
    let before = dump(&conn, "friend");
    drop(conn);
    drop(Db::open(&path).unwrap());
    let conn = rusqlite::Connection::open(&path).unwrap();
    let after = dump(&conn, "friend");
    assert_eq!(after, before.iter().map(|r| format!("{r}|Null")).collect::<Vec<_>>());
}

// ---------------------------------------------------------------- friend sync ----
// PRD FR-79 to FR-81, against `follow_anilist`. The logged-in account is
// tester (id 1); nothing here may carry its token.

fn follows(following: &[i64], followers: &[i64]) -> Arc<Mutex<Follows>> {
    Arc::new(Mutex::new(Follows { following: following.to_vec(), followers: followers.to_vec(), ..Default::default() }))
}

/// A logged-in state on a temp-file database, so a test can age rows through
/// a second connection.
fn file_state(fake: &Fake) -> (Shared, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("library.db")).unwrap();
    let st = AppState::new(db, AniList::with_url(&fake.url), Config { client_id: "1".into() });
    login(&st);
    (st, dir)
}

fn sql(dir: &tempfile::TempDir, sql: &str) {
    rusqlite::Connection::open(dir.path().join("library.db")).unwrap().execute_batch(sql).unwrap();
}

fn days_ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

/// GET /friends as (id, source, list_status), by id.
async fn friend_rows(st: &Shared) -> Vec<(i64, String, String)> {
    let (_, b) = call(st, "GET", "/friends", None).await;
    let mut rows: Vec<_> = b["friends"].as_array().unwrap().iter()
        .map(|f| (f["anilist_user_id"].as_i64().unwrap(), f["source"].as_str().unwrap().into(), f["list_status"].as_str().unwrap().into()))
        .collect();
    rows.sort();
    rows
}

fn row(id: i64, source: &str, status: &str) -> (i64, String, String) {
    (id, source.into(), status.into())
}

fn list_fetches(fake: &Fake) -> usize {
    fake.calls_containing("anime: MediaListCollection").len()
}

#[tokio::test]
async fn friend_sync_imports_every_page_of_who_you_follow_and_fetches_no_lists() {
    let graph = follows(&[100, 101, 102, 45, 48], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    login(&st);

    let (s, b) = call(&st, "POST", "/friends/sync", None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b, call(&st, "GET", "/friends", None).await.1); // PRD §7: same shape as GET /friends
    assert!(b["synced_at"].as_str().is_some_and(|t| t.starts_with("20")), "{b}");
    assert_eq!(b["mutual_only"], json!(false));
    let stars = b["friends"].as_array().unwrap().iter().find(|f| f["anilist_user_id"] == 45).unwrap();
    assert_eq!(*stars, json!({
        "anilist_user_id": 45, "name": "stars", "avatar_url": "https://img/45.png", "source": "anilist",
        "list_status": "pending", "fetched_at": null, "anime_count": 0, "manga_count": 0,
    }));
    let all = ["anilist", "pending"];
    assert_eq!(friend_rows(&st).await, [45, 48, 100, 101, 102].map(|id| row(id, all[0], all[1])));

    // Three pages of who tester follows, logged out, and no lists yet.
    let calls = fake.calls();
    assert_eq!(calls.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(), [1, 2, 3].map(|p| json!({"userId": 1, "page": p})));
    assert!(calls.iter().all(|(q, _)| q.contains("following(")));
    // FR-78: detail-page chips only show friends whose lists are cached.
    assert_eq!(call(&st, "GET", "/media/by-anilist/1/friend-scores", None).await, (200, json!({"scores": []})));

    // Failing part-way changes nothing: page 1 (100, 101) arrives, page 2 fails,
    // and 45, 48 and 102 must not be taken for unfollowed.
    {
        let mut g = graph.lock().unwrap();
        g.following = vec![100, 101, 102, 103];
        g.failing_page = Some(2);
    }
    assert_eq!(call(&st, "POST", "/friends/sync", None).await.0, 502);
    graph.lock().unwrap().failing_page = None;
    let (_, unchanged) = call(&st, "GET", "/friends", None).await;
    assert_eq!(unchanged, b);
    assert!(fake.auths().iter().all(Option::is_none), "{:?}", fake.auths());
}

fn friend_ids(b: &Value) -> Vec<i64> {
    let mut ids: Vec<i64> = b["friends"].as_array().unwrap().iter().map(|f| f["anilist_user_id"].as_i64().unwrap()).collect();
    ids.sort();
    ids
}

/// Each request since `from`: (which follow list, whether it carried the token).
fn follow_requests(fake: &Fake, from: usize) -> Vec<(&'static str, bool)> {
    fake.calls()[from..].iter().zip(&fake.auths()[from..])
        .map(|((q, _), auth)| (if q.contains("following(") { "following" } else if q.contains("followers(") { "followers" } else { "other" }, auth.is_some()))
        .collect()
}

#[tokio::test]
async fn mutual_only_reads_your_own_following_list_with_your_token_and_no_followers() {
    let graph = follows(&[100, 101, 102], &[101, 102, 103]);
    let fake = follow_anilist(graph).await;
    let st = state_with(&fake);
    login(&st);

    assert_eq!(call(&st, "PUT", "/friends/settings", Some(json!({"mutual_only": true}))).await, (200, json!({"mutual_only": true})));
    assert!(fake.calls().is_empty()); // the setting alone is local
    let (s, b) = call(&st, "POST", "/friends/sync", None).await;
    assert_eq!((s, &b["mutual_only"], friend_ids(&b)), (200, &json!(true), vec![101, 102]));
    // As many requests as an everyone sync: both following pages, read with
    // your token so AniList can say who follows you back. No followers pages.
    assert_eq!(follow_requests(&fake, 0), [("following", true), ("following", true)]);
    assert!(fake.calls().iter().all(|(q, _)| q.contains("isFollower") && q.contains("Viewer")));
    assert_eq!(fake.auths()[0].as_deref(), Some("Bearer test-token"));

    // The token is for your own following list only: friends' lists never
    // get it, and an everyone sync doesn't need it.
    let n = fake.calls().len();
    assert_eq!(call(&st, "POST", "/friends/101/refresh", None).await.0, 200);
    call(&st, "PUT", "/friends/settings", Some(json!({"mutual_only": false}))).await;
    assert_eq!(friend_ids(&call(&st, "POST", "/friends/sync", None).await.1), vec![100, 101, 102]);
    assert!(fake.auths()[n..].iter().all(Option::is_none), "{:?}", fake.auths());
    call(&st, "PUT", "/friends/settings", Some(json!({"mutual_only": true}))).await;
    assert_eq!(friend_ids(&call(&st, "POST", "/friends/sync", None).await.1), vec![101, 102]);
    assert_eq!(call(&st, "PUT", "/friends/settings", Some(json!({"mutual_only": "yes"}))).await.0, 422);
    assert!(fake.calls().iter().all(|(q, _)| !q.contains("mutation")));
}

#[tokio::test]
async fn mutual_only_falls_back_to_your_followers_list_when_anilist_does_not_vouch_for_is_follower() {
    let graph = follows(&[100, 101, 102], &[101, 102, 103]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    login(&st);
    call(&st, "PUT", "/friends/settings", Some(json!({"mutual_only": true}))).await;

    // The token answered as if logged out: no Viewer, isFollower false for
    // everyone. Trusting that would drop every friend; the followers list decides.
    graph.lock().unwrap().token_ignored = true;
    let (s, b) = call(&st, "POST", "/friends/sync", None).await;
    assert_eq!((s, friend_ids(&b)), (200, vec![101, 102]));
    assert_eq!(follow_requests(&fake, 0), [("following", true), ("following", true), ("followers", false), ("followers", false)]);

    // The token rejected outright: your following list is read again, logged out.
    let n = fake.calls().len();
    {
        let mut g = graph.lock().unwrap();
        g.token_ignored = false;
        g.reject_token = true;
    }
    let (s, b) = call(&st, "POST", "/friends/sync", None).await;
    assert_eq!((s, friend_ids(&b)), (200, vec![101, 102]));
    assert_eq!(
        follow_requests(&fake, n),
        [("following", true), ("following", false), ("following", false), ("followers", false), ("followers", false)]
    );
}

#[tokio::test]
async fn unfollowing_removes_friends_from_anilist_only_and_removing_one_you_follow_hides_them() {
    let graph = follows(&[100, 101, 102], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    login(&st);
    call(&st, "POST", "/friends/sync", None).await;
    // 100's list is stored, so it must go with them later.
    assert_eq!(call(&st, "POST", "/friends/100/refresh", None).await.0, 200);
    assert_eq!(st.db.friend_entries(100, "anime").unwrap().len(), 3);
    // Pal is added by hand, and so is 101, which makes a followed friend manual.
    for username in ["pal", "u101"] {
        assert_eq!(call(&st, "POST", "/friends", Some(json!({"username": username}))).await.0, 200, "{username}");
    }
    // Removing someone you still follow hides them (FR-70).
    assert_eq!(call(&st, "DELETE", "/friends/102", None).await, (200, json!({"deleted": true, "hidden": true})));
    for (method, path) in [("DELETE", "/friends/102"), ("POST", "/friends/102/refresh"), ("GET", "/friends/102/compare?media_type=anime")] {
        assert_eq!(call(&st, method, path, None).await.0, 404, "{path}");
    }
    assert_eq!(friend_rows(&st).await, vec![row(42, "manual", "fetched"), row(100, "anilist", "fetched"), row(101, "manual", "fetched")]);

    // Unfollow 100 and 101 on AniList; 102 is still followed, and still hidden.
    graph.lock().unwrap().following = vec![102];
    assert_eq!(call(&st, "POST", "/friends/sync", None).await.0, 200);
    assert_eq!(friend_rows(&st).await, vec![row(42, "manual", "fetched"), row(101, "manual", "fetched")]);
    assert!(st.db.friend_entries(100, "anime").unwrap().is_empty());

    // Adding a hidden friend by username brings them back, as a manual friend.
    assert_eq!(call(&st, "POST", "/friends", Some(json!({"username": "u102"}))).await.0, 200);
    // A manual friend is simply deleted.
    assert_eq!(call(&st, "DELETE", "/friends/42", None).await, (200, json!({"deleted": true, "hidden": false})));
    assert_eq!(friend_rows(&st).await, vec![row(101, "manual", "fetched"), row(102, "manual", "fetched")]);
    assert!(st.db.friend_entries(42, "anime").unwrap().is_empty());
    assert!(fake.auths().iter().all(Option::is_none));
}

#[tokio::test]
async fn the_list_queue_takes_one_friend_per_turn_never_fetched_first_then_the_oldest() {
    // The real pace: a turn every 12 s at most, two requests each, 10 a minute.
    assert!(sync::FRIEND_QUEUE_SPACING >= Duration::from_secs(12));
    let fake = follow_anilist(follows(&[100, 101, 102], &[])).await;
    let (st, dir) = file_state(&fake);
    call(&st, "POST", "/friends/sync", None).await;
    for id in [101, 102] {
        assert_eq!(call(&st, "POST", &format!("/friends/{id}/refresh"), None).await.0, 200);
    }
    // 100 never fetched, 102 two days ago, 101 just now (fresh).
    sql(&dir, &format!("UPDATE friend SET fetched_at = '{}' WHERE anilist_user_id = 102", days_ago(2)));

    let before = fake.calls().len();
    let spacing = Duration::from_millis(150);
    let queue = tokio::spawn(sync::friend_queue_loop(st.clone(), spacing));
    wait_for(|| list_fetches(&fake) >= 4).await;
    tokio::time::sleep(spacing * 3).await; // then nothing: every list is fresh
    queue.abort();

    let calls = &fake.calls()[before..];
    let lookups: Vec<&Value> = calls.iter().filter(|(q, _)| q.contains("User(")).map(|(_, v)| v).collect();
    assert_eq!(lookups, [&json!({"id": 100}), &json!({"id": 102})]);
    assert_eq!(calls.len(), 4); // two requests per friend
    let times = &fake.times()[before..];
    assert!(times[2] - times[0] >= spacing, "turns {:?} apart", times[2] - times[0]);
    assert_eq!(friend_rows(&st).await, [100, 101, 102].map(|id| row(id, "anilist", "fetched")));
    assert!(fake.auths().iter().all(Option::is_none));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_comparison_or_refresh_during_a_friends_fetch_reuses_it_instead_of_fetching_again() {
    // Pal's lists don't come back until released.
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let h = hold.clone();
    let fake = fake_anilist(move |q, v| {
        if q.contains("anime:") {
            tokio::task::block_in_place(|| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while h.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
        }
        friend_reply(q, v, false)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    mine(&st, 1, "anime", "watching", Some(8.0), &["Action"]);
    // A day-old copy of Pal's list: due for the queue, and for a comparison.
    st.db.replace_friend_list(&friend_list(42, "Pal", vec![their(1, "anime", "completed", Some(5.0), &["Action"])]), "2026-01-01T00:00:00+00:00").unwrap();

    let queue = tokio::spawn({
        let st = st.clone();
        async move { sync::friend_queue_step(&st).await.unwrap() }
    });
    wait_for(|| fake.calls_containing("anime:").len() == 1).await;
    let compare = tokio::spawn({
        let st = st.clone();
        async move { call(&st, "GET", "/friends/42/compare?media_type=anime", None).await }
    });
    let refresh = tokio::spawn({
        let st = st.clone();
        async move { call(&st, "POST", "/friends/42/refresh", None).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(friend_rows(&st).await, vec![row(42, "manual", "fetching")]);
    hold.store(false, std::sync::atomic::Ordering::SeqCst);

    assert_eq!(queue.await.unwrap(), Some(42));
    let (s, c) = compare.await.unwrap();
    // Compared against the list just fetched (8.5 for title 1), not the old 5.0.
    assert_eq!((s, &c["shared"][0]["their_score"]), (200, &json!(8.5)), "{c}");
    let (s, r) = refresh.await.unwrap();
    assert_eq!((s, &r["list_status"]), (200, &json!("fetched")), "{r}");
    // One fetch in all: the user lookup and the lists, once each.
    assert_eq!((fake.calls_containing("User(").len(), fake.calls_containing("anime:").len()), (1, 1));

    // A fetch dropped half-way answers nothing: whoever waited fetches
    // for themselves rather than waiting forever.
    hold.store(true, std::sync::atomic::Ordering::SeqCst);
    st.db.replace_friend_list(&friend_list(42, "Pal", vec![]), "2026-01-01T00:00:00+00:00").unwrap();
    let dropped = tokio::spawn({
        let st = st.clone();
        async move { sync::fetch_friend(&st, "Pal", Some(42), Priority::Background).await.map(|_| ()) }
    });
    wait_for(|| fake.calls_containing("anime:").len() == 2).await;
    let waiting = tokio::spawn({
        let st = st.clone();
        async move { call(&st, "POST", "/friends/42/refresh", None).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    dropped.abort();
    hold.store(false, std::sync::atomic::Ordering::SeqCst);
    let (s, r) = waiting.await.unwrap();
    assert_eq!((s, &r["list_status"]), (200, &json!("fetched")), "{r}");
    assert_eq!(fake.calls_containing("anime:").len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_list_queue_waits_while_other_anilist_calls_run_and_after_a_429() {
    let graph = follows(&[100, 101], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    login(&st);
    call(&st, "POST", "/friends/sync", None).await;

    // A Discover request is in flight: the queue's turn does nothing.
    graph.lock().unwrap().hold_discover = true;
    let busy = tokio::spawn({
        let st = st.clone();
        async move { call(&st, "GET", "/discover?section=trending&media_type=anime", None).await.0 }
    });
    wait_for(|| !st.anilist.is_quiet()).await;
    assert!(!st.anilist.is_quiet());
    let before = fake.calls().len();
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
    assert_eq!(fake.calls().len(), before);
    graph.lock().unwrap().hold_discover = false;
    assert_eq!(busy.await.unwrap(), 200);
    assert!(st.anilist.is_quiet());
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(100));

    // A 429 on any call pauses the queue, even after that call got through.
    graph.lock().unwrap().throttle_next = true;
    assert_eq!(call(&st, "POST", "/friends/sync", None).await.0, 200);
    assert!(!st.anilist.is_quiet());
    let before = fake.calls().len();
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
    assert_eq!(fake.calls().len(), before);
    assert!(fake.auths().iter().all(Option::is_none));
}

#[tokio::test]
async fn opening_a_comparison_fetches_a_missing_or_stale_list_first() {
    let graph = follows(&[100, 101, 48], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let (st, dir) = file_state(&fake);
    call(&st, "POST", "/friends/sync", None).await;
    let compare = |id: i64| format!("/friends/{id}/compare?media_type=anime");

    // Never fetched: fetched first, ahead of the queue (two requests).
    let n = fake.calls().len();
    let (s, b) = call(&st, "GET", &compare(100), None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!((&b["friend"]["list_status"], &b["friend"]["anime_count"]), (&json!("fetched"), &json!(3)));
    assert_eq!((fake.calls().len() - n, &fake.calls()[n].1), (2, &json!({"id": 100})));
    // Fresh now: the next comparison reads the stored copy only.
    let n = fake.calls().len();
    assert_eq!(call(&st, "GET", "/friends/100/compare?media_type=manga", None).await.0, 200);
    assert_eq!(fake.calls().len(), n);
    // Older than 24 hours: fetched again first...
    let stale = format!("UPDATE friend SET fetched_at = '{}' WHERE anilist_user_id = 100", days_ago(2));
    sql(&dir, &stale);
    assert_eq!(call(&st, "GET", &compare(100), None).await.0, 200);
    assert_eq!(fake.calls().len(), n + 2);
    // ...and with AniList down, the stored copy still compares; with no copy, 502.
    sql(&dir, &stale);
    graph.lock().unwrap().down = true;
    let (s, b) = call(&st, "GET", &compare(100), None).await;
    assert_eq!((s, &b["friend"]["anime_count"]), (200, &json!(3)), "{b}");
    assert_eq!(call(&st, "GET", &compare(101), None).await.0, 502);
    graph.lock().unwrap().down = false;

    // A private friend is marked on the first try, then not asked again here.
    let (s, b) = call(&st, "GET", &compare(48), None).await;
    assert_eq!((s, b["detail"].as_str()), (403, Some("shy's list is private on AniList")));
    let n = fake.calls().len();
    assert_eq!(call(&st, "GET", &compare(48), None).await.0, 403);
    assert_eq!(fake.calls().len(), n);
    assert!(friend_rows(&st).await.contains(&row(48, "anilist", "private")));
    assert_eq!(call(&st, "GET", &compare(7), None).await.0, 404);
    assert!(fake.auths().iter().all(Option::is_none));
}

#[tokio::test]
async fn a_friend_whose_fetch_keeps_failing_does_not_hold_up_the_queue() {
    let fake = follow_anilist(follows(&[49, 100], &[])).await;
    let st = state_with(&fake);
    login(&st);
    call(&st, "POST", "/friends/sync", None).await;
    // 49's account is gone: tried once, then skipped while 100 goes ahead.
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(49));
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(100));
    let n = fake.calls().len();
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
    assert_eq!(fake.calls().len(), n);
    assert_eq!(friend_rows(&st).await, vec![row(49, "anilist", "pending"), row(100, "anilist", "fetched")]);
}

#[tokio::test]
async fn private_friends_stay_listed_and_are_not_asked_again_for_a_week() {
    let fake = follow_anilist(follows(&[48], &[])).await;
    let (st, dir) = file_state(&fake);
    call(&st, "POST", "/friends/sync", None).await;
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(48));
    assert_eq!(friend_rows(&st).await, vec![row(48, "anilist", "private")]);

    // Neither the queue nor a sync asks for their list again...
    let n = fake.calls().len();
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
    assert_eq!(call(&st, "POST", "/friends/sync", None).await.0, 200);
    assert!(fake.calls()[n..].iter().all(|(q, _)| q.contains("following(")));
    assert_eq!(friend_rows(&st).await, vec![row(48, "anilist", "private")]);
    // ...Refresh always does...
    let n = fake.calls().len();
    let (s, b) = call(&st, "POST", "/friends/48/refresh", None).await;
    assert_eq!((s, b["detail"].as_str()), (403, Some("shy's list is private on AniList")));
    assert_eq!(fake.calls().len(), n + 2);
    // ...and a week later the queue tries once more.
    sql(&dir, &format!("UPDATE friend SET private_at = '{}'", days_ago(8)));
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(48));
    assert_eq!(fake.calls().len(), n + 4);
    assert_eq!(friend_rows(&st).await, vec![row(48, "anilist", "private")]);
    assert!(fake.auths().iter().all(Option::is_none));
}

#[tokio::test]
async fn a_login_and_its_pull_sync_friends_once_without_the_token() {
    let graph = follows(&[100], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    let syncs = || fake.calls().iter().filter(|(q, _)| q.contains("following(")).count();
    let (s, _, _) = oauth_call(&st, "/token?access_token=good-token&expires_in=3600").await;
    assert_eq!(s, 200);
    // The page Pulls right after login (FR-23), and that Pull's sync is the one.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(syncs(), 0, "login on its own doesn't sync");
    assert_eq!(call(&st, "POST", "/sync/pull", None).await.0, 200);
    wait_for(|| st.db.get_friends().unwrap().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(syncs(), 1, "one sync for a login plus its Pull");

    graph.lock().unwrap().following = vec![100, 101];
    assert_eq!(call(&st, "POST", "/sync/pull", None).await.0, 200);
    wait_for(|| st.db.get_friends().unwrap().len() == 2).await;
    assert_eq!(syncs(), 2, "and one per later Pull");
    // Login and Pull carry the token; the friend sync never does.
    let (calls, auths) = (fake.calls(), fake.auths());
    for ((q, _), auth) in calls.iter().zip(&auths) {
        assert_eq!(auth.is_some(), !q.contains("following("), "{q}");
    }
}

#[tokio::test]
async fn unhiding_brings_back_a_friend_you_still_follow_and_drops_one_you_no_longer_do() {
    let graph = follows(&[100, 101], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    login(&st);
    call(&st, "POST", "/friends/sync", None).await;
    for id in [100, 101] {
        assert_eq!(call(&st, "DELETE", &format!("/friends/{id}"), None).await.1, json!({"deleted": true, "hidden": true}));
    }
    let hidden = |id: i64| json!({"anilist_user_id": id, "name": format!("u{id}"), "avatar_url": format!("https://img/{id}.png")});
    let (_, b) = call(&st, "GET", "/friends", None).await;
    assert_eq!((&b["friends"], &b["hidden"]), (&json!([]), &json!([hidden(100), hidden(101)])));

    // You unfollowed 101 on AniList since the last sync: unhiding just drops them.
    graph.lock().unwrap().following = vec![100];
    let n = fake.calls().len();
    let (s, b) = call(&st, "POST", "/friends/101/unhide", None).await;
    assert_eq!((s, &b["unhidden"]), (200, &json!(false)), "{b}");
    assert_eq!((&b["friends"], &b["hidden"]), (&json!([]), &json!([hidden(100)])));
    assert_eq!(follow_requests(&fake, n), [("following", false)]); // deciding took one sync
    // Still followed: back on the spot, their list next in line.
    let (s, b) = call(&st, "POST", "/friends/100/unhide", None).await;
    assert_eq!((s, &b["unhidden"], &b["hidden"]), (200, &json!(true), &json!([])));
    assert_eq!(friend_rows(&st).await, vec![row(100, "anilist", "pending")]);
    assert_eq!(call(&st, "POST", "/friends/100/unhide", None).await.0, 404); // not hidden now
    assert_eq!(call(&st, "POST", "/friends/7/unhide", None).await.0, 404);

    // With AniList down they're still unhidden; the next sync settles it.
    call(&st, "DELETE", "/friends/100", None).await;
    graph.lock().unwrap().down = true;
    let (s, b) = call(&st, "POST", "/friends/100/unhide", None).await;
    assert_eq!((s, &b["unhidden"]), (200, &json!(true)));
    assert!(fake.auths().iter().all(Option::is_none));
}

#[tokio::test]
async fn the_queue_remembers_whom_it_set_aside_across_a_restart() {
    let fake = follow_anilist(follows(&[48, 49, 100], &[])).await;
    let (st, dir) = file_state(&fake);
    call(&st, "POST", "/friends/sync", None).await;
    // 48 is private and 49's account is gone: both set aside.
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(48));
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(49));

    // Restart: a new app on the same database goes straight to 100.
    drop(st);
    let db = Db::open(&dir.path().join("library.db")).unwrap();
    let st = AppState::new(db, AniList::with_url(&fake.url), Config { client_id: "1".into() });
    let n = fake.calls().len();
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(100));
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
    assert_eq!(fake.calls().len(), n + 2);
    // An hour on, 49 is tried again; 48 still waits out its week.
    let an_hour_ago = (chrono::Utc::now() - chrono::Duration::minutes(61)).to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    sql(&dir, &format!("UPDATE friend SET retry_at = '{an_hour_ago}' WHERE anilist_user_id = 49"));
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(49));
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
}

// ---------------------------------------------------------------------- login ----

/// One request to the OAuth listener's router: (status, body, whether the
/// listener was told to shut down).
async fn oauth_call(st: &Shared, path: &str) -> (u16, String, bool) {
    let (done, mut closed) = tokio::sync::oneshot::channel();
    let req = Request::builder().uri(path).body(Body::empty()).unwrap();
    let resp = oauth::router(st.clone(), done).oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned(), closed.try_recv().is_ok())
}

#[tokio::test]
async fn token_from_the_callback_page_is_checked_with_anilist_then_saved() {
    let fake = fake_anilist(|q, _| {
        if q.contains("Viewer") {
            (200, json!({"data": {"Viewer": {"id": 42, "name": "Alice", "mediaListOptions": {"scoreFormat": "POINT_100"}}}}), None)
        } else {
            (500, json!({}), None)
        }
    })
    .await;
    let st = state_with(&fake);
    let (s, _, closed) = oauth_call(&st, "/token?access_token=good-token&expires_in=31536000").await;
    assert_eq!((s, closed), (200, true));
    let auth = st.db.get_auth().unwrap().unwrap();
    // The page warns before this date (FR-22).
    assert_eq!(
        call(&st, "GET", "/auth/status", None).await,
        (200, json!({"connected": true, "username": "Alice", "token_expires_at": auth.token_expires_at}))
    );
    assert_eq!((auth.access_token.as_str(), auth.anilist_user_id), ("good-token", 42));
    let expires = chrono::DateTime::parse_from_rfc3339(auth.token_expires_at.as_deref().unwrap()).unwrap();
    assert!((expires.timestamp() - chrono::Utc::now().timestamp() - 31_536_000).abs() < 60);
    // FR-25: the account's current format is stored as-is, never changed here.
    assert_eq!(auth.score_format.as_deref(), Some("POINT_100"));
    assert!(fake.calls_containing("UpdateUser").is_empty());
}

#[tokio::test]
async fn a_token_anilist_rejects_saves_nothing() {
    let fake = fake_anilist(|_, _| (400, json!({"data": null, "errors": [{"message": "Invalid token", "status": 400}]}), None)).await;
    let st = state_with(&fake);
    let (s, body, closed) = oauth_call(&st, "/token?access_token=bad-token&expires_in=31536000").await;
    assert_ne!(s, 200);
    assert!(body.contains("Invalid token"), "{body}");
    assert!(closed);
    assert!(st.db.get_auth().unwrap().is_none());
    assert_eq!(call(&st, "GET", "/auth/status", None).await, (200, json!({"connected": false, "username": null, "token_expires_at": null})));

    let (s, _, _) = oauth_call(&st, "/token").await;
    assert_eq!(s, 400);
    assert!(st.db.get_auth().unwrap().is_none());
}

#[tokio::test]
async fn token_errors_come_back_as_plain_text_never_html() {
    // The callback page shows this reply with textContent; served as
    // text/plain, error text from AniList can't be rendered as markup either.
    let fake = fake_anilist(|_, _| (400, json!({"data": null, "errors": [{"message": "<img src=x onerror=alert(1)>", "status": 400}]}), None)).await;
    let st = state_with(&fake);
    let (done, _closed) = tokio::sync::oneshot::channel();
    let req = Request::builder().uri("/token?access_token=bad-token").body(Body::empty()).unwrap();
    let resp = oauth::router(st, done).oneshot(req).await.unwrap();
    assert_eq!(resp.headers()["content-type"], "text/plain; charset=utf-8");
}

#[tokio::test]
async fn callback_page_never_reflects_query_text_as_html() {
    let st = offline_state().await;
    let (s, page, closed) = oauth_call(&st, "/callback").await;
    assert_eq!((s, closed), (200, false)); // still waiting for the page to send the token
    assert!(page.contains("location.hash") && page.contains("textContent") && !page.contains("innerHTML"));

    let injected = "/callback?error=%3Cscript%3Ealert(1)%3C%2Fscript%3E&error_description=%3Cimg%20src%3Dx%20onerror%3Dalert(2)%3E";
    let (s, error_page, closed) = oauth_call(&st, injected).await;
    assert_eq!((s, closed), (400, true)); // AniList refused: nothing left to wait for
    assert_eq!(error_page, page); // static: nothing from the request is written into it
    assert!(!error_page.contains("alert("));
}

#[test]
fn client_id_comes_from_the_env_var_then_local_config_toml_then_the_builtin() {
    let dir = tempfile::tempdir().unwrap();
    let toml = dir.path().join("local_config.toml");
    // Nothing set (no config folder, or no file in it): the built-in ID.
    assert_eq!(Config::from_sources(None, None).client_id, config::BUILTIN_CLIENT_ID);
    assert_eq!(Config::from_sources(None, Some(&toml)).client_id, config::BUILTIN_CLIENT_ID);
    assert_eq!(Config::from_sources(Some(String::new()), Some(&toml)).client_id, config::BUILTIN_CLIENT_ID);
    assert_eq!(
        anilist::authorize_url(config::BUILTIN_CLIENT_ID),
        format!("https://anilist.co/api/v2/oauth/authorize?client_id={}&response_type=token", config::BUILTIN_CLIENT_ID)
    );

    // Overrides: local_config.toml, then the environment variable over it.
    std::fs::write(&toml, "ANILIST_CLIENT_ID = \"777\"\n").unwrap();
    assert_eq!(Config::from_sources(None, Some(&toml)).client_id, "777");
    assert_eq!(Config::from_sources(Some("888".into()), Some(&toml)).client_id, "888");

    // A local_config.py in the config folder is never read.
    std::fs::remove_file(&toml).unwrap();
    std::fs::write(dir.path().join("local_config.py"), "ANILIST_CLIENT_ID = \"999\"\n").unwrap();
    assert_eq!(Config::from_sources(None, Some(&toml)).client_id, config::BUILTIN_CLIENT_ID);
}

// ------------------------------------------------------- pick an anime (FR-84) ----

/// One pool title: ids are 1000 + its index in ID order, whichever way the
/// query sorts.
fn pick_node(index: usize, n: usize, sort: &str) -> Value {
    let i = if sort == "ID_DESC" { n - 1 - index } else { index };
    let mut node = media_node(1000 + i as i64, "ANIME");
    node["popularity"] = json!(12345);
    node["status"] = json!("FINISHED");
    node["startDate"] = json!({"year": 2019});
    node["tags"] = json!([
        {"name": "School", "rank": 60, "isMediaSpoiler": false, "isGeneralSpoiler": false, "isAdult": false},
        {"name": "Twist", "rank": 90, "isMediaSpoiler": true, "isGeneralSpoiler": false, "isAdult": false},
        {"name": "Isekai", "rank": 95, "isMediaSpoiler": false, "isGeneralSpoiler": false, "isAdult": false},
        {"name": "Nudity", "rank": 40, "isMediaSpoiler": false, "isGeneralSpoiler": false, "isAdult": true},
    ]);
    node
}

/// AniList's Page.media over `n` matches, `item(i)` being the i-th in sort
/// order: answers every aliased `Page(page:, perPage:)` in the query, with
/// AniList's 5000-entry paging limit (anilist-api-notes #20).
fn page_reply(q: &str, n: usize, item: impl Fn(usize) -> Value) -> Reply {
    let mut data = serde_json::Map::new();
    for (at, marker) in q.match_indices(": Page(page: ") {
        let alias = q[..at].rsplit(|c: char| c.is_whitespace() || c == '{').next().unwrap();
        let rest = &q[at + marker.len()..];
        let page: usize = rest.split(',').next().unwrap().parse().unwrap();
        let per: usize = rest.split("perPage: ").nth(1).unwrap().split(')').next().unwrap().parse().unwrap();
        if page * per > 5000 {
            let error = json!({"message": "Page depth exceeds maximum allowed for API requests (5000 entries)", "status": 400});
            return (400, json!({"data": null, "errors": [error]}), None);
        }
        let start = (page - 1) * per;
        let media: Vec<Value> = (start..(page * per).min(n).max(start)).map(&item).collect();
        data.insert(alias.into(), json!({"pageInfo": {"hasNextPage": page * per < n}, "media": media}));
    }
    (200, json!({"data": data}), None)
}

/// A pool of `n` titles with no relations (so none is held back by FR-85).
fn pool_reply(n: usize, q: &str, v: &Value) -> Reply {
    let sort = v["sort"][0].as_str().unwrap_or("ID");
    page_reply(q, n, |i| pick_node(i, n, sort))
}

/// The page numbers a pick request fetched whole, from its `page{n}:` aliases.
fn fetched_pages(q: &str) -> Vec<usize> {
    q.match_indices(" page").filter_map(|(i, _)| q[i + 5..].split(':').next()?.parse().ok()).collect()
}

/// The variable a pick query binds to AniList argument `arg`, or None when
/// the request leaves it out (an explicit null can 500 on AniList, notes #22).
fn pick_arg(q: &str, v: &Value, arg: &str) -> Option<Value> {
    let needle = format!(" {arg}: $");
    let at = q.find(&needle).unwrap_or_else(|| panic!("{arg} is not in the query"));
    let name: String = q[at + needle.len()..].chars().take_while(|c| c.is_alphanumeric()).collect();
    v.get(name).cloned()
}

/// The pool indexes a pick query asks for, from its `at{index}:` aliases.
fn pick_indexes(q: &str) -> Vec<usize> {
    q.match_indices(" at").filter_map(|(i, _)| q[i + 3..].split(':').next()?.parse().ok()).collect()
}

fn sorted_ids(v: Option<Value>) -> Vec<i64> {
    let mut ids: Vec<i64> = v.unwrap_or_default().as_array().cloned().unwrap_or_default().iter().filter_map(Value::as_i64).collect();
    ids.sort_unstable();
    ids
}

/// One Not on Planning pick over a fake pool of `n`: (response, AniList calls).
async fn pick_over(n: usize, roll: f64) -> (Value, Vec<(String, Value)>) {
    let fake = fake_anilist(move |q, v| pool_reply(n, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let (s, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": roll}))).await;
    assert_eq!(s, 200, "{body}");
    (body, fake.calls())
}

#[tokio::test]
async fn pick_sends_each_filter_as_its_anilist_argument() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let filters = json!({
        "genres_in": ["Action", "Comedy"], "genres_not_in": ["Horror"],
        "tags_in": ["School"], "tags_not_in": ["Isekai", "Gore"],
        "popularity_min": 10000, "popularity_max": 49999, "score_min": 7.5,
        "formats": ["TV", "ONA"], "year_min": 2010, "year_max": 2015, "season": "SPRING",
        "episodes_min": 14, "episodes_max": 49, "statuses": ["FINISHED", "RELEASING"],
    });
    let (s, _) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5, "filters": filters}))).await;
    assert_eq!(s, 200);
    let (q, v) = fake.calls()[0].clone();
    assert!(q.contains("media(type: ANIME,"), "{q}");
    let expected = [
        ("genre_in", json!(["Action", "Comedy"])),
        ("genre_not_in", json!(["Horror"])),
        ("tag_in", json!(["School"])),
        ("tag_not_in", json!(["Isekai", "Gore"])),
        // The app's ranges are inclusive; AniList's popularity and episode bounds are strict.
        ("popularity_greater", json!(9999)),
        ("popularity_lesser", json!(50000)),
        // averageScore_greater already includes its bound, on AniList's 100 scale.
        ("averageScore_greater", json!(75)),
        ("format_in", json!(["TV", "ONA"])),
        // FuzzyDateInt: all of 2010 through all of 2015, year-only dates (YYYY0000) included.
        ("startDate_greater", json!(20099999)),
        ("startDate_lesser", json!(20159999)),
        ("season", json!("SPRING")),
        ("episodes_greater", json!(13)),
        ("episodes_lesser", json!(50)),
        ("status_in", json!(["FINISHED", "RELEASING"])),
        ("isAdult", json!(false)),
        ("sort", json!(["ID"])),
    ];
    for (arg, want) in expected {
        assert_eq!(pick_arg(&q, &v, arg), Some(want), "{arg}");
    }
}

#[tokio::test]
async fn pick_leaves_unset_filters_out_and_adult_titles_are_opt_in() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5, "filters": {"include_adult": true, "genres_in": []}}))).await;
    let calls = fake.calls();
    assert_eq!(keys(&calls[0].1), ["isAdult", "sort"]);
    assert_eq!(calls[0].1["isAdult"], false);
    assert_eq!(keys(&calls[1].1), ["sort"]);
}

#[tokio::test]
async fn not_on_planning_excludes_every_library_anime_and_the_titles_already_shown() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    for (i, status) in ANIME_STATUSES.iter().enumerate() {
        st.db.insert_or_update_media(&fields(i as i64 + 1, "anime"), Some(status)).unwrap();
    }
    st.db.insert_or_update_media(&fields(7, "manga"), Some("reading")).unwrap();
    let body = json!({"source": "not_planning", "roll": 0.5, "exclude": [501, 500]});
    assert_eq!(call(&st, "POST", "/pick", Some(body)).await.0, 200);
    let (q, v) = fake.calls()[0].clone();
    assert_eq!(sorted_ids(pick_arg(&q, &v, "id_not_in")), [1, 2, 3, 4, 5, 6, 500, 501]);
    assert_eq!(pick_arg(&q, &v, "id_in"), None);
}

#[tokio::test]
async fn on_planning_offers_only_planning_anime_never_manga_minus_the_titles_already_shown() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    for (anilist_id, media_type, status) in [(1, "anime", "planning"), (2, "anime", "planning"), (3, "anime", "planning"), (4, "anime", "watching"), (7, "manga", "planning")] {
        st.db.insert_or_update_media(&fields(anilist_id, media_type), Some(status)).unwrap();
    }
    let body = json!({"source": "planning", "roll": 0.5, "exclude": [3]});
    assert_eq!(call(&st, "POST", "/pick", Some(body)).await.0, 200);
    let (q, v) = fake.calls()[0].clone();
    assert!(q.contains("media(type: ANIME,"), "{q}");
    assert_eq!(sorted_ids(pick_arg(&q, &v, "id_in")), [1, 2]);
    assert_eq!(pick_arg(&q, &v, "id_not_in"), None);
}

#[tokio::test]
async fn an_empty_planning_pool_answers_without_calling_anilist() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    // Planning manga and a Watching anime: no Planning anime at all.
    st.db.insert_or_update_media(&fields(7, "manga"), Some("planning")).unwrap();
    st.db.insert_or_update_media(&fields(4, "anime"), Some("watching")).unwrap();
    let nothing = json!({"result": null, "pool": 0, "pool_exact": true, "exhausted": false, "size": null, "next_up_for": null, "blocked": false, "requests": 0, "wait_ms": 0});
    assert_eq!(call(&st, "POST", "/pick", Some(json!({"source": "planning", "roll": 0.5}))).await, (200, nothing));
    // Every Planning anime already shown: exhausted, still no call.
    st.db.insert_or_update_media(&fields(1, "anime"), Some("planning")).unwrap();
    let used_up = json!({"result": null, "pool": 0, "pool_exact": true, "exhausted": true, "size": null, "next_up_for": null, "blocked": false, "requests": 0, "wait_ms": 0});
    assert_eq!(call(&st, "POST", "/pick", Some(json!({"source": "planning", "roll": 0.5, "exclude": [1]}))).await, (200, used_up));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn an_empty_pick_says_whether_the_shown_titles_used_up_the_pool() {
    let fake = fake_anilist(|q, v| pool_reply(0, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    for (exclude, exhausted) in [(json!([5]), true), (json!([]), false)] {
        let body = json!({"source": "not_planning", "roll": 0.5, "exclude": exclude});
        let want = json!({"result": null, "pool": 0, "pool_exact": true, "exhausted": exhausted, "size": null, "next_up_for": null, "blocked": false, "requests": 1, "wait_ms": 0});
        assert_eq!(call(&st, "POST", "/pick", Some(body)).await, (200, want));
    }
}

#[tokio::test]
async fn a_pool_that_fits_on_page_one_is_counted_exactly_and_picked_in_one_request() {
    let (body, calls) = pick_over(30, 0.5).await;
    // No probes: past the end of a small pool, each costs AniList a full scan (notes #27).
    assert_eq!(calls.len(), 1);
    assert!(pick_indexes(&calls[0].0).is_empty());
    assert_eq!((body["pool"].as_i64(), body["pool_exact"].as_bool(), body["exhausted"].as_bool(), &body["size"]), (Some(30), Some(true), Some(false), &Value::Null));
    assert_eq!((&body["next_up_for"], &body["blocked"], &body["requests"]), (&Value::Null, &json!(false), &json!(1)));
    // §7 shape: the search result fields, plus popularity, airing status and ranked tags.
    let result = &body["result"];
    assert!((1000..1030).contains(&result["anilist_id"].as_i64().unwrap()));
    for key in ["anilist_id", "media_type", "title", "title_english", "cover_url", "genres", "tags", "producers", "year", "season", "format", "episodes", "synopsis", "avg_score"] {
        assert!(result.get(key).is_some(), "missing {key}");
    }
    assert_eq!(
        (&result["media_type"], &result["avg_score"], &result["popularity"], &result["airing_status"], &result["start_year"]),
        (&json!("anime"), &json!(7.5), &json!(12345), &json!("FINISHED"), &json!(2019))
    );
    assert_eq!(
        result["tags_ranked"],
        json!([
            {"name": "Isekai", "rank": 95, "is_spoiler": false, "is_adult": false},
            {"name": "Twist", "rank": 90, "is_spoiler": true, "is_adult": false},
            {"name": "School", "rank": 60, "is_spoiler": false, "is_adult": false},
            {"name": "Nudity", "rank": 40, "is_spoiler": false, "is_adult": true},
        ])
    );
    // Any of the 30 can come up.
    let mut seen = std::collections::HashSet::new();
    for i in 0..40 {
        seen.insert(pick_over(30, i as f64 / 40.0).await.0["result"]["anilist_id"].as_i64().unwrap());
    }
    assert!(seen.len() > 15, "only {} distinct picks", seen.len());
}

/// The (lo, hi) a probe request brackets a pool of `n` into.
fn bracket(q: &str, n: usize) -> (usize, usize) {
    let probes = pick_indexes(q);
    (probes.iter().filter(|&&i| i < n).max().unwrap() + 1, *probes.iter().find(|&&i| i >= n).unwrap())
}

#[tokio::test]
async fn a_bigger_pool_is_sized_by_probes_then_picked_from_a_random_page() {
    // pageInfo.total isn't a count (notes #19): after page 1, single-entry
    // probes bracket the pool, and lo..hi holds its real size.
    for roll in [0.01, 0.3, 0.85, 0.99] {
        let (body, calls) = pick_over(1000, roll).await;
        let (lo, hi) = bracket(&calls[1].0, 1000);
        assert!(lo <= 1000 && 1000 <= hi);
        assert_eq!(body["size"], json!({"lo": lo, "hi": hi, "shown": 0}));
        assert_eq!((body["pool"].as_u64(), body["pool_exact"].as_bool()), (Some(lo as u64), Some(false)));
        assert_eq!(body["requests"].as_u64(), Some(calls.len() as u64));
        // The rolled page, whole: page 1 is already in hand, any other is one more request.
        let page = 1 + (roll * hi.div_ceil(50) as f64) as usize;
        let id = body["result"]["anilist_id"].as_i64().unwrap() as usize - 1000;
        if page == 1 {
            assert_eq!(calls.len(), 2);
        } else if (page - 1) * 50 < 1000 {
            assert_eq!((calls.len(), fetched_pages(&calls[2].0)), (3, vec![page]));
            assert!((page - 1) * 50 <= id && id < page * 50, "{id} not on page {page}");
        } else {
            // Past the real end: empty, so page 1 instead (it's in hand).
            assert_eq!((calls.len(), fetched_pages(&calls[2].0)), (3, vec![page]));
            assert!(id < 50);
        }
    }
}

#[tokio::test]
async fn a_reroll_with_the_last_size_skips_straight_to_a_page() {
    let fake = fake_anilist(|q, v| pool_reply(1000, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let (_, first) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.3}))).await;
    let (lo, hi) = (first["size"]["lo"].as_u64().unwrap() as usize, first["size"]["hi"].as_u64().unwrap() as usize);
    let before = fake.calls().len();

    // Two titles shown since the size was measured: the pool is two smaller.
    let body = json!({"source": "not_planning", "roll": 0.6, "exclude": [1300, 1301], "size": first["size"]});
    let (s, again) = call(&st, "POST", "/pick", Some(body)).await;
    assert_eq!(s, 200);
    let calls = fake.calls();
    assert_eq!(calls.len(), before + 1, "one request: no page 1, no probes");
    let page = 1 + (0.6 * (hi - 2).div_ceil(50) as f64) as usize;
    assert_eq!(fetched_pages(&calls[before].0), [page]);
    assert_eq!(sorted_ids(pick_arg(&calls[before].0, &calls[before].1, "id_not_in")), [1300, 1301]);
    assert_eq!(again["size"], json!({"lo": lo - 2, "hi": hi - 2, "shown": 2}));
    assert_eq!((again["pool"].as_u64(), again["requests"].as_u64()), (Some(lo as u64 - 2), Some(1)));
    let id = again["result"]["anilist_id"].as_i64().unwrap() as usize - 1000;
    assert!((page - 1) * 50 <= id && id < page * 50);
}

#[tokio::test]
async fn a_stale_size_finds_nothing_and_the_pool_is_sized_afresh() {
    // The hint says ~1000, but only 40 match now.
    let fake = fake_anilist(|q, v| pool_reply(40, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let body = json!({"source": "not_planning", "roll": 0.5, "size": {"lo": 910, "hi": 1137, "shown": 0}});
    let (s, picked) = call(&st, "POST", "/pick", Some(body)).await;
    assert_eq!((s, fake.calls().len()), (200, 2));
    assert_eq!((picked["pool"].as_u64(), picked["pool_exact"].as_bool(), &picked["size"]), (Some(40), Some(true), &Value::Null));
    assert!((1000..1040).contains(&picked["result"]["anilist_id"].as_i64().unwrap()));
    // A hint that can't be right (more shown than excluded) is ignored outright.
    let body = json!({"source": "not_planning", "roll": 0.5, "size": {"lo": 910, "hi": 1137, "shown": 3}});
    assert_eq!(call(&st, "POST", "/pick", Some(body)).await.0, 200);
    assert_eq!(fake.calls().len(), 3);
}

#[tokio::test]
async fn over_5000_matches_picks_from_the_oldest_or_newest_5000_within_the_paging_limit() {
    for (roll, sort) in [(0.2, "ID"), (0.7, "ID_DESC")] {
        // The fake 400s past AniList's 5000-entry depth, so a 200 means every page asked was in range.
        let (body, calls) = pick_over(8000, roll).await;
        assert_eq!((body["pool"].as_u64(), body["pool_exact"].as_bool()), (Some(5000), Some(false)), "{body}");
        assert_eq!(body["size"], json!({"lo": 5000, "hi": 5000, "shown": 0}));
        assert_eq!((&calls[0].1["sort"], &calls[1].1["sort"]), (&json!(["ID"]), &json!(["ID"])));
        let id = body["result"]["anilist_id"].as_i64().unwrap() as usize - 1000;
        // Page 1 sorted by ID is already in hand; anything else is fetched with the chosen sort.
        let (page, index) = if calls.len() == 2 {
            assert_eq!(sort, "ID");
            (1, id)
        } else {
            assert_eq!((calls.len(), &calls[2].1["sort"]), (3, &json!([sort])));
            (fetched_pages(&calls[2].0)[0], if sort == "ID" { id } else { 8000 - 1 - id })
        };
        assert!((page - 1) * 50 <= index && index < page * 50 && index < 5000, "{index} not on page {page}");
    }
    // A capped size stays capped however many have been shown: the window is still full.
    let fake = fake_anilist(|q, v| pool_reply(8000, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let body = json!({"source": "not_planning", "roll": 0.7, "exclude": [1, 2, 3], "size": {"lo": 5000, "hi": 5000, "shown": 0}});
    let (_, again) = call(&st, "POST", "/pick", Some(body)).await;
    assert_eq!((fake.calls().len(), &again["size"]), (1, &json!({"lo": 5000, "hi": 5000, "shown": 3})));
    assert_eq!(fake.calls()[0].1["sort"], json!(["ID_DESC"]));
}

#[tokio::test]
async fn a_pick_page_that_comes_back_empty_falls_back_to_page_one() {
    // The pool shrinks to 40 between the probes and the pick.
    let requests = Arc::new(Mutex::new(0));
    let seen = requests.clone();
    let fake = fake_anilist(move |q, v| {
        *seen.lock().unwrap() += 1;
        pool_reply(if *seen.lock().unwrap() <= 2 { 1000 } else { 40 }, q, v)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let (s, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.3}))).await;
    assert_eq!((s, *requests.lock().unwrap()), (200, 3));
    assert!(fetched_pages(&fake.calls()[2].0)[0] > 1);
    // Page 1 from the first request: one of the first 50 of the 1000.
    assert!((1000..1050).contains(&body["result"]["anilist_id"].as_i64().unwrap()));
}

#[tokio::test]
async fn pick_rejects_bad_input_with_422_before_calling_anilist() {
    let st = offline_state().await;
    login(&st);
    let with = |filters: Value| json!({"source": "planning", "roll": 0.5, "filters": filters});
    let bad = [
        json!({"source": "watching", "roll": 0.5}),
        json!({"source": "planning"}),
        json!({"source": "planning", "roll": 1.0}),
        json!({"source": "planning", "roll": -0.1}),
        json!({"source": "planning", "roll": 0.5, "exclude": ["9"]}),
        with(json!({"formats": ["MANGA"]})),
        with(json!({"statuses": ["CANCELLED"]})),
        with(json!({"season": "spring"})),
        with(json!({"score_min": 10.5})),
        with(json!({"score_min": 0.5})),
        with(json!({"popularity_min": 5000, "popularity_max": 100})),
        with(json!({"episodes_min": -1})),
        with(json!({"year_min": 2020, "year_max": 2010})),
        with(json!({"year_min": 20})),
        with(json!({"genres_in": "Action"})),
        with(json!({"genre": "Action"})),
        json!({"source": "planning", "roll": 0.5, "size": "big"}),
        with(json!({"include_unwatched_sequels": "yes"})),
        json!({"source": "planning", "roll": 0.5, "size": {"lo": 100, "hi": 125}}),
    ];
    for body in bad {
        let (s, b) = call(&st, "POST", "/pick", Some(body.clone())).await;
        assert_eq!(s, 422, "{body} -> {b}");
    }
    // The fake AniList here only 500s: a valid pick with no Planning anime never reaches it.
    let ok = json!({"source": "planning", "roll": 0.0, "filters": {"score_min": 10, "year_min": 1990, "year_max": 1990, "formats": ["TV_SHORT"], "season": "FALL", "statuses": ["NOT_YET_RELEASED"]}});
    assert_eq!(call(&st, "POST", "/pick", Some(ok)).await.0, 200);
}

#[tokio::test]
async fn pick_options_come_from_one_anilist_request_and_stay_cached() {
    let fake = fake_anilist(|_, _| {
        let tags = json!([
            {"name": "School", "category": "Setting-Scene", "isGeneralSpoiler": false, "isAdult": false},
            {"name": "Twist Ending", "category": "Plot", "isGeneralSpoiler": true, "isAdult": false},
            {"name": "Nudity", "category": "Sexual Content", "isGeneralSpoiler": false, "isAdult": true},
        ]);
        (200, json!({"data": {"GenreCollection": ["Action", "Hentai"], "MediaTagCollection": tags}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let want = json!({
        "genres": ["Action", "Hentai"],
        "tags": [
            {"name": "School", "category": "Setting-Scene", "is_spoiler": false, "is_adult": false},
            {"name": "Twist Ending", "category": "Plot", "is_spoiler": true, "is_adult": false},
            {"name": "Nudity", "category": "Sexual Content", "is_spoiler": false, "is_adult": true},
        ],
    });
    assert_eq!(call(&st, "GET", "/pick/options", None).await, (200, want.clone()));
    assert_eq!(call(&st, "GET", "/pick/options", None).await, (200, want));
    let calls = fake.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.contains("GenreCollection") && calls[0].0.contains("MediaTagCollection"));
}

#[tokio::test]
async fn pick_routes_require_login() {
    let st = offline_state().await;
    assert_eq!(call(&st, "GET", "/pick/options", None).await.0, 401);
    assert_eq!(call(&st, "POST", "/pick", Some(json!({"source": "planning", "roll": 0.5}))).await.0, 401);
}

// -------------------------------------- pick: sequels you're not caught up on (FR-85) ----

/// An anime with `relations`: (relationType, related id, its format, its type).
fn related(id: i64, relations: &[(&str, i64, &str, &str)]) -> Value {
    let mut node = media_node(id, "ANIME");
    node["isAdult"] = json!(false);
    node["popularity"] = json!(5000);
    node["status"] = json!("FINISHED");
    node["tags"] = json!([{"name": "School", "rank": 80, "isMediaSpoiler": false, "isGeneralSpoiler": false, "isAdult": false}]);
    let edges: Vec<Value> = relations
        .iter()
        .map(|(rel, rid, format, al_type)| json!({"relationType": rel, "node": {"id": rid, "format": format, "type": al_type}}))
        .collect();
    node["relations"] = json!({"edges": edges});
    node
}

/// A three-season chain: S1 (10) <- S2 (11) <- S3 (12), each the PREQUEL of the next.
fn three_seasons() -> Vec<Value> {
    vec![
        related(10, &[("SEQUEL", 11, "TV", "ANIME")]),
        related(11, &[("PREQUEL", 10, "TV", "ANIME"), ("SEQUEL", 12, "TV", "ANIME")]),
        related(12, &[("PREQUEL", 11, "TV", "ANIME")]),
    ]
}

/// AniList over a fixed `catalog`: Page.media matches the entries whose ids
/// are in `pool` (minus id_not_in, within id_in, by id), and `Media(id:)`
/// finds any catalog entry, or 404s like AniList does. A lookup that asks for
/// its related entries in full gets them, with their own relations, as far
/// as the catalog has them (anilist-api-notes #29).
fn catalog_reply(catalog: &[Value], pool: &[i64], q: &str, v: &Value) -> Reply {
    if q.contains("Media(id: $id") {
        let Some(found) = catalog.iter().find(|m| m["id"] == v["id"]) else {
            return (404, json!({"data": {"Media": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None);
        };
        let mut found = found.clone();
        if q.contains("relations { edges { node {") {
            for edge in found["relations"]["edges"].as_array_mut().unwrap() {
                if let Some(full) = catalog.iter().find(|c| c["id"] == edge["node"]["id"]) {
                    edge["node"] = full.clone();
                }
            }
        }
        return (200, json!({"data": {"Media": found}}), None);
    }
    let ids = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(Value::as_i64).collect::<Vec<_>>());
    let mut matches: Vec<Value> = catalog
        .iter()
        .filter(|m| {
            let id = m["id"].as_i64().unwrap();
            pool.contains(&id) && ids("idIn").is_none_or(|i| i.contains(&id)) && !ids("idNotIn").unwrap_or_default().contains(&id)
        })
        .cloned()
        .collect();
    matches.sort_by_key(|m| m["id"].as_i64());
    page_reply(q, matches.len(), |i| matches[i].clone())
}

/// The prequel lookups (`Media(id:)`) a fake was asked for, in order.
fn lookups(fake: &Fake) -> Vec<i64> {
    fake.calls().iter().filter(|(q, _)| q.contains("Media(id: $id")).map(|(_, v)| v["id"].as_i64().unwrap()).collect()
}

async fn catalog_state(catalog: Vec<Value>, pool: &'static [i64]) -> (Fake, Shared) {
    let fake = fake_anilist(move |q, v| catalog_reply(&catalog, pool, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    (fake, st)
}

fn add(st: &Shared, anilist_id: i64, status: &str) {
    st.db.insert_or_update_media(&fields(anilist_id, "anime"), Some(status)).unwrap();
}

#[tokio::test]
async fn a_sequel_whose_tv_movie_or_ona_prequel_isnt_completed_is_never_offered() {
    // 20 stands alone; 21's prequel 99 isn't on AniList here, so there's no "next up" either.
    for format in ["TV", "TV_SHORT", "MOVIE", "ONA"] {
        let catalog = vec![related(20, &[]), related(21, &[("PREQUEL", 99, format, "ANIME")])];
        for source in ["not_planning", "planning"] {
            let (_, st) = catalog_state(catalog.clone(), &[20, 21]).await;
            add(&st, 20, "planning");
            add(&st, 21, "planning");
            if source == "not_planning" {
                st.db.delete_media(st.db.get_media_by_anilist_id(20).unwrap().unwrap().id).unwrap();
                st.db.delete_media(st.db.get_media_by_anilist_id(21).unwrap().unwrap().id).unwrap();
            }
            for i in 0..10 {
                let (s, body) = call(&st, "POST", "/pick", Some(json!({"source": source, "roll": i as f64 / 10.0}))).await;
                assert_eq!((s, body["result"]["anilist_id"].as_i64()), (200, Some(20)), "{format} {source} {body}");
            }
        }
        // With 21 alone in the pool: nothing to offer, and the response says why.
        let (_, st) = catalog_state(catalog.clone(), &[21]).await;
        let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
        assert_eq!((&body["result"], &body["blocked"], &body["next_up_for"]), (&Value::Null, &json!(true), &Value::Null), "{format}");
    }
}

#[tokio::test]
async fn a_sequel_whose_prequel_is_completed_or_rewatching_is_offered() {
    let catalog = vec![related(21, &[("PREQUEL", 99, "TV", "ANIME")])];
    for (status, offered) in [("completed", true), ("rewatching", true), ("watching", false), ("paused", false), ("dropped", false), ("planning", false)] {
        let (_, st) = catalog_state(catalog.clone(), &[21]).await;
        add(&st, 99, status);
        let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
        assert_eq!(body["result"]["anilist_id"].as_i64() == Some(21), offered, "prequel {status}: {body}");
    }
}

#[tokio::test]
async fn ova_special_music_manga_and_other_relations_never_block() {
    let catalog = vec![related(
        30,
        &[
            ("PREQUEL", 31, "OVA", "ANIME"),
            ("PREQUEL", 32, "SPECIAL", "ANIME"),
            ("PREQUEL", 33, "MUSIC", "ANIME"),
            ("PREQUEL", 34, "MANGA", "MANGA"),
            ("PREQUEL", 35, "NOVEL", "MANGA"),
            ("SIDE_STORY", 36, "TV", "ANIME"),
            ("ALTERNATIVE", 37, "TV", "ANIME"),
            ("SPIN_OFF", 38, "TV", "ANIME"),
            ("PARENT", 39, "TV", "ANIME"),
            ("SOURCE", 40, "MANGA", "MANGA"),
            // Only anime prequels count, whatever format a manga entry claims.
            ("PREQUEL", 41, "TV", "MANGA"),
        ],
    )];
    let (fake, st) = catalog_state(catalog, &[30]).await;
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((body["result"]["anilist_id"].as_i64(), &body["next_up_for"]), (Some(30), &Value::Null));
    assert!(lookups(&fake).is_empty());
}

#[tokio::test]
async fn next_up_is_the_earliest_unwatched_entry_of_the_chain() {
    // Only S1 seen: the pick lands on S3 and offers S2, after one lookup (S2's own prequel is S1).
    let (fake, st) = catalog_state(three_seasons(), &[12]).await;
    add(&st, 10, "completed");
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!(body["result"]["anilist_id"], 11, "{body}");
    assert_eq!(body["next_up_for"], json!({"anilist_id": 12, "title": "Title 12", "title_english": null}));
    assert_eq!((&body["blocked"], lookups(&fake)), (&json!(false), vec![11]));
    // Nothing seen: S1 itself. The lookup of S2 brought S1 in full, so still one lookup.
    let (fake, st) = catalog_state(three_seasons(), &[12]).await;
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((body["result"]["anilist_id"].as_i64(), lookups(&fake)), (Some(10), vec![11]));
    // From On Planning too.
    let (_, st) = catalog_state(three_seasons(), &[12]).await;
    add(&st, 10, "completed");
    add(&st, 12, "planning");
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "planning", "roll": 0.5}))).await;
    assert_eq!((body["result"]["anilist_id"].as_i64(), &body["next_up_for"]["anilist_id"]), (Some(11), &json!(12)));
}

#[tokio::test]
async fn next_up_is_only_offered_when_the_filters_allow_it() {
    let mut adult = three_seasons();
    adult[1]["isAdult"] = json!(true);
    let mut horror = three_seasons();
    horror[1]["genres"] = json!(["Horror"]);
    let cases = [
        (three_seasons(), json!({"filters": {"genres_not_in": ["Action"]}})),
        (three_seasons(), json!({"filters": {"tags_not_in": ["School"]}})),
        (horror, json!({"filters": {"genres_in": ["Action"]}})),
        (adult.clone(), json!({})),
        (three_seasons(), json!({"exclude": [11]})),
    ];
    for (catalog, extra) in cases {
        let (_, st) = catalog_state(catalog, &[12]).await;
        add(&st, 10, "completed");
        let mut body = json!({"source": "not_planning", "roll": 0.5});
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let (_, picked) = call(&st, "POST", "/pick", Some(body.clone())).await;
        assert_eq!((&picked["result"], &picked["blocked"]), (&Value::Null, &json!(true)), "{body}");
    }
    // An adult next-up is fine once adult titles are on.
    let (_, st) = catalog_state(adult, &[12]).await;
    add(&st, 10, "completed");
    let (_, picked) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5, "filters": {"include_adult": true}}))).await;
    assert_eq!(picked["result"]["anilist_id"], 11);
}

#[tokio::test]
async fn the_walk_back_stops_when_the_request_budget_is_spent() {
    // 50 <- 51 <- ... <- 57, nothing seen. Page 1 is one request, leaving three
    // lookups, and each settles two entries: from 57 the start is seven back.
    let catalog: Vec<Value> = (50..=57).map(|id| if id == 50 { related(id, &[]) } else { related(id, &[("PREQUEL", id - 1, "TV", "ANIME")]) }).collect();
    let (fake, st) = catalog_state(catalog.clone(), &[57]).await;
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((&body["result"], &body["blocked"], &body["requests"]), (&Value::Null, &json!(true), &json!(4)));
    assert_eq!((lookups(&fake), fake.calls().len()), (vec![56, 54, 52], 4));
    // Six back is within reach.
    let (fake, st) = catalog_state(catalog, &[56]).await;
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((body["result"]["anilist_id"].as_i64(), lookups(&fake)), (Some(50), vec![55, 53, 51]));
}

#[tokio::test]
async fn the_toggle_turns_the_prequel_check_off() {
    let catalog = vec![related(21, &[("PREQUEL", 99, "TV", "ANIME")])];
    let (fake, st) = catalog_state(catalog, &[21]).await;
    let body = json!({"source": "not_planning", "roll": 0.5, "filters": {"include_unwatched_sequels": true}});
    let (_, picked) = call(&st, "POST", "/pick", Some(body)).await;
    assert_eq!((picked["result"]["anilist_id"].as_i64(), &picked["next_up_for"]), (Some(21), &Value::Null));
    assert!(lookups(&fake).is_empty());
    // It's the app's own check: AniList never sees the toggle.
    assert!(!fake.calls()[0].1.as_object().unwrap().keys().any(|k| k.to_lowercase().contains("sequel")));
}

#[tokio::test]
async fn retrying_other_pages_stops_when_the_request_budget_is_spent() {
    // 1000 titles, every one held back by a TV prequel AniList doesn't have (so no next-up).
    let fake = fake_anilist(|q, _| {
        if q.contains("Media(id: $id") {
            return (404, json!({"data": {"Media": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None);
        }
        page_reply(q, 1000, |i| related(1000 + i as i64, &[("PREQUEL", 99999, "TV", "ANIME")]))
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let body = json!({"source": "not_planning", "roll": 0.5, "size": {"lo": 1000, "hi": 1000, "shown": 0}});
    let (s, picked) = call(&st, "POST", "/pick", Some(body)).await;
    assert_eq!((s, &picked["result"], &picked["blocked"], &picked["requests"]), (200, &Value::Null, &json!(true), &json!(4)));
    let calls = fake.calls();
    let pages: Vec<usize> = calls.iter().flat_map(|(q, _)| fetched_pages(q)).collect();
    // The rolled page, one walk back (once per pick), then two more pages: four requests.
    assert_eq!((pages.len(), lookups(&fake), calls.len()), (3, vec![99999], 4), "{pages:?}");
    assert_eq!(pages.iter().collect::<std::collections::HashSet<_>>().len(), 3, "never the same page twice");
}

// ----------------------------------------------- pick: AniList's 30 a minute (notes #26) ----

#[tokio::test]
async fn a_pick_never_sends_more_than_four_requests_429_retries_included() {
    // 1000 titles, each held back by a prequel that's held back in turn, forever: a walk that never ends.
    let endless = |q: &str, v: &Value| -> Reply {
        if q.contains("Media(id: $id") {
            let id = v["id"].as_i64().unwrap();
            return (200, json!({"data": {"Media": related(id, &[("PREQUEL", id + 1, "TV", "ANIME")])}}), None);
        }
        page_reply(q, 1000, |i| related(1000 + i as i64, &[("PREQUEL", 50000 + 10 * i as i64, "TV", "ANIME")]))
    };
    for size in [Value::Null, json!({"lo": 1000, "hi": 1000, "shown": 0})] {
        let fake = fake_anilist(endless).await;
        let st = state_with(&fake);
        login(&st);
        let mut body = json!({"source": "not_planning", "roll": 0.5});
        if !size.is_null() {
            body["size"] = size.clone();
        }
        let (s, picked) = call(&st, "POST", "/pick", Some(body)).await;
        assert_eq!((s, &picked["result"], &picked["blocked"]), (200, &Value::Null, &json!(true)), "size {size}");
        assert_eq!((fake.calls().len(), picked["requests"].as_u64()), (4, Some(4)), "size {size}");
    }

    // Two 429s on page 1, then fine: the retries are two of the four, so after
    // the probes there's nothing left for another page and page 1 is the pick.
    let sent = Arc::new(Mutex::new(0));
    let counter = sent.clone();
    let fake = fake_anilist(move |q, v| {
        *counter.lock().unwrap() += 1;
        if *counter.lock().unwrap() <= 2 {
            return (429, json!({"errors": [{"message": "Too Many Requests.", "status": 429}]}), Some("0.01"));
        }
        pool_reply(1000, q, v)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let (s, picked) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((s, *sent.lock().unwrap(), picked["requests"].as_u64()), (200, 4, Some(4)));
    assert!((1000..1050).contains(&picked["result"]["anilist_id"].as_i64().unwrap()), "{picked}");

    // 429 every time: page 1 gives up after its usual three tries, and the pick fails cleanly.
    let fake = fake_anilist(|_, _| (429, json!({"errors": [{"message": "Too Many Requests.", "status": 429}]}), Some("0.01"))).await;
    let st = state_with(&fake);
    login(&st);
    let (s, _) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((s, fake.calls().len()), (502, 3));
}

#[tokio::test]
async fn a_large_pool_first_pick_reaches_a_next_up_two_entries_back() {
    // Re:Zero's shape (notes #28): every one of 1000 titles is a "3rd Season"
    // waiting on 2nd Season Part 2 (2), which waits on 2nd Season (3), which
    // waits on the 1st Season (4).
    let chain = vec![
        related(2, &[("PREQUEL", 3, "TV", "ANIME"), ("SEQUEL", 1000, "TV", "ANIME")]),
        related(3, &[("PREQUEL", 4, "TV", "ANIME"), ("SEQUEL", 2, "TV", "ANIME")]),
        related(4, &[("SEQUEL", 3, "TV", "ANIME")]),
    ];
    for (first_season, want) in [("completed", Some(3)), ("planning", None)] {
        let chain = chain.clone();
        let fake = fake_anilist(move |q, v| {
            if q.contains("Media(id: $id") {
                return catalog_reply(&chain, &[], q, v);
            }
            page_reply(q, 1000, |i| related(1000 + i as i64, &[("PREQUEL", 2, "TV", "ANIME")]))
        })
        .await;
        let st = state_with(&fake);
        login(&st);
        add(&st, 4, first_season);
        let (s, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
        assert_eq!(s, 200);
        // Page 1, the probes and the rolled page (12 of 23) leave one request:
        // one lookup of 2nd Season Part 2, which brings 2nd Season in full.
        assert_eq!((fake.calls().len(), body["requests"].as_u64(), lookups(&fake)), (4, Some(4), vec![2]), "S1 {first_season}");
        assert_eq!(body["result"]["anilist_id"].as_i64(), want, "S1 {first_season}: {body}");
        if want.is_some() {
            assert!(body["next_up_for"]["anilist_id"].as_i64().unwrap() >= 1000);
        } else {
            // The 1st Season would be three back: past what one lookup settles.
            assert_eq!(body["blocked"], json!(true));
        }
    }
}

#[tokio::test]
async fn page_one_in_hand_is_still_tried_after_the_requests_run_out() {
    // 51 titles: 1..=50 stand alone (page 1), and 99 (alone on page 2) waits
    // on a prequel AniList doesn't have.
    let mut catalog: Vec<Value> = (1..=50).map(|id| related(id, &[])).collect();
    catalog.push(related(99, &[("PREQUEL", 98, "TV", "ANIME")]));
    let pool: &'static [i64] = Box::leak((1..=50).chain([99]).collect::<Vec<i64>>().into_boxed_slice());
    let (fake, st) = catalog_state(catalog, pool).await;
    // roll 0.75 lands on page 2; its walk spends the last request.
    let (s, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.75}))).await;
    assert_eq!((s, body["requests"].as_u64(), lookups(&fake)), (200, Some(4), vec![98]));
    assert!((1..=50).contains(&body["result"]["anilist_id"].as_i64().unwrap_or(0)), "page 1 costs nothing to try: {body}");
}

// ------------------------------------ pick an anime and the friend-list queue (FR-80) ----

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pick_in_flight_holds_the_friend_list_queue_back() {
    let graph = follows(&[100, 101], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    login(&st);
    call(&st, "POST", "/friends/sync", None).await;

    // The pick's request is held: while it runs, the queue's turn does nothing.
    graph.lock().unwrap().hold_discover = true;
    let pick = tokio::spawn({
        let st = st.clone();
        async move { call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await }
    });
    wait_for(|| !st.anilist.is_quiet()).await;
    assert!(!st.anilist.is_quiet());
    let before = fake.calls().len();
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
    assert_eq!(fake.calls().len(), before);

    graph.lock().unwrap().hold_discover = false;
    let (s, picked) = pick.await.unwrap();
    assert_eq!((s, picked["requests"].as_u64()), (200, Some(1)));
    assert!((1000..1003).contains(&picked["result"]["anilist_id"].as_i64().unwrap()), "{picked}");
    // Pick done: the queue takes its turn.
    assert!(st.anilist.is_quiet());
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), Some(100));
}

#[tokio::test]
async fn a_429_during_a_pick_pauses_the_friend_list_queue() {
    let graph = follows(&[100], &[]);
    let fake = follow_anilist(graph.clone()).await;
    let st = state_with(&fake);
    login(&st);
    call(&st, "POST", "/friends/sync", None).await;
    assert!(st.anilist.is_quiet());

    // The pick's first request gets a 429; its retry, the second of its 4, gets through.
    graph.lock().unwrap().throttle_next = true;
    let (s, picked) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((s, picked["requests"].as_u64()), (200, Some(2)));
    assert!((1000..1003).contains(&picked["result"]["anilist_id"].as_i64().unwrap()), "{picked}");

    // AniList asked the whole app to slow down, so the queue stays off after the pick.
    assert!(!st.anilist.is_quiet());
    let before = fake.calls().len();
    assert_eq!(sync::friend_queue_step(&st).await.unwrap(), None);
    assert_eq!(fake.calls().len(), before);
}

// ------------------------------------------- the shared AniList limiter (FR-86) ----

/// A logged-in state whose limiter counts over `window` instead of a minute,
/// so a test sees it slide; the budget and each priority's share are the real ones.
fn state_windowed(fake: &Fake, window: Duration) -> Shared {
    let st = AppState::new(Db::open_in_memory().unwrap(), AniList::with_window(&fake.url, window), Config { client_id: "1".into() });
    login(&st);
    st
}

/// Answers every query these tests send with nothing in it: searches,
/// Discover, Pull's lists, a following page.
async fn empty_anilist() -> Fake {
    fake_anilist(|_, _| (200, json!({"data": {"Page": {"media": [], "studios": []}, "MediaListCollection": {"lists": []}}}), None)).await
}

/// One request at `al`'s priority, told apart by its search text `tag`.
fn send(al: &AniList, tag: &str) -> tokio::task::JoinHandle<()> {
    let (al, tag) = (al.clone(), tag.to_string());
    tokio::spawn(async move {
        al.search_studios(&tag).await.unwrap();
    })
}

/// Sends `n` requests one after another, `gap` apart.
async fn fill(al: &AniList, n: usize, gap: Duration) {
    for i in 0..n {
        send(al, &format!("fill{i}")).await.unwrap();
        tokio::time::sleep(gap).await;
    }
}

/// The search texts of the requests from `from` on, in the order they arrived.
fn tags(fake: &Fake, from: usize) -> Vec<String> {
    fake.calls()[from..].iter().map(|(_, v)| v["q"].as_str().unwrap_or_default().to_string()).collect()
}

/// The most requests that arrived within any `span`.
fn busiest(times: &[Instant], span: Duration) -> usize {
    let mut times = times.to_vec();
    times.sort();
    (0..times.len()).map(|i| times[i..].iter().take_while(|t| **t - times[i] < span).count()).max().unwrap_or(0)
}

#[tokio::test]
async fn the_budget_stays_under_anilists_thirty_and_each_priority_stops_at_its_share() {
    assert_eq!(limiter::ANILIST_LIMIT, 30);
    const { assert!(limiter::BUDGET < limiter::ANILIST_LIMIT, "the budget must leave AniList's limit some margin") };
    assert!(limiter::WINDOW >= Duration::from_secs(60));
    // A normal request always leaves room for one worst-case pick (FR-84).
    const { assert!(limiter::NORMAL_RESERVE >= anilist::PICK_BUDGET) };
    assert!(Priority::Interactive > Priority::Normal && Priority::Normal > Priority::Background);
    assert_eq!((Priority::Interactive.share(), Priority::Normal.share(), Priority::Background.share()), (27, 23, 19));

    // 40 at once, at each priority: exactly its share goes out within the window.
    for (priority, share) in [(Priority::Interactive, 27), (Priority::Normal, 23), (Priority::Background, 19)] {
        let fake = empty_anilist().await;
        let al = AniList::with_url(&fake.url).at(priority);
        let all: Vec<_> = (0..40).map(|i| send(&al, &format!("r{i}"))).collect();
        wait_for(|| fake.calls().len() >= share).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(fake.calls().len(), share, "{priority:?}");
        let snap = al.limiter().snapshot();
        assert_eq!((snap["used"].as_u64(), snap["remaining"].as_u64()), (Some(share as u64), Some(27 - share as u64)), "{snap}");
        all.iter().for_each(|h| h.abort());
    }
}

#[tokio::test]
async fn interactive_requests_go_ahead_of_queued_normal_and_background_ones() {
    let fake = empty_anilist().await;
    let window = Duration::from_millis(1600);
    let al = AniList::with_window(&fake.url, window);
    // A full window, sent 40 ms apart so its slots free one at a time.
    fill(&al, 27, Duration::from_millis(40)).await;
    // Background work queues first, then normal, then a click.
    let mut queued = Vec::new();
    for (priority, tag) in [(Priority::Background, "bg1"), (Priority::Background, "bg2"), (Priority::Normal, "n1"), (Priority::Normal, "n2"), (Priority::Interactive, "click")] {
        queued.push(send(&al.at(priority), tag));
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let snap = al.limiter().snapshot();
    assert_eq!(snap["queued"], json!({"interactive": 1, "normal": 2, "background": 2}), "{snap}");
    assert_eq!(fake.calls().len(), 27);
    for h in queued {
        h.await.unwrap();
    }
    assert_eq!(tags(&fake, 27), ["click", "n1", "n2", "bg1", "bg2"]);
    let times = fake.times();
    assert!(times[27] - times[0] >= window - Duration::from_millis(50), "nothing went out before the window slid");
}

#[tokio::test]
async fn raising_a_waiting_background_request_sends_it_at_once() {
    // FR-81: a comparison joining the queue's fetch raises it.
    let fake = empty_anilist().await;
    let al = AniList::with_url(&fake.url);
    fill(&al, 19, Duration::ZERO).await;
    let queue_fetch = al.at(Priority::Background);
    let waiting = send(&queue_fetch, "friend");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fake.calls().len(), 19, "no spare budget for background work");
    al.limiter().raise(queue_fetch.lane(), Priority::Interactive);
    waiting.await.unwrap();
    assert_eq!(tags(&fake, 19), ["friend"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_background_request_waits_while_higher_priority_work_is_in_flight() {
    // "slow" takes 400 ms to answer; budget is plentiful throughout.
    let fake = fake_anilist(|_, v| {
        if v["q"] == "slow" {
            tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(400)));
        }
        (200, json!({"data": {"Page": {"studios": []}}}), None)
    })
    .await;
    let al = AniList::with_url(&fake.url);
    let slow = send(&al.at(Priority::Normal), "slow");
    wait_for(|| fake.calls().len() == 1).await;
    let background = send(&al.at(Priority::Background), "bg");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fake.calls().len(), 1, "background went while a normal request was out");
    assert_eq!(al.limiter().snapshot()["queued"]["background"], json!(1));
    slow.await.unwrap();
    background.await.unwrap();
    assert_eq!(tags(&fake, 0), ["slow", "bg"]);
}

#[tokio::test]
async fn a_429_pauses_every_request_and_they_resume_highest_priority_first() {
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fake = fake_anilist(move |_, v| {
        if v["q"] == "unlucky" && first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return (429, json!({"errors": [{"message": "Too Many Requests.", "status": 429}]}), Some("0.5"));
        }
        (200, json!({"data": {"Page": {"studios": []}}}), None)
    })
    .await;
    let window = Duration::from_millis(1500);
    let al = AniList::with_window(&fake.url, window);
    // Background work is already waiting behind a normal request in flight.
    let unlucky = send(&al.at(Priority::Normal), "unlucky");
    wait_for(|| fake.calls().len() == 1).await;
    let mut queued = Vec::new();
    for (priority, tag) in [(Priority::Background, "bg"), (Priority::Normal, "normal"), (Priority::Interactive, "click")] {
        queued.push(send(&al.at(priority), tag));
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(al.limiter().snapshot()["paused_ms"].as_u64().unwrap() > 300);
    unlucky.await.unwrap();
    for h in queued {
        h.await.unwrap();
    }
    let times = fake.times();
    let order = tags(&fake, 1);
    // Nothing at all while paused; then the click first, background last
    // (and only once a window has passed since the 429, FR-80).
    assert!(times[1] - times[0] >= Duration::from_millis(480), "sent {:?} into the pause", times[1] - times[0]);
    assert_eq!(order[0], "click", "{order:?}");
    assert_eq!(order[3], "bg", "{order:?}");
    assert!(times[4] - times[0] >= window - Duration::from_millis(50));
    // The 429'd request was retried once (it's normal, not background).
    assert_eq!(order.iter().filter(|t| *t == "unlucky").count(), 1);
}

#[tokio::test]
async fn a_long_retry_after_fails_fast_for_everyone_instead_of_waiting() {
    let fake = fake_anilist(|_, v| {
        if v["q"] == "first" {
            return (429, json!({}), Some("120"));
        }
        (200, json!({"data": {"Page": {"studios": []}}}), None)
    })
    .await;
    let al = AniList::with_url(&fake.url);
    assert!(al.search_studios("first").await.unwrap_err().is_network());
    let started = Instant::now();
    // Any priority: refused at once, without sending.
    for priority in [Priority::Interactive, Priority::Normal, Priority::Background] {
        assert!(al.at(priority).search_studios("later").await.unwrap_err().is_network());
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(fake.calls().len(), 1);
    assert!(!al.is_quiet());
}

#[tokio::test]
async fn the_limiter_slows_down_when_anilist_has_counted_more_than_it_has() {
    // AniList says only 5 are left on the first answer (another client, an
    // earlier run), one fewer on each after.
    for with_headers in [true, false] {
        let seen = Arc::new(Mutex::new(0usize));
        let fake = fake_anilist_with_headers(move |_, _, _| {
            let mut n = seen.lock().unwrap();
            *n += 1;
            let headers = if with_headers {
                vec![("X-RateLimit-Limit", "30".to_string()), ("X-RateLimit-Remaining", (5usize.saturating_sub(*n - 1)).to_string())]
            } else {
                vec![]
            };
            (200, json!({"data": {"Page": {"studios": []}}}), headers)
        })
        .await;
        let window = Duration::from_millis(1200);
        let al = AniList::with_window(&fake.url, window);
        for i in 0..4 {
            al.search_studios(&format!("r{i}")).await.unwrap();
        }
        let t = fake.times();
        // 25 counted after the first answer: two more fit under 27, the
        // fourth waits for the window to slide.
        assert!(t[2] - t[0] < Duration::from_millis(400), "with_headers {with_headers}");
        if with_headers {
            assert!(t[3] - t[0] >= window - Duration::from_millis(50), "the fourth went after {:?}", t[3] - t[0]);
            assert_eq!(al.limiter().snapshot()["anilist_remaining"], json!(2));
        } else {
            assert!(t[3] - t[0] < Duration::from_millis(400));
            assert_eq!(al.limiter().snapshot()["anilist_remaining"], Value::Null);
        }
    }
}

#[tokio::test]
async fn the_push_retry_loop_stops_at_a_429_and_when_there_is_no_spare_budget() {
    // Every request is a 429: the first retry gets one, isn't retried
    // (background), and the round stops there.
    let fake = fake_anilist(|_, _| (429, json!({}), Some("0.05"))).await;
    let st = state_windowed(&fake, Duration::from_secs(1));
    let ids: Vec<i64> = (20..23).map(|anilist_id| synced_then_edited(&st, anilist_id)).collect();
    for &id in &ids {
        st.db.queue_push(id).unwrap();
    }
    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 1);
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(st.db.queued_pushes().unwrap(), ids);

    // AniList answers, but the last minute leaves background work nothing.
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let window = Duration::from_millis(1000);
    let st = state_windowed(&fake, window);
    let ids: Vec<i64> = (20..23).map(|anilist_id| synced_then_edited(&st, anilist_id)).collect();
    for &id in &ids {
        st.db.queue_push(id).unwrap();
    }
    fill(&st.anilist, 18, Duration::ZERO).await;
    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 0);
    assert_eq!(fake.calls().len(), 18);

    // Once it slides, one round retries every title, spaced, two requests each.
    tokio::time::sleep(window).await;
    let spacing = Duration::from_millis(150);
    assert_eq!(sync::retry_pushes(&st, spacing).await, 3);
    assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 3);
    assert_eq!(fake.calls().len(), 18 + 6);
    let t = fake.times();
    assert!(t[20] - t[19] >= spacing && t[22] - t[21] >= spacing, "retries {:?} and {:?} apart", t[20] - t[19], t[22] - t[21]);
    assert!(st.db.queued_pushes().unwrap().is_empty());
}

const SHELVES: [&str; 6] = ["trending", "current_season", "upcoming_season", "top_ranked", "top_ranked_movies", "popular"];

#[tokio::test]
async fn discover_shelves_are_cached_ten_minutes_so_switching_anime_and_manga_refetches_nothing() {
    assert!(api::DISCOVER_TTL >= Duration::from_secs(10 * 60));
    let fake = empty_anilist().await;
    let st = state_with(&fake);
    login(&st);
    for _ in 0..3 {
        for media_type in ["anime", "manga"] {
            for section in SHELVES {
                let (s, b) = call(&st, "GET", &format!("/discover?section={section}&media_type={media_type}"), None).await;
                assert_eq!((s, &b["count"]), (200, &json!(0)));
            }
        }
    }
    assert_eq!(fake.calls().len(), 12);
    // A feed entry stored meanwhile (60 s) doesn't evict the shelves.
    call(&st, "GET", "/feed?type=global", None).await;
    call(&st, "GET", "/discover?section=trending&media_type=anime", None).await;
    assert_eq!(fake.calls().len(), 13);
}

#[tokio::test]
async fn discover_and_pull_wait_at_normal_priority_while_a_search_goes() {
    let fake = empty_anilist().await;
    let window = Duration::from_millis(1500);
    let st = state_windowed(&fake, window);
    fill(&st.anilist, 23, Duration::ZERO).await;
    let shelf = tokio::spawn({
        let st = st.clone();
        async move { call(&st, "GET", "/discover?section=trending&media_type=anime", None).await.0 }
    });
    let pull = tokio::spawn({
        let st = st.clone();
        async move { call(&st, "POST", "/sync/pull", None).await.0 }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(st.anilist.limiter().snapshot()["queued"]["normal"], json!(2));
    let started = Instant::now();
    assert_eq!(call(&st, "GET", "/search?q=x&type=anime", None).await.0, 200);
    assert!(started.elapsed() < Duration::from_millis(500), "the search waited behind normal work");
    assert_eq!(fake.calls().len(), 24);
    assert_eq!((shelf.await.unwrap(), pull.await.unwrap()), (200, 200));
    assert!(fake.times()[24] - fake.times()[0] >= window - Duration::from_millis(50));
}

#[tokio::test]
async fn a_pick_that_cant_send_its_four_requests_now_answers_with_the_wait_and_sends_nothing() {
    let fake = fake_anilist(|q, v| pool_reply(1000, q, v)).await;
    let window = Duration::from_millis(1500);
    let st = state_windowed(&fake, window);
    fill(&st.anilist, 24, Duration::ZERO).await;

    let (s, b) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!(s, 429, "{b}");
    let wait = b["wait_ms"].as_u64().unwrap();
    assert!((1..=1500).contains(&wait), "{b}");
    assert_eq!(fake.calls().len(), 24);

    tokio::time::sleep(Duration::from_millis(wait)).await;
    let (s, b) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!(s, 200, "{b}");
    let requests = b["requests"].as_u64().unwrap();
    assert!((1..=anilist::PICK_BUDGET as u64).contains(&requests), "{b}");
    assert_eq!(fake.calls().len() as u64, 24 + requests);
    assert!(b["wait_ms"].is_u64(), "{b}");
    assert!(b["result"]["anilist_id"].is_i64(), "{b}");
}

#[tokio::test]
async fn the_debug_endpoint_reports_the_limiters_state_behind_the_login_gate() {
    let fake = empty_anilist().await;
    let st = state_with(&fake);
    assert_eq!(call(&st, "GET", "/debug/rate-limit", None).await.0, 401);
    login(&st);
    fill(&st.anilist, 3, Duration::ZERO).await;
    let (s, b) = call(&st, "GET", "/debug/rate-limit", None).await;
    assert_eq!(s, 200);
    let idle = json!({"interactive": 0, "normal": 0, "background": 0});
    assert_eq!(
        b,
        json!({"budget": 27, "window_seconds": 60.0, "used": 3, "remaining": 24, "queued": idle, "in_flight": idle,
               "paused_ms": 0, "background_paused_ms": 0, "anilist_remaining": null, "sent": 3})
    );
}

/// Everything at once, through the routes, on a window scaled down from a
/// minute: startup Pull and its friend sync, the friend-list queue, rapid
/// picks, Discover on both media types, searches, comparisons, ratings and
/// push retries. In no window does more than the budget arrive at AniList.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_whole_app_stays_within_the_budget_in_every_window_under_a_mixed_load() {
    let window = Duration::from_millis(2000);
    let scaled = move |real: Duration| real * window.as_millis() as u32 / 60_000;
    let graph = follows(&(100..130).collect::<Vec<i64>>(), &[]);
    let fake = fake_anilist_seeing_auth(move |q, v, auth| {
        if q.contains("SaveMediaListEntry") {
            return save_ok();
        }
        if q.contains("MediaList(userId: $userId, mediaId") {
            return on_list("POINT_10_DECIMAL", 1_700_000_000);
        }
        if q.contains("media(search") {
            return (200, json!({"data": {"Page": {"media": []}}}), None);
        }
        follow_reply(&graph, q, v, auth)
    })
    .await;
    let st = state_windowed(&fake, window);
    let rated: Vec<i64> = (20..23).map(|anilist_id| synced_then_edited(&st, anilist_id)).collect();
    let retried: Vec<i64> = (30..38).map(|anilist_id| synced_then_edited(&st, anilist_id)).collect();
    for &id in &retried {
        st.db.queue_push(id).unwrap();
    }

    let mut work = Vec::new();
    let spawn = |work: &mut Vec<tokio::task::JoinHandle<()>>, f: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>| work.push(tokio::spawn(f));
    // Startup: the Pull, then (from it) the friend sync.
    let s = st.clone();
    spawn(&mut work, Box::pin(async move { assert_eq!(call(&s, "POST", "/sync/pull", None).await.0, 200) }));
    let queue = tokio::spawn(sync::friend_queue_loop(st.clone(), scaled(sync::FRIEND_QUEUE_SPACING)));
    // Rapid picks: again as soon as allowed.
    let s = st.clone();
    spawn(&mut work, Box::pin(async move {
        for i in 0..20 {
            let (status, b) = call(&s, "POST", "/pick", Some(json!({"source": "not_planning", "roll": (i as f64) / 20.0}))).await;
            match status {
                200 => assert!(b["requests"].as_u64().unwrap() <= anilist::PICK_BUDGET as u64),
                429 => tokio::time::sleep(Duration::from_millis(b["wait_ms"].as_u64().unwrap())).await,
                _ => panic!("{status} {b}"),
            }
        }
    }));
    // Discover, both media types, every shelf at once, twice.
    for media_type in ["anime", "manga"] {
        for section in SHELVES {
            let s = st.clone();
            spawn(&mut work, Box::pin(async move {
                for _ in 0..2 {
                    assert_eq!(call(&s, "GET", &format!("/discover?section={section}&media_type={media_type}"), None).await.0, 200);
                }
            }));
        }
    }
    // Searches, comparisons, ratings (each pushes at once).
    for i in 0..10 {
        let s = st.clone();
        spawn(&mut work, Box::pin(async move { assert_eq!(call(&s, "GET", &format!("/search?q=s{i}&type=anime"), None).await.0, 200) }));
    }
    for id in &rated {
        let (s, id) = (st.clone(), *id);
        spawn(&mut work, Box::pin(async move {
            let scores = json!({"story": 8.0, "characters": 8.0, "animation": 8.0, "audio": 8.0, "enjoyment": 8.0});
            assert_eq!(call(&s, "PUT", &format!("/media/{id}/rating"), Some(scores)).await.0, 200);
        }));
    }
    let s = st.clone();
    spawn(&mut work, Box::pin(async move {
        // The friend sync runs at normal priority, so it can take a while here.
        while s.db.get_friends().map(|f| f.len() < 30).unwrap_or(true) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        for id in [129, 128, 127] {
            assert_eq!(call(&s, "GET", &format!("/friends/{id}/compare?media_type=anime"), None).await.0, 200);
        }
    }));
    // Push retries, round after round: background work, so it gets through
    // as the rest of the load lets it.
    let s = st.clone();
    spawn(&mut work, Box::pin(async move {
        for _ in 0..20 {
            if s.db.queued_pushes().unwrap().is_empty() {
                break;
            }
            sync::retry_pushes(&s, scaled(sync::PUSH_RETRY_SPACING)).await;
            tokio::time::sleep(window / 2).await;
        }
    }));
    for w in work {
        w.await.unwrap();
    }
    tokio::time::sleep(window).await;
    queue.abort();

    let times = fake.times();
    // Enough traffic to fill several windows, so the limit was really tested.
    assert!(times.len() >= 70, "only {} requests", times.len());
    // Counted as AniList counts them, on arrival, over the full window.
    assert!(busiest(&times, window) <= limiter::BUDGET, "busiest {}", busiest(&times, window));
    assert!(st.db.queued_pushes().unwrap().is_empty(), "every retried push went through");
    let fetched = st.db.get_friends().unwrap().iter().filter(|f| f.fetched_at.is_some()).count();
    assert!(fetched >= 3, "the friend-list queue ran too: {fetched} fetched");
}

// ---------------------------------------------- advanced scores (pull) ----

/// A MediaListCollection reply whose owner has advanced scoring on (or off)
/// for both lists with AniList's default categories, in `format`.
fn collection_with(entries: Vec<Value>, format: &str, enabled: bool) -> Value {
    let list = json!({"advancedScoring": DEFAULT_CATEGORIES, "advancedScoringEnabled": enabled});
    json!({"data": {"MediaListCollection": {
        "user": {"mediaListOptions": {"scoreFormat": format, "animeList": list, "mangaList": list}},
        "lists": [{"entries": entries}]}}})
}

fn advanced_node(anilist_id: i64, al_type: &str, updated_at: i64, score: f64, advanced: Value) -> Value {
    let mut node = list_node(anilist_id, al_type, updated_at, score);
    node["advancedScores"] = advanced;
    node
}

fn criteria_of(st: &Shared, anilist_id: i64) -> (Vec<f64>, f64, String) {
    let r = st.db.get_media_by_anilist_id(anilist_id).unwrap().unwrap().rating.unwrap();
    (vec![r.story, r.characters, r.animation.unwrap(), r.audio, r.enjoyment], r.overall, r.source)
}

#[tokio::test]
async fn pull_fills_criteria_from_advanced_scores_mapped_by_name() {
    let fake = fake_anilist(|q, v| {
        assert!(q.contains("advancedScores") && q.contains("advancedScoring"), "{q}");
        let ts = 1_700_000_000;
        match v["type"].as_str() {
            Some("ANIME") => (200, collection_with(vec![
                // The Promised Neverland, POINT_100: Visuals -> Animation.
                advanced_node(1, "ANIME", ts, 7.9, json!({"Story": 85, "Characters": 80, "Visuals": 80, "Audio": 70, "Enjoyment": 80})),
                // Enjoyment unscored: no complete set, so copied from the overall.
                advanced_node(2, "ANIME", ts, 7.0, json!({"Story": 85, "Characters": 80, "Visuals": 80, "Audio": 70, "Enjoyment": 0})),
                // No advanced scores at all.
                list_node(3, "ANIME", ts, 6.0),
            ], "POINT_100", true), None),
            // Manga: Visuals -> Art, Audio and unknown categories ignored.
            _ => (200, collection_with(vec![
                advanced_node(4, "MANGA", ts, 8.7, json!({"Story": 90, "Characters": 85, "Visuals": 75, "Audio": 30, "Enjoyment": 95, "Pacing": 10})),
            ], "POINT_100", true), None),
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let out = sync::pull(&st).await.unwrap();
    assert_eq!(out["imported"], 4);

    assert_eq!(criteria_of(&st, 1), (vec![8.5, 8.0, 8.0, 7.0, 8.0], 7.9, "app".into()));
    assert_eq!(criteria_of(&st, 2), (vec![7.0; 5], 7.0, "anilist".into()));
    assert_eq!(criteria_of(&st, 3), (vec![6.0; 5], 6.0, "anilist".into()));
    // AniList's own overall, not the criteria's 8.6.
    assert_eq!(criteria_of(&st, 4), (vec![9.0, 8.5, 7.5, 0.0, 9.5], 8.7, "app".into()));
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
}

/// A real account (FirstAyd's) renamed Audio to "Sound/Music". All or
/// nothing, one unknown name used to leave every title AniList-only, so This
/// or That had no rounds and the wrap was empty.
#[tokio::test]
async fn pull_reads_renamed_categories_and_review_and_wrap_date_them_by_finish_date() {
    let fake = fake_anilist(|_, v| {
        let ts = 1_700_000_000;
        let cats = json!(["Story", "Characters", "Visuals", "Sound/Music", "Enjoyment"]);
        let list = json!({"advancedScoring": cats, "advancedScoringEnabled": true});
        let mut node = match v["type"].as_str() {
            Some("ANIME") => advanced_node(1, "ANIME", ts, 8.5, json!({"Story": 9, "Characters": 8, "Visuals": 9, "Sound/Music": 8, "Enjoyment": 8.5})),
            _ => return (200, json!({"data": {"MediaListCollection": {"user": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL", "animeList": list, "mangaList": list}}, "lists": []}}}), None),
        };
        node["status"] = json!("COMPLETED");
        node["completedAt"] = json!({"year": 2024, "month": 3, "day": 9});
        (200, json!({"data": {"MediaListCollection": {
            "user": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL", "animeList": list, "mangaList": list}},
            "lists": [{"entries": [node]}]}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    assert_eq!(criteria_of(&st, 1), (vec![9.0, 8.0, 9.0, 8.0, 8.5], 8.5, "app".into()));
    let m = st.db.get_media_by_anilist_id(1).unwrap().unwrap();
    assert!(myanimerank_lib::duel::eligible(&m), "This or That can use it");

    // Pulled, not rated here: the wrap puts it in the year it was finished.
    let w = st.db.get_wrap(2024, None, &[]).unwrap();
    assert_eq!(w["total"], 1, "{w}");
    assert_eq!(w["top"]["no1"]["media_id"], m.id);
    let now = chrono::Datelike::year(&chrono::Local::now());
    assert_eq!(st.db.get_wrap(now, None, &[]).unwrap()["total"], 0);
    // Year in Review dates it the same way, and offers 2024, so the page,
    // its year chips and its wrap agree.
    let review = st.db.get_year_review(2024, now).unwrap();
    assert_eq!(review["total"], 1, "{review}");
    assert_eq!(review["by_month"][2], 1, "finished in March");
    assert_eq!(review["years"], json!([now, 2024]));
    assert_eq!(st.db.get_year_review(now, now).unwrap()["total"], 0);

    // Only the year is known: it counts in that year, in no month, however
    // late AniList's entry was last updated.
    st.db.set_dates(m.id, &db::ListDates { started_at: None, completed_at: Some("2019".into()) }).unwrap();
    let review = st.db.get_year_review(2019, now).unwrap();
    assert_eq!(review["total"], 1, "{review}");
    assert_eq!(review["by_month"], json!(vec![0; 12]));
    assert_eq!(review["years"], json!([now, 2019]));
    assert_eq!(st.db.get_wrap(2019, None, &[]).unwrap()["total"], 1);
    st.db.set_dates(m.id, &db::ListDates { started_at: None, completed_at: Some("2024-03".into()) }).unwrap();
    assert_eq!(st.db.get_year_review(2024, now).unwrap()["by_month"][2], 1);

    // Rated here afterwards: dated by that rating again.
    st.db.upsert_rating(m.id, &Scores { story: 7.0, characters: 7.0, animation: 7.0, audio: 7.0, enjoyment: 7.0 }).unwrap();
    assert_eq!(st.db.get_wrap(2024, None, &[]).unwrap()["total"], 0);
    assert_eq!(st.db.get_wrap(now, None, &[]).unwrap()["total"], 1);
    assert_eq!(st.db.get_year_review(now, now).unwrap()["total"], 1);
    assert_eq!(st.db.get_year_review(now, now).unwrap()["years"], json!([now]));
}

#[tokio::test]
async fn pull_ignores_advanced_scores_when_advanced_scoring_is_off() {
    let fake = fake_anilist(|_, v| {
        let node = advanced_node(1, "ANIME", 1_700_000_000, 7.9, json!({"Story": 8.5, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 8}));
        (200, collection_with(if v["type"] == "ANIME" { vec![node] } else { vec![] }, "POINT_10_DECIMAL", false), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    assert_eq!(criteria_of(&st, 1), (vec![8.0; 5], 7.9, "anilist".into()));
}

#[test]
fn advanced_scores_read_back_by_name_and_format() {
    use myanimerank_lib::scoring::{criteria_from_advanced, AdvancedScoring, ListOptions};
    let options = |format: &str| ListOptions {
        score_format: Some(format.into()),
        anime: AdvancedScoring { enabled: true, categories: vec![] },
        manga: AdvancedScoring { enabled: true, categories: vec![] },
    };
    let raw = |pairs: &[(&str, f64)]| pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect();
    // POINT_10_DECIMAL kept exactly, never snapped (7.3 stays 7.3).
    let anime = raw(&[("story", 8.5), ("Characters", 8.0), ("Visuals", 7.3), ("Audio", 7.0), ("Enjoyment", 8.0)]);
    let c = criteria_from_advanced("anime", &anime, &options("POINT_10_DECIMAL")).unwrap();
    assert_eq!((c.story, c.characters, c.animation, c.audio, c.enjoyment), (8.5, 8.0, 7.3, 7.0, 8.0));
    // POINT_100: 83 -> 8.3, 77 -> 7.7.
    let hundred = raw(&[("Story", 83.0), ("Characters", 77.0), ("Visuals", 80.0), ("Audio", 70.0), ("Enjoyment", 85.0)]);
    let c = criteria_from_advanced("anime", &hundred, &options("POINT_100")).unwrap();
    assert_eq!((c.story, c.characters, c.animation, c.audio, c.enjoyment), (8.3, 7.7, 8.0, 7.0, 8.5));
    // Manga's Art can be named Art.
    let manga = raw(&[("Story", 9.0), ("Characters", 8.5), ("Art", 7.5), ("Enjoyment", 9.5)]);
    let c = criteria_from_advanced("manga", &manga, &options("POINT_10_DECIMAL")).unwrap();
    assert_eq!((c.animation, c.audio), (7.5, 0.0));
    // Anime with no Audio category: incomplete.
    assert!(criteria_from_advanced("anime", &manga, &options("POINT_10_DECIMAL")).is_none());
    // Formats without advanced scoring read nothing.
    assert!(criteria_from_advanced("anime", &anime, &options("POINT_10")).is_none());
}

#[tokio::test]
async fn copied_criteria_from_a_pull_are_never_pushed_as_advanced_scores() {
    let fake = fake_anilist(|q, v| {
        if q.contains("MediaListCollection") {
            let node = list_node(9, "ANIME", 1_700_000_000, 8.0);
            (200, collection_with(if v["type"] == "ANIME" { vec![node] } else { vec![] }, "POINT_10_DECIMAL", true), None)
        } else if q.contains("MediaList(userId") {
            on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), true, json!({"Story": 9.5}))
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    let id = st.db.get_media_by_anilist_id(9).unwrap().unwrap().id;
    assert_eq!(criteria_of(&st, 9).2, "anilist");
    let (s, _) = call(&st, "PUT", &format!("/media/{id}/progress"), Some(json!({"progress": 4}))).await;
    assert_eq!(s, 200);
    wait_for(|| !fake.calls_containing("SaveMediaListEntry").is_empty()).await;
    let save = &fake.calls_containing("SaveMediaListEntry")[0];
    assert_eq!(save["score"], json!(8.0));
    assert!(save.get("advancedScores").is_none(), "{save}");
}

/// A library title rated in the app with `s`, synced just now.
fn rated_locally(st: &Shared, anilist_id: i64, s: Scores) -> i64 {
    let id = st.db.insert_or_update_media(&fields(anilist_id, "anime"), Some("completed")).unwrap();
    st.db.set_anilist_list_entry_id(id, 1000 + anilist_id).unwrap();
    st.db.upsert_rating(id, &s).unwrap();
    st.db.set_last_synced(id, &chrono::Utc::now().to_rfc3339()).unwrap();
    id
}

#[tokio::test]
async fn backfill_replaces_copied_criteria_and_asks_about_real_ones_that_differ() {
    let later = chrono::Utc::now().timestamp() + 3600;
    let neverland_al = json!({"Story": 9, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 7.5});
    let same = json!({"Story": 8.5, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 8});
    let (a, b) = (neverland_al.clone(), same.clone());
    let fake = fake_anilist(move |q, v| {
        if q.contains("MediaListCollection") {
            let old = 1_700_000_000;
            let entries = if v["type"] == "ANIME" {
                vec![
                    advanced_node(1, "ANIME", old, 7.5, b.clone()),   // copied locally
                    advanced_node(2, "ANIME", old, 7.9, b.clone()),   // real, the same
                    advanced_node(3, "ANIME", old, 7.9, a.clone()),   // real, differs
                    advanced_node(4, "ANIME", later, 7.9, a.clone()), // real, differs, and AniList changed since
                ]
            } else {
                vec![]
            };
            (200, collection_with(entries, "POINT_10_DECIMAL", true), None)
        } else if q.contains("MediaList(userId") {
            on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), true, a.clone())
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    st.db.import_remote_entry(&fields(1, "anime"), 1001, "completed", 12, 0, &Default::default(), Some(7.5), None, "2026-01-01T00:00:00+00:00").unwrap();
    rated_locally(&st, 2, neverland());
    let three = rated_locally(&st, 3, neverland());
    let four = rated_locally(&st, 4, neverland());

    let out = sync::pull(&st).await.unwrap();
    // Copied values replaced by AniList's real ones, next to its own overall.
    assert_eq!(criteria_of(&st, 1), (vec![8.5, 8.0, 8.0, 7.0, 8.0], 7.5, "app".into()));
    // Real local criteria never change in the backfill, on either side.
    for n in [2, 3, 4] {
        assert_eq!(criteria_of(&st, n), (vec![8.5, 8.0, 8.0, 7.0, 8.0], 7.9, "app".into()), "{n}");
    }
    // #4's status/progress change still applies; only its rating waits.
    assert_eq!(st.db.get_media_by_anilist_id(4).unwrap().unwrap().progress, 3);
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
    let expected = |id: i64, n: i64| json!({"media_id": id, "title": format!("Title {n}"), "title_english": null, "media_type": "anime",
        "criteria": [{"criterion": "story", "local": 8.5, "anilist": 9.0}, {"criterion": "enjoyment", "local": 8.0, "anilist": 7.5}]});
    assert_eq!(out["criteria_conflicts"], json!([expected(three, 3), expected(four, 4)]));
    let (s, b) = call(&st, "GET", "/sync/criteria-conflicts", None).await;
    assert_eq!((s, b["criteria_conflicts"].as_array().unwrap().len()), (200, 2));

    // One-time: a second pull asks nothing new, and the open ones stay open.
    let again = sync::pull(&st).await.unwrap();
    assert_eq!(again["criteria_conflicts"].as_array().unwrap().len(), 2);

    // Use AniList's: taken locally, nothing pushed.
    let (s, b) = call(&st, "POST", &format!("/sync/criteria-conflicts/{three}"), Some(json!({"winner": "anilist"}))).await;
    assert_eq!((s, b), (200, json!({"pushed": false})));
    assert_eq!(criteria_of(&st, 3), (vec![9.0, 8.0, 8.0, 7.0, 7.5], 7.9, "app".into()));
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
    // Score history: the import and the backfill were AniList's (Pull); the
    // pick was the user's (Conflict), and nothing was recorded while asking.
    let one = st.db.get_media_by_anilist_id(1).unwrap().unwrap().id;
    assert_eq!(history_causes(&st, one), ["pull", "pull"]);
    assert_eq!(history_causes(&st, three), ["rating", "conflict"]);
    assert_eq!(history_causes(&st, four), ["rating"]);

    // Keep mine: pushed to AniList as advanced scores.
    let (s, b) = call(&st, "POST", &format!("/sync/criteria-conflicts/{four}"), Some(json!({"winner": "local"}))).await;
    assert_eq!((s, b), (200, json!({"pushed": true})));
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0]["advancedScores"], json!([8.5, 8.0, 8.0, 7.0, 8.0]));
    assert_eq!(criteria_of(&st, 4).0, vec![8.5, 8.0, 8.0, 7.0, 8.0]);

    let (_, b) = call(&st, "GET", "/sync/criteria-conflicts", None).await;
    assert_eq!(b, json!({"criteria_conflicts": []}));
    let (s, _) = call(&st, "POST", &format!("/sync/criteria-conflicts/{four}"), Some(json!({"winner": "local"}))).await;
    assert_eq!(s, 404);
}

#[tokio::test]
async fn criteria_changed_only_on_anilist_since_they_last_agreed_are_taken() {
    let later = chrono::Utc::now().timestamp() + 3600;
    let fake = fake_anilist(move |_, v| {
        let node = advanced_node(5, "ANIME", later, 8.0, json!({"Story": 9, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 8}));
        (200, collection_with(if v["type"] == "ANIME" { vec![node] } else { vec![] }, "POINT_10_DECIMAL", true), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    // Both sides agreed on these (say, pushed by this app); AniList's Story
    // has changed since, this app's criteria haven't.
    let id = rated_locally(&st, 5, neverland());
    st.db.set_criteria_synced(id, &neverland()).unwrap();
    let out = sync::pull(&st).await.unwrap();
    assert_eq!(out["criteria_conflicts"], json!([]));
    assert_eq!(criteria_of(&st, 5), (vec![9.0, 8.0, 8.0, 7.0, 8.0], 8.0, "app".into()));
}

#[tokio::test]
async fn the_stepper_gets_real_criteria_and_knows_copied_ones() {
    let st = offline_state().await;
    login(&st);
    let real = rated_locally(&st, 1, neverland());
    let copied = st.db.import_remote_entry(&fields(2, "anime"), 1002, "completed", 12, 0, &Default::default(), Some(7.8), None, "2026-01-01T00:00:00+00:00").unwrap();
    let (_, b) = call(&st, "GET", &format!("/media/{real}"), None).await;
    let r = &b["rating"];
    assert_eq!(
        (r["story"].clone(), r["characters"].clone(), r["animation"].clone(), r["audio"].clone(), r["enjoyment"].clone(), r["source"].clone()),
        (json!(8.5), json!(8.0), json!(8.0), json!(7.0), json!(8.0), json!("app"))
    );
    let (_, b) = call(&st, "GET", &format!("/media/{copied}"), None).await;
    assert_eq!((b["rating"]["story"].clone(), b["rating"]["overall"].clone(), b["rating"]["source"].clone()), (json!(8.0), json!(7.8), json!("anilist")));
    let (_, lib) = call(&st, "GET", "/library", None).await;
    let sources: Vec<Value> = lib["results"].as_array().unwrap().iter().map(|m| m["rating"]["source"].clone()).collect();
    assert!(sources.contains(&json!("anilist")) && sources.contains(&json!("app")), "{sources:?}");
}

#[tokio::test]
async fn pulled_exact_scores_survive_an_untouched_save_and_snap_only_when_moved() {
    let fake = fake_anilist(|q, v| {
        if q.contains("MediaListCollection") {
            let node = advanced_node(1, "ANIME", 1_700_000_000, 7.9, json!({"Story": 83, "Characters": 77, "Visuals": 80, "Audio": 70, "Enjoyment": 85}));
            (200, collection_with(if v["type"] == "ANIME" { vec![node] } else { vec![] }, "POINT_100", true), None)
        } else {
            (500, json!({}), None) // the background push after a save; not what this test checks
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    // (8.3 + 7.7 + 8 + 7 + 8.5) / 5 = 7.9
    assert_eq!(criteria_of(&st, 1), (vec![8.3, 7.7, 8.0, 7.0, 8.5], 7.9, "app".into()));
    let id = st.db.get_media_by_anilist_id(1).unwrap().unwrap().id;
    let path = format!("/media/{id}/rating");

    // Saved untouched: every exact value stays as it was.
    let untouched = json!({"story": 8.3, "characters": 7.7, "animation": 8.0, "audio": 7.0, "enjoyment": 8.5});
    let (s, b) = call(&st, "PUT", &path, Some(untouched)).await;
    assert_eq!((s, b["overall"].clone()), (200, json!(7.9)));
    assert_eq!(criteria_of(&st, 1).0, vec![8.3, 7.7, 8.0, 7.0, 8.5]);

    // Story moved (to the 0.5 grid), the rest untouched.
    let moved = json!({"story": 8.5, "characters": 7.7, "animation": 8.0, "audio": 7.0, "enjoyment": 8.5});
    assert_eq!(call(&st, "PUT", &path, Some(moved)).await.0, 200);
    assert_eq!(criteria_of(&st, 1).0, vec![8.5, 7.7, 8.0, 7.0, 8.5]);

    // An off-grid value that isn't the stored one is still refused.
    let invented = json!({"story": 8.4, "characters": 7.7, "animation": 8.0, "audio": 7.0, "enjoyment": 8.5});
    assert_eq!(call(&st, "PUT", &path, Some(invented)).await.0, 422);
    // ...including the old exact 8.3, now that Story is 8.5.
    let back = json!({"story": 8.3, "characters": 7.7, "animation": 8.0, "audio": 7.0, "enjoyment": 8.5});
    assert_eq!(call(&st, "PUT", &path, Some(back)).await.0, 422);
}

#[tokio::test]
async fn a_difference_that_is_only_snapping_is_never_a_conflict() {
    // Local 8.5 / 8.0 rated here; AniList 8.3 / 7.8 snap to the same.
    let fake = fake_anilist(|_, v| {
        let node = advanced_node(2, "ANIME", 1_700_000_000, 7.9, json!({"Story": 8.3, "Characters": 7.8, "Visuals": 8, "Audio": 7, "Enjoyment": 8}));
        (200, collection_with(if v["type"] == "ANIME" { vec![node] } else { vec![] }, "POINT_10_DECIMAL", true), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    rated_locally(&st, 2, neverland());
    let out = sync::pull(&st).await.unwrap();
    assert_eq!(out["criteria_conflicts"], json!([]));
    // Nothing changes locally either.
    assert_eq!(criteria_of(&st, 2), (vec![8.5, 8.0, 8.0, 7.0, 8.0], 7.9, "app".into()));
}

#[test]
fn an_advanced_score_of_zero_is_unscored_never_raised_to_one() {
    use myanimerank_lib::scoring::{criteria_from_advanced, AdvancedScoring, ListOptions};
    let options = |format: &str| ListOptions {
        score_format: Some(format.into()),
        anime: AdvancedScoring { enabled: true, categories: vec![] },
        manga: AdvancedScoring { enabled: true, categories: vec![] },
    };
    let set = |enjoyment: f64, scale: f64| -> std::collections::BTreeMap<String, f64> {
        [("Story", 8.5), ("Characters", 8.0), ("Visuals", 8.0), ("Audio", 7.0), ("Enjoyment", enjoyment)]
            .iter()
            .map(|(k, v)| (k.to_string(), if *k == "Enjoyment" { *v } else { v * scale }))
            .collect()
    };
    // 0 means "not scored" in both formats: no complete set, so None (the
    // title keeps copied criteria), never a criterion of 1.0.
    assert!(criteria_from_advanced("anime", &set(0.0, 1.0), &options("POINT_10_DECIMAL")).is_none());
    assert!(criteria_from_advanced("anime", &set(0.0, 10.0), &options("POINT_100")).is_none());
    // A real score below the app's scale is not 0: it is raised to 1.0.
    let c = criteria_from_advanced("anime", &set(0.4, 1.0), &options("POINT_10_DECIMAL")).unwrap();
    assert_eq!(c.enjoyment, 1.0);
    let c = criteria_from_advanced("anime", &set(4.0, 10.0), &options("POINT_100")).unwrap();
    assert_eq!(c.enjoyment, 1.0);
}

// ------------------------------- ratings saved before advanced scores ----

/// The Promised Neverland's AniList entry: overall 7.9, advanced scores
/// with Enjoyment 7.5 (or none), last changed at `updated_at`.
fn neverland_on_anilist(updated_at: i64, advanced: Value) -> Value {
    collection_with(vec![advanced_node(101, "ANIME", updated_at, 7.9, advanced)], "POINT_10_DECIMAL", true)
}

fn anilist_enjoyment_7_5() -> Value {
    json!({"Story": 8.5, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 7.5})
}

#[tokio::test]
async fn a_stepper_rating_from_an_old_build_that_differs_from_anilist_is_asked_about_never_taken() {
    // Whether AniList's entry looks older or newer than the last sync
    // (a push, a progress edit, clock skew) must not matter.
    for offset in [-3600_i64, 3600] {
        let reply = Arc::new(Mutex::new(neverland_on_anilist(1_700_000_000, Value::Null)));
        let r = reply.clone();
        let fake = fake_anilist(move |q, v| {
            if q.contains("MediaListCollection") && v["type"] == "ANIME" {
                (200, r.lock().unwrap().clone(), None)
            } else if q.contains("MediaListCollection") {
                (200, collection_with(vec![], "POINT_10_DECIMAL", true), None)
            } else {
                save_ok()
            }
        })
        .await;
        let st = state_with(&fake);
        login(&st);

        // The old build's history: a pull that read no advanced scores
        // imported the title with copied criteria; then it was rated in
        // the stepper and that rating was pushed (overall only).
        sync::pull(&st).await.unwrap();
        let id = st.db.get_media_by_anilist_id(101).unwrap().unwrap().id;
        assert_eq!(criteria_of(&st, 101).2, "anilist");
        let (s, _) = call(&st, "PUT", &format!("/media/{id}/rating"), Some(json!({"story": 8.5, "characters": 8.0, "animation": 8.0, "audio": 7.0, "enjoyment": 8.0}))).await;
        assert_eq!(s, 200);
        wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
        let synced = chrono::Utc::now();
        st.db.set_last_synced(id, &synced.to_rfc3339()).unwrap();
        assert_eq!(st.db.get_criteria_synced(id).unwrap(), None, "the old build never compared criteria");
        let saves_before = fake.calls_containing("SaveMediaListEntry").len();

        // This build's pull sees AniList's Enjoyment 7.5.
        *reply.lock().unwrap() = neverland_on_anilist(synced.timestamp() + offset, anilist_enjoyment_7_5());
        let out = sync::pull(&st).await.unwrap();
        assert_eq!(criteria_of(&st, 101), (vec![8.5, 8.0, 8.0, 7.0, 8.0], 7.9, "app".into()), "offset {offset}");
        assert_eq!(
            out["criteria_conflicts"],
            json!([{"media_id": id, "title": "Title 101", "title_english": null, "media_type": "anime",
                "criteria": [{"criterion": "enjoyment", "local": 8.0, "anilist": 7.5}]}]),
            "offset {offset}"
        );
        // Asked again on every pull until answered, never taken meanwhile.
        let again = sync::pull(&st).await.unwrap();
        assert_eq!(again["criteria_conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(criteria_of(&st, 101).0[4], 8.0);
        // And nothing was written to AniList by any of these pulls.
        assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), saves_before);
    }
}

#[tokio::test]
async fn a_rating_from_before_the_copied_marker_existed_counts_as_real() {
    // A library file older than rating.source: the one-time classification
    // marks only all-equal criteria (how Pull copied them) as copied.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    {
        drop(Db::open(&path).unwrap()); // today's media table, then the old rating table
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "DROP TABLE rating;
             CREATE TABLE rating (media_id INTEGER PRIMARY KEY REFERENCES media(id), story REAL NOT NULL,
                characters REAL NOT NULL, animation REAL, audio REAL NOT NULL DEFAULT 0.0,
                enjoyment REAL NOT NULL, overall REAL NOT NULL, updated_at TEXT NOT NULL);
             INSERT INTO media (id, anilist_id, media_type, title, genres, tags, producers, status, progress, anilist_list_entry_id, updated_at, last_synced_at)
                VALUES (1, 101, 'anime', 'The Promised Neverland', '[]', '[]', '[]', 'completed', 12, 1101,
                        '2026-10-01T00:00:00+00:00', '2026-10-01T00:00:00+00:00'),
                       (2, 102, 'anime', 'Copied', '[]', '[]', '[]', 'completed', 12, 1102,
                        '2026-10-01T00:00:00+00:00', '2026-10-01T00:00:00+00:00');
             INSERT INTO rating VALUES (1, 8.5, 8.0, 8.0, 7.0, 8.0, 7.9, '2026-10-01T00:00:00+00:00');
             INSERT INTO rating VALUES (2, 8.0, 8.0, 8.0, 8.0, 8.0, 7.8, '2026-10-01T00:00:00+00:00');",
        )
        .unwrap();
    }
    let fake = fake_anilist(|_, v| {
        let entries = if v["type"] == "ANIME" {
            vec![
                advanced_node(101, "ANIME", 1_800_000_000, 7.9, anilist_enjoyment_7_5()),
                advanced_node(102, "ANIME", 1_800_000_000, 7.8, json!({"Story": 7.5, "Characters": 8, "Visuals": 8, "Audio": 7.5, "Enjoyment": 8})),
            ]
        } else {
            vec![]
        };
        (200, collection_with(entries, "POINT_10_DECIMAL", true), None)
    })
    .await;
    let st = AppState::new(Db::open(&path).unwrap(), AniList::with_url(&fake.url), Config { client_id: "1".into() });
    login(&st);
    assert_eq!(criteria_of(&st, 101).2, "app");
    assert_eq!(criteria_of(&st, 102).2, "anilist");

    let out = sync::pull(&st).await.unwrap();
    // The real one is asked about and kept; the copied one is replaced.
    assert_eq!(criteria_of(&st, 101), (vec![8.5, 8.0, 8.0, 7.0, 8.0], 7.9, "app".into()));
    assert_eq!(out["criteria_conflicts"].as_array().unwrap().iter().map(|c| c["media_id"].clone()).collect::<Vec<_>>(), vec![json!(1)]);
    assert_eq!(criteria_of(&st, 102), (vec![7.5, 8.0, 8.0, 7.5, 8.0], 7.8, "app".into()));
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
}

#[tokio::test]
async fn criteria_changed_only_here_since_they_last_agreed_stay_and_push() {
    // Agreed on Enjoyment 7.5 (taken from AniList); since then rated 8.0
    // here, and AniList still has 7.5: not a conflict, nothing taken.
    let later = chrono::Utc::now().timestamp() + 3600;
    let fake = fake_anilist(move |_, v| {
        let entries = if v["type"] == "ANIME" { vec![advanced_node(101, "ANIME", later, 7.8, anilist_enjoyment_7_5())] } else { vec![] };
        (200, collection_with(entries, "POINT_10_DECIMAL", true), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = rated_locally(&st, 101, neverland());
    st.db.set_criteria_synced(id, &Scores { enjoyment: 7.5, ..neverland() }).unwrap();
    let out = sync::pull(&st).await.unwrap();
    assert_eq!(out["criteria_conflicts"], json!([]));
    // Criteria and overall stay this app's, even though AniList's entry is newer.
    assert_eq!(criteria_of(&st, 101), (vec![8.5, 8.0, 8.0, 7.0, 8.0], 7.9, "app".into()));
}


// ------------------------------------------------------- rate series (FR-44, FR-69) ----

/// A Media node as the series walk asks for it. `date` is (year, month, day);
/// `edges` are (relationType, related id, its type).
fn series_node(id: i64, al_type: &str, format: &str, date: (Option<i64>, Option<i64>, Option<i64>), edges: &[(&str, i64, &str)]) -> Value {
    let edges: Vec<Value> = edges.iter().map(|(rel, rid, t)| json!({"relationType": rel, "node": {"id": rid, "type": t}})).collect();
    json!({
        "id": id, "type": al_type, "format": format,
        "title": {"romaji": format!("Title {id}"), "english": null, "native": null},
        "coverImage": {"large": null},
        "startDate": {"year": date.0, "month": date.1, "day": date.2},
        "relations": {"edges": edges},
    })
}

/// An anime released on the first of `month`, 2020.
fn anime_in(id: i64, month: i64, edges: &[(&str, i64, &str)]) -> Value {
    series_node(id, "ANIME", "TV", (Some(2020), Some(month), Some(1)), edges)
}

/// `n` anime in a line, 1 to `n`, each the SEQUEL of the one before.
fn anime_line(n: i64) -> Vec<Value> {
    (1..=n)
        .map(|id| {
            let mut edges = vec![];
            if id > 1 {
                edges.push(("PREQUEL", id - 1, "ANIME"));
            }
            if id < n {
                edges.push(("SEQUEL", id + 1, "ANIME"));
            }
            anime_in(id, id, &edges)
        })
        .collect()
}

/// AniList over a fixed `catalog`: `Media(id:)` finds an entry and brings its
/// related entries in full, whose own related entries come without their
/// relations, or 404s like AniList does.
fn series_reply(catalog: &[Value], q: &str, v: &Value) -> Reply {
    assert!(q.contains("Media(id: $id"), "unexpected query: {q}");
    let Some(found) = catalog.iter().find(|m| m["id"] == v["id"]) else {
        return (404, json!({"data": {"Media": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None);
    };
    let bare = |id: &Value| {
        catalog.iter().find(|c| &c["id"] == id).map(|c| {
            let mut c = c.clone();
            c.as_object_mut().unwrap().remove("relations");
            c
        })
    };
    let mut found = found.clone();
    for edge in found["relations"]["edges"].as_array_mut().unwrap() {
        if let Some(full) = catalog.iter().find(|c| c["id"] == edge["node"]["id"]) {
            let mut full = full.clone();
            for inner in full["relations"]["edges"].as_array_mut().unwrap() {
                if let Some(b) = bare(&inner["node"]["id"]) {
                    inner["node"] = b;
                }
            }
            edge["node"] = full;
        }
    }
    (200, json!({"data": {"Media": found}}), None)
}

/// A logged-in app over `catalog`, with each of `library` imported as its
/// catalog `type` says. Returns the rows' local ids, in `library`'s order.
async fn series_state(catalog: Vec<Value>, library: &[i64]) -> (Fake, Shared, Vec<i64>) {
    let types: Vec<(i64, String)> = catalog.iter().map(|m| (m["id"].as_i64().unwrap(), m["type"].as_str().unwrap().to_lowercase())).collect();
    let fake = fake_anilist(move |q, v| series_reply(&catalog, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let rows = library
        .iter()
        .map(|id| {
            let media_type = &types.iter().find(|(i, _)| i == id).unwrap().1;
            st.db.insert_or_update_media(&fields(*id, media_type), Some("completed")).unwrap()
        })
        .collect();
    (fake, st, rows)
}

async fn series(st: &Shared, media_id: i64) -> Value {
    let (status, body) = call(st, "GET", &format!("/media/{media_id}/series"), None).await;
    assert_eq!(status, 200, "{body}");
    body
}

fn entry_ids(series: &Value) -> Vec<i64> {
    series["entries"].as_array().unwrap().iter().map(|e| e["anilist_id"].as_i64().unwrap()).collect()
}

/// The chain must be `want`, complete, from every library row in `rows`.
async fn assert_chain_from_every_start(st: &Shared, rows: &[i64], want: &[i64]) {
    for row in rows {
        let s = series(st, *row).await;
        assert_eq!(entry_ids(&s), want, "starting from row {row}");
        assert_eq!(s["partial"], json!(false));
    }
}

#[tokio::test]
async fn series_is_the_same_ids_in_the_same_order_from_every_start() {
    let (_fake, st, rows) = series_state(anime_line(4), &[1, 2, 3, 4]).await;
    assert_chain_from_every_start(&st, &rows, &[1, 2, 3, 4]).await;
}

#[tokio::test]
async fn series_follows_both_sides_of_a_fork_that_rejoins() {
    // The Demon Slayer shape: the same arc as a movie and as a TV cut, each
    // between the same two seasons.
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("SEQUEL", 3, "ANIME")]),
        series_node(2, "ANIME", "MOVIE", (Some(2020), Some(2), Some(1)), &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        anime_in(3, 3, &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        anime_in(4, 4, &[("PREQUEL", 3, "ANIME"), ("PREQUEL", 2, "ANIME")]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[1, 2, 3, 4]).await;
    assert_chain_from_every_start(&st, &rows, &[1, 2, 3, 4]).await;
}

#[tokio::test]
async fn series_keeps_an_entry_one_side_of_a_fork_skips() {
    // The Saiki K. shape: the last entry also lists the entry before the
    // special as a prequel, so one path back from it misses the special.
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 3, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        series_node(3, "ANIME", "SPECIAL", (Some(2020), Some(3), Some(1)), &[("PREQUEL", 2, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        series_node(4, "ANIME", "ONA", (Some(2020), Some(4), Some(1)), &[("PREQUEL", 2, "ANIME"), ("PREQUEL", 3, "ANIME")]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[1, 2, 3, 4]).await;
    assert_chain_from_every_start(&st, &rows, &[1, 2, 3, 4]).await;
}

#[tokio::test]
async fn series_entry_shape_with_a_first_entry_not_in_the_library() {
    let catalog = vec![
        series_node(10, "ANIME", "OVA", (Some(2019), Some(5), Some(6)), &[("SEQUEL", 11, "ANIME")]),
        anime_in(11, 1, &[("PREQUEL", 10, "ANIME"), ("SEQUEL", 12, "ANIME")]),
        anime_in(12, 2, &[("PREQUEL", 11, "ANIME")]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[11, 12]).await;
    st.db.upsert_rating(rows[0], &scores(8.0)).unwrap();
    let s = series(&st, rows[1]).await;
    assert_eq!(entry_ids(&s), [10, 11, 12]);
    assert_eq!(
        s["entries"][0],
        json!({
            "anilist_id": 10, "media_id": null, "media_type": "anime",
            "title": "Title 10", "title_english": null, "cover_url": null, "format": "OVA", "airing_status": null, "is_adult": false,
            "start_date": {"year": 2019, "month": 5, "day": 6},
            "in_library": false, "score": null,
        })
    );
    assert_eq!(s["entries"][1]["media_id"], json!(rows[0]));
    assert_eq!(s["entries"][1]["in_library"], json!(true));
    assert_eq!(s["entries"][1]["score"], json!(8.0));
    assert_eq!(s["entries"][2]["in_library"], json!(true));
    assert_eq!(s["entries"][2]["score"], Value::Null);
    assert_eq!(s["error"], Value::Null);
}

#[tokio::test]
async fn a_prequel_of_the_other_media_type_is_never_in_the_chain_from_either_side() {
    let catalog = vec![
        anime_in(20, 1, &[("PREQUEL", 21, "MANGA"), ("ADAPTATION", 21, "MANGA"), ("ALTERNATIVE", 21, "MANGA")]),
        series_node(21, "MANGA", "MANGA", (Some(2019), Some(1), Some(1)), &[("SEQUEL", 20, "ANIME"), ("SOURCE", 20, "ANIME"), ("SIDE_STORY", 20, "ANIME")]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[20, 21]).await;
    for (row, id, media_type) in [(rows[0], 20, "anime"), (rows[1], 21, "manga")] {
        let s = series(&st, row).await;
        assert_eq!(entry_ids(&s), [id]);
        assert_eq!(s["entries"][0]["media_type"], json!(media_type));
        assert_eq!(s["side_anilist_ids"], json!([]));
    }
}

#[tokio::test]
async fn manga_chains_walk_like_anime_chains() {
    let manga = |id, month, edges: &[(&str, i64, &str)]| series_node(id, "MANGA", "MANGA", (Some(2020), Some(month), Some(1)), edges);
    let catalog = vec![manga(30, 1, &[("SEQUEL", 31, "MANGA")]), manga(31, 2, &[("PREQUEL", 30, "MANGA")])];
    let (_fake, st, rows) = series_state(catalog, &[30, 31]).await;
    assert_chain_from_every_start(&st, &rows, &[30, 31]).await;
}

#[tokio::test]
async fn a_failed_hop_says_partial_keeps_nothing_and_recovers() {
    let catalog = anime_line(5);
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let down = failing.clone();
    let fake = fake_anilist(move |q, v| {
        if down.load(std::sync::atomic::Ordering::SeqCst) && v["id"] == json!(3) {
            return (500, json!({"errors": [{"message": "Internal Server Error", "status": 500}]}), None);
        }
        series_reply(&catalog, q, v)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let row = st.db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();

    let s = series(&st, row).await;
    assert_eq!(s["partial"], json!(true));
    assert!(s["error"].is_string(), "{s}");
    assert_eq!(entry_ids(&s), [1, 2], "what was reached before the failure");

    // The failure isn't remembered: the next call walks from the start.
    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    let before = fake.calls().len();
    let s = series(&st, row).await;
    assert_eq!(s["partial"], json!(false));
    assert_eq!(s["error"], Value::Null);
    assert_eq!(entry_ids(&s), [1, 2, 3, 4, 5]);
    assert_eq!(fake.calls()[before].1["id"], json!(1), "starts over from the title itself");
}

#[tokio::test]
async fn a_failed_first_lookup_is_partial_with_no_entries() {
    let fake = fake_anilist(|_, _| (500, json!({"errors": [{"message": "down", "status": 500}]}), None)).await;
    let st = state_with(&fake);
    login(&st);
    let row = st.db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    let s = series(&st, row).await;
    assert_eq!(s["partial"], json!(true));
    assert_eq!(s["entries"], json!([]));
}

#[tokio::test]
async fn a_relation_anilist_cant_find_is_a_dead_end_not_a_failure() {
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 99, "ANIME")]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[1]).await;
    let s = series(&st, rows[0]).await;
    assert_eq!(entry_ids(&s), [1, 2]);
    assert_eq!(s["partial"], json!(false));
}

#[tokio::test]
async fn series_sorts_by_full_date_with_undated_last_and_ties_by_id() {
    let date = |y, m, d| (Some(y), m, d);
    let all = [("SEQUEL", 1, "ANIME"), ("SEQUEL", 2, "ANIME"), ("SEQUEL", 3, "ANIME"), ("SEQUEL", 4, "ANIME"), ("SEQUEL", 5, "ANIME"), ("SEQUEL", 6, "ANIME"), ("SEQUEL", 7, "ANIME")];
    let node = |id, d| {
        let edges: Vec<_> = all.iter().filter(|e| e.1 != id).copied().collect();
        series_node(id, "ANIME", "TV", d, &edges)
    };
    let catalog = vec![
        node(1, (None, None, None)),
        node(2, date(2020, None, None)),
        node(3, date(2020, Some(3), None)),
        node(4, date(2020, Some(3), Some(9))),
        node(5, date(2019, Some(12), Some(31))),
        node(6, (None, None, None)),
        node(7, date(2020, Some(3), Some(9))),
    ];
    let (_fake, st, rows) = series_state(catalog, &[1, 4]).await;
    assert_chain_from_every_start(&st, &rows, &[5, 4, 7, 3, 2, 1, 6]).await;
}

#[tokio::test]
async fn a_relation_cycle_ends() {
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("PREQUEL", 3, "ANIME")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 3, "ANIME")]),
        anime_in(3, 3, &[("PREQUEL", 2, "ANIME"), ("SEQUEL", 1, "ANIME")]),
    ];
    let (fake, st, rows) = series_state(catalog, &[1, 2, 3]).await;
    assert_chain_from_every_start(&st, &rows, &[1, 2, 3]).await;
    assert_eq!(fake.calls().len(), 3, "one lookup per start: each brings both of the others");
}

#[tokio::test]
async fn one_lookup_settles_two_entries_of_a_series() {
    let (fake, st, rows) = series_state(anime_line(6), &[1]).await;
    assert_eq!(entry_ids(&series(&st, rows[0]).await), [1, 2, 3, 4, 5, 6]);
    assert_eq!(fake.calls().len(), 3, "notes #29: each request also brings the next entry's relations");
}

#[tokio::test]
async fn side_relations_come_from_every_member_and_stay_in_the_media_type() {
    let catalog = vec![
        // A side relation that's also a member is only a member (the 3 here).
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("SIDE_STORY", 50, "ANIME"), ("SIDE_STORY", 3, "ANIME"), ("ALTERNATIVE", 60, "MANGA")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 3, "ANIME"), ("SPIN_OFF", 51, "ANIME"), ("OTHER", 52, "ANIME")]),
        anime_in(3, 3, &[("PREQUEL", 2, "ANIME"), ("PARENT", 53, "ANIME"), ("ALTERNATIVE", 54, "ANIME"), ("SUMMARY", 55, "ANIME"), ("CHARACTER", 56, "ANIME")]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[1, 2, 3]).await;
    for row in rows {
        assert_eq!(series(&st, row).await["side_anilist_ids"], json!([50, 51, 53, 54, 55]));
    }
}

#[tokio::test]
async fn series_needs_a_library_row_and_a_login() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    assert_eq!(call(&st, "GET", "/media/1/series", None).await.0, 401);
    login(&st);
    assert_eq!(call(&st, "GET", "/media/1/series", None).await.0, 404);
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn community_relations_carry_the_full_start_date_format_and_media_type() {
    let fake = fake_anilist(|_, _| {
        let edge = json!({"relationType": "SEQUEL", "node": {
            "id": 2, "type": "ANIME", "format": "MOVIE", "title": {"romaji": "Two", "english": "2"},
            "coverImage": {"large": null}, "startDate": {"year": 2021, "month": 7, "day": 4},
        }});
        (200, json!({"data": {"Media": {"relations": {"edges": [edge]}, "characters": {"edges": []}, "recommendations": {"nodes": []}, "rankings": []}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let (status, body) = call(&st, "GET", "/media/by-anilist/1/community", None).await;
    assert_eq!(status, 200);
    let r = &body["relations"][0];
    assert_eq!((&r["year"], &r["month"], &r["day"]), (&json!(2021), &json!(7), &json!(4)));
    assert_eq!(r["format"], json!("MOVIE"));
    assert_eq!(r["media_type"], json!("anime"));
    let (query, _) = &fake.calls()[0];
    assert!(query.contains("startDate { year month day }") && query.contains("format"), "{query}");
}


// ------------------------------------- franchise view and face-off (ideas 16, 10) ----
// PRD 4.24 and 4.25, FR-153 to FR-160.

use myanimerank_lib::franchise;

async fn franchise_of(st: &Shared, media_id: i64) -> Value {
    let (status, body) = call(st, "GET", &format!("/media/{media_id}/franchise"), None).await;
    assert_eq!(status, 200, "{body}");
    body
}

fn franchise_ids(f: &Value) -> Vec<i64> {
    f["entries"].as_array().unwrap().iter().map(|e| e["anilist_id"].as_i64().unwrap()).collect()
}

fn crit_scores(story: f64, characters: f64, animation: f64, audio: f64, enjoyment: f64) -> Scores {
    Scores { story, characters, animation, audio, enjoyment }
}

#[tokio::test]
async fn franchise_ranks_chain_and_side_entries_by_overall_with_release_order_ties() {
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("SIDE_STORY", 50, "ANIME")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 3, "ANIME")]),
        anime_in(3, 3, &[("PREQUEL", 2, "ANIME"), ("SPIN_OFF", 51, "ANIME")]),
        series_node(50, "ANIME", "OVA", (Some(2020), Some(1), Some(15)), &[("PARENT", 1, "ANIME")]),
        series_node(51, "ANIME", "MOVIE", (Some(2021), None, None), &[]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[1, 2, 3, 50]).await;
    st.db.upsert_rating(rows[0], &scores(7.0)).unwrap();
    st.db.upsert_rating(rows[1], &scores(9.0)).unwrap();
    st.db.upsert_rating(rows[3], &scores(7.0)).unwrap();
    for row in &rows[..3] {
        let f = franchise_of(&st, *row).await;
        // 2 first; 1 and the OVA tie at 7.0 and keep release order (chain
        // before side); unrated 3, then 51 (not in the library) last.
        assert_eq!(franchise_ids(&f), [2, 1, 50, 3, 51]);
        let ranks: Vec<Value> = f["entries"].as_array().unwrap().iter().map(|e| e["rank"].clone()).collect();
        assert_eq!(ranks, [json!(1), json!(2), json!(3), Value::Null, Value::Null]);
        let parts: Vec<&str> = f["entries"].as_array().unwrap().iter().map(|e| e["part"].as_str().unwrap()).collect();
        assert_eq!(parts, ["main", "main", "side", "main", "side"]);
        assert_eq!(f["partial"], json!(false));
        assert_eq!(f["media_type"], json!("anime"));
    }
    let f = franchise_of(&st, rows[0]).await;
    let ova = &f["entries"][2];
    assert_eq!((&ova["format"], &ova["title"], &ova["in_library"]), (&json!("OVA"), &json!("Title 50"), &json!(true)));
    assert_eq!(ova["rating"]["overall"], json!(7.0));
    assert_eq!(ova["status"], json!("completed"));
    let movie = &f["entries"][4];
    assert_eq!((&movie["media_id"], &movie["in_library"], &movie["rating"]), (&Value::Null, &json!(false), &Value::Null));
    assert_eq!(movie["title"], json!("Title 51"), "a side entry comes with its details");
}

#[tokio::test]
async fn franchise_never_ranks_the_other_media_type_and_lists_it_as_an_adaptation() {
    let manga = |id, edges: &[(&str, i64, &str)]| series_node(id, "MANGA", "MANGA", (Some(2015), Some(1), Some(1)), edges);
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("ADAPTATION", 60, "MANGA"), ("ALTERNATIVE", 61, "MANGA")]),
        // AniList sometimes says SOURCE; the 2 is only reached through 1.
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SOURCE", 60, "MANGA")]),
        manga(60, &[("ADAPTATION", 1, "ANIME"), ("ADAPTATION", 2, "ANIME")]),
        manga(61, &[]),
    ];
    let (_fake, st, rows) = series_state(catalog, &[1, 2, 60]).await;
    st.db.upsert_rating(rows[0], &crit_scores(8.0, 7.0, 9.0, 9.0, 8.0)).unwrap();
    st.db.upsert_rating(rows[1], &scores(6.0)).unwrap();
    st.db.upsert_rating(rows[2], &crit_scores(9.0, 8.0, 5.0, 0.0, 9.0)).unwrap();

    let f = franchise_of(&st, rows[0]).await;
    assert_eq!(franchise_ids(&f), [1, 2]);
    let adaptations = f["adaptations"].as_array().unwrap();
    assert_eq!(adaptations.len(), 1, "ALTERNATIVE isn't an adaptation: {adaptations:?}");
    assert_eq!((&adaptations[0]["anilist_id"], &adaptations[0]["media_type"]), (&json!(60), &json!("manga")));
    assert_eq!(adaptations[0]["title"], json!("Title 60"), "an edge from an entry nobody looked up still has details");
    assert_eq!(adaptations[0]["rating"]["story"], json!(9.0));

    let faceoffs = f["faceoffs"].as_array().unwrap();
    assert_eq!(faceoffs.len(), 2, "one per edge, in release order: {faceoffs:?}");
    let first = &faceoffs[0];
    assert_eq!((&first["anime_anilist_id"], &first["manga_anilist_id"]), (&json!(1), &json!(60)));
    assert_eq!(
        first["criteria"],
        json!([
            {"criterion": "story", "anime": 8.0, "manga": 9.0, "diff": -1.0},
            {"criterion": "characters", "anime": 7.0, "manga": 8.0, "diff": -1.0},
            {"criterion": "enjoyment", "anime": 8.0, "manga": 9.0, "diff": -1.0},
        ])
    );
    assert_eq!((&first["anime_shared"], &first["manga_shared"], &first["winner"]), (&json!(7.7), &json!(8.7), &json!("manga")));
    assert_eq!(faceoffs[1]["anime_anilist_id"], json!(2));

    // From the manga's side it's the manga's own franchise, with the anime
    // as adaptations, still anime on the left.
    let f = franchise_of(&st, rows[2]).await;
    assert_eq!(franchise_ids(&f), [60]);
    let ids: Vec<i64> = f["adaptations"].as_array().unwrap().iter().map(|e| e["anilist_id"].as_i64().unwrap()).collect();
    assert_eq!(ids, [1, 2]);
    let pairs: Vec<(i64, i64)> = f["faceoffs"].as_array().unwrap().iter().map(|x| (x["anime_anilist_id"].as_i64().unwrap(), x["manga_anilist_id"].as_i64().unwrap())).collect();
    assert_eq!(pairs, [(1, 60), (2, 60)]);
}

#[tokio::test]
async fn a_faceoff_with_a_missing_side_has_no_criteria() {
    let catalog = vec![anime_in(1, 1, &[("ADAPTATION", 60, "MANGA")]), series_node(60, "MANGA", "NOVEL", (None, None, None), &[])];
    let (_fake, st, rows) = series_state(catalog, &[1]).await;
    st.db.upsert_rating(rows[0], &scores(8.0)).unwrap();
    let f = franchise_of(&st, rows[0]).await;
    assert_eq!(f["adaptations"][0]["format"], json!("NOVEL"));
    assert_eq!(f["adaptations"][0]["in_library"], json!(false));
    let x = &f["faceoffs"][0];
    assert_eq!((&x["criteria"], &x["winner"], &x["anime_shared"]), (&Value::Null, &Value::Null, &Value::Null));
}

#[test]
fn faceoff_needs_real_criteria_on_both_sides_and_calls_close_ones_a_draw() {
    let rating = |story: f64, characters: f64, enjoyment: f64, source: &str| Rating {
        story,
        characters,
        animation: Some(1.0),
        audio: 1.0,
        enjoyment,
        overall: 5.0,
        updated_at: "2026-01-01".into(),
        source: source.into(),
    };
    // FR-82: criteria only copied from AniList's overall aren't real.
    let copied = rating(8.0, 8.0, 8.0, "anilist");
    let real = rating(8.0, 8.0, 8.0, "app");
    assert_eq!(franchise::faceoff(Some(&real), Some(&copied))["criteria"], Value::Null);
    assert_eq!(franchise::faceoff(Some(&copied), Some(&real))["winner"], Value::Null);
    assert_eq!(franchise::faceoff(None, Some(&real))["winner"], Value::Null);
    // Animation and Audio never count: only Story, Characters, Enjoyment.
    let close = rating(8.0, 8.5, 8.0, "app");
    let x = franchise::faceoff(Some(&close), Some(&real));
    assert_eq!(x["winner"], json!("draw"), "a 0.17 gap is a draw: {x}");
    assert_eq!(x["criteria"].as_array().unwrap().len(), 3);
    let ahead = rating(8.5, 8.5, 8.0, "app");
    assert_eq!(franchise::faceoff(Some(&ahead), Some(&real))["winner"], json!("anime"));
    assert_eq!(franchise::faceoff(Some(&real), Some(&ahead))["winner"], json!("manga"));
}

#[tokio::test]
async fn franchise_is_partial_when_a_lookup_fails() {
    let catalog = anime_line(3);
    let fake = fake_anilist(move |q, v| if v["id"] == json!(1) { series_reply(&catalog, q, v) } else { (500, json!({}), None) }).await;
    let st = state_with(&fake);
    login(&st);
    let row = st.db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    let f = franchise_of(&st, row).await;
    assert_eq!(f["partial"], json!(true));
    assert!(f["error"].is_string());
    assert_eq!(franchise_ids(&f), [1, 2], "what was reached before the failure");
}

#[tokio::test]
async fn franchise_needs_a_library_row_and_a_login() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    assert_eq!(call(&st, "GET", "/media/1/franchise", None).await.0, 401);
    login(&st);
    assert_eq!(call(&st, "GET", "/media/1/franchise", None).await.0, 404);
    assert!(fake.calls().is_empty());
}

// ------------------------------------------------ watch order (PRD 4.67) ----

/// `/media/by-anilist/{opened}/franchise`'s watch order over `catalog`, with `library`'s statuses.
async fn order_of(catalog: &[Value], library: &[(i64, &str)], opened: i64) -> Value {
    let all = catalog.to_vec();
    let media_type = all[0]["type"].as_str().unwrap().to_lowercase();
    let fake = fake_anilist(move |q, v| series_reply(&all, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    for (id, status) in library {
        st.db.insert_or_update_media(&fields(*id, &media_type), Some(status)).unwrap();
    }
    let (status, body) = call(&st, "GET", &format!("/media/by-anilist/{opened}/franchise?media_type={media_type}"), None).await;
    assert_eq!((status, &body["partial"]), (200, &json!(false)), "{body}");
    body["watch_order"].clone()
}

fn roles(order: &Value) -> Vec<(i64, &str)> {
    order["entries"].as_array().unwrap().iter().map(|e| (e["anilist_id"].as_i64().unwrap(), e["role"].as_str().unwrap())).collect()
}

/// (kind, title, whether you've seen a later one)
fn next_of(order: &Value) -> (&str, Option<i64>, bool) {
    let n = &order["next"];
    (n["kind"].as_str().unwrap_or("none"), n["anilist_id"].as_i64(), n["later_seen"] == true)
}

fn with(mut node: Value, key: &str, value: Value) -> Value {
    node[key] = value;
    node
}

fn in_month(id: i64, format: &str, month: i64, edges: &[(&str, i64, &str)]) -> Value {
    series_node(id, "ANIME", format, (Some(2020), Some(month), Some(1)), edges)
}

#[tokio::test]
async fn watch_order_is_by_release_and_says_what_each_title_is() {
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("SIDE_STORY", 50, "ANIME"), ("SUMMARY", 51, "ANIME"), ("SPIN_OFF", 52, "ANIME"), ("SEQUEL", 53, "ANIME")]),
        anime_in(2, 5, &[("PREQUEL", 1, "ANIME"), ("ALTERNATIVE", 54, "ANIME"), ("SEQUEL", 3, "ANIME")]),
        // Summed up as a sequel too: still a recap.
        in_month(3, "MOVIE", 7, &[("PREQUEL", 2, "ANIME"), ("SUMMARY", 1, "ANIME")]),
        in_month(50, "OVA", 3, &[]),
        in_month(51, "MOVIE", 4, &[]),
        in_month(52, "TV", 2, &[]),
        in_month(53, "MUSIC", 2, &[("PREQUEL", 1, "ANIME")]),
        in_month(54, "MOVIE", 6, &[]),
    ];
    let order = order_of(&catalog, &[], 2).await;
    assert_eq!(roles(&order), [(1, "recap"), (52, "spin_off"), (50, "optional"), (51, "recap"), (2, "main"), (54, "other_version"), (3, "main")]);
}

#[tokio::test]
async fn watch_order_next_follows_what_you_have_seen() {
    let line = anime_line(4);
    for (library, want) in [
        (&[][..], ("start", Some(1), false)),
        (&[(1, "planning")], ("start", Some(1), false)),
        (&[(1, "completed")], ("next", Some(2), false)),
        (&[(1, "rewatching"), (2, "paused")], ("next", Some(2), false)),
        (&[(1, "completed"), (2, "watching")], ("continue", Some(2), false)),
        // In the middle of a later one: that's the one, whatever came before.
        (&[(3, "watching")], ("continue", Some(3), false)),
        (&[(1, "completed"), (3, "completed")], ("next", Some(2), true)),
        (&[(1, "completed"), (2, "dropped")], ("dropped", Some(2), false)),
        (&[(1, "completed"), (2, "dropped"), (3, "completed")], ("next", Some(4), false)),
        (&[(1, "completed"), (2, "completed"), (3, "completed"), (4, "completed")], ("done", None, false)),
    ] {
        assert_eq!(next_of(&order_of(&line, library, 1).await), want, "{library:?}");
    }
}

#[tokio::test]
async fn watch_order_waits_for_what_is_not_out_and_skips_what_was_cancelled() {
    let mut line = anime_line(4);
    line[1]["status"] = json!("CANCELLED");
    line[2]["status"] = json!("NOT_YET_RELEASED");
    line[3]["status"] = json!("NOT_YET_RELEASED");
    assert_eq!(next_of(&order_of(&line, &[(1, "completed")], 1).await), ("waiting", Some(3), false));
    line[2]["status"] = json!("RELEASING");
    assert_eq!(next_of(&order_of(&line, &[(1, "completed")], 1).await), ("next", Some(3), false));
}

#[tokio::test]
async fn watch_order_offers_a_special_in_its_place_but_not_once_passed() {
    let catalog = vec![
        in_month(1, "OVA", 1, &[("SEQUEL", 2, "ANIME")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SEQUEL", 3, "ANIME")]),
        in_month(3, "SPECIAL", 3, &[("PREQUEL", 2, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        anime_in(4, 4, &[("PREQUEL", 3, "ANIME")]),
    ];
    assert_eq!(next_of(&order_of(&catalog, &[], 1).await), ("start", Some(2), false));
    assert_eq!(next_of(&order_of(&catalog, &[(2, "completed")], 1).await), ("next", Some(3), false));
    assert_eq!(next_of(&order_of(&catalog, &[(2, "completed"), (3, "dropped")], 1).await), ("next", Some(4), false));
    assert_eq!(next_of(&order_of(&catalog, &[(4, "completed")], 1).await), ("next", Some(2), true));
    assert_eq!(next_of(&order_of(&catalog, &[(2, "completed"), (4, "completed")], 1).await), ("done", None, false));
    // Nothing but OVAs: then they are the series.
    let ovas = vec![in_month(1, "OVA", 1, &[("SEQUEL", 2, "ANIME")]), in_month(2, "OVA", 2, &[("PREQUEL", 1, "ANIME")])];
    assert_eq!(next_of(&order_of(&ovas, &[], 1).await), ("start", Some(1), false));
}

#[tokio::test]
async fn watch_order_names_what_was_dropped_or_passed_at_the_end() {
    let mut line = anime_line(4);
    line[2]["format"] = json!("SPECIAL");
    let library = [(1, "completed"), (2, "dropped"), (4, "completed")];
    let order = order_of(&line, &library, 1).await;
    assert_eq!((next_of(&order), &order["next"]["left"]), (("done", None, false), &json!([2, 3])));
    line[3]["status"] = json!("NOT_YET_RELEASED");
    let order = order_of(&line, &[(1, "completed"), (2, "completed"), (3, "dropped")], 1).await;
    assert_eq!((next_of(&order), &order["next"]["left"]), (("waiting", Some(4), false), &json!([3])));
    let order = order_of(&line, &[(1, "completed"), (2, "completed"), (3, "completed")], 1).await;
    assert_eq!((next_of(&order), &order["next"]["left"]), (("waiting", Some(4), false), &json!([])));
}

/// Gintama's The Semi-Final came out a week after The Final it leads up to.
#[tokio::test]
async fn watch_order_puts_a_prequel_first_when_dates_hardly_differ() {
    let on = |id, date, edges: &[(&str, i64, &str)]| series_node(id, "ANIME", "TV", date, edges);
    let pair = |second, first| vec![on(1, second, &[("SEQUEL", 2, "ANIME")]), on(2, first, &[("PREQUEL", 1, "ANIME")])];
    let day = |m, d| (Some(2021), Some(m), Some(d));
    for (prequel, sequel, want) in [
        (day(1, 15), day(1, 8), [1, 2]),
        (day(3, 15), day(1, 8), [2, 1]),
        ((Some(2021), None, None), day(1, 8), [1, 2]),
        ((Some(2022), None, None), day(1, 8), [2, 1]),
        ((None, None, None), day(1, 8), [2, 1]),
    ] {
        let order = order_of(&pair(prequel, sequel), &[], 1).await;
        assert_eq!(roles(&order).iter().map(|r| r.0).collect::<Vec<_>>(), want, "{prequel:?} leads to {sequel:?}");
    }
    // Each the prequel of the other: still an answer.
    let same = day(1, 8);
    let loops = vec![on(1, same, &[("SEQUEL", 2, "ANIME"), ("PREQUEL", 2, "ANIME")]), on(2, same, &[])];
    assert_eq!(roles(&order_of(&loops, &[], 1).await).len(), 2);
}

/// Demon Slayer's Mugen Train, as AniList has it: a film, and the season that tells it again.
#[tokio::test]
async fn watch_order_takes_either_version_of_the_same_part() {
    let catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("SEQUEL", 3, "ANIME")]),
        in_month(2, "MOVIE", 2, &[("PREQUEL", 1, "ANIME"), ("ALTERNATIVE", 3, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        anime_in(3, 3, &[("PREQUEL", 1, "ANIME"), ("ALTERNATIVE", 2, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        anime_in(4, 4, &[("PREQUEL", 3, "ANIME"), ("PREQUEL", 2, "ANIME")]),
    ];
    let order = order_of(&catalog, &[(1, "completed")], 1).await;
    assert_eq!(next_of(&order), ("next", Some(2), false));
    assert_eq!(order["entries"][1]["versions"], json!([3]));
    for seen in [2, 3] {
        assert_eq!(next_of(&order_of(&catalog, &[(1, "completed"), (seen, "completed")], 1).await), ("next", Some(4), false), "seen {seen}");
    }
}

/// Madoka's recap films lead to a film that follows the season too; Fate's
/// remake leads to a second season that follows nothing else.
#[tokio::test]
async fn watch_order_skips_a_version_only_when_nothing_after_needs_it() {
    let madoka = vec![
        anime_in(1, 1, &[("SEQUEL", 4, "ANIME"), ("ALTERNATIVE", 2, "ANIME"), ("ALTERNATIVE", 3, "ANIME")]),
        in_month(2, "MOVIE", 2, &[("SEQUEL", 3, "ANIME"), ("ALTERNATIVE", 1, "ANIME")]),
        in_month(3, "MOVIE", 3, &[("PREQUEL", 2, "ANIME"), ("SEQUEL", 4, "ANIME"), ("ALTERNATIVE", 1, "ANIME")]),
        in_month(4, "MOVIE", 4, &[("PREQUEL", 1, "ANIME"), ("PREQUEL", 3, "ANIME")]),
    ];
    assert_eq!(next_of(&order_of(&madoka, &[(1, "completed")], 1).await), ("next", Some(4), false));
    let fate = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("SEQUEL", 3, "ANIME")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("ALTERNATIVE", 3, "ANIME")]),
        anime_in(3, 3, &[("PREQUEL", 1, "ANIME"), ("ALTERNATIVE", 2, "ANIME"), ("SEQUEL", 4, "ANIME")]),
        anime_in(4, 4, &[("PREQUEL", 3, "ANIME")]),
    ];
    assert_eq!(next_of(&order_of(&fate, &[(1, "completed"), (2, "completed")], 1).await), ("next", Some(3), false));
}

#[tokio::test]
async fn watch_order_of_a_film_beside_a_series_is_the_series() {
    let mut catalog = vec![
        anime_in(1, 1, &[("SEQUEL", 2, "ANIME"), ("SIDE_STORY", 50, "ANIME")]),
        anime_in(2, 2, &[("PREQUEL", 1, "ANIME"), ("SIDE_STORY", 51, "ANIME")]),
        in_month(50, "MOVIE", 3, &[("PARENT", 1, "ANIME")]),
        // A series of its own keeps its own order.
        in_month(51, "TV", 4, &[("PARENT", 2, "ANIME")]),
        // Its parent doesn't know it.
        in_month(52, "OVA", 5, &[("PARENT", 1, "ANIME")]),
    ];
    let order = order_of(&catalog, &[(1, "completed")], 50).await;
    assert_eq!(roles(&order), [(1, "main"), (2, "main"), (50, "optional"), (51, "optional")]);
    assert_eq!(next_of(&order), ("next", Some(2), false));
    assert_eq!(roles(&order_of(&catalog, &[], 51).await), [(2, "main_series"), (51, "main")]);
    assert_eq!(roles(&order_of(&catalog, &[], 52).await), [(1, "main_series"), (52, "main")]);
    // Adult titles only when they're yours, or you came from one.
    catalog[2] = with(catalog[2].clone(), "isAdult", json!(true));
    assert_eq!(roles(&order_of(&catalog, &[], 1).await), [(1, "main"), (2, "main"), (51, "optional")]);
    assert_eq!(order_of(&catalog, &[(50, "planning")], 1).await["entries"].as_array().unwrap().len(), 4);
    assert_eq!(order_of(&catalog, &[], 50).await["entries"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn watch_order_of_a_partial_series_names_no_next() {
    let catalog = anime_line(3);
    let fake = fake_anilist(move |q, v| if v["id"] == json!(3) { series_reply(&catalog, q, v) } else { (500, json!({}), None) }).await;
    let st = state_with(&fake);
    login(&st);
    let row = st.db.insert_or_update_media(&fields(3, "anime"), Some("completed")).unwrap();
    let f = franchise_of(&st, row).await;
    assert_eq!((&f["partial"], &f["watch_order"]["next"]), (&json!(true), &Value::Null));
    assert_eq!(roles(&f["watch_order"]), [(2, "main"), (3, "main")]);
    assert_eq!(call(&st, "GET", "/media/by-anilist/3/franchise?media_type=film", None).await.0, 400);
}

#[tokio::test]
async fn reading_order_counts_reading_and_rereading() {
    let part = |id, year, edges: &[(&str, i64, &str)]| series_node(id, "MANGA", "MANGA", (Some(year), None, None), edges);
    let catalog = vec![part(30, 2001, &[("SEQUEL", 31, "MANGA")]), part(31, 2002, &[("PREQUEL", 30, "MANGA")])];
    assert_eq!(next_of(&order_of(&catalog, &[(30, "rereading")], 30).await), ("next", Some(31), false));
    assert_eq!(next_of(&order_of(&catalog, &[(30, "reading")], 31).await), ("continue", Some(30), false));
}

// ------------------------------------------------------------ this or that ----
// PRD 4.13, FR-87 to FR-94.

use myanimerank_lib::db::{Media, Rating};
use myanimerank_lib::duel::{self, Answer, Margin, Outcome, Win};
use std::collections::{HashMap as Map, HashSet as Set};

/// An anime rated at `story` on Story and `rest` on every other criterion.
fn duel_media(id: i64, genres: &[&str], story: f64, rest: f64, rated_at: &str, source: &str) -> Media {
    Media {
        id,
        fields: MediaFields {
            anilist_id: id,
            media_type: "anime".into(),
            title: Some(format!("Title {id}")),
            genres: genres.iter().map(|g| g.to_string()).collect(),
            ..Default::default()
        },
        status: "completed".into(),
        progress: 12,
        repeat_count: 0,
        anilist_list_entry_id: None,
        updated_at: None,
        last_synced_at: None,
        remote_synced_at: None,
        pending_conflict: false,
        dates: Default::default(),
        dates_synced: false,
        push_rejected: None,
        score_check: None,
        notes: String::new(),
        notes_synced: None,
        rating: Some(Rating {
            story,
            characters: rest,
            animation: Some(rest),
            audio: rest,
            enjoyment: rest,
            overall: 0.0,
            updated_at: rated_at.into(),
            source: source.into(),
        }),
    }
}

fn ans(a: i64, b: i64, outcome: Outcome) -> Answer {
    Answer { a, b, criterion: "story".into(), outcome, margin: Margin::Slightly }
}

fn by_id(titles: &[Media]) -> Map<i64, &Media> {
    titles.iter().map(|m| (m.id, m)).collect()
}

#[test]
fn duel_pairs_are_close_same_genre_app_rated_and_off_cooldown() {
    // Other criteria far apart (1, 5, 9) so only story pairs can be close.
    let titles = vec![
        duel_media(1, &["Action"], 8.0, 1.0, "2024-01-01", "app"),
        duel_media(2, &["Action"], 8.0, 5.0, "2025-01-01", "app"),
        duel_media(3, &["Action"], 8.5, 9.0, "2023-01-01", "app"),
        duel_media(4, &["Romance"], 8.0, 1.0, "2020-01-01", "app"), // no shared genre
        duel_media(5, &["Action"], 8.0, 1.0, "2020-01-01", "anilist"), // AniList-only rating
        duel_media(6, &["Action"], 3.0, 1.0, "2020-01-01", "app"), // too far on story
    ];
    let pairs = duel::pick_pairs(&titles, "genre", &Set::new(), 10);
    let keys: Vec<(i64, i64, &str)> = pairs.iter().map(|p| (p.a, p.b, p.criterion.as_str())).collect();
    // Exact ties first (stalest on the left), then the 0.5 gaps.
    assert!(keys.contains(&(1, 2, "story")), "{keys:?}");
    let gap = |p: &duel::Pair| {
        let s = |id: i64| titles.iter().find(|m| m.id == id).unwrap().rating.as_ref().unwrap().criterion(&p.criterion).unwrap();
        (s(p.a) - s(p.b)).abs()
    };
    assert!(pairs.windows(2).all(|w| gap(&w[0]) <= gap(&w[1])), "{keys:?}");
    assert!(keys.contains(&(3, 1, "story")) || keys.contains(&(3, 2, "story")));
    for p in &pairs {
        for id in [p.a, p.b] {
            assert!(![4, 5].contains(&id), "pair {p:?} should not include title {id}");
        }
        assert!(!(p.a == 6 || p.b == 6) || p.criterion != "story");
    }
    // The same two titles never come up twice in one round.
    let unique: Set<(i64, i64)> = pairs.iter().map(|p| (p.a.min(p.b), p.a.max(p.b))).collect();
    assert_eq!(unique.len(), pairs.len());

    // "All" scope drops the genre rule; cooldown drops answered pairs.
    let all = duel::pick_pairs(&titles, "all", &Set::new(), 10);
    assert!(all.iter().any(|p| p.a == 4 || p.b == 4));
    let cooldown: Set<_> = [duel::pair_key(2, 1, "story")].into_iter().collect();
    let again = duel::pick_pairs(&titles, "genre", &cooldown, 10);
    assert!(!again.iter().any(|p| duel::pair_key(p.a, p.b, &p.criterion) == duel::pair_key(1, 2, "story")));
}

#[test]
fn duel_round_caps_size_and_appearances() {
    let titles: Vec<Media> = (1..=4).map(|i| duel_media(i, &["Action"], 7.0, 7.0, "2024-01-01", "app")).collect();
    let pairs = duel::pick_pairs(&titles, "genre", &Set::new(), 3);
    assert_eq!(pairs.len(), 3);
    let big = duel::pick_pairs(&titles, "genre", &Set::new(), 30);
    let mut uses: Map<i64, usize> = Map::new();
    for p in &big {
        *uses.entry(p.a).or_default() += 1;
        *uses.entry(p.b).or_default() += 1;
    }
    assert!(uses.values().all(|n| *n <= 2), "{uses:?}");
    assert!(duel::pick_pairs(&[], "genre", &Set::new(), 10).is_empty());
}

#[test]
fn duel_suggests_the_smallest_move_on_the_older_rating() {
    let titles = vec![
        duel_media(1, &["Action"], 8.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 8.5, 5.0, "2025-01-01", "app"),
    ];
    let t = by_id(&titles);
    // Agreeing picks and skips suggest nothing.
    assert!(duel::suggest(&t, &[], &[ans(2, 1, Outcome::A), ans(1, 2, Outcome::Skip)]).is_empty());
    // Picking the lower score moves the older title (1) just past the other.
    let s = duel::suggest(&t, &[], &[ans(1, 2, Outcome::A)]);
    assert_eq!(s.len(), 1);
    assert_eq!((s[0].media_id, s[0].criterion.as_str(), s[0].from, s[0].to), (1, "story", 8.0, 9.0));
    assert_eq!((s[0].reasons[0].other_id, s[0].reasons[0].your_pick), (2, "this"));
    // Picked the other way round, the older title is the loser: it drops.
    let titles = vec![
        duel_media(1, &["Action"], 8.5, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 8.5, 5.0, "2025-01-01", "app"),
    ];
    let s = duel::suggest(&by_id(&titles), &[], &[ans(1, 2, Outcome::B)]);
    assert_eq!((s[0].media_id, s[0].to, s[0].reasons[0].your_pick), (1, 8.0, "other"));
}

#[test]
fn duel_about_equal_closes_only_a_wide_gap() {
    let titles = vec![
        duel_media(1, &["Action"], 6.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 7.0, 5.0, "2025-01-01", "app"),
        duel_media(3, &["Action"], 8.5, 5.0, "2025-01-01", "app"),
    ];
    let t = by_id(&titles);
    assert!(duel::suggest(&t, &[], &[ans(1, 2, Outcome::Tie)]).is_empty()); // 1.0 apart is fine
    let s = duel::suggest(&t, &[], &[ans(1, 3, Outcome::Tie)]); // 2.5 apart
    assert_eq!((s[0].media_id, s[0].to, s[0].reasons[0].your_pick), (1, 7.5, "equal"));
}

#[test]
fn duel_never_breaks_an_earlier_pick_and_moves_the_other_title_instead() {
    let titles = vec![
        duel_media(1, &["Action"], 8.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 8.5, 5.0, "2025-01-01", "app"),
        duel_media(3, &["Action"], 9.0, 5.0, "2025-01-01", "app"),
    ];
    let t = by_id(&titles);
    // An earlier pick the scores agree with: 1 (8.0) beat 5 (7.0).
    let mut titles2 = titles.clone();
    titles2.push(duel_media(4, &["Action"], 7.5, 5.0, "2025-01-01", "app"));
    titles2.push(duel_media(5, &["Action"], 7.0, 5.0, "2025-01-01", "app"));
    let t2 = by_id(&titles2);
    let history = vec![Win { winner: 1, loser: 5, criterion: "story".into() }];
    // Losing to 4 (7.5) would drop the older 1 to 7.0, tying 5 and breaking
    // "1 beat 5": so 4 moves up instead.
    let s = duel::suggest(&t2, &history, &[ans(4, 1, Outcome::A)]);
    assert_eq!(s.len(), 1);
    assert_eq!((s[0].media_id, s[0].from, s[0].to), (4, 7.5, 8.5));
    // Two moves on one title in a round merge into one suggestion: past 2
    // (8.5) to 9.0, then past 3 (9.0) to 9.5.
    let s = duel::suggest(&t, &[], &[ans(1, 2, Outcome::A), ans(1, 3, Outcome::A)]);
    assert_eq!(s.len(), 1);
    assert_eq!((s[0].media_id, s[0].from, s[0].to, s[0].reasons.len()), (1, 8.0, 9.5, 2));
}

#[test]
fn duel_agreement_rule() {
    assert_eq!(duel::agrees(Outcome::A, Margin::Slightly, 8.0, 7.5), Some(true));
    assert_eq!(duel::agrees(Outcome::A, Margin::Slightly, 7.5, 7.5), Some(false));
    assert_eq!(duel::agrees(Outcome::B, Margin::Slightly, 8.0, 7.5), Some(false));
    assert_eq!(duel::agrees(Outcome::Tie, Margin::Slightly, 8.0, 7.0), Some(true));
    assert_eq!(duel::agrees(Outcome::Tie, Margin::Slightly, 8.5, 7.0), Some(false));
    assert_eq!(duel::agrees(Outcome::Skip, Margin::Slightly, 8.0, 1.0), None);
}

/// Three anime rated in order (so 101 is the stalest), all Action, story
/// 7.5 / 8.0 / 8.0 and every other criterion 7.0; plus one AniList-only
/// rating and one manga, neither of which may show up.
fn seed_duel_library(st: &Shared) -> Vec<i64> {
    let mut ids = Vec::new();
    for (aid, story) in [(101, 7.5), (102, 8.0), (103, 8.0)] {
        let id = st.db.insert_or_update_media(&fields(aid, "anime"), Some("completed")).unwrap();
        // On the AniList list and synced, so a push is a plain local change.
        st.db.set_anilist_list_entry_id(id, 1009).unwrap();
        st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
        st.db.upsert_rating(id, &Scores { story, ..scores(7.0) }).unwrap();
        ids.push(id);
        std::thread::sleep(Duration::from_millis(2));
    }
    let al = st.db.insert_or_update_media(&fields(104, "anime"), Some("completed")).unwrap();
    st.db.apply_remote_entry(al, "completed", 12, 0, &Default::default(), Some(8.0), None, &db::now_iso()).unwrap();
    let manga = st.db.insert_or_update_media(&fields(105, "manga"), Some("completed")).unwrap();
    st.db.upsert_rating(manga, &Scores { audio: 0.0, ..scores(8.0) }).unwrap();
    ids
}

#[tokio::test]
async fn duel_round_answers_and_apply_end_to_end() {
    // Pushes check the list entry, then save.
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let ids = seed_duel_library(&st);
    let (a, b, c) = (ids[0], ids[1], ids[2]);

    let (status, round) = call(&st, "GET", "/duel/round?media_type=anime", None).await;
    assert_eq!(status, 200, "{round}");
    assert_eq!(round["eligible"], 3);
    let pairs = round["pairs"].as_array().unwrap();
    assert!(!pairs.is_empty());
    let seen: Set<i64> = pairs.iter().flat_map(|p| [p["a"]["id"].as_i64().unwrap(), p["b"]["id"].as_i64().unwrap()]).collect();
    assert!(seen.is_subset(&[a, b, c].into_iter().collect()), "{seen:?}");
    // Blind: the round never carries scores.
    assert!(pairs[0]["a"].get("rating").is_none() && pairs[0]["a"].get("score").is_none());

    // Bad input is refused before anything is stored.
    for (body, why) in [
        (json!({"media_type": "anime", "answers": []}), "empty"),
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": b, "criterion": "story", "result": "maybe"}]}), "result"),
        (json!({"media_type": "manga", "answers": [{"a_id": a, "b_id": b, "criterion": "audio", "result": "a"}]}), "manga audio"),
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": a, "criterion": "story", "result": "a"}]}), "self"),
    ] {
        assert_eq!(call(&st, "POST", "/duel/answers", Some(body)).await.0, 422, "{why}");
    }
    assert_eq!(call(&st, "GET", "/duel/round?media_type=both", None).await.0, 400);
    assert_eq!(call(&st, "GET", "/duel/round?media_type=anime&size=0", None).await.0, 422);

    // You say the 7.5 (oldest) beats an 8.0 on story; the other answers agree or skip.
    let answers = json!({"media_type": "anime", "answers": [
        {"a_id": a, "b_id": b, "criterion": "story", "result": "a"},
        {"a_id": b, "b_id": c, "criterion": "story", "result": "tie"},
        {"a_id": a, "b_id": c, "criterion": "characters", "result": "skip"},
    ]});
    let (status, out) = call(&st, "POST", "/duel/answers", Some(answers)).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!((out["agreed"].as_i64(), out["total"].as_i64()), (Some(1), Some(2)));
    let sugg = out["suggestions"].as_array().unwrap();
    assert_eq!(sugg.len(), 1, "{out}");
    assert_eq!((sugg[0]["media_id"].as_i64(), sugg[0]["from"].as_f64(), sugg[0]["to"].as_f64()), (Some(a), Some(7.5), Some(8.5)));
    assert_eq!((sugg[0]["overall_from"].as_f64(), sugg[0]["overall_to"].as_f64()), (Some(7.1), Some(7.3)));
    assert_eq!(sugg[0]["reasons"][0]["other"]["id"].as_i64(), Some(b));
    // Nothing was written yet, and nothing pushed.
    assert_eq!(st.db.get_media_by_id(a).unwrap().unwrap().rating.unwrap().story, 7.5);
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());

    // Stored: Insights counts them, and answered pairs sit out the next round.
    let (_, insights) = call(&st, "GET", "/insights", None).await;
    assert_eq!(insights["duel_consistency"]["anime"], json!({"agreed": 1, "total": 2}));
    assert_eq!(insights["duel_consistency"]["manga"], json!({"agreed": 0, "total": 0}));
    let (_, next) = call(&st, "GET", "/duel/round?media_type=anime&size=30", None).await;
    for p in next["pairs"].as_array().unwrap() {
        let key = duel::pair_key(p["a"]["id"].as_i64().unwrap(), p["b"]["id"].as_i64().unwrap(), p["criterion"].as_str().unwrap());
        assert!(![duel::pair_key(a, b, "story"), duel::pair_key(b, c, "story"), duel::pair_key(a, c, "characters")].contains(&key), "{key:?}");
    }

    // Apply: one current change goes through, a stale one is skipped.
    let apply = json!({"changes": [
        {"media_id": a, "criterion": "story", "from": 7.5, "to": 8.5},
        {"media_id": c, "criterion": "story", "from": 6.0, "to": 6.5},
    ]});
    let (status, res) = call(&st, "POST", "/duel/apply", Some(apply)).await;
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["applied"].as_array().unwrap().len(), 1);
    assert_eq!(res["applied"][0]["rating"]["story"], 8.5);
    assert_eq!(res["applied"][0]["rating"]["overall"], 7.3);
    assert_eq!(res["applied"][0]["pushed"], true);
    assert_eq!(res["skipped"][0]["media_id"].as_i64(), Some(c));
    let m = st.db.get_media_by_id(a).unwrap().unwrap();
    let r = m.rating.unwrap();
    assert_eq!((r.story, r.characters, r.overall, r.source.as_str()), (8.5, 7.0, 7.3, "app"));
    assert_eq!(st.db.get_media_by_id(c).unwrap().unwrap().rating.unwrap().story, 8.0);
    // Score history: the applied change is recorded as This or That's.
    assert_eq!(history_causes(&st, a).last().map(String::as_str), Some("duel"));
    assert_eq!(history_causes(&st, c).last().map(String::as_str), Some("rating"));

    // The changed overall reaches AniList through the normal guarded push.
    wait_for(|| !fake.calls_containing("SaveMediaListEntry").is_empty()).await;
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0]["score"], 7.3);

    // An off-grid target is skipped and reported, not a failed request.
    let bad = json!({"changes": [{"media_id": a, "criterion": "story", "from": 8.5, "to": 8.3}]});
    let (status, res) = call(&st, "POST", "/duel/apply", Some(bad)).await;
    assert_eq!((status, res["applied"].as_array().unwrap().len(), res["skipped"][0]["media_id"].as_i64()), (200, 0, Some(a)));
}

/// FR-92: the review lets you set your own score instead of the suggested one,
/// even one that goes past the pick's fix or stops short of it.
#[tokio::test]
async fn duel_apply_takes_your_own_score_instead_of_the_suggestion() {
    let st = offline_state().await;
    login(&st);
    let ids = seed_duel_library(&st);
    let (a, b) = (ids[0], ids[1]);
    let answers = json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": b, "criterion": "story", "result": "a"}]});
    let (_, out) = call(&st, "POST", "/duel/answers", Some(answers)).await;
    assert_eq!(out["suggestions"][0]["to"], 8.5, "{out}");
    // 8.0 only ties the other title, 9.5 overshoots, 7.0 goes the other way.
    let mut from = 7.5;
    for (to, overall) in [(8.0, 7.2), (9.5, 7.5), (7.0, 7.0)] {
        let apply = json!({"changes": [{"media_id": a, "criterion": "story", "from": from, "to": to}]});
        let (status, res) = call(&st, "POST", "/duel/apply", Some(apply)).await;
        assert_eq!((status, res["applied"].as_array().unwrap().len()), (200, 1), "{res}");
        let r = st.db.get_media_by_id(a).unwrap().unwrap().rating.unwrap();
        assert_eq!((r.story, r.overall), (to, overall));
        assert_eq!(history_causes(&st, a).last().map(String::as_str), Some("duel"));
        from = to;
    }
    // The round's answer is what consistency counts, whatever you then set.
    assert_eq!(st.db.duel_consistency("anime").unwrap(), json!({"agreed": 0, "total": 1}));
}

#[tokio::test]
async fn duel_change_that_keeps_the_overall_does_not_push() {
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    // Two moves on one manga that cancel out: the overall stays 7.0.
    let id = st.db.insert_or_update_media(&fields(7, "manga"), Some("completed")).unwrap();
    st.db.set_anilist_list_entry_id(id, 1009).unwrap();
    st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.upsert_rating(id, &Scores { audio: 0.0, ..scores(7.0) }).unwrap();
    let apply = json!({"changes": [
        {"media_id": id, "criterion": "story", "from": 7.0, "to": 7.5},
        {"media_id": id, "criterion": "enjoyment", "from": 7.0, "to": 6.5},
    ]});
    let (status, res) = call(&st, "POST", "/duel/apply", Some(apply)).await;
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["applied"][0]["pushed"], false);
    let r = st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap();
    assert_eq!((r.story, r.enjoyment, r.audio, r.overall), (7.5, 6.5, 0.0, 7.0));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
}

#[tokio::test]
async fn deleting_a_title_removes_its_duels_and_anilist_only_ratings_cannot_be_applied() {
    let st = offline_state().await;
    login(&st);
    let ids = seed_duel_library(&st);
    let body = json!({"media_type": "anime", "answers": [{"a_id": ids[0], "b_id": ids[1], "criterion": "story", "result": "b"}]});
    assert_eq!(call(&st, "POST", "/duel/answers", Some(body)).await.0, 200);
    assert_eq!(st.db.duel_wins("anime").unwrap().len(), 1);
    assert!(st.db.delete_media(ids[0]).unwrap());
    assert!(st.db.duel_wins("anime").unwrap().is_empty());

    let al = st.db.get_media_by_anilist_id(104).unwrap().unwrap();
    let apply = json!({"changes": [{"media_id": al.id, "criterion": "story", "from": 8.0, "to": 8.5}]});
    let (_, res) = call(&st, "POST", "/duel/apply", Some(apply)).await;
    assert_eq!(res["applied"].as_array().unwrap().len(), 0);
    assert_eq!(res["skipped"][0]["reason"], "not rated in this app");
    // And an AniList-only title can't be put in a duel either.
    let body = json!({"media_type": "anime", "answers": [{"a_id": al.id, "b_id": ids[1], "criterion": "story", "result": "a"}]});
    assert_eq!(call(&st, "POST", "/duel/answers", Some(body)).await.0, 422);
}

#[tokio::test]
async fn an_open_criteria_conflict_keeps_the_rating_off_every_push() {
    let anilist_criteria = Scores { story: 9.0, characters: 8.0, animation: 8.0, audio: 7.0, enjoyment: 7.5 };
    let fake = fake_anilist(|q, v| {
        if q.contains("MediaListCollection") {
            let node = advanced_node(7, "ANIME", 1_700_000_000, 7.9, json!({"Story": 9, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 7.5}));
            (200, collection_with(if v["type"] == "ANIME" { vec![node] } else { vec![] }, "POINT_10_DECIMAL", true), None)
        } else if q.contains("MediaList(userId") {
            on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), true, json!({"Story": 9, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 7.5}))
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = rated_locally(&st, 7, neverland());
    st.db.save_criteria_conflict(id, &anilist_criteria, None).unwrap();

    // A guarded push (say, a progress change) still sends status and
    // progress, but neither the overall nor the criteria.
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    // The retry queue goes through the same push.
    st.db.queue_push(id).unwrap();
    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 1);
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 2);
    for save in &saves {
        assert!(save.get("advancedScores").is_none_or(Value::is_null), "{save}");
        assert!(save.get("score").is_none_or(Value::is_null), "{save}");
        assert_eq!(save["status"], json!("COMPLETED"), "{save}");
    }
    assert_eq!(st.db.get_criteria_conflict(id).unwrap(), Some(anilist_criteria));

    // "Use AniList's" then holds through the next pull.
    let (s, _) = call(&st, "POST", &format!("/sync/criteria-conflicts/{id}"), Some(json!({"winner": "anilist"}))).await;
    assert_eq!(s, 200);
    sync::pull(&st).await.unwrap();
    assert_eq!(criteria_of(&st, 7).0, vec![9.0, 8.0, 8.0, 7.0, 7.5]);
}

/// Title 7 on a fake AniList that keeps what's saved to it, rated there with
/// other criteria than `neverland()`. `down` makes its lookups fail.
struct RatedEntry {
    progress: i64,
    score: f64,
    advanced: Value,
    updated_at: i64,
    down: bool,
}

async fn rated_entry(progress: i64) -> (Fake, Arc<Mutex<RatedEntry>>) {
    let advanced = json!({"Story": 9, "Characters": 8, "Visuals": 8, "Audio": 7, "Enjoyment": 7.5});
    let entry = Arc::new(Mutex::new(RatedEntry { progress, score: 7.9, advanced, updated_at: 1_700_000_000, down: false }));
    let e = entry.clone();
    let fake = fake_anilist(move |q, v| {
        let mut e = e.lock().unwrap();
        if q.contains("SaveMediaListEntry") {
            e.updated_at += 10;
            if let Some(p) = v["progress"].as_i64() {
                e.progress = p;
            }
            if let Some(s) = v["score"].as_f64() {
                e.score = s;
            }
            if let Some(a) = v["advancedScores"].as_array() {
                e.advanced = DEFAULT_CATEGORIES.iter().zip(a).map(|(c, s)| (c.to_string(), s.clone())).collect::<serde_json::Map<_, _>>().into();
            }
            return (200, json!({"data": {"SaveMediaListEntry": {"id": 1007, "updatedAt": e.updated_at}}}), None);
        }
        if q.contains("MediaListCollection") {
            let mut node = advanced_node(7, "ANIME", e.updated_at, e.score, e.advanced.clone());
            node["progress"] = json!(e.progress);
            return (200, collection_with(if v["type"] == "ANIME" { vec![node] } else { vec![] }, "POINT_10_DECIMAL", true), None);
        }
        if e.down {
            return (503, json!({}), None);
        }
        let mut reply = on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), true, e.advanced.clone());
        for (key, value) in [("progress", json!(e.progress)), ("score", json!(e.score)), ("updatedAt", json!(e.updated_at))] {
            reply.1["data"]["MediaList"][key] = value;
        }
        reply
    })
    .await;
    (fake, entry)
}

/// Title 7 rated here with `neverland()`, one episode in, never compared with
/// this AniList account.
fn never_compared(st: &Shared) -> i64 {
    let id = st.db.insert_or_update_media(&fields(7, "anime"), Some("watching")).unwrap();
    st.db.update_progress(id, 1).unwrap();
    st.db.set_dates(id, &db::ListDates::default()).unwrap(); // not the date that just stamped
    st.db.upsert_rating(id, &neverland()).unwrap();
    id
}

async fn keep_my_rating(st: &Shared, id: i64) -> u16 {
    call(st, "POST", &format!("/sync/criteria-conflicts/{id}"), Some(json!({"winner": "local"}))).await.0
}

#[tokio::test]
async fn keeping_my_rating_leaves_an_open_conflict_open_and_sends_nothing_else() {
    for winner in ["remote", "local"] {
        let (fake, entry) = rated_entry(21).await;
        let st = state_with(&fake);
        login(&st);
        let id = never_compared(&st);
        let out = sync::pull(&st).await.unwrap();
        assert_eq!((out["conflicts"].as_array().unwrap().len(), out["criteria_conflicts"].as_array().unwrap().len()), (1, 1), "{out}");

        assert_eq!(keep_my_rating(&st, id).await, 200);
        assert_eq!(fake.calls_containing("SaveMediaListEntry"), [json!({"mediaId": 7, "score": 7.9, "advancedScores": [8.5, 8.0, 8.0, 7.0, 8.0]})]);
        assert_eq!(entry.lock().unwrap().progress, 21);
        // The rating is settled, the conflict isn't, through retries and Pulls.
        sync::retry_pushes(&st, Duration::from_millis(10)).await;
        let out = sync::pull(&st).await.unwrap();
        assert_eq!((out["conflicts"][0]["remote"]["progress"].clone(), out["criteria_conflicts"].clone()), (json!(21), json!([])), "{out}");
        assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 1);

        sync::resolve(&st, id, winner).await.unwrap();
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        let kept = if winner == "remote" { 21 } else { 1 };
        assert_eq!((m.progress, entry.lock().unwrap().progress, m.pending_conflict), (kept, kept, false));
        assert_eq!(criteria_of(&st, 7).0, vec![8.5, 8.0, 8.0, 7.0, 8.0]);
    }
}

#[tokio::test]
async fn keeping_my_rating_never_overwrites_a_change_anilist_got_since_the_last_sync() {
    for edited_here in [false, true] {
        let (fake, entry) = rated_entry(1).await;
        let st = state_with(&fake);
        login(&st);
        let id = never_compared(&st);
        st.db.set_synced(id, &db::now_iso(), Some("2023-11-14T22:13:20+00:00")).unwrap();
        assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
        if edited_here {
            st.db.update_progress(id, 2).unwrap();
        }
        {
            let mut e = entry.lock().unwrap();
            (e.progress, e.updated_at) = (21, 1_700_001_000);
        }
        assert_eq!(keep_my_rating(&st, id).await, 200);
        let saves = fake.calls_containing("SaveMediaListEntry");
        assert!(saves.len() == 1 && saves[0].get("progress").is_none() && saves[0].get("status").is_none(), "{saves:?}");
        let out = sync::pull(&st).await.unwrap();
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        // Changed only there: it comes in. Changed here too: the user picks.
        assert_eq!((m.progress, m.pending_conflict), if edited_here { (2, true) } else { (21, false) }, "{out}");
        assert_eq!(out["criteria_conflicts"], json!([]));
        assert_eq!(criteria_of(&st, 7).0, vec![8.5, 8.0, 8.0, 7.0, 8.0]);
    }
}

#[tokio::test]
async fn keeping_my_rating_settles_a_conflict_that_was_only_about_the_rating() {
    let (fake, _entry) = rated_entry(1).await;
    let st = state_with(&fake);
    login(&st);
    let id = never_compared(&st);
    assert_eq!(sync::pull(&st).await.unwrap()["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(keep_my_rating(&st, id).await, 200);
    assert!(!st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);
    let out = sync::pull(&st).await.unwrap();
    assert_eq!((&out["conflicts"], &out["criteria_conflicts"]), (&json!([]), &json!([])));
    assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 1);
}

#[tokio::test]
async fn a_kept_rating_isnt_lost_when_anilist_cant_be_reached() {
    for conflict in [false, true] {
        let (fake, entry) = rated_entry(if conflict { 21 } else { 1 }).await;
        let st = state_with(&fake);
        login(&st);
        let id = never_compared(&st);
        if !conflict {
            st.db.set_synced(id, &db::now_iso(), Some("2023-11-14T22:13:20+00:00")).unwrap();
        }
        sync::pull(&st).await.unwrap();
        entry.lock().unwrap().down = true;
        assert!(keep_my_rating(&st, id).await >= 500);
        entry.lock().unwrap().down = false;
        assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
        // With a conflict open the question waits; otherwise the push does.
        assert_eq!((st.db.get_criteria_conflict(id).unwrap().is_some(), st.db.queued_pushes().unwrap().len()), (conflict, usize::from(!conflict)));
        if conflict {
            assert_eq!(keep_my_rating(&st, id).await, 200);
        } else {
            sync::retry_pushes(&st, Duration::from_millis(10)).await;
        }
        let e = entry.lock().unwrap();
        assert_eq!((e.advanced["Story"].clone(), e.progress), (json!(8.5), if conflict { 21 } else { 1 }));
    }
}

#[tokio::test]
async fn duel_change_that_keeps_the_overall_pushes_criteria_already_on_anilist() {
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            on_list_advanced("POINT_10_DECIMAL", "animeList", json!(DEFAULT_CATEGORIES), true, json!({"Story": 7, "Characters": 7, "Visuals": 7, "Audio": 7, "Enjoyment": 7}))
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    // AniList already has this title's criteria as advanced scores.
    let id = rated_locally(&st, 8, scores(7.0));
    st.db.set_criteria_synced(id, &scores(7.0)).unwrap();
    // Two moves that cancel out: the overall stays 7.0, the criteria don't.
    let apply = json!({"changes": [
        {"media_id": id, "criterion": "story", "from": 7.0, "to": 7.5},
        {"media_id": id, "criterion": "characters", "from": 7.0, "to": 6.5},
    ]});
    let (status, res) = call(&st, "POST", "/duel/apply", Some(apply)).await;
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["applied"][0]["pushed"], true);
    wait_for(|| !fake.calls_containing("SaveMediaListEntry").is_empty()).await;
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0]["advancedScores"], json!([7.5, 6.5, 7.0, 7.0, 7.0]));
    assert_eq!(saves[0]["score"], json!(7.0));
    // Both sides agree on the new criteria, so a Pull won't take AniList's old ones back.
    let synced = st.db.get_criteria_synced(id).unwrap().unwrap();
    assert_eq!((synced.story, synced.characters), (7.5, 6.5));
}

// ------------------------------------------------- this or that: margins ----
// FR-95.

fn ans_by(a: i64, b: i64, outcome: Outcome, margin: Margin) -> Answer {
    Answer { a, b, criterion: "story".into(), outcome, margin }
}

#[test]
fn duel_margin_sets_the_gap_a_pick_should_show() {
    assert_eq!((Margin::Slightly.gap(), Margin::Clearly.gap(), Margin::Way.gap()), (0.5, 1.0, 2.0));
    // 8.0 vs 7.5: agrees with "slightly", not with "clearly" or "way".
    assert_eq!(duel::agrees(Outcome::A, Margin::Slightly, 8.0, 7.5), Some(true));
    assert_eq!(duel::agrees(Outcome::A, Margin::Clearly, 8.0, 7.5), Some(false));
    assert_eq!(duel::agrees(Outcome::B, Margin::Clearly, 7.0, 8.0), Some(true));
    assert_eq!(duel::agrees(Outcome::A, Margin::Way, 9.0, 7.0), Some(true));
    assert_eq!(duel::agrees(Outcome::A, Margin::Way, 9.0, 7.5), Some(false));

    let titles = vec![
        duel_media(1, &["Action"], 8.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 7.5, 5.0, "2025-01-01", "app"),
    ];
    let t = by_id(&titles);
    // Already ahead by 0.5: fine for slightly, widened for clearly and way,
    // always on the older title (1), which moves up.
    assert!(duel::suggest(&t, &[], &[ans_by(1, 2, Outcome::A, Margin::Slightly)]).is_empty());
    let s = duel::suggest(&t, &[], &[ans_by(1, 2, Outcome::A, Margin::Clearly)]);
    assert_eq!((s[0].media_id, s[0].from, s[0].to, s[0].reasons[0].margin), (1, 8.0, 8.5, Some("clearly")));
    let s = duel::suggest(&t, &[], &[ans_by(1, 2, Outcome::A, Margin::Way)]);
    assert_eq!((s[0].media_id, s[0].to), (1, 9.5));
    // Picking the lower one "way better": the older title drops 2.0 below.
    let s = duel::suggest(&t, &[], &[ans_by(1, 2, Outcome::B, Margin::Way)]);
    assert_eq!((s[0].media_id, s[0].to, s[0].reasons[0].your_pick), (1, 5.5, "other"));
}

#[test]
fn duel_margin_moves_the_other_title_when_the_scale_runs_out() {
    let titles = vec![
        duel_media(1, &["Action"], 9.5, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 9.0, 5.0, "2025-01-01", "app"),
    ];
    // 1 "way better" would need 11.0: so 2 drops to 7.5 instead.
    let s = duel::suggest(&by_id(&titles), &[], &[ans_by(1, 2, Outcome::A, Margin::Way)]);
    assert_eq!((s[0].media_id, s[0].from, s[0].to), (2, 9.0, 7.5));
}

#[tokio::test]
async fn duel_answers_take_an_optional_margin_and_store_it() {
    let st = offline_state().await;
    login(&st);
    let ids = seed_duel_library(&st); // story 7.5 (oldest), 8.0, 8.0
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    for (body, why) in [
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": b, "criterion": "story", "result": "a", "margin": "huge"}]}), "unknown"),
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": b, "criterion": "story", "result": "tie", "margin": "way"}]}), "with tie"),
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": b, "criterion": "story", "result": "skip", "margin": "clearly"}]}), "with skip"),
    ] {
        assert_eq!(call(&st, "POST", "/duel/answers", Some(body)).await.0, 422, "{why}");
    }
    // b (8.0) "clearly" over a (7.5): only 0.5 apart, so a (older) drops to 7.0.
    // c (8.0) over a on characters (7.0 each) with no margin: plain "slightly".
    let body = json!({"media_type": "anime", "answers": [
        {"a_id": b, "b_id": a, "criterion": "story", "result": "a", "margin": "clearly"},
        {"a_id": c, "b_id": a, "criterion": "characters", "result": "a"},
    ]});
    let (status, out) = call(&st, "POST", "/duel/answers", Some(body)).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!((out["agreed"].as_i64(), out["total"].as_i64()), (Some(0), Some(2)));
    let sugg = out["suggestions"].as_array().unwrap();
    let story = sugg.iter().find(|s| s["criterion"] == "story").unwrap();
    assert_eq!((story["media_id"].as_i64(), story["from"].as_f64(), story["to"].as_f64()), (Some(a), Some(7.5), Some(7.0)));
    assert_eq!((story["reasons"][0]["your_pick"].as_str(), story["reasons"][0]["margin"].as_str()), (Some("other"), Some("clearly")));
    let chars = sugg.iter().find(|s| s["criterion"] == "characters").unwrap();
    assert_eq!(chars["reasons"][0]["margin"], "slightly");
    let (_, insights) = call(&st, "GET", "/insights", None).await;
    assert_eq!(insights["duel_consistency"]["anime"], json!({"agreed": 0, "total": 2}));
}

#[test]
fn a_comparison_table_from_before_margins_gains_the_column() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    {
        let db = Db::open(&path).unwrap();
        let a = db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
        let b = db.insert_or_update_media(&fields(2, "anime"), Some("completed")).unwrap();
        drop(db);
        // The table as the first release created it, with one answer in it.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(&format!(
            "DROP TABLE comparison;
             CREATE TABLE comparison (id INTEGER PRIMARY KEY AUTOINCREMENT,
               media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')), criterion TEXT NOT NULL,
               a_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
               b_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
               result TEXT NOT NULL CHECK (result IN ('a','b','tie','skip')),
               a_score REAL NOT NULL, b_score REAL NOT NULL, created_at TEXT NOT NULL);
             INSERT INTO comparison (media_type, criterion, a_id, b_id, result, a_score, b_score, created_at)
               VALUES ('anime', 'story', {a}, {b}, 'a', 8.0, 7.5, '2026-12-01T00:00:00+00:00');"
        ))
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    // The old answer reads as "slightly": 8.0 over 7.5 agrees.
    assert_eq!(db.duel_consistency("anime").unwrap(), json!({"agreed": 1, "total": 1}));
    assert_eq!(db.duel_wins("anime").unwrap().len(), 1);
    // And a second open finds the column already there.
    drop(db);
    Db::open(&path).unwrap();
}

// ------------------------------------------- this or that: decimal scores ----
// AniList advanced scores carry one decimal (FR-91, FR-95).

#[test]
fn duel_compares_decimal_scores_in_tenths() {
    // f64 says 8.2 - 7.2 = 0.9999999999999996: still exactly "clearly".
    assert_eq!(duel::agrees(Outcome::A, Margin::Clearly, 8.2, 7.2), Some(true));
    assert_eq!(duel::agrees(Outcome::A, Margin::Way, 9.7, 7.7), Some(true));
    assert_eq!(duel::agrees(Outcome::B, Margin::Way, 7.7, 9.7), Some(true));
    assert_eq!(duel::agrees(Outcome::Tie, Margin::Slightly, 8.6, 7.2), Some(true)); // 1.4 apart
    assert_eq!(duel::agrees(Outcome::Tie, Margin::Slightly, 8.7, 7.2), Some(false)); // 1.5 apart
    for (hi, lo, m) in [(8.2, 7.2, Margin::Clearly), (9.7, 7.7, Margin::Way), (3.1, 2.6, Margin::Slightly)] {
        let titles = vec![
            duel_media(1, &["Action"], hi, 5.0, "2022-01-01", "app"),
            duel_media(2, &["Action"], lo, 5.0, "2025-01-01", "app"),
        ];
        let s = duel::suggest(&by_id(&titles), &[], &[ans_by(1, 2, Outcome::A, m)]);
        assert!(s.is_empty(), "{hi} over {lo} ({m:?}) agrees, got {s:?}");
    }
}

#[test]
fn duel_targets_from_decimal_scores_land_on_the_half_step_grid() {
    // Older 7.0 picked over 7.8: 7.8 + 0.5 = 8.3, snapped up to 8.5.
    let titles = vec![
        duel_media(1, &["Action"], 7.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 7.8, 5.0, "2025-01-01", "app"),
    ];
    let s = duel::suggest(&by_id(&titles), &[], &[ans_by(1, 2, Outcome::A, Margin::Slightly)]);
    assert_eq!((s[0].media_id, s[0].from, s[0].to), (1, 7.0, 8.5));
    // Older 7.8 passed over for 7.2: 7.2 - 0.5 = 6.7, snapped down to 6.5.
    let titles = vec![
        duel_media(1, &["Action"], 7.8, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 7.2, 5.0, "2025-01-01", "app"),
    ];
    let s = duel::suggest(&by_id(&titles), &[], &[ans_by(2, 1, Outcome::A, Margin::Slightly)]);
    assert_eq!((s[0].media_id, s[0].from, s[0].to), (1, 7.8, 6.5));
    // "About equal" from 3.3 down to 8.8: up to within 1.0, snapped up to 8.0.
    let titles = vec![
        duel_media(1, &["Action"], 3.3, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 8.8, 5.0, "2025-01-01", "app"),
    ];
    let s = duel::suggest(&by_id(&titles), &[], &[ans_by(1, 2, Outcome::Tie, Margin::Slightly)]);
    assert_eq!((s[0].media_id, s[0].to), (1, 8.0));
    for sug in &s {
        assert_eq!((sug.to * 2.0).fract(), 0.0, "{sug:?}");
    }
}

#[test]
fn duel_way_pick_with_no_room_clamps_to_the_end_of_the_scale() {
    // 2.0 "way better" than 9.0: 11.0 and 0.0 are both off the scale, so the
    // older title (1) goes as far as it can, to 10.0.
    let titles = vec![
        duel_media(1, &["Action"], 2.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 9.0, 5.0, "2025-01-01", "app"),
    ];
    let s = duel::suggest(&by_id(&titles), &[], &[ans_by(1, 2, Outcome::A, Margin::Way)]);
    assert_eq!((s[0].media_id, s[0].from, s[0].to), (1, 2.0, 10.0));
    // Already at the top: the other title drops to the bottom instead.
    let titles = vec![
        duel_media(1, &["Action"], 10.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 9.5, 5.0, "2025-01-01", "app"),
    ];
    // Full fix for 2 is 8.0, which is on the scale, so no clamping needed.
    let s = duel::suggest(&by_id(&titles), &[], &[ans_by(1, 2, Outcome::A, Margin::Way)]);
    assert_eq!((s[0].media_id, s[0].to), (2, 8.0));
    let titles = vec![
        duel_media(1, &["Action"], 10.0, 5.0, "2022-01-01", "app"),
        duel_media(2, &["Action"], 1.0, 5.0, "2025-01-01", "app"),
    ];
    // 1.0 "way better" than 10.0: neither full fix fits (12.0, -1.0), so the
    // older title (1) drops as far as it can, to 1.0.
    let s = duel::suggest(&by_id(&titles), &[], &[ans_by(2, 1, Outcome::A, Margin::Way)]);
    assert_eq!((s[0].media_id, s[0].from, s[0].to), (1, 10.0, 1.0));
}

#[tokio::test]
async fn duel_apply_keeps_decimal_scores_it_does_not_move_and_skips_only_the_bad_row() {
    let st = offline_state().await;
    login(&st);
    // AniList advanced scores, one decimal, on every criterion.
    let a = st.db.insert_or_update_media(&fields(201, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(a, &Scores { story: 7.2, characters: 8.1, animation: 6.4, audio: 7.7, enjoyment: 8.3 }).unwrap();
    let b = st.db.insert_or_update_media(&fields(202, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(b, &scores(7.0)).unwrap();
    let apply = json!({"changes": [
        {"media_id": a, "criterion": "story", "from": 7.2, "to": 8.5},
        {"media_id": b, "criterion": "story", "from": 7.0, "to": 7.3},
    ]});
    let (status, res) = call(&st, "POST", "/duel/apply", Some(apply)).await;
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["applied"].as_array().unwrap().len(), 1);
    assert_eq!(res["applied"][0]["media_id"].as_i64(), Some(a));
    assert_eq!(res["skipped"][0]["media_id"].as_i64(), Some(b));
    let r = st.db.get_media_by_id(a).unwrap().unwrap().rating.unwrap();
    assert_eq!((r.story, r.characters, r.animation, r.audio, r.enjoyment), (8.5, 8.1, Some(6.4), 7.7, 8.3));
    assert_eq!(st.db.get_media_by_id(b).unwrap().unwrap().rating.unwrap().story, 7.0);
}

#[tokio::test]
async fn duel_round_with_decimal_scores_suggests_only_real_on_grid_moves() {
    let st = offline_state().await;
    login(&st);
    let a = st.db.insert_or_update_media(&fields(301, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(a, &Scores { story: 8.2, ..scores(7.0) }).unwrap();
    std::thread::sleep(Duration::from_millis(2));
    let b = st.db.insert_or_update_media(&fields(302, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(b, &Scores { story: 7.2, ..scores(7.8) }).unwrap();
    let body = json!({"media_type": "anime", "answers": [
        {"a_id": a, "b_id": b, "criterion": "story", "result": "a", "margin": "clearly"},
        {"a_id": a, "b_id": b, "criterion": "characters", "result": "a"},
    ]});
    let (status, out) = call(&st, "POST", "/duel/answers", Some(body)).await;
    assert_eq!(status, 200, "{out}");
    // 8.2 clearly over 7.2 agrees; 7.0 over 7.8 doesn't, and a (older) goes to 8.5.
    assert_eq!((out["agreed"].as_i64(), out["total"].as_i64()), (Some(1), Some(2)));
    let sugg = out["suggestions"].as_array().unwrap();
    assert_eq!(sugg.len(), 1, "{out}");
    assert_eq!((sugg[0]["criterion"].as_str(), sugg[0]["from"].as_f64(), sugg[0]["to"].as_f64()), (Some("characters"), Some(7.0), Some(8.5)));
    let apply = json!({"changes": [{"media_id": a, "criterion": "characters", "from": 7.0, "to": 8.5}]});
    let (status, res) = call(&st, "POST", "/duel/apply", Some(apply)).await;
    assert_eq!((status, res["applied"].as_array().unwrap().len()), (200, 1), "{res}");
}

// ------------------------------------------------- insights batch (19-23) ----

/// One anime per row of (story, characters, animation, audio, enjoyment).
fn rate_anime(st: &Shared, first_id: i64, rows: &[[f64; 5]]) -> Vec<i64> {
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let id = st.db.insert_or_update_media(&fields(first_id + i as i64, "anime"), Some("completed")).unwrap();
            st.db.upsert_rating(id, &Scores { story: r[0], characters: r[1], animation: r[2], audio: r[3], enjoyment: r[4] }).unwrap();
            id
        })
        .collect()
}

#[test]
fn pearson_and_slope_handle_flat_and_short_inputs() {
    use myanimerank_lib::insights::{pearson, slope};
    assert_eq!(pearson(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]).map(|r| (r * 1e9).round()), Some(1e9));
    assert_eq!(pearson(&[1.0, 2.0, 3.0], &[6.0, 4.0, 2.0]).map(|r| (r * 1e9).round()), Some(-1e9));
    assert_eq!(pearson(&[5.0, 5.0, 5.0], &[1.0, 2.0, 3.0]), None);
    assert_eq!(pearson(&[1.0], &[1.0]), None);
    assert_eq!(slope(&[2000.0, 2010.0, 2020.0], &[9.0, 8.0, 7.0]).map(|s| (s * 1e9).round() / 1e9), Some(-0.1));
    assert_eq!(slope(&[2020.0, 2020.0], &[1.0, 9.0]), None);
}

#[tokio::test]
async fn taste_profile_names_the_criterion_that_tracks_the_rest_and_needs_five_real_ratings() {
    let st = offline_state().await;
    login(&st);
    // Characters rises with every other real signal; story is flat, and
    // animation and audio zig-zag at random.
    let rows = [
        [6.0, 4.0, 5.0, 7.0, 4.5],
        [6.0, 5.0, 8.0, 6.0, 5.0],
        [6.0, 6.0, 5.0, 7.0, 6.5],
        [6.0, 7.0, 8.0, 6.0, 7.0],
        [6.0, 8.0, 5.0, 7.0, 8.5],
    ];
    rate_anime(&st, 1, &rows[..4]);
    let (_, i) = call(&st, "GET", "/insights", None).await;
    assert_eq!(i["taste_profile"]["anime"]["top"], Value::Null, "four titles are too few");
    assert_eq!(i["taste_profile"]["anime"]["count"], 4);

    rate_anime(&st, 5, &rows[4..]);
    // A score copied from AniList (every criterion equal) doesn't count.
    let copied = st.db.insert_or_update_media(&fields(99, "anime"), None).unwrap();
    st.db.apply_remote_entry(copied, "completed", 12, 0, &Default::default(), Some(9.0), None, &db::now_iso()).unwrap();

    let (_, i) = call(&st, "GET", "/insights", None).await;
    let tp = &i["taste_profile"]["anime"];
    assert_eq!(tp["count"], 5, "{tp}");
    let crits = tp["criteria"].as_array().unwrap();
    assert_eq!(crits.len(), 5);
    let names: Vec<&str> = crits.iter().map(|c| c["criterion"].as_str().unwrap()).collect();
    assert_eq!(tp["top"], names[0]);
    assert!(["characters", "enjoyment"].contains(&names[0]), "{tp}");
    // Flat story predicts nothing and sorts last.
    assert_eq!(names[4], "story");
    assert_eq!(crits[4]["correlation"], Value::Null);
    assert_eq!(i["taste_profile"]["manga"]["top"], Value::Null);
}

#[tokio::test]
async fn studio_and_tag_averages_skip_thin_groups_and_compare_with_your_average() {
    let st = offline_state().await;
    login(&st);
    let titles = [
        (1, 9.0, vec!["Bones"], vec!["Found Family", "Time Travel"]),
        (2, 8.0, vec!["Bones"], vec!["Found Family"]),
        (3, 5.0, vec!["Madhouse"], vec!["Found Family", "Time Travel"]),
        (4, 6.0, vec!["Madhouse", "Bones"], vec!["Time Travel"]),
        (5, 7.0, vec!["Trigger"], vec!["Time Travel", "Time Travel"]),
    ];
    for (al, score, studios, tags) in &titles {
        let mut f = fields(*al, "anime");
        f.producers = studios.iter().map(|s| s.to_string()).collect();
        f.tags = tags.iter().map(|s| s.to_string()).collect();
        let id = st.db.insert_or_update_media(&f, Some("completed")).unwrap();
        st.db.upsert_rating(id, &scores(*score)).unwrap();
    }
    // Unrated titles never count.
    let mut unrated = fields(6, "anime");
    unrated.producers = vec!["Trigger".into()];
    st.db.insert_or_update_media(&unrated, None).unwrap();

    let (_, i) = call(&st, "GET", "/insights", None).await;
    let sa = &i["studio_affinity"];
    assert_eq!(sa["baseline"], 7.0);
    assert_eq!(sa["count"], 5);
    let studios: Vec<(&str, f64, i64)> = sa["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["studio"].as_str().unwrap(), r["avg_overall"].as_f64().unwrap(), r["count"].as_i64().unwrap()))
        .collect();
    // Trigger has one rated title, under the minimum of two.
    assert_eq!(studios, vec![("Bones", 23.0 / 3.0, 3), ("Madhouse", 5.5, 2)]);
    assert!((sa["rows"][0]["delta"].as_f64().unwrap() - (23.0 / 3.0 - 7.0)).abs() < 1e-9);

    let tags = i["tag_insights"]["anime"]["rows"].as_array().unwrap();
    let got: Vec<(&str, i64)> = tags.iter().map(|r| (r["tag"].as_str().unwrap(), r["count"].as_i64().unwrap())).collect();
    // A tag repeated on one title counts that title once.
    assert_eq!(got, vec![("Found Family", 3), ("Time Travel", 4)]);
    assert_eq!(tags[1]["avg_overall"], 6.75);
    assert_eq!(i["tag_insights"]["manga"]["rows"], json!([]));
    assert_eq!(i["tag_insights"]["manga"]["baseline"], Value::Null);
}

#[tokio::test]
async fn drop_analysis_buckets_where_you_drop_and_ranks_genres_by_drop_rate() {
    let st = offline_state().await;
    login(&st);
    let add = |al: i64, status: &str, progress: i64, genres: &[&str], episodes: Option<i64>| {
        let mut f = fields(al, "anime");
        f.genres = genres.iter().map(|g| g.to_string()).collect();
        f.episodes = episodes;
        let id = st.db.insert_or_update_media(&f, Some(status)).unwrap();
        if progress > 0 {
            st.db.update_progress(id, progress).unwrap();
        }
    };
    add(1, "dropped", 2, &["Action"], Some(12));
    add(2, "dropped", 3, &["Action", "Romance"], Some(24));
    add(3, "dropped", 0, &["Romance"], None);
    add(4, "dropped", 30, &["Action"], None);
    add(5, "completed", 12, &["Action"], Some(12));
    add(6, "completed", 12, &["Romance", "Comedy"], Some(12));
    add(7, "rewatching", 1, &["Comedy"], Some(12));
    add(8, "watching", 5, &["Action"], Some(12));
    add(9, "planning", 0, &["Action"], Some(12));

    let (_, i) = call(&st, "GET", "/insights", None).await;
    let d = &i["drop_analysis"]["anime"];
    assert_eq!((d["dropped"].as_i64(), d["finished"].as_i64()), (Some(4), Some(3)), "{d}");
    assert!((d["drop_rate"].as_f64().unwrap() - 4.0 / 7.0).abs() < 1e-9);
    assert_eq!(d["median_progress"], 2.5);
    // 2 of 12 and 3 of 24; titles with no known total are left out.
    assert!((d["median_percent"].as_f64().unwrap() - (2.0 / 12.0 + 3.0 / 24.0) / 2.0).abs() < 1e-9);
    let buckets: Vec<(&str, i64)> =
        d["buckets"].as_array().unwrap().iter().map(|b| (b["label"].as_str().unwrap(), b["count"].as_i64().unwrap())).collect();
    assert_eq!(buckets, vec![("0", 1), ("1", 0), ("2-3", 2), ("4-6", 0), ("7-12", 0), ("13-24", 0), ("25+", 1)]);
    let genres: Vec<(&str, i64, i64)> = d["genres"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["genre"].as_str().unwrap(), g["dropped"].as_i64().unwrap(), g["finished"].as_i64().unwrap()))
        .collect();
    // Action 3 of 4, Romance 2 of 3; Comedy was never dropped. Watching and
    // planning titles count for neither side.
    assert_eq!(genres, vec![("Action", 3, 1), ("Romance", 2, 1)]);

    let m = &i["drop_analysis"]["manga"];
    assert_eq!((m["dropped"].as_i64(), m["drop_rate"].clone()), (Some(0), Value::Null));
    assert_eq!(m["buckets"][1]["label"], "1-5");
}

#[tokio::test]
async fn bias_trends_read_release_decades_and_when_you_first_rated() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let st = AppState::new(Db::open(&path).unwrap(), AniList::with_url(&fake.url), Config { client_id: "1".into() });
    login(&st);
    // Older titles rated higher, and each later rating harsher.
    let rows = [(1995, 9.0, "2025-01-10"), (2003, 8.5, "2025-04-10"), (2008, 8.0, "2025-07-10"), (2015, 7.0, "2025-10-10"), (2022, 6.0, "2026-01-10")];
    let side = rusqlite::Connection::open(&path).unwrap();
    let mut ids = Vec::new();
    for (n, (year, score, date)) in rows.iter().enumerate() {
        let mut f = fields(n as i64 + 1, "anime");
        f.year = Some(*year);
        let id = st.db.insert_or_update_media(&f, Some("completed")).unwrap();
        ids.push(id);
        st.db.upsert_rating(id, &scores(*score)).unwrap();
        // First rated on `date`: the score history dates it.
        side.execute("UPDATE rating_history SET changed_at = ? WHERE media_id = ?", rusqlite::params![format!("{date}T12:00:00.000000+00:00"), id])
            .unwrap();
    }

    let (_, i) = call(&st, "GET", "/insights", None).await;
    let b = &i["bias_trends"]["anime"];
    let decades: Vec<(i64, i64)> =
        b["by_decade"].as_array().unwrap().iter().map(|d| (d["decade"].as_i64().unwrap(), d["count"].as_i64().unwrap())).collect();
    assert_eq!(decades, vec![(1990, 1), (2000, 2), (2010, 1), (2020, 1)]);
    assert_eq!(b["by_decade"][1]["avg_overall"], 8.25);
    assert!(b["release_slope_per_decade"].as_f64().unwrap() < -1.0, "{b}");
    let quarters: Vec<&str> = b["by_quarter"].as_array().unwrap().iter().map(|q| q["period"].as_str().unwrap()).collect();
    assert_eq!(quarters, vec!["2025 Q1", "2025 Q2", "2025 Q3", "2025 Q4", "2026 Q1"]);
    assert!(b["time_slope_per_year"].as_f64().unwrap() < -2.0, "{b}");
    assert_eq!(b["time_count"], 5);

    // Re-rating the 1995 title today keeps it in 2025 Q1.
    st.db.upsert_rating(ids[0], &scores(9.5)).unwrap();
    let (_, i) = call(&st, "GET", "/insights", None).await;
    assert_eq!(i["bias_trends"]["anime"]["by_quarter"][0]["count"], 1);

    // All first rated the same evening: no time trend, though release still has one.
    side.execute("UPDATE rating_history SET changed_at = '2025-01-10T12:00:00.000000+00:00'", []).unwrap();
    let (_, i) = call(&st, "GET", "/insights", None).await;
    assert_eq!(i["bias_trends"]["anime"]["time_slope_per_year"], Value::Null);
    assert!(i["bias_trends"]["anime"]["release_slope_per_decade"].is_number());
    assert_eq!(i["bias_trends"]["manga"]["by_decade"], json!([]));
}

// ------------------------------------------------------------ score history ----
// Backlog idea 4: every rating write is recorded, each title has a timeline,
// and a change can be undone.

/// The causes of a title's history, oldest first.
fn history_causes(st: &Shared, id: i64) -> Vec<String> {
    let mut h = st.db.rating_history(id).unwrap().unwrap();
    h.reverse();
    h.into_iter().map(|e| e.cause).collect()
}

#[test]
fn every_rating_change_is_recorded_once_with_what_moved() {
    let st_db = Db::open_in_memory().unwrap();
    let id = st_db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    assert_eq!(st_db.rating_history(id).unwrap(), Some(vec![]));
    assert_eq!(st_db.rating_history(999).unwrap(), None);

    st_db.upsert_rating(id, &Scores { story: 7.5, ..scores(8.0) }).unwrap();
    // Saving the same values again is not a change.
    st_db.upsert_rating(id, &Scores { story: 7.5, ..scores(8.0) }).unwrap();
    st_db.upsert_rating(id, &Scores { story: 8.5, ..scores(8.0) }).unwrap();

    let h = st_db.rating_history(id).unwrap().unwrap();
    assert_eq!(h.len(), 2);
    // Newest first.
    assert_eq!((h[0].cause.as_str(), h[0].story, h[0].first), ("rating", 8.5, false));
    assert_eq!(
        h[0].changes,
        vec![
            db::HistoryChange { criterion: "story".into(), from: 7.5, to: 8.5 },
            db::HistoryChange { criterion: "overall".into(), from: 7.9, to: 8.1 },
        ]
    );
    assert!(h[1].first && h[1].changes.is_empty());
    assert!(h[0].changed_at >= h[1].changed_at);
}

#[test]
fn manga_history_never_lists_audio_and_pull_overall_changes_are_recorded() {
    let st_db = Db::open_in_memory().unwrap();
    let id = st_db.insert_or_update_media(&fields(2, "manga"), Some("completed")).unwrap();
    st_db.apply_remote_entry(id, "completed", 10, 0, &Default::default(), Some(7.0), None, "2026-01-01T00:00:00+00:00").unwrap();
    // A pull that finds the same score writes nothing new.
    st_db.apply_remote_entry(id, "completed", 10, 0, &Default::default(), Some(7.0), None, "2026-01-02T00:00:00+00:00").unwrap();
    // An empty score isn't a rating.
    st_db.apply_remote_entry(id, "completed", 10, 0, &Default::default(), None, None, "2026-01-03T00:00:00+00:00").unwrap();
    st_db.apply_remote_entry(id, "completed", 10, 0, &Default::default(), Some(8.2), None, "2026-01-04T00:00:00+00:00").unwrap();
    let h = st_db.rating_history(id).unwrap().unwrap();
    assert_eq!(h.len(), 2);
    assert_eq!((h[1].source.as_str(), h[1].cause.as_str()), ("anilist", "pull"));
    assert_eq!(h[0].changes, vec![db::HistoryChange { criterion: "overall".into(), from: 7.0, to: 8.2 }]);
    assert_eq!(h[0].changed_at, "2026-01-04T00:00:00+00:00");

    st_db.upsert_rating(id, &Scores { story: 9.0, audio: 0.0, ..scores(8.0) }).unwrap();
    let h = st_db.rating_history(id).unwrap().unwrap();
    assert!(h[0].changes.iter().all(|c| c.criterion != "audio"), "{:?}", h[0].changes);
    assert_eq!(h[0].source, "app");
}

#[test]
fn a_rewatch_between_two_changes_is_flagged() {
    let st_db = Db::open_in_memory().unwrap();
    let id = st_db.insert_or_update_media(&fields(3, "anime"), Some("completed")).unwrap();
    st_db.upsert_rating(id, &scores(7.5)).unwrap();
    st_db.update_repeat_count(id, 1).unwrap();
    st_db.upsert_rating(id, &Scores { story: 8.5, ..scores(7.5) }).unwrap();
    st_db.upsert_rating(id, &Scores { story: 9.0, ..scores(7.5) }).unwrap();
    let h = st_db.rating_history(id).unwrap().unwrap();
    assert_eq!(h.iter().map(|e| e.after_rewatch).collect::<Vec<_>>(), [false, true, false]);
    assert_eq!(h[1].repeat_count, 1);
}

#[test]
fn ratings_from_before_score_history_get_one_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let id = {
        let d = Db::open(&path).unwrap();
        let id = d.insert_or_update_media(&fields(4, "anime"), Some("completed")).unwrap();
        d.upsert_rating(id, &scores(6.5)).unwrap();
        id
    };
    // As a library.db from before this feature: ratings, no history.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE rating_history; UPDATE rating SET updated_at = '2025-03-01T00:00:00+00:00'").unwrap();
    drop(conn);

    let d = Db::open(&path).unwrap();
    let h = d.rating_history(id).unwrap().unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!((h[0].cause.as_str(), h[0].overall, h[0].changed_at.as_str()), ("baseline", 6.5, "2025-03-01T00:00:00+00:00"));
    // Opening again adds nothing.
    drop(d);
    assert_eq!(Db::open(&path).unwrap().rating_history(id).unwrap().unwrap().len(), 1);
}

#[test]
fn deleting_a_title_deletes_its_history() {
    let st_db = Db::open_in_memory().unwrap();
    let id = st_db.insert_or_update_media(&fields(5, "anime"), Some("completed")).unwrap();
    st_db.upsert_rating(id, &scores(7.0)).unwrap();
    assert!(st_db.delete_media(id).unwrap());
    let again = st_db.insert_or_update_media(&fields(5, "anime"), Some("completed")).unwrap();
    assert_eq!(st_db.rating_history(again).unwrap(), Some(vec![]));
    assert!(st_db.score_changes("2000-01-01", "2100-01-01", None).unwrap().is_empty());
}

#[tokio::test]
async fn undo_and_restore_through_the_api_and_push() {
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(6, "anime"), Some("completed")).unwrap();
    st.db.set_anilist_list_entry_id(id, 1009).unwrap();
    st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();

    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), None).await.0, 409);
    let (s, _) = call(&st, "PUT", &format!("/media/{id}/rating"), Some(json!({"story": 7.0, "characters": 7.0, "animation": 7.0, "audio": 7.0, "enjoyment": 7.0}))).await;
    assert_eq!(s, 200);
    // One snapshot: nothing before it to go back to.
    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), None).await.0, 409);
    call(&st, "PUT", &format!("/media/{id}/rating"), Some(json!({"story": 9.0, "characters": 7.0, "animation": 7.0, "audio": 7.0, "enjoyment": 7.0}))).await;
    wait_for(|| fake.calls_containing("SaveMediaListEntry").len() >= 2).await;
    let pushes_before = fake.calls_containing("SaveMediaListEntry").len();

    let (s, b) = call(&st, "GET", &format!("/media/{id}/rating/history"), None).await;
    assert_eq!(s, 200);
    let hist = b["history"].as_array().unwrap();
    assert_eq!(hist.len(), 2);
    assert_eq!(hist[0]["changes"], json!([{"criterion": "story", "from": 7.0, "to": 9.0}, {"criterion": "overall", "from": 7.0, "to": 7.4}]));
    let first_id = hist[1]["id"].as_i64().unwrap();

    // Undo: back to 7.0, recorded, and pushed like any rating change.
    let (s, b) = call(&st, "POST", &format!("/media/{id}/rating/undo"), None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!((b["changed"].as_bool(), b["rating"]["story"].as_f64(), b["rating"]["overall"].as_f64()), (Some(true), Some(7.0), Some(7.0)));
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().story, 7.0);
    let h = st.db.rating_history(id).unwrap().unwrap();
    assert_eq!((h[0].cause.as_str(), h[0].restored_from), ("undo", Some(first_id)));
    wait_for(|| fake.calls_containing("SaveMediaListEntry").len() > pushes_before).await;
    assert_eq!(fake.calls_containing("SaveMediaListEntry").last().unwrap()["score"], 7.0);

    // Undo again: redoes.
    let (_, b) = call(&st, "POST", &format!("/media/{id}/rating/undo"), None).await;
    assert_eq!(b["rating"]["story"], 9.0);

    // Restore any snapshot; restoring the current values writes nothing.
    let (s, b) = call(&st, "POST", &format!("/media/{id}/rating/restore"), Some(json!({"history_id": first_id}))).await;
    assert_eq!((s, b["changed"].as_bool(), b["rating"]["story"].as_f64()), (200, Some(true), Some(7.0)));
    let n = st.db.rating_history(id).unwrap().unwrap().len();
    let (s, b) = call(&st, "POST", &format!("/media/{id}/rating/restore"), Some(json!({"history_id": first_id}))).await;
    assert_eq!((s, b["changed"].as_bool()), (200, Some(false)));
    assert_eq!(st.db.rating_history(id).unwrap().unwrap().len(), n);

    // Another title's snapshot, or a missing title, is refused.
    let other = st.db.insert_or_update_media(&fields(7, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(other, &scores(5.0)).unwrap();
    let other_snap = st.db.rating_history(other).unwrap().unwrap()[0].id;
    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/restore"), Some(json!({"history_id": other_snap}))).await.0, 409);
    assert_eq!(call(&st, "POST", "/media/999/rating/undo", None).await.0, 404);
    assert_eq!(call(&st, "GET", "/media/999/rating/history", None).await.0, 404);
}

#[tokio::test]
async fn undo_restores_a_rating_copied_from_anilist_as_copied() {
    let st = offline_state().await;
    login(&st);
    let id = st.db.insert_or_update_media(&fields(8, "anime"), Some("completed")).unwrap();
    st.db.apply_remote_entry(id, "completed", 12, 0, &Default::default(), Some(7.8), None, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.upsert_rating(id, &scores(9.0)).unwrap();
    let (s, b) = call(&st, "POST", &format!("/media/{id}/rating/undo"), None).await;
    assert_eq!(s, 200, "{b}");
    let r = st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap();
    // AniList's exact overall, criteria still marked as copied.
    assert_eq!((r.overall, r.story, r.source.as_str()), (7.8, 8.0, "anilist"));
}

#[tokio::test]
async fn score_changes_over_a_window_rank_the_biggest_risers_first() {
    let st = offline_state().await;
    login(&st);
    let rated = |n: i64, mt: &str| {
        let id = st.db.insert_or_update_media(&fields(n, mt), Some("completed")).unwrap();
        st.db.apply_remote_entry(id, "completed", 1, 0, &Default::default(), Some(6.0), None, "2025-06-01T00:00:00+00:00").unwrap();
        id
    };
    let (riser, faller, steady) = (rated(10, "anime"), rated(11, "anime"), rated(12, "anime"));
    let manga = rated(13, "manga");
    st.db.apply_remote_entry(riser, "completed", 1, 0, &Default::default(), Some(7.0), None, "2026-02-01T00:00:00+00:00").unwrap();
    st.db.apply_remote_entry(riser, "completed", 1, 0, &Default::default(), Some(8.5), None, "2026-03-01T00:00:00+00:00").unwrap();
    st.db.apply_remote_entry(faller, "completed", 1, 0, &Default::default(), Some(5.0), None, "2026-04-01T00:00:00+00:00").unwrap();
    st.db.apply_remote_entry(manga, "completed", 1, 0, &Default::default(), Some(9.0), None, "2026-05-01T00:00:00+00:00").unwrap();
    // Changed after the window: doesn't count.
    st.db.apply_remote_entry(steady, "completed", 1, 0, &Default::default(), Some(9.0), None, "2027-01-05T00:00:00+00:00").unwrap();
    let new = st.db.insert_or_update_media(&fields(14, "anime"), Some("completed")).unwrap();
    st.db.apply_remote_entry(new, "completed", 1, 0, &Default::default(), Some(8.0), None, "2026-07-01T00:00:00+00:00").unwrap();

    let (s, b) = call(&st, "GET", "/history/changes?from=2026-01-01&to=2027-01-01&media_type=anime", None).await;
    assert_eq!(s, 200, "{b}");
    let rows = b["changes"].as_array().unwrap();
    type Row = (i64, Option<f64>, f64, Option<f64>, i64);
    let got: Vec<Row> = rows
        .iter()
        .map(|r| (r["media_id"].as_i64().unwrap(), r["before"].as_f64(), r["after"].as_f64().unwrap(), r["delta"].as_f64(), r["changes"].as_i64().unwrap()))
        .collect();
    assert_eq!(got, vec![(riser, Some(6.0), 8.5, Some(2.5), 2), (faller, Some(6.0), 5.0, Some(-1.0), 1), (new, None, 8.0, None, 1)]);
    assert_eq!(rows[0]["title"], "Title 10");
    assert_eq!(rows[0]["first_changed_at"], "2026-02-01T00:00:00+00:00");

    let (_, both) = call(&st, "GET", "/history/changes?from=2026-01-01&to=2027-01-01", None).await;
    assert_eq!(both["changes"].as_array().unwrap().len(), 4);
    assert_eq!(call(&st, "GET", "/history/changes?from=2026-01-01", None).await.0, 422);
    assert_eq!(call(&st, "GET", "/history/changes?from=2026-01-01&to=2027-01-01&media_type=both", None).await.0, 400);
}

// ------------------------------------------------------------ backups (38) ----

use myanimerank_lib::backup::{self, Kind};

fn state_at(fake: &Fake, path: &std::path::Path) -> Shared {
    AppState::new(Db::open(path).unwrap(), AniList::with_url(&fake.url), Config { client_id: "1".into() })
}

fn user_version(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path).unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap()
}

fn has_column(path: &std::path::Path, table: &str, col: &str) -> bool {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?"), [col], |r| r.get(0))
        .unwrap()
}

/// A library as an older build left it: one title, version 0, and a
/// migration still to run (comparison.margin missing).
fn legacy_library(path: &std::path::Path) {
    let db = Db::open(path).unwrap();
    db.insert_or_update_media(&fields(1, "anime"), Some("watching")).unwrap();
    drop(db);
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("ALTER TABLE comparison DROP COLUMN margin; PRAGMA user_version = 0;").unwrap();
    // Opening it the first time made a migration backup of its own; start clean.
    let _ = std::fs::remove_dir_all(backup::folder_for(path));
}

fn kinds(list: &[backup::Backup]) -> Vec<Kind> {
    list.iter().map(|b| b.kind).collect()
}

#[test]
fn a_new_library_gets_the_schema_version_and_no_backup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let db = Db::open(&path).unwrap();
    assert_eq!(user_version(&path), db::SCHEMA_VERSION);
    assert!(db.list_backups().unwrap().is_empty());
}

#[test]
fn an_older_library_is_backed_up_before_it_is_migrated_and_only_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    legacy_library(&path);

    let db = Db::open(&path).unwrap();
    let list = db.list_backups().unwrap();
    assert_eq!(kinds(&list), vec![Kind::Migration]);
    assert_eq!((list[0].titles, list[0].rated), (Some(1), Some(0)));
    // The snapshot is the library as it was before migrating.
    let snap = backup::folder_for(&path).join(&list[0].name);
    assert_eq!(user_version(&snap), 0);
    assert!(!has_column(&snap, "comparison", "margin"));
    // The library itself is migrated and versioned.
    assert_eq!(user_version(&path), db::SCHEMA_VERSION);
    assert!(has_column(&path, "comparison", "margin"));
    drop(db);

    // Up to date now: reopening takes no further backup.
    let db = Db::open(&path).unwrap();
    assert_eq!(db.list_backups().unwrap().len(), 1);
}

#[test]
fn a_migration_never_runs_if_its_backup_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    legacy_library(&path);
    // A file where the backups folder should be: the snapshot can't be written.
    std::fs::write(backup::folder_for(&path), b"in the way").unwrap();

    let err = Db::open(&path).err().expect("open must fail").to_string();
    assert!(err.contains("Could not back up the library"), "{err}");
    assert_eq!(user_version(&path), 0);
    assert!(!has_column(&path, "comparison", "margin"));
}

#[tokio::test]
async fn every_pull_is_preceded_by_a_backup() {
    let fake = fake_anilist(|q, v| {
        match (q.contains("MediaListCollection"), v["type"].as_str()) {
            (true, Some("ANIME")) => (200, collection(vec![list_node(1, "ANIME", 1_700_000_000, 8.5)]), None),
            (true, Some("MANGA")) => (200, collection(vec![]), None),
            _ => (500, json!({}), None),
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let st = state_at(&fake, &dir.path().join("library.db"));
    login(&st);

    sync::pull(&st).await.unwrap();
    let list = st.db.list_backups().unwrap();
    assert_eq!(kinds(&list), vec![Kind::Pull]);
    // Taken before the Pull imported anything.
    assert_eq!(list[0].titles, Some(0));
    sync::pull(&st).await.unwrap();
    assert_eq!(kinds(&st.db.list_backups().unwrap()), vec![Kind::Pull, Kind::Pull]);
}

#[tokio::test]
async fn a_pull_while_logged_out_takes_no_backup() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let dir = tempfile::tempdir().unwrap();
    let st = state_at(&fake, &dir.path().join("library.db"));
    assert!(sync::pull(&st).await.is_err());
    assert!(st.db.list_backups().unwrap().is_empty());
}

#[tokio::test]
async fn back_up_now_and_restore_round_trip_through_the_api() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let st = state_at(&fake, &path);
    login(&st);
    let kept = st.db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(kept, &scores(8.0)).unwrap();
    // Backlog 46: the snapshot carries a saved queued push of its own.
    st.db.queue_push(kept).unwrap();

    let (s, b) = call(&st, "POST", "/backups", None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["folder"].as_str().unwrap(), backup::folder_for(&path).display().to_string());
    let snap = b["backups"][0].clone();
    assert_eq!((snap["kind"].as_str(), snap["titles"].as_i64(), snap["rated"].as_i64()), (Some("manual"), Some(1), Some(1)));

    // Change the library after the snapshot.
    st.db.delete_media(kept).unwrap();
    let added = st.db.insert_or_update_media(&fields(2, "manga"), Some("reading")).unwrap();
    st.db.queue_push(added).unwrap();

    let name = snap["name"].as_str().unwrap();
    let (s, b) = call(&st, "POST", &format!("/backups/{name}/restore"), None).await;
    assert_eq!(s, 200, "{b}");
    // The library is the snapshot again, on the same open connection.
    let back = st.db.get_media_by_anilist_id(1).unwrap().expect("restored title");
    assert_eq!(back.rating.unwrap().overall, 8.0);
    assert!(st.db.get_media_by_anilist_id(2).unwrap().is_none());
    assert!(st.db.is_connected());
    // Pushes queued for the replaced library, and any saved in the
    // snapshot, are dropped.
    assert!(st.db.queued_pushes().unwrap().is_empty());
    // The replaced library was saved first, so the restore can be undone.
    let listed: Vec<&str> = b["backups"].as_array().unwrap().iter().map(|x| x["kind"].as_str().unwrap()).collect();
    assert_eq!(listed, vec!["restore", "manual"]);
    let undo = b["backups"][0]["name"].as_str().unwrap().to_string();
    assert_eq!(b["backups"][0]["titles"].as_i64(), Some(1));
    let (s, _) = call(&st, "POST", &format!("/backups/{undo}/restore"), None).await;
    assert_eq!(s, 200);
    assert!(st.db.get_media_by_anilist_id(2).unwrap().is_some());
    assert!(st.db.get_media_by_anilist_id(1).unwrap().is_none());
}

#[tokio::test]
async fn restoring_an_older_backup_migrates_it() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    legacy_library(&path);
    let st = state_at(&fake, &path);
    login(&st);
    let name = st.db.list_backups().unwrap()[0].name.clone();

    let (s, _) = call(&st, "POST", &format!("/backups/{name}/restore"), None).await;
    assert_eq!(s, 200);
    assert!(has_column(&path, "comparison", "margin"));
    assert_eq!(user_version(&path), db::SCHEMA_VERSION);
    assert!(st.db.get_media_by_anilist_id(1).unwrap().is_some());
}

#[tokio::test]
async fn restore_only_accepts_this_folders_backups() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let st = state_at(&fake, &path);
    login(&st);
    st.db.insert_or_update_media(&fields(1, "anime"), Some("watching")).unwrap();

    for name in ["library.db", "..%2Flibrary.db", "library-20260101-000000-000-manual.db", "library-20260101-000000-000-bogus.db"] {
        let (s, _) = call(&st, "POST", &format!("/backups/{name}/restore"), None).await;
        assert_eq!(s, 404, "{name}");
    }
    // A file with a backup's name that isn't a library is refused, and
    // nothing changes (no "before restore" snapshot either).
    let folder = backup::folder_for(&path);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("library-20260101-000000-000-manual.db"), b"not sqlite").unwrap();
    let (s, _) = call(&st, "POST", "/backups/library-20260101-000000-000-manual.db/restore", None).await;
    assert_eq!(s, 500);
    assert!(st.db.get_media_by_anilist_id(1).unwrap().is_some());
    assert!(!st.db.list_backups().unwrap().iter().any(|b| b.kind == Kind::Restore));
}

#[test]
fn each_kind_keeps_only_its_newest_backups() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("library.db")).unwrap();
    db.backup(Kind::Update).unwrap();
    let mut made = Vec::new();
    for _ in 0..backup::KEEP_PER_KIND + 3 {
        made.push(db.backup(Kind::Pull).unwrap());
    }
    let list = db.list_backups().unwrap();
    assert_eq!(list.iter().filter(|b| b.kind == Kind::Pull).count(), backup::KEEP_PER_KIND);
    // The Pull flood didn't push out the other kind.
    assert_eq!(list.iter().filter(|b| b.kind == Kind::Update).count(), 1);
    // The oldest three went; the newest is first in the list.
    assert!(made[..3].iter().all(|p| !p.exists()));
    assert!(made[3..].iter().all(|p| p.exists()));
    assert_eq!(list[0].name, made.last().unwrap().file_name().unwrap().to_str().unwrap());
}

#[test]
fn the_daily_backup_is_taken_once_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("library.db")).unwrap();
    db.backup_if_due(Kind::Daily, chrono::Duration::hours(20));
    db.backup_if_due(Kind::Daily, chrono::Duration::hours(20));
    assert_eq!(kinds(&db.list_backups().unwrap()), vec![Kind::Daily]);
    // Once the newest is older than the interval, another is taken.
    db.backup_if_due(Kind::Daily, chrono::Duration::zero());
    assert_eq!(db.list_backups().unwrap().len(), 2);
}

#[tokio::test]
async fn an_in_memory_library_has_no_backups() {
    let st = offline_state().await;
    login(&st);
    assert_eq!(call(&st, "GET", "/backups", None).await, (200, json!({"folder": null, "keep_per_kind": backup::KEEP_PER_KIND, "backups": []})));
    assert_eq!(call(&st, "POST", "/backups", None).await.0, 409);
    // The automatic kinds are a quiet no-op there.
    st.db.backup_quietly(Kind::Pull);
}

// ---------------------------------------------------------- group consensus ----

fn fresh() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// You, Amy (42) and Ben (43) as a group, plus Cal (44), a friend outside it.
async fn group_fixture() -> (Fake, Shared) {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    login(&st);
    mine(&st, 1, "anime", "completed", Some(9.0), &["Action"]);
    mine(&st, 2, "anime", "completed", Some(6.0), &["Drama"]);
    mine(&st, 3, "anime", "completed", Some(8.0), &["Action"]);
    // On your Planning list, with AniList's community score and no outside score.
    let mut f = fields(10, "anime");
    f.genres = vec!["Comedy".into()];
    f.avg_score = Some(7.0);
    st.db.insert_or_update_media(&f, Some("planning")).unwrap();
    // A manga never shows up in an anime group.
    mine(&st, 30, "manga", "completed", Some(9.0), &["Action"]);
    let amy = vec![
        their(1, "anime", "completed", Some(9.0), &["Action"]),
        their(2, "anime", "completed", Some(10.0), &["Drama"]),
        their(3, "anime", "completed", Some(7.0), &["Action"]),
        their(4, "anime", "completed", Some(8.0), &["Action"]),
        their(11, "anime", "planning", None, &["Comedy"]),
    ];
    let ben = vec![
        their(1, "anime", "completed", Some(8.0), &["Action"]),
        their(3, "anime", "dropped", Some(5.0), &["Action"]),
        their(4, "anime", "completed", Some(8.0), &["Action"]),
        their(31, "manga", "completed", Some(9.0), &["Action"]),
    ];
    let cal = vec![
        their(20, "anime", "completed", Some(9.0), &["Action"]),
        their(21, "anime", "completed", Some(6.0), &["Drama"]),
        their(1, "anime", "completed", Some(10.0), &["Action"]),
        their(4, "anime", "completed", Some(9.0), &["Action"]), // Amy has seen it
        their(11, "anime", "completed", Some(8.0), &["Comedy"]),
        their(22, "anime", "completed", None, &["Action"]), // unscored: no support
    ];
    st.db.replace_friend_list(&friend_list(42, "Amy", amy), &fresh()).unwrap();
    st.db.replace_friend_list(&friend_list(43, "Ben", ben), &fresh()).unwrap();
    st.db.replace_friend_list(&friend_list(44, "Cal", cal), &fresh()).unwrap();
    (fake, st)
}

#[tokio::test]
async fn group_consensus_ranks_by_average_minus_disagreement() {
    let (fake, st) = group_fixture().await;
    let (s, b) = call(&st, "GET", "/friends/group?ids=42,43&media_type=anime", None).await;
    assert_eq!(s, 200, "{b}");
    assert!(fake.calls().is_empty()); // fresh lists: nothing calls AniList

    let names: Vec<&str> = b["members"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["You", "Amy", "Ben"]);
    assert_eq!(b["members"][0]["is_you"], json!(true));
    assert_eq!(b["members"][0]["anilist_user_id"], Value::Null);
    assert_eq!((b["members"][0]["rated"].as_i64(), b["members"][2]["rated"].as_i64()), (Some(3), Some(3)));
    assert_eq!(b["min_raters"], json!(2));

    // 1: 9, 9, 8 -> 8.4.  4: 8, 8 -> 8.0.  2: 6, 10 -> 8 - 0.5 * 2 = 7.0.
    // 3: 8, 7, 5 -> 6.0. A title only one of you scored never ranks.
    let r = &b["ranking"];
    assert_eq!(ids(r), [1, 4, 2, 3]);
    assert_eq!(r[0]["scores"], json!([9.0, 9.0, 8.0]));
    assert_eq!((r[0]["consensus"].as_f64(), r[0]["mean"].as_f64(), r[0]["raters"].as_i64()), (Some(8.4), Some(8.7), Some(3)));
    assert_eq!(r[1]["scores"], json!([null, 8.0, 8.0]));
    assert_eq!(r[1]["media_id"], Value::Null); // not in your library
    assert!(r[2]["media_id"].is_i64());
    assert_eq!((r[2]["consensus"].as_f64(), r[2]["spread"].as_f64()), (Some(7.0), Some(4.0)));
    assert_eq!(r[3]["consensus"].as_f64(), Some(6.0));

    // Biggest spread first; a title you all scored the same isn't divisive.
    assert_eq!(ids(&b["divisive"]), [2, 3, 1]);

    // Under 5 shared titles no pair has a match, so the group has no harmony.
    assert_eq!(b["harmony"]["score"], Value::Null);
    assert_eq!(b["harmony"]["closest"], Value::Null);
    let shared: Vec<i64> = b["harmony"]["pairs"].as_array().unwrap().iter().map(|p| p["shared"].as_i64().unwrap()).collect();
    assert_eq!(shared, [3, 2, 3]); // You-Amy, You-Ben, Amy-Ben
}

#[tokio::test]
async fn group_watch_together_lists_what_nobody_in_the_group_has_seen() {
    let (_, st) = group_fixture().await;
    let (_, b) = call(&st, "GET", "/friends/group?ids=42,43&media_type=anime", None).await;
    let w = &b["watch_together"];
    // 1 and 4 are seen. The group averages 7.8 over its 10 scores, and leans
    // +0.1 on Action (you +0.8, Amy -0.5, Ben 0).
    // 20: (9 + 7.8) / 2 = 8.4, +0.1 -> 8.5.  11: (8 + 7.8) / 2 = 7.9, on Amy's
    // Planning list.  10: your Planning list, community 7.0.  21: 6.9.
    assert_eq!(ids(w), [20, 11, 10, 21]);
    assert_eq!((w[0]["fit"].as_f64(), w[0]["base"].as_f64(), w[0]["lean"].as_f64()), (Some(8.5), Some(8.4), Some(0.1)));
    assert_eq!((w[0]["supporters"].as_i64(), &w[0]["planned_by"]), (Some(1), &json!([])));
    assert_eq!(w[1]["planned_by"], json!(["Amy"]));
    assert_eq!((w[2]["fit"].as_f64(), w[2]["supporters"].as_i64(), &w[2]["planned_by"]), (Some(7.0), Some(0), &json!(["You"])));

    // Cal in the group: what Cal has seen drops out, and nobody outside is left.
    let (_, b) = call(&st, "GET", "/friends/group?ids=42,43,44&media_type=anime", None).await;
    assert_eq!(ids(&b["watch_together"]), [10]);
    assert_eq!(b["min_raters"], json!(2));
    // A removed friend no longer counts from outside the group either.
    call(&st, "DELETE", "/friends/44", None).await;
    let (_, b) = call(&st, "GET", "/friends/group?ids=42,43&media_type=anime", None).await;
    assert_eq!(ids(&b["watch_together"]), [10]);
}

#[tokio::test]
async fn group_harmony_averages_every_pairs_taste_match() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    login(&st);
    for id in 1..=5 {
        mine(&st, id, "anime", "completed", Some(8.0), &["Action"]);
    }
    let list = |v: f64| (1..=5).map(|id| their(id, "anime", "completed", Some(v), &["Action"])).collect::<Vec<_>>();
    st.db.replace_friend_list(&friend_list(42, "Amy", list(8.0)), &fresh()).unwrap();
    st.db.replace_friend_list(&friend_list(43, "Ben", list(5.0)), &fresh()).unwrap();
    let (_, b) = call(&st, "GET", "/friends/group?ids=42,43&media_type=anime", None).await;
    // You-Amy 100%, You-Ben and Amy-Ben 3 apart: 100 * (1 - 3/9) = 67%.
    assert_eq!(b["harmony"]["score"], json!(78));
    assert_eq!(b["harmony"]["closest"], json!({"a": "You", "b": "Amy", "match": 100}));
    assert_eq!(b["harmony"]["furthest"], json!({"a": "You", "b": "Ben", "match": 67}));
    // A group of you and one friend has one pair: no separate furthest.
    let (_, b) = call(&st, "GET", "/friends/group?ids=43&media_type=anime", None).await;
    assert_eq!((b["harmony"]["score"].as_i64(), &b["harmony"]["furthest"]), (Some(67), &Value::Null));
}

#[tokio::test]
async fn group_consensus_checks_its_input() {
    let (fake, st) = group_fixture().await;
    let nine = (42..51).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    for (path, status) in [
        ("/friends/group?media_type=anime".to_string(), 422),
        ("/friends/group?ids=42".to_string(), 422),
        ("/friends/group?ids=42&media_type=movie".to_string(), 400),
        ("/friends/group?ids=&media_type=anime".to_string(), 400),
        (format!("/friends/group?ids={nine}&media_type=anime"), 400),
        ("/friends/group?ids=42,x&media_type=anime".to_string(), 422),
        ("/friends/group?ids=42,99&media_type=anime".to_string(), 404),
    ] {
        assert_eq!(call(&st, "GET", &path, None).await.0, status, "{path}");
    }
    // The same friend twice counts once.
    let (s, b) = call(&st, "GET", "/friends/group?ids=42,42&media_type=anime", None).await;
    assert_eq!((s, b["members"].as_array().unwrap().len()), (200, 2));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn group_consensus_refetches_a_stale_list_and_falls_back_to_the_stored_copy() {
    let (fake, st) = group_fixture().await;
    st.db.replace_friend_list(&friend_list(45, "Old", vec![their(1, "anime", "completed", Some(2.0), &[])]), "2026-01-01T00:00:00+00:00").unwrap();
    let (s, b) = call(&st, "GET", "/friends/group?ids=42,45&media_type=anime", None).await;
    assert_eq!(s, 200, "{b}");
    // AniList was asked for Old's list (only), failed, and the stored copy was used.
    assert!(!fake.calls().is_empty());
    let one = b["ranking"].as_array().unwrap().iter().find(|r| r["anilist_id"] == 1).unwrap();
    assert_eq!(one["scores"], json!([9.0, 9.0, 2.0]));
}

// ------------------------------------------------------- drag to reorder ----
// Backlog idea 1, PRD 4.18, FR-121 to FR-124.

use myanimerank_lib::reorder::{self, Key, PlanError, Role};

/// A rated title with these criteria (anime: 5, manga: 4) and its overall
/// computed like the upsert does.
fn ro_media(id: i64, media_type: &str, c: &[f64], source: &str) -> Media {
    let s = if media_type == "anime" {
        Scores { story: c[0], characters: c[1], animation: c[2], audio: c[3], enjoyment: c[4] }
    } else {
        Scores { story: c[0], characters: c[1], animation: c[2], audio: 0.0, enjoyment: c[3] }
    };
    let overall = myanimerank_lib::db::compute_overall(media_type, &s);
    let mut m = duel_media(id, &["Action"], 0.0, 0.0, "2024-01-01", source);
    m.fields.media_type = media_type.into();
    m.rating = Some(Rating {
        story: s.story,
        characters: s.characters,
        animation: Some(s.animation),
        audio: s.audio,
        enjoyment: s.enjoyment,
        overall,
        updated_at: "2024-01-01".into(),
        source: source.into(),
    });
    m
}

fn ro_plan(titles: &[Media], order: &[i64], moved: i64, key: Key) -> Result<reorder::Plan, PlanError> {
    let refs: Vec<&Media> = titles.iter().collect();
    reorder::plan(&refs, order, moved, key)
}

#[test]
fn reorder_moves_only_the_dragged_title_when_there_is_room() {
    let titles = vec![
        ro_media(1, "anime", &[8.5, 8.5, 8.5, 8.0, 8.5], "app"), // 8.4
        ro_media(2, "anime", &[8.0; 5], "app"),                  // 8.0
        ro_media(3, "anime", &[6.0; 5], "app"),                  // 6.0, dragged between
    ];
    let plan = ro_plan(&titles, &[1, 3, 2], 3, Key::Overall).unwrap();
    assert_eq!(plan.suggestions.len(), 1);
    let s = &plan.suggestions[0];
    assert_eq!((s.media_id, s.role.clone(), s.value_from, s.value_to), (3, Role::Moved, 6.0, 8.1));
    // Lowest criterion first, criteria order on a tie: every criterion to 8.0, then Story to 8.5.
    let to: Vec<(String, f64)> = s.changes.iter().map(|c| (c.criterion.clone(), c.to)).collect();
    assert_eq!(to, vec![("story".into(), 8.5), ("characters".into(), 8.0), ("animation".into(), 8.0), ("audio".into(), 8.0), ("enjoyment".into(), 8.0)]);
    assert_eq!((s.above_id, s.above_value, s.below_id, s.below_value), (Some(1), Some(8.4), Some(2), Some(8.0)));

    // Dragged to the top: just past the old leader, no further.
    let plan = ro_plan(&titles, &[2, 1, 3], 2, Key::Overall).unwrap();
    let s = &plan.suggestions[0];
    assert_eq!((s.media_id, s.value_to), (2, 8.5));

    // Already in place: nothing to change.
    assert!(ro_plan(&titles, &[1, 2, 3], 3, Key::Overall).unwrap().suggestions.is_empty());
    // A stale page order is ranked again by current scores around the drop.
    assert!(ro_plan(&titles, &[2, 1, 3], 3, Key::Overall).unwrap().suggestions.is_empty());
}

#[test]
fn reorder_makes_room_when_the_neighbours_are_too_close() {
    let titles = vec![
        ro_media(1, "anime", &[8.0, 8.0, 8.0, 8.5, 8.5], "app"), // 8.2
        ro_media(2, "anime", &[8.0, 8.0, 8.0, 8.0, 8.5], "app"), // 8.1
        ro_media(3, "anime", &[7.0, 7.0, 7.0, 7.0, 7.0], "app"), // 7.0
        ro_media(4, "anime", &[6.0; 5], "app"),
    ];
    let plan = ro_plan(&titles, &[1, 4, 2, 3], 4, Key::Overall).unwrap();
    // Down plan: the moved title to 8.1, and the 8.1 below it to 8.0
    // (cheaper than the moved title to 8.2 and the 8.2 above it to 8.3).
    let got: Vec<(i64, Role, f64, f64)> = plan.suggestions.iter().map(|s| (s.media_id, s.role.clone(), s.value_from, s.value_to)).collect();
    assert_eq!(got, vec![(4, Role::Moved, 6.0, 8.1), (2, Role::Lowered, 8.1, 8.0)]);
    // The lowered title moves its highest criterion, and says what it stays below.
    let lowered = &plan.suggestions[1];
    assert_eq!(lowered.changes.len(), 1);
    assert_eq!((lowered.changes[0].criterion.as_str(), lowered.changes[0].to), ("enjoyment", 8.0));
    assert_eq!((lowered.above_id, lowered.above_value), (Some(4), Some(8.1)));
    // It stops at the 7.0, which is already clear.
    assert!(plan.suggestions.iter().all(|s| s.media_id != 3));
}

#[test]
fn reorder_at_the_top_goes_as_high_as_the_scale_allows() {
    let titles = vec![ro_media(1, "anime", &[10.0; 5], "app"), ro_media(2, "anime", &[9.0; 5], "app"), ro_media(3, "anime", &[6.0; 5], "app")];
    let plan = ro_plan(&titles, &[3, 1, 2], 3, Key::Overall).unwrap();
    let got: Vec<(i64, f64)> = plan.suggestions.iter().map(|s| (s.media_id, s.value_to)).collect();
    assert_eq!(got, vec![(3, 10.0), (1, 9.9)]);
    // Dropped at the bottom: only below the last title.
    let plan = ro_plan(&titles, &[3, 2, 1], 1, Key::Overall).unwrap();
    assert_eq!(plan.suggestions.iter().map(|s| (s.media_id, s.value_to)).collect::<Vec<_>>(), vec![(1, 5.9)]);
}

#[test]
fn reorder_by_a_criterion_moves_only_that_criterion() {
    let titles = vec![
        ro_media(1, "anime", &[9.0, 5.0, 5.0, 5.0, 5.0], "app"),
        ro_media(2, "anime", &[7.0, 5.0, 5.0, 5.0, 5.0], "app"),
        ro_media(3, "anime", &[6.0, 9.0, 9.0, 9.0, 9.0], "app"),
    ];
    let plan = ro_plan(&titles, &[1, 3, 2], 3, Key::Criterion("story")).unwrap();
    assert_eq!(plan.suggestions.len(), 1);
    let s = &plan.suggestions[0];
    assert_eq!(s.changes.len(), 1);
    assert_eq!((s.changes[0].criterion.as_str(), s.changes[0].from, s.changes[0].to), ("story", 6.0, 7.5));
    assert_eq!((s.value_from, s.value_to), (6.0, 7.5));
    // A decimal criterion snaps onto the 0.5 grid: 7.2 dropped above 7.5 goes to 8.0.
    let mut t = titles.clone();
    t[2] = ro_media(3, "anime", &[7.2, 9.0, 9.0, 9.0, 9.0], "app");
    t[1] = ro_media(2, "anime", &[7.5, 5.0, 5.0, 5.0, 5.0], "app");
    let plan = ro_plan(&t, &[1, 3, 2], 3, Key::Criterion("story")).unwrap();
    assert_eq!(plan.suggestions[0].changes[0].to, 8.0);
    assert_eq!(Key::parse("manga", "audio"), None);
    assert_eq!(Key::parse("anime", "audio"), Some(Key::Criterion("audio")));
}

#[test]
fn reorder_manga_lands_strictly_between_on_the_rounded_overall() {
    let titles = vec![
        ro_media(1, "manga", &[8.0, 8.0, 8.0, 8.5], "app"), // 8.125 -> 8.1
        ro_media(2, "manga", &[7.5, 7.5, 7.5, 7.5], "app"), // 7.5
        ro_media(3, "manga", &[5.0; 4], "app"),
    ];
    let plan = ro_plan(&titles, &[1, 3, 2], 3, Key::Overall).unwrap();
    let s = &plan.suggestions[0];
    assert!(s.value_to > 7.5 && s.value_to < 8.1, "{}", s.value_to);
    assert_eq!(s.value_to, 7.6);
}

#[test]
fn reorder_never_moves_an_anilist_only_rating() {
    let titles = vec![
        ro_media(1, "anime", &[8.2; 5], "anilist"),
        ro_media(2, "anime", &[8.1; 5], "anilist"),
        ro_media(3, "anime", &[6.0; 5], "app"),
        ro_media(4, "anime", &[5.0; 5], "anilist"),
    ];
    assert_eq!(ro_plan(&titles, &[1, 3, 2, 4], 3, Key::Overall), Err(PlanError::NoRoom));
    assert_eq!(ro_plan(&titles, &[4, 1, 2, 3], 4, Key::Overall), Err(PlanError::NotMovable));
    assert_eq!(ro_plan(&titles, &[1, 2, 3], 9, Key::Overall), Err(PlanError::NotInList));
    // Between AniList-only titles with room, the app-rated one still moves.
    let plan = ro_plan(&titles, &[1, 2, 4, 3], 3, Key::Overall).unwrap();
    assert!(plan.suggestions.is_empty() || plan.suggestions[0].media_id == 3);
}

#[tokio::test]
async fn reorder_routes_suggest_then_apply_through_the_rating_upsert() {
    let st = offline_state().await;
    login(&st);
    let mut ids = Vec::new();
    for (n, s) in [(1, [8.0, 8.0, 8.0, 8.5, 8.5]), (2, [8.0, 8.0, 8.0, 8.0, 8.5]), (3, [6.0; 5])] {
        let id = st.db.insert_or_update_media(&fields(n, "anime"), Some("completed")).unwrap();
        st.db.upsert_rating(id, &Scores { story: s[0], characters: s[1], animation: s[2], audio: s[3], enjoyment: s[4] }).unwrap();
        ids.push(id);
    }
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    let body = json!({"media_type": "anime", "order": [a, c, b], "moved_id": c});
    let (status, out) = call(&st, "POST", "/reorder/suggest", Some(body)).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["sort"], "overall");
    let sugg = out["suggestions"].as_array().unwrap();
    assert_eq!(sugg.len(), 2, "{out}");
    assert_eq!((sugg[0]["media_id"].as_i64(), sugg[0]["role"].as_str()), (Some(c), Some("moved")));
    assert_eq!((sugg[0]["above"]["id"].as_i64(), sugg[0]["below"]["id"].as_i64()), (Some(a), Some(b)));
    assert_eq!((sugg[0]["overall_from"].as_f64(), sugg[0]["overall_to"].as_f64()), (Some(6.0), Some(8.1)));
    assert_eq!((sugg[1]["media_id"].as_i64(), sugg[1]["role"].as_str(), sugg[1]["above"]["id"].as_i64()), (Some(b), Some("lowered"), Some(c)));
    // Suggesting writes nothing.
    assert_eq!(st.db.get_media_by_id(c).unwrap().unwrap().rating.unwrap().overall, 6.0);

    // Apply every change, as the review sends them.
    let changes: Vec<Value> = sugg
        .iter()
        .flat_map(|s| {
            let id = s["media_id"].clone();
            s["changes"].as_array().unwrap().iter().map(move |c| json!({"media_id": id, "criterion": c["criterion"], "from": c["from"], "to": c["to"]})).collect::<Vec<_>>()
        })
        .collect();
    let (status, res) = call(&st, "POST", "/reorder/apply", Some(json!({"changes": changes}))).await;
    assert_eq!(status, 200, "{res}");
    assert_eq!(res["applied"].as_array().unwrap().len(), 2, "{res}");
    let overall = |id| st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().overall;
    assert_eq!((overall(a), overall(c), overall(b)), (8.2, 8.1, 8.0));
    assert_eq!(history_causes(&st, c).last().map(String::as_str), Some("reorder"));
    assert_eq!(history_causes(&st, b).last().map(String::as_str), Some("reorder"));
    // The rankings now read in the dropped order.
    let (_, r) = call(&st, "GET", "/rankings?media_type=anime", None).await;
    let order: Vec<i64> = r["results"].as_array().unwrap().iter().map(|m| m["id"].as_i64().unwrap()).collect();
    assert_eq!(order, vec![a, c, b]);
    // Applying the same changes again is stale and skipped.
    let (_, again) = call(&st, "POST", "/reorder/apply", Some(json!({"changes": changes}))).await;
    assert_eq!(again["applied"].as_array().unwrap().len(), 0);

    // Bad input.
    for (body, why) in [
        (json!({"media_type": "anime", "order": [a], "moved_id": a}), "one title"),
        (json!({"media_type": "anime", "order": [a, a], "moved_id": a}), "twice"),
        (json!({"media_type": "anime", "order": [a, b], "moved_id": c}), "moved not listed"),
        (json!({"media_type": "anime", "order": [a, 999], "moved_id": a}), "unknown title"),
        (json!({"media_type": "manga", "order": [a, b], "moved_id": a, "sort": "audio"}), "manga audio"),
        (json!({"media_type": "anime", "order": [a, b], "moved_id": a, "sort": "vibes"}), "sort"),
    ] {
        assert_eq!(call(&st, "POST", "/reorder/suggest", Some(body)).await.0, 422, "{why}");
    }
}

// ------------------------------------------------------ predicted score (idea 24) ----

use myanimerank_lib::predict::{self, FriendSignal, NoPrediction};

fn titled(anilist_id: i64, media_type: &str, genres: &[&str], tags: &[&str], avg: Option<f64>) -> MediaFields {
    let mut f = fields(anilist_id, media_type);
    f.genres = genres.iter().map(|g| g.to_string()).collect();
    f.tags = tags.iter().map(|g| g.to_string()).collect();
    f.avg_score = avg;
    f
}

/// Adds `f` to the library with `status`, rated `overall` if given; its media id.
fn add_title(st: &Shared, f: &MediaFields, status: &str, overall: Option<f64>) -> i64 {
    let id = st.db.insert_or_update_media(f, Some(status)).unwrap();
    if let Some(v) = overall {
        st.db.upsert_rating(id, &scores(v)).unwrap();
    }
    id
}

fn library_of(st: &Shared) -> Vec<db::Media> {
    st.db.get_library(None, None, "overall").unwrap()
}

#[test]
fn similarity_weighs_genres_tags_and_studios_and_skips_what_the_target_lacks() {
    let a = titled(1, "anime", &["Action", "Drama"], &["Mecha"], None);
    assert!((predict::similarity(&a, &a) - 1.0).abs() < 1e-9);
    let disjoint = titled(2, "anime", &["Romance"], &["Idol"], None);
    assert_eq!(predict::similarity(&a, &disjoint), 0.0);
    // No tags on the target: genres alone decide (studios are empty too).
    let untagged = titled(3, "anime", &["Action", "Drama"], &[], None);
    let other = titled(4, "anime", &["Action", "Drama"], &["Idol"], None);
    assert!((predict::similarity(&untagged, &other) - 1.0).abs() < 1e-9);
}

#[test]
fn taste_match_needs_five_shared_titles_and_reports_the_skew() {
    assert_eq!(predict::taste_match(&[(8.0, 7.0); 4]), None);
    let (m, skew) = predict::taste_match(&[(8.0, 7.0); 5]).unwrap();
    assert_eq!(m, 89.0); // 100 * (1 - 1/9)
    assert!((skew - 1.0).abs() < 1e-9);
}

#[tokio::test]
async fn no_prediction_until_five_titles_of_that_media_type_are_rated() {
    let st = offline_state().await;
    for i in 1..=4 {
        add_title(&st, &titled(i, "anime", &["Action"], &[], None), "completed", Some(8.0));
    }
    // Manga don't count toward an anime prediction.
    add_title(&st, &titled(50, "manga", &["Action"], &[], None), "completed", Some(8.0));
    let target = titled(99, "anime", &["Action"], &[], None);
    assert_eq!(predict::predict(&target, &library_of(&st), &[]), Err(NoPrediction::TooFewRated));
    add_title(&st, &titled(5, "anime", &["Action"], &[], None), "completed", Some(8.0));
    assert!(predict::predict(&target, &library_of(&st), &[]).is_ok());
}

#[tokio::test]
async fn similar_titles_pull_the_guess_toward_how_you_scored_them() {
    let st = offline_state().await;
    for i in 1..=5 {
        add_title(&st, &titled(i, "anime", &["Action"], &["Mecha"], None), "completed", Some(9.0));
        add_title(&st, &titled(10 + i, "anime", &["Romance"], &["Idol"], None), "completed", Some(5.0));
    }
    let lib = library_of(&st);
    let action = predict::predict(&titled(99, "anime", &["Action"], &["Mecha"], None), &lib, &[]).unwrap();
    let romance = predict::predict(&titled(98, "anime", &["Romance"], &["Idol"], None), &lib, &[]).unwrap();
    assert_eq!(action.your_average, 7.0);
    assert!(action.predicted > 8.0, "{action:?}");
    assert!(romance.predicted < 6.0, "{romance:?}");
    let similar = action.signals.iter().find(|s| s["kind"] == "similar").unwrap();
    assert_eq!(similar["estimate"], json!(9.0));
    assert_eq!(similar["titles"].as_array().unwrap().len(), 3);
    // The target itself never counts as its own neighbour.
    let mut lib2 = lib.clone();
    let id = add_title(&st, &titled(97, "anime", &["Action"], &["Mecha"], None), "completed", Some(1.0));
    lib2.push(st.db.get_media_by_id(id).unwrap().unwrap());
    let again = predict::predict(&titled(97, "anime", &["Action"], &["Mecha"], None), &lib2, &[]).unwrap();
    assert_eq!(again.predicted, action.predicted);
}

#[tokio::test]
async fn the_community_score_is_shifted_by_how_you_usually_score_against_it() {
    let st = offline_state().await;
    // You score every title exactly 1.0 above its community average.
    for (i, avg) in [(1, 6.0), (2, 7.0), (3, 7.5), (4, 8.0), (5, 6.5)] {
        add_title(&st, &titled(i, "anime", &["Action"], &[], Some(avg)), "completed", Some(avg + 1.0));
    }
    let p = predict::predict(&titled(99, "anime", &["Sports"], &[], Some(6.0)), &library_of(&st), &[]).unwrap();
    let c = p.signals.iter().find(|s| s["kind"] == "community").unwrap();
    assert_eq!(c["estimate"], json!(7.0));
    assert_eq!(c["offset"], json!(1.0));
    assert!(p.signals.iter().all(|s| s["kind"] != "similar"));
    assert_eq!(p.confidence, "low");
}

#[tokio::test]
async fn friends_count_by_taste_match_and_are_shifted_by_their_skew() {
    let st = offline_state().await;
    for i in 1..=6 {
        add_title(&st, &titled(i, "anime", &["Action"], &[], None), "completed", Some(8.0));
    }
    let lib = library_of(&st);
    let yours: std::collections::HashMap<i64, f64> = (1..=6).map(|i| (i, 8.0)).collect();
    // Close: always 0.5 lower than you. Far: 4 points off, a 56% match.
    let close = FriendSignal {
        anilist_user_id: 1, name: "Close".into(), avatar_url: None, score: 6.0,
        shared: predict::shared_pairs(&yours, &(1..=6).map(|i| (i, 7.5)).collect::<Vec<_>>()),
    };
    let far = FriendSignal {
        anilist_user_id: 2, name: "Far".into(), avatar_url: None, score: 10.0,
        shared: predict::shared_pairs(&yours, &(1..=6).map(|i| (i, 4.0)).collect::<Vec<_>>()),
    };
    let few = FriendSignal { anilist_user_id: 3, name: "Few".into(), avatar_url: None, score: 1.0, shared: vec![(8.0, 8.0); 4] };
    let p = predict::predict(&titled(99, "anime", &["Sports"], &[], None), &lib, &[close, far, few]).unwrap();
    let f = p.signals.iter().find(|s| s["kind"] == "friends").unwrap();
    let names: Vec<&str> = f["friends"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["Close"]);
    assert_eq!(f["estimate"], json!(6.5));
    assert_eq!(f["friends"][0]["taste_match"], json!(94));
    assert!(p.predicted < 8.0 && p.predicted > 6.5, "{p:?}");
}

#[tokio::test]
async fn the_prediction_route_reads_stored_friends_and_hides_hidden_ones() {
    let st = offline_state().await;
    login(&st);
    for i in 1..=6 {
        add_title(&st, &titled(i, "anime", &["Action"], &[], None), "completed", Some(8.0));
    }
    let target = add_title(&st, &titled(99, "anime", &["Sports"], &[], None), "planning", None);
    let mut entries: Vec<FriendEntry> = (1..=6).map(|i| their(i, "anime", "completed", Some(8.0), &["Action"])).collect();
    entries.push(their(99, "anime", "completed", Some(10.0), &["Sports"]));
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();

    let (code, body) = call(&st, "GET", &format!("/media/{target}/prediction"), None).await;
    assert_eq!(code, 200, "{body}");
    let friends = body["prediction"]["signals"].as_array().unwrap().iter().find(|s| s["kind"] == "friends").unwrap().clone();
    assert_eq!(friends["friends"][0]["name"], "Pal");
    assert_eq!(friends["friends"][0]["taste_match"], json!(100));
    assert!(body["kept"].is_null());

    st.db.delete_friend(42).unwrap();
    let (_, body) = call(&st, "GET", &format!("/media/{target}/prediction"), None).await;
    assert!(body["prediction"]["signals"].as_array().unwrap().iter().all(|s| s["kind"] != "friends"), "{body}");
}

#[tokio::test]
async fn starting_a_title_keeps_its_prediction_and_scoring_it_shows_how_close_it_got() {
    let st = offline_state().await;
    login(&st);
    for i in 1..=5 {
        add_title(&st, &titled(i, "anime", &["Action"], &[], None), "completed", Some(9.0));
    }
    let target = add_title(&st, &titled(99, "anime", &["Action"], &[], None), "planning", None);
    // Planning keeps nothing.
    let (_, body) = call(&st, "GET", &format!("/media/{target}/prediction"), None).await;
    assert!(body["kept"].is_null());
    let live = body["prediction"]["predicted"].as_f64().unwrap();
    assert_eq!(live, 9.0);

    let (code, _) = call(&st, "PUT", &format!("/media/{target}/status"), Some(json!({"status": "watching"}))).await;
    assert_eq!(code, 200);
    let (_, body) = call(&st, "GET", &format!("/media/{target}/prediction"), None).await;
    assert_eq!(body["kept"]["predicted"], json!(9.0));
    assert!(body["kept"]["outcome"].is_null());

    // New ratings since don't move what was kept.
    for i in 6..=15 {
        add_title(&st, &titled(i, "anime", &["Action"], &[], None), "completed", Some(3.0));
    }
    let (code, _) = call(&st, "PUT", &format!("/media/{target}/rating"), Some(json!({"story": 7.0, "characters": 7.0, "animation": 7.0, "audio": 7.0, "enjoyment": 7.0}))).await;
    assert_eq!(code, 200);
    let (_, body) = call(&st, "GET", &format!("/media/{target}/prediction"), None).await;
    assert!(body["prediction"].is_null(), "a scored title gets no live guess");
    assert_eq!(body["kept"]["predicted"], json!(9.0));
    assert_eq!(body["kept"]["outcome"]["first_score"], json!(7.0));
    assert_eq!(body["kept"]["outcome"]["diff"], json!(-2.0));

    // A rescore later is the current score; the first one is what's judged.
    call(&st, "PUT", &format!("/media/{target}/rating"), Some(json!({"story": 8.0, "characters": 8.0, "animation": 8.0, "audio": 8.0, "enjoyment": 8.0}))).await;
    let (_, body) = call(&st, "GET", &format!("/media/{target}/prediction"), None).await;
    assert_eq!(body["kept"]["outcome"]["first_score"], json!(7.0));
    assert_eq!(body["kept"]["outcome"]["current_score"], json!(8.0));

    let (_, ins) = call(&st, "GET", "/insights", None).await;
    let a = &ins["prediction_accuracy"];
    assert_eq!(a["count"], json!(1));
    assert_eq!(a["mean_error"], json!(2.0));
    assert_eq!(a["bias"], json!(-2.0));
    assert_eq!(a["within_one"], json!(0));
    assert_eq!(a["titles"][0]["media_id"], json!(target));
    // Stats shows one media type at a time.
    assert_eq!(a["by_type"]["anime"]["count"], json!(1));
    assert_eq!(a["by_type"]["manga"]["count"], json!(0));
}

#[tokio::test]
async fn insights_divergence_is_also_split_by_media_type() {
    let st = offline_state().await;
    login(&st);
    let add = |i: i64, mt: &str, avg: Option<f64>, score: f64| {
        let mut f = titled(i, mt, &["Action"], &[], None);
        f.avg_score = avg;
        add_title(&st, &f, "completed", Some(score))
    };
    let (up, down) = (add(1, "anime", Some(7.0), 9.0), add(2, "anime", Some(8.0), 7.0));
    let manga = add(3, "manga", Some(8.0), 5.0);
    add(4, "manga", None, 9.0); // no AniList score, so not compared
    let (_, ins) = call(&st, "GET", "/insights", None).await;
    let d = &ins["community_divergence"];
    assert!((d["avg_divergence"].as_f64().unwrap() + 2.0 / 3.0).abs() < 1e-9);
    let a = &d["by_type"]["anime"];
    assert_eq!(a["avg_divergence"], json!(0.5));
    assert_eq!((&a["most_above"][0]["media_id"], &a["most_below"][0]["media_id"]), (&json!(up), &json!(down)));
    let m = &d["by_type"]["manga"];
    assert_eq!(m["avg_divergence"], json!(-3.0));
    assert_eq!(m["most_above"].as_array().unwrap().len(), 1);
    assert_eq!(m["most_above"][0]["media_id"], json!(manga));
}

#[tokio::test]
async fn a_first_score_keeps_the_prediction_but_a_scored_title_never_gets_one() {
    let st = offline_state().await;
    login(&st);
    for i in 1..=5 {
        add_title(&st, &titled(i, "anime", &["Action"], &[], None), "completed", Some(8.0));
    }
    // Rated straight from Planning: the guess is kept just before the score lands.
    let fresh = add_title(&st, &titled(98, "anime", &["Action"], &[], None), "planning", None);
    call(&st, "PUT", &format!("/media/{fresh}/rating"), Some(json!({"story": 8.5, "characters": 8.5, "animation": 8.5, "audio": 8.5, "enjoyment": 8.5}))).await;
    let (_, body) = call(&st, "GET", &format!("/media/{fresh}/prediction"), None).await;
    assert_eq!(body["kept"]["predicted"], json!(8.0));
    assert_eq!(body["kept"]["outcome"]["first_score"], json!(8.5));

    // Already scored before it was started (e.g. from AniList): nothing to keep.
    let old = add_title(&st, &titled(97, "anime", &["Action"], &[], None), "planning", Some(6.0));
    call(&st, "PUT", &format!("/media/{old}/status"), Some(json!({"status": "watching"}))).await;
    let (_, body) = call(&st, "GET", &format!("/media/{old}/prediction"), None).await;
    assert!(body["kept"].is_null());
    assert!(body["prediction"].is_null());

    // Removing a title drops its kept prediction with it.
    assert!(st.db.delete_media(fresh).unwrap());
    let (_, ins) = call(&st, "GET", "/insights", None).await;
    assert_eq!(ins["prediction_accuracy"]["count"], json!(0));
}

#[tokio::test]
async fn too_few_ratings_says_why_and_titles_outside_the_library_are_looked_up() {
    let fake = fake_anilist(media_lookup).await;
    let st = state_with(&fake);
    login(&st);
    let (code, body) = call(&st, "GET", "/media/by-anilist/9/prediction", None).await;
    assert_eq!(code, 200, "{body}");
    assert!(body["prediction"].is_null());
    assert_eq!(body["reason"], "too_few_rated");
    assert_eq!(body["min_rated"], json!(5));

    for i in 1..=5 {
        add_title(&st, &titled(100 + i, "anime", &["Action"], &[], Some(7.0)), "completed", Some(8.0));
    }
    let (_, body) = call(&st, "GET", "/media/by-anilist/9/prediction", None).await;
    // media_node(9) is an Action anime with a 7.5 community average.
    let p = &body["prediction"];
    assert_eq!(body["media_type"], "anime");
    assert!(p["signals"].as_array().unwrap().iter().any(|s| s["kind"] == "similar"), "{body}");
    assert!(p["signals"].as_array().unwrap().iter().any(|s| s["kind"] == "community" && s["estimate"] == json!(8.5)), "{body}");

    let (code, _) = call(&st, "GET", "/media/by-anilist/12345/prediction", None).await;
    assert_eq!(code, 404);
}

// ------------------------------------------------- calibration (ideas 11, 12) ----

#[tokio::test]
async fn calibration_health_blends_this_or_that_agreement_with_score_drift() {
    let st = offline_state().await;
    login(&st);
    let (_, i) = call(&st, "GET", "/insights", None).await;
    let h = &i["calibration_health"]["anime"];
    assert_eq!((h["score"].clone(), h["reason"].clone()), (Value::Null, json!("not_enough_data")), "{h}");

    let ids: Vec<i64> = (0..4).map(|n| st.db.insert_or_update_media(&fields(200 + n, "anime"), Some("completed")).unwrap()).collect();
    for (id, v) in ids.iter().zip([5.0, 6.0, 7.0, 8.0]) {
        st.db.upsert_rating(*id, &scores(v)).unwrap();
    }
    // Re-scored: 5 -> 6, 6 -> 6.5, 7 -> 7.5; the 8.0 is never revisited and
    // a save that changes nothing records nothing.
    for (id, v) in [(ids[0], 6.0), (ids[1], 6.5), (ids[2], 7.5), (ids[3], 8.0)] {
        st.db.upsert_rating(id, &scores(v)).unwrap();
    }
    let (_, i) = call(&st, "GET", "/insights", None).await;
    let h = &i["calibration_health"]["anime"];
    assert_eq!(h["drift"]["rated"], 4, "{h}");
    assert_eq!(h["drift"]["rescored"], 3, "{h}");
    assert_eq!(h["drift"]["moved"], 1, "{h}");
    assert_eq!(h["drift"]["avg_change"], 0.67, "{h}");
    // Drift alone: 1 - 0.667 / 2 = 0.667 -> 67.
    assert_eq!(h["score"], 67, "{h}");
    assert_eq!(h["label"], "Some drift");
    assert_eq!(h["drift"]["biggest"][0]["media_id"].as_i64(), Some(ids[0]));
    assert_eq!(i["calibration_health"]["manga"]["score"], Value::Null);

    // Five answered picks, four agreeing (8.0 over 6.0 and 6.5; 7.5 over 6.0
    // and 6.5) and one not (6.0 over 8.0 on characters); the skip doesn't count.
    let ans = |a: i64, b: i64, c: &str, r: &str| json!({"a_id": a, "b_id": b, "criterion": c, "result": r});
    let body = json!({"media_type": "anime", "answers": [
        ans(ids[3], ids[0], "story", "a"), ans(ids[3], ids[1], "story", "a"),
        ans(ids[2], ids[0], "story", "a"), ans(ids[2], ids[1], "story", "a"),
        ans(ids[0], ids[3], "characters", "a"), ans(ids[1], ids[2], "characters", "skip"),
    ]});
    let (s, out) = call(&st, "POST", "/duel/answers", Some(body)).await;
    assert_eq!(s, 200, "{out}");
    let (_, i) = call(&st, "GET", "/insights", None).await;
    let h = &i["calibration_health"]["anime"];
    assert_eq!(h["agreement"]["agreed"], 4, "{h}");
    assert_eq!(h["agreement"]["total"], 5, "{h}");
    // 0.6 * 0.8 + 0.4 * 0.667 = 0.747 -> 75.
    assert_eq!(h["score"], 75, "{h}");
    assert_eq!(h["label"], "Mostly consistent");
}

#[tokio::test]
async fn anchors_fall_back_to_other_genres_only_when_asked_with_a_value_and_too_few_are_near() {
    let st = offline_state().await;
    login(&st);
    let mut subject = fields(300, "anime");
    subject.genres = vec!["Action".into()];
    let subject = st.db.insert_or_update_media(&subject, None).unwrap();
    let add = |anilist_id: i64, media_type: &str, genre: &str, v: f64| {
        let mut f = fields(anilist_id, media_type);
        f.genres = vec![genre.into()];
        let id = st.db.insert_or_update_media(&f, Some("completed")).unwrap();
        st.db.upsert_rating(id, &if media_type == "manga" { Scores { audio: 0.0, ..scores(v) } } else { scores(v) }).unwrap();
        id
    };
    let action = add(301, "anime", "Action", 7.5);
    let romance_close = add(302, "anime", "Romance", 7.0);
    let comedy_near = add(303, "anime", "Comedy", 6.0);
    let drama_close = add(304, "anime", "Drama", 7.0);
    let _far = add(305, "anime", "Romance", 2.0);
    let _manga = add(306, "manga", "Action", 7.0);

    let ids = |b: &Value| -> Vec<i64> { b["anchors"].as_array().unwrap().iter().map(|a| a["id"].as_i64().unwrap()).collect() };
    // Without value: strict, as before.
    let (s, b) = call(&st, "GET", &format!("/media/{subject}/anchors?criterion=story"), None).await;
    assert_eq!(s, 200);
    assert_eq!(ids(&b), vec![action]);
    assert!(b.get("fallback").is_none());

    // At 7.0 only one Action title is near, so the two closest others join, marked.
    let (s, b) = call(&st, "GET", &format!("/media/{subject}/anchors?criterion=story&value=7.0"), None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["fallback"], 2);
    assert_eq!(ids(&b), vec![action, romance_close, drama_close]);
    assert_eq!(b["anchors"][1]["cross_genre"], true);
    assert!(b["anchors"][0].get("cross_genre").is_none());
    assert!(!ids(&b).contains(&comedy_near), "a 1.0 move loses to two exact matches");

    // scope=all never falls back (it has no genre filter to relax).
    let (_, b) = call(&st, "GET", &format!("/media/{subject}/anchors?criterion=story&scope=all&value=7.0"), None).await;
    assert!(b.get("fallback").is_none());
    assert_eq!(ids(&b).len(), 5);

    for bad in ["abc", "0.5", "10.5", "NaN"] {
        let (s, _) = call(&st, "GET", &format!("/media/{subject}/anchors?criterion=story&value={bad}"), None).await;
        assert_eq!(s, 400, "{bad}");
    }
}

// ---------------------------------------------------------- rewatch re-rate ----
// Backlog idea 5: a title rewatched since its rating last changed is due for
// a re-rate, which the app offers with the old scores in view.

fn due_ids(d: &Db) -> Vec<i64> {
    d.rerate_due().unwrap().into_iter().map(|r| r.id).collect()
}

#[test]
fn finishing_a_rewatch_makes_a_rated_title_due_until_its_rating_changes() {
    let d = Db::open_in_memory().unwrap();
    let rated = d.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
    let unrated = d.insert_or_update_media(&fields(2, "anime"), Some("completed")).unwrap();
    d.upsert_rating(rated, &scores(7.5)).unwrap();
    assert!(due_ids(&d).is_empty());

    for id in [rated, unrated] {
        d.update_status(id, "rewatching").unwrap();
        d.update_progress(id, 0).unwrap();
        d.update_progress(id, 6).unwrap();
    }
    // Mid-rewatch: not yet.
    assert!(due_ids(&d).is_empty());
    for id in [rated, unrated] {
        d.update_progress(id, 12).unwrap(); // FR-53: completed, rewatch counted
    }
    // Unrated titles have nothing to re-rate.
    assert_eq!(
        d.rerate_due().unwrap(),
        vec![db::RerateDue { id: rated, repeat_count: 1, rated_repeat_count: 0 }]
    );

    // Saving the same scores changes nothing, so it's still due.
    d.upsert_rating(rated, &scores(7.5)).unwrap();
    assert_eq!(due_ids(&d), [rated]);
    // A real re-rate settles it, and the history says it came after the rewatch.
    d.upsert_rating(rated, &Scores { story: 9.0, ..scores(7.5) }).unwrap();
    assert!(due_ids(&d).is_empty());
    assert!(d.rating_history(rated).unwrap().unwrap()[0].after_rewatch);
}

#[test]
fn rereads_and_pulled_rewatch_counts_are_due_too() {
    let d = Db::open_in_memory().unwrap();
    let manga = d.insert_or_update_media(&fields(3, "manga"), Some("rereading")).unwrap();
    d.upsert_rating(manga, &Scores { audio: 0.0, ..scores(8.0) }).unwrap();
    d.update_progress(manga, 100).unwrap();
    assert_eq!(due_ids(&d), [manga]);

    // A rewatch logged on AniList arrives through a Pull with the same score.
    let anime = d.insert_or_update_media(&fields(4, "anime"), Some("completed")).unwrap();
    d.apply_remote_entry(anime, "completed", 12, 0, &Default::default(), Some(7.0), None, "2026-01-01T00:00:00+00:00").unwrap();
    d.apply_remote_entry(anime, "completed", 12, 1, &Default::default(), Some(7.0), None, "2026-02-01T00:00:00+00:00").unwrap();
    assert!(due_ids(&d).contains(&anime));
    // A Pull that brings a new score along with the rewatch is already the re-rate.
    let other = d.insert_or_update_media(&fields(5, "anime"), Some("completed")).unwrap();
    d.apply_remote_entry(other, "completed", 12, 0, &Default::default(), Some(7.0), None, "2026-01-01T00:00:00+00:00").unwrap();
    d.apply_remote_entry(other, "completed", 12, 1, &Default::default(), Some(8.0), None, "2026-02-01T00:00:00+00:00").unwrap();
    assert!(!due_ids(&d).contains(&other));

    // Lowering the count by hand isn't a rewatch.
    d.update_repeat_count(manga, 0).unwrap();
    assert!(!due_ids(&d).contains(&manga));
}

#[tokio::test]
async fn rerate_route_lists_titles_due_after_a_rewatch_finishes() {
    let st = offline_state().await;
    login(&st);
    let id = st.db.insert_or_update_media(&fields(6, "anime"), Some("rewatching")).unwrap();
    st.db.upsert_rating(id, &scores(6.5)).unwrap();
    assert_eq!(call(&st, "GET", "/rerate", None).await, (200, json!({"items": []})));

    let (s, _) = call(&st, "PUT", &format!("/media/{id}/progress"), Some(json!({"progress": 12}))).await;
    assert_eq!(s, 200);
    assert_eq!(
        call(&st, "GET", "/rerate", None).await,
        (200, json!({"items": [{"id": id, "repeat_count": 1, "rated_repeat_count": 0}]}))
    );

    let body = json!({"story": 8.0, "characters": 6.5, "animation": 6.5, "audio": 6.5, "enjoyment": 7.0});
    let (s, _) = call(&st, "PUT", &format!("/media/{id}/rating"), Some(body)).await;
    assert_eq!(s, 200);
    assert_eq!(call(&st, "GET", "/rerate", None).await, (200, json!({"items": []})));
}

/// Tester follow-up to backlog idea 5: "Keep my scores" is saved with the
/// library (not on the device), so it holds on every device and in backups,
/// until the next rewatch.
#[tokio::test]
async fn keep_my_scores_is_saved_with_the_library_until_the_next_rewatch() {
    let st = offline_state().await;
    login(&st);
    let id = st.db.insert_or_update_media(&fields(7, "anime"), Some("rewatching")).unwrap();
    st.db.upsert_rating(id, &scores(6.5)).unwrap();
    call(&st, "PUT", &format!("/media/{id}/progress"), Some(json!({"progress": 12}))).await;
    assert_eq!(due_ids(&st.db), [id]);

    assert_eq!(call(&st, "POST", &format!("/rerate/{id}/keep"), None).await, (200, json!({"id": id, "kept_repeat_count": 1})));
    assert_eq!(call(&st, "GET", "/rerate", None).await, (200, json!({"items": []})));

    // Another rewatch makes it due again.
    st.db.update_status(id, "rewatching").unwrap();
    st.db.update_progress(id, 0).unwrap();
    st.db.update_progress(id, 12).unwrap();
    assert_eq!(due_ids(&st.db), [id]);

    // A choice an earlier build kept on the device moves over at its own
    // count, and never lowers one already saved.
    assert_eq!(call(&st, "POST", &format!("/rerate/{id}/keep"), Some(json!({"repeat_count": 1}))).await.0, 200);
    assert_eq!(due_ids(&st.db), [id], "kept at 1, now at 2");
    call(&st, "POST", &format!("/rerate/{id}/keep"), Some(json!({"repeat_count": 2}))).await;
    call(&st, "POST", &format!("/rerate/{id}/keep"), Some(json!({"repeat_count": 1}))).await;
    assert!(due_ids(&st.db).is_empty());

    assert_eq!(call(&st, "POST", "/rerate/9999/keep", None).await.0, 404);
    assert_eq!(call(&st, "POST", &format!("/rerate/{id}/keep"), Some(json!({"repeat_count": -1}))).await.0, 422);
    // Deleting the title takes the choice with it.
    assert!(st.db.delete_media(id).unwrap());
    assert_eq!(st.db.keep_rerate(id, None).unwrap(), None);
}

// ------------------------------------------------------- rank your backlog ----

/// Four Planning anime (anilist 201..204), one Watching anime and one
/// Planning manga. Returns the four Planning anime's media ids.
fn seed_backlog(st: &Shared) -> Vec<i64> {
    let ids: Vec<i64> = (201..=204).map(|aid| st.db.insert_or_update_media(&fields(aid, "anime"), Some("planning")).unwrap()).collect();
    st.db.insert_or_update_media(&fields(205, "anime"), Some("watching")).unwrap();
    st.db.insert_or_update_media(&fields(206, "manga"), Some("planning")).unwrap();
    ids
}

fn ranked_ids(v: &Value) -> Vec<i64> {
    v["ranked"].as_array().unwrap().iter().map(|r| r["title"]["id"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn backlog_round_answers_and_order_end_to_end() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    login(&st);
    let ids = seed_backlog(&st);
    let (a, b, c, d) = (ids[0], ids[1], ids[2], ids[3]);

    // Nothing compared yet: all four wait, in the order they were added.
    let (status, start) = call(&st, "GET", "/backlog?media_type=anime", None).await;
    assert_eq!(status, 200, "{start}");
    assert_eq!(start["planning"], 4);
    assert!(start["ranked"].as_array().unwrap().is_empty());
    let waiting: Vec<i64> = start["unranked"].as_array().unwrap().iter().map(|t| t["id"].as_i64().unwrap()).collect();
    assert_eq!(waiting, ids);

    // A round only pairs Planning anime, each at most twice.
    let (status, round) = call(&st, "GET", "/backlog/round?media_type=anime", None).await;
    assert_eq!(status, 200, "{round}");
    let pairs = round["pairs"].as_array().unwrap();
    assert!(!pairs.is_empty());
    let seen: Set<i64> = pairs.iter().flat_map(|p| [p["a"]["id"].as_i64().unwrap(), p["b"]["id"].as_i64().unwrap()]).collect();
    assert!(seen.is_subset(&ids.iter().copied().collect()), "{seen:?}");

    // Bad input is refused before anything is stored.
    let watching = st.db.get_media_by_anilist_id(205).unwrap().unwrap().id;
    for (body, why) in [
        (json!({"media_type": "anime", "answers": []}), "empty"),
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": b, "result": "maybe"}]}), "result"),
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": a, "result": "a"}]}), "self"),
        (json!({"media_type": "anime", "answers": [{"a_id": a, "b_id": watching, "result": "a"}]}), "not planning"),
        (json!({"media_type": "manga", "answers": [{"a_id": a, "b_id": b, "result": "a"}]}), "wrong media type"),
    ] {
        assert_eq!(call(&st, "POST", "/backlog/answers", Some(body)).await.0, 422, "{why}");
    }
    assert_eq!(call(&st, "GET", "/backlog/round?media_type=both", None).await.0, 400);
    assert_eq!(call(&st, "GET", "/backlog/round?media_type=anime&size=31", None).await.0, 422);
    assert!(st.db.backlog_answers("anime").unwrap().is_empty());

    // c beats a, a beats b, d is skipped: c, a, b in order, d still waiting.
    let answers = json!({"media_type": "anime", "answers": [
        {"a_id": c, "b_id": a, "result": "a"},
        {"a_id": a, "b_id": b, "result": "a"},
        {"a_id": d, "b_id": b, "result": "skip"},
    ]});
    let (status, out) = call(&st, "POST", "/backlog/answers", Some(answers)).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(ranked_ids(&out), [c, a, b]);
    assert_eq!(out["ranked"][0]["rank"], 1);
    assert_eq!(out["ranked"][0]["was"], Value::Null);
    assert_eq!(out["unranked"][0]["id"].as_i64(), Some(d));

    // Nothing else changed: no rating, the status as it was, no AniList call.
    for id in &ids {
        let m = st.db.get_media_by_id(*id).unwrap().unwrap();
        assert!(m.rating.is_none());
        assert_eq!(m.status, "planning");
    }
    assert!(fake.calls().is_empty());

    // Answered pairs, skips included, sit out the next round.
    let (_, next) = call(&st, "GET", "/backlog/round?media_type=anime&size=30", None).await;
    for p in next["pairs"].as_array().unwrap() {
        let key = myanimerank_lib::backlog::pair_key(p["a"]["id"].as_i64().unwrap(), p["b"]["id"].as_i64().unwrap());
        assert!(![(a.min(c), a.max(c)), (a.min(b), a.max(b)), (b.min(d), b.max(d))].contains(&key), "{key:?}");
    }

    // The next round reports where each title was.
    let answers = json!({"media_type": "anime", "answers": [{"a_id": b, "b_id": c, "result": "a"}]});
    let (_, out) = call(&st, "POST", "/backlog/answers", Some(answers)).await;
    let was: Vec<Option<i64>> = out["ranked"].as_array().unwrap().iter().map(|r| r["was"].as_i64()).collect();
    assert!(was.iter().all(|w| w.is_some()), "{out}");

    // Leaving Planning drops a title from the list; Start over forgets the rest.
    st.db.update_status(c, "watching").unwrap();
    let (_, now) = call(&st, "GET", "/backlog?media_type=anime", None).await;
    assert!(!ranked_ids(&now).contains(&c));
    let (status, cleared) = call(&st, "DELETE", "/backlog?media_type=anime", None).await;
    assert_eq!((status, cleared["cleared"].as_i64()), (200, Some(4)));
    assert!(cleared["ranked"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn pick_top_of_backlog_offers_only_the_best_ranked_planning_anime() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let ids = seed_backlog(&st);
    // 203 beats 201; 202 and 204 never compared.
    st.db
        .record_backlog_answers("anime", &[myanimerank_lib::backlog::Answer { a: ids[2], b: ids[0], result: myanimerank_lib::backlog::Outcome::A }])
        .unwrap();
    let body = json!({"source": "planning", "roll": 0.5, "backlog_top": true, "exclude": [201]});
    assert_eq!(call(&st, "POST", "/pick", Some(body)).await.0, 200);
    let (q, v) = fake.calls()[0].clone();
    assert_eq!(sorted_ids(pick_arg(&q, &v, "id_in")), [203]);
    // Only with Planning.
    let bad = json!({"source": "not_planning", "roll": 0.5, "backlog_top": true});
    assert_eq!(call(&st, "POST", "/pick", Some(bad)).await.0, 422);
}

// ------------------------------------------------- export and logs (39, 41) ----

/// A route's raw answer: status, Content-Type, Content-Disposition, body.
async fn call_raw(st: &Shared, path: &str) -> (u16, String, String, Vec<u8>) {
    let req = Request::builder().uri(path).body(Body::empty()).unwrap();
    let resp = api::router(st.clone()).oneshot(req).await.unwrap();
    let header = |name: &str| resp.headers().get(name).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    let (status, ctype, disposition) = (resp.status().as_u16(), header("content-type"), header("content-disposition"));
    let bytes = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, ctype, disposition, bytes)
}

/// Two rated anime, one rated manga, one unrated anime.
fn seed_export(st: &Shared) -> (i64, i64, i64) {
    let a = st.db.insert_or_update_media(&fields(11, "anime"), None).unwrap();
    st.db.upsert_rating(a, &scores(7.0)).unwrap();
    let mut f = fields(12, "anime");
    f.title = Some("Hello, \"World\"".into());
    f.title_english = Some("=cmd()".into());
    let b = st.db.insert_or_update_media(&f, None).unwrap();
    st.db.upsert_rating(b, &Scores { story: 9.0, characters: 8.5, animation: 9.0, audio: 8.0, enjoyment: 9.5 }).unwrap();
    let m = st.db.insert_or_update_media(&fields(21, "manga"), None).unwrap();
    st.db.upsert_rating(m, &scores(6.0)).unwrap();
    st.db.insert_or_update_media(&fields(13, "anime"), None).unwrap();
    (a, b, m)
}

#[tokio::test]
async fn export_csv_has_every_criterion_and_ranks_within_each_media_type() {
    let st = offline_state().await;
    login(&st);
    seed_export(&st);
    let (status, ctype, disposition, bytes) = call_raw(&st, "/export/rankings?format=csv").await;
    assert_eq!(status, 200);
    assert_eq!(ctype, "text/csv; charset=utf-8");
    assert!(disposition.starts_with("attachment; filename=\"myanimerank-all-rankings-") && disposition.ends_with(".csv\""), "{disposition}");
    let text = String::from_utf8(bytes).unwrap();
    let text = text.strip_prefix('\u{feff}').expect("UTF-8 BOM for Excel");
    let lines: Vec<&str> = text.split("\r\n").filter(|l| !l.is_empty()).collect();
    assert_eq!(
        lines[0],
        "rank,anilist_id,media_type,title,title_english,status,progress,length,story,characters,animation,audio,enjoyment,overall,rewatches,scored_from,rated_at"
    );
    // Unrated titles aren't ranked, so they aren't exported.
    assert_eq!(lines.len(), 4, "{text}");
    // Highest overall first; anime and manga each start at rank 1.
    assert!(lines[1].starts_with("1,12,anime,\"Hello, \"\"World\"\"\",'=cmd(),"), "{}", lines[1]);
    assert!(lines[1].contains(",9,8.5,9,8,9.5,8.8,0,app,"), "{}", lines[1]);
    assert!(lines[2].starts_with("2,11,anime,Title 11,,"), "{}", lines[2]);
    assert!(lines[3].starts_with("1,21,manga,Title 21,,"), "{}", lines[3]);
    // Manga: audio is stored as 0 and the length is chapters.
    assert!(lines[3].contains(",100,6,6,6,0,6,6,"), "{}", lines[3]);
}

#[tokio::test]
async fn export_json_filters_by_media_type_and_rejects_bad_input() {
    let st = offline_state().await;
    login(&st);
    seed_export(&st);
    let (status, ctype, disposition, bytes) = call_raw(&st, "/export/rankings?format=json&media_type=anime").await;
    assert_eq!((status, ctype.as_str()), (200, "application/json"));
    assert!(disposition.contains("myanimerank-anime-rankings-") && disposition.ends_with(".json\""), "{disposition}");
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["media_type"], "anime");
    assert_eq!(body["count"], 2);
    let first = &body["rankings"][0];
    assert_eq!(first["rank"], 1);
    assert_eq!(first["anilist_id"], 12);
    assert_eq!(first["status"], "planning");
    assert_eq!(first["progress"], 0);
    assert_eq!(first["length"], 12);
    assert_eq!(first["scores"], json!({"story": 9.0, "characters": 8.5, "animation": 9.0, "audio": 8.0, "enjoyment": 9.5, "overall": 8.8}));
    assert_eq!(first["scored_from"], "app");
    assert!(body["rankings"].as_array().unwrap().iter().all(|r| r["media_type"] == "anime"));

    assert_eq!(call(&st, "GET", "/export/rankings?format=xml", None).await.0, 400);
    assert_eq!(call(&st, "GET", "/export/rankings?media_type=movies", None).await.0, 400);
    // An empty library exports just the header.
    let empty = offline_state().await;
    login(&empty);
    let (_, _, _, bytes) = call_raw(&empty, "/export/rankings").await;
    assert_eq!(String::from_utf8(bytes).unwrap().matches("\r\n").count(), 1);
}

#[tokio::test]
async fn logs_route_lists_recent_records_by_level() {
    myanimerank_lib::applog::init();
    let st = offline_state().await;
    log::info!("idea41-info-marker");
    log::warn!("idea41-warn-marker");
    let (status, all) = call(&st, "GET", "/logs", None).await;
    assert_eq!(status, 200, "readable signed out");
    let messages = |v: &Value| v["entries"].as_array().unwrap().iter().map(|e| e["message"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let m = messages(&all);
    assert!(m.contains(&"idea41-info-marker".to_string()) && m.contains(&"idea41-warn-marker".to_string()));
    let warn = all["entries"].as_array().unwrap().iter().find(|e| e["message"] == "idea41-warn-marker").unwrap();
    assert_eq!(warn["level"], "WARN");
    assert!(warn["at"].as_str().unwrap().ends_with('Z'));
    let (_, warns) = call(&st, "GET", "/logs?level=warn", None).await;
    let m = messages(&warns);
    assert!(m.contains(&"idea41-warn-marker".to_string()) && !m.contains(&"idea41-info-marker".to_string()));
    assert_eq!(call(&st, "GET", "/logs?level=loud", None).await.0, 400);
}

/// Every file in a stored (uncompressed) zip: (name, text).
fn unzip_stored(bytes: &[u8]) -> Vec<(String, String)> {
    let u16_at = |i: usize| u16::from_le_bytes([bytes[i], bytes[i + 1]]) as usize;
    let u32_at = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
    let eocd = bytes.len() - 22;
    assert_eq!(u32_at(eocd), 0x0605_4b50, "end of central directory");
    let (count, mut at) = (u16_at(eocd + 10), u32_at(eocd + 16));
    let mut files = Vec::new();
    for _ in 0..count {
        assert_eq!(u32_at(at), 0x0201_4b50);
        let (size, name_len, offset) = (u32_at(at + 24), u16_at(at + 28), u32_at(at + 42));
        let name = String::from_utf8(bytes[at + 46..at + 46 + name_len].to_vec()).unwrap();
        assert_eq!(u32_at(offset), 0x0403_4b50);
        let data_at = offset + 30 + u16_at(offset + 26) + u16_at(offset + 28);
        files.push((name, String::from_utf8(bytes[data_at..data_at + size].to_vec()).unwrap()));
        at += 46 + name_len;
    }
    files
}

#[tokio::test]
async fn bug_report_zip_holds_logs_and_version_but_never_the_token() {
    myanimerank_lib::applog::init();
    let st = offline_state().await;
    let token = "idea41-secret-token-0123456789abcdef";
    st.db.save_auth(token, None, 1, "tester", Some("POINT_10_DECIMAL")).unwrap();
    // Every way the token could end up in a log line.
    log::error!("request failed for {token}");
    log::warn!("Authorization: Bearer {token}");
    log::info!("callback ?access_token={token}&token_type=Bearer");
    let jwt = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiI5OTk5In0.c2lnbmF0dXJlLWlkZWE0MQ";
    log::info!("idea41-unregistered {jwt}");

    let (_, logs) = call(&st, "GET", "/logs", None).await;
    let text = logs.to_string();
    assert!(!text.contains(token) && !text.contains(jwt), "{text}");
    assert!(text.contains("request failed for [redacted]"));
    assert!(text.contains("Bearer [redacted]\"") && text.contains("access_token=[redacted]&token_type"), "{text}");
    assert!(text.contains("idea41-unregistered [redacted]"));

    let (status, ctype, disposition, bytes) = call_raw(&st, "/logs/bundle").await;
    assert_eq!((status, ctype.as_str()), (200, "application/zip"));
    assert!(disposition.contains("myanimerank-bug-report-") && disposition.ends_with(".zip\""), "{disposition}");
    assert!(!String::from_utf8_lossy(&bytes).contains(token));
    let files = unzip_stored(&bytes);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["about.txt", "recent.log"], "no database, no config");
    let about = &files[0].1;
    assert!(about.contains(&format!("MyAnimeRank {}", env!("CARGO_PKG_VERSION"))), "{about}");
    assert!(about.contains(std::env::consts::OS));
    let recent = &files[1].1;
    assert!(recent.contains("ERROR") && recent.contains("request failed for [redacted]"), "{recent}");
    assert!(!recent.contains(token) && !recent.contains(jwt));
}

#[tokio::test]
async fn export_is_signed_in_only() {
    let st = offline_state().await;
    let (status, _, _, _) = call_raw(&st, "/export/rankings").await;
    assert_eq!(status, 401);
}

// ------------------------------------------------------- watch together ----

/// You plan 1-4 and the manga 30. Amy (42) plans 1 and 2, Ben (43) plans 1, 2
/// and 3, and Dan (45) is followed but not fetched yet.
fn together_fixture(st: &Shared) {
    login(st);
    for (id, media_type, average) in [(1, "anime", Some(7.0)), (2, "anime", Some(8.5)), (3, "anime", None), (4, "anime", Some(9.0)), (30, "manga", None)] {
        let mut f = fields(id, media_type);
        f.avg_score = average;
        st.db.insert_or_update_media(&f, Some("planning")).unwrap();
    }
    mine(st, 5, "anime", "completed", Some(8.0), &["Action"]);
    mine(st, 6, "anime", "watching", None, &["Action"]);
    let plans = |ids: &[i64]| ids.iter().map(|&id| their(id, "anime", "planning", None, &["Action"])).collect::<Vec<_>>();
    let mut amy = plans(&[1, 2, 5, 6, 9]); // you've started 5 and 6, and 9 isn't yours
    amy.push(their(4, "anime", "watching", None, &["Action"])); // Amy has started it
    amy.push(their(30, "manga", "planning", None, &["Action"]));
    st.db.replace_friend_list(&friend_list(42, "Amy", amy), &fresh()).unwrap();
    st.db.replace_friend_list(&friend_list(43, "Ben", plans(&[1, 2, 3])), &fresh()).unwrap();
    // Nothing in common, so not offered.
    st.db.replace_friend_list(&friend_list(44, "Cal", plans(&[9])), &fresh()).unwrap();
    let dan = db::FollowedUser { anilist_user_id: 45, name: "Dan".into(), avatar_url: None };
    st.db.sync_followed(&[dan], &fresh()).unwrap();
}

#[tokio::test]
async fn watch_together_lists_what_you_and_a_friend_both_plan() {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    together_fixture(&st);
    let (s, b) = call(&st, "GET", "/friends/together?media_type=anime", None).await;
    assert_eq!(s, 200, "{b}");
    assert!(fake.calls().is_empty()); // stored lists only, even with Dan never fetched

    // Two friends plan 1 and 2, and 2 has the better average. 3 has none.
    assert_eq!(ids(&b["titles"]), [2, 1, 3]);
    // Ben shares more, so Ben comes first, in each title's friends too.
    let friends: Vec<(&str, i64)> = b["friends"].as_array().unwrap().iter().map(|f| (f["name"].as_str().unwrap(), f["shared"].as_i64().unwrap())).collect();
    assert_eq!(friends, [("Ben", 3), ("Amy", 2)]);
    assert_eq!(b["titles"][0]["friends"], json!([43, 42]));
    assert_eq!(b["titles"][2]["friends"], json!([43]));
    assert_eq!((b["titles"][0]["episodes"].as_i64(), b["titles"][0]["avg_score"].as_f64()), (Some(12), Some(8.5)));
    assert_eq!((b["planned"].as_i64(), b["not_fetched"].as_i64()), (Some(4), Some(1)));

    let (_, m) = call(&st, "GET", "/friends/together?media_type=manga", None).await;
    assert_eq!((ids(&m["titles"]), m["titles"][0]["friends"].clone()), (vec![30], json!([42])));

    assert_eq!(call(&st, "GET", "/friends/together", None).await.0, 422);
    assert_eq!(call(&st, "GET", "/friends/together?media_type=movie", None).await.0, 400);
}

#[tokio::test]
async fn watch_together_follows_your_list_and_who_is_a_friend() {
    let st = offline_state().await;
    together_fixture(&st);
    // Starting a title takes it off.
    let id = st.db.get_library(Some("anime"), Some("planning"), "overall").unwrap().iter().find(|m| m.fields.anilist_id == 2).unwrap().id;
    let (s, _) = call(&st, "PUT", &format!("/media/{id}/status"), Some(json!({"status": "watching"}))).await;
    assert_eq!(s, 200);
    let (_, b) = call(&st, "GET", "/friends/together?media_type=anime", None).await;
    assert_eq!(ids(&b["titles"]), [1, 3]);

    // A friend whose list is private now still counts by the stored copy.
    st.db.mark_friend_private(42, &fresh()).unwrap();
    let (_, b) = call(&st, "GET", "/friends/together?media_type=anime", None).await;
    assert_eq!(b["titles"][0]["friends"], json!([43, 42]));

    // One you removed doesn't.
    assert_eq!(call(&st, "DELETE", "/friends/43", None).await.0, 200);
    let (_, b) = call(&st, "GET", "/friends/together?media_type=anime", None).await;
    assert_eq!((ids(&b["titles"]), b["friends"].as_array().unwrap().len()), (vec![1], 1));
}

// ------------------------------------- taste leaderboard and friend recs ----

/// You rate 1-5 at 8 and 7 at 9, and plan 6. Amy (42) scores like you, Ben
/// (43) three points lower, Cal (44) shares only two titles, and Dan (45) is
/// followed but not fetched yet.
async fn taste_fixture() -> (Fake, Shared) {
    let fake = fake_anilist(|_, _| (500, json!({}), None)).await;
    let st = state_with(&fake);
    login(&st);
    for id in 1..=5 {
        mine(&st, id, "anime", "completed", Some(8.0), &["Action"]);
    }
    mine(&st, 6, "anime", "planning", None, &["Drama"]);
    mine(&st, 7, "anime", "completed", Some(9.0), &["Drama"]);
    let shared = |v: f64, n: i64| (1..=n).map(|id| their(id, "anime", "completed", Some(v), &["Action"])).collect::<Vec<_>>();
    let mut amy = shared(8.0, 5);
    amy.extend([
        their(10, "anime", "completed", Some(9.0), &["Drama"]),
        their(6, "anime", "completed", Some(10.0), &["Drama"]), // on your Planning list
        their(7, "anime", "completed", Some(9.0), &["Drama"]),  // you've seen it (and agree)
        their(11, "anime", "dropped", Some(9.0), &["Drama"]),   // not finished
        their(12, "anime", "completed", Some(7.5), &["Drama"]), // under 8
        their(50, "manga", "completed", Some(10.0), &["Drama"]), // other media type
    ]);
    let mut ben = shared(5.0, 5);
    ben.extend([their(10, "anime", "rewatching", Some(8.0), &["Drama"]), their(13, "anime", "completed", Some(9.0), &["Drama"])]);
    let mut cal = shared(8.0, 2);
    cal.push(their(14, "anime", "completed", Some(10.0), &["Drama"]));
    st.db.replace_friend_list(&friend_list(42, "Amy", amy), &fresh()).unwrap();
    st.db.replace_friend_list(&friend_list(43, "Ben", ben), &fresh()).unwrap();
    st.db.replace_friend_list(&friend_list(44, "Cal", cal), &fresh()).unwrap();
    let dan = db::FollowedUser { anilist_user_id: 45, name: "Dan".into(), avatar_url: None };
    st.db.sync_followed(&[dan], &fresh()).unwrap();
    (fake, st)
}

#[tokio::test]
async fn taste_leaderboard_ranks_friends_by_taste_match() {
    let (fake, st) = taste_fixture().await;
    let (s, b) = call(&st, "GET", "/friends/taste?media_type=anime", None).await;
    assert_eq!(s, 200, "{b}");
    assert!(fake.calls().is_empty()); // stored lists only, even with Dan never fetched

    let board = b["leaderboard"].as_array().unwrap();
    let names: Vec<&str> = board.iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Amy", "Ben"]);
    assert_eq!((board[0]["rank"].as_i64(), board[0]["taste_match"].as_i64(), board[0]["overlap"].as_i64()), (Some(1), Some(100), Some(6)));
    // Three points apart on every shared title: 100 × (1 − 3/9) = 67%, and you score higher.
    assert_eq!((board[1]["taste_match"].as_i64(), board[1]["skew"].as_f64(), board[1]["rated"].as_i64()), (Some(67), Some(3.0), Some(7)));
    // Under 5 shared titles: listed apart, without a match.
    assert_eq!(b["below_threshold"].as_array().unwrap().len(), 1);
    assert_eq!((b["below_threshold"][0]["name"].as_str(), b["below_threshold"][0]["overlap"].as_i64()), (Some("Cal"), Some(2)));
    assert_eq!(b["below_threshold"][0]["taste_match"], Value::Null);
    assert_eq!((b["not_fetched"].clone(), b["private"].clone()), (json!(1), json!(0)));
    assert_eq!((b["min_overlap"].as_i64(), b["your_rated"].as_i64()), (Some(5), Some(6)));
    // A friend whose list turned out private is counted as private, not as
    // waiting to be fetched.
    st.db.mark_friend_private(45, &fresh()).unwrap();
    let (_, p) = call(&st, "GET", "/friends/taste?media_type=anime", None).await;
    assert_eq!((p["not_fetched"].clone(), p["private"].clone()), (json!(0), json!(1)));

    // Without recs=true the picks are left out, and AniList isn't asked.
    assert_eq!(b["recs"], Value::Null);

    // Manga is its own pool: Amy's one manga shares nothing with you.
    let (_, m) = call(&st, "GET", "/friends/taste?media_type=manga&recs=true", None).await;
    assert_eq!(m["leaderboard"], json!([]));
    assert_eq!(m["below_threshold"].as_array().unwrap().len(), 3);
    assert_eq!(ids(&m["recs"]), [50]);
}

#[tokio::test]
async fn friend_recs_merge_every_friends_picks_weighted_by_taste_match() {
    let (_, st) = taste_fixture().await;
    let (_, b) = call(&st, "GET", "/friends/taste?media_type=anime&recs=true", None).await;
    let r = &b["recs"];
    // Every one is 8 or higher and at least 1 above what that friend usually
    // gives (Amy 8.0, Ben 6.4, Cal 7.6). Your average is 49 / 6 = 8.17, worth
    // half a vote. Amy weighs 1 (100%), Ben 0.67² = 0.45 with his scores lifted
    // by his skew of 3 (capped at 10), Cal 0.25 (no match yet), his score as
    // given. Your one Drama is 0.83 over your average, so Drama adds 0.83 / 4 = 0.21.
    // 10: (9 + 0.45 × 10 + 4.08) / 1.95 = 9.02, first with two friends behind it.
    // 6: (10 + 0.5 × 8.17) / 1.5 = 9.39.  13: (0.45 × 10 + 4.08) / 0.95 = 9.03.
    // 14: (0.25 × 10 + 4.08) / 0.75 = 8.78.
    assert_eq!(ids(r), [10, 6, 13, 14]);
    let fits: Vec<f64> = r.as_array().unwrap().iter().map(|x| x["fit"].as_f64().unwrap()).collect();
    assert_eq!(fits, [9.2, 9.6, 9.2, 9.0]);
    // On your Planning list: it says so and opens your copy.
    assert_eq!(r[1]["planned"], json!(true));
    assert!(r[1]["media_id"].is_i64());
    assert_eq!((r[2]["planned"].clone(), r[2]["media_id"].clone()), (json!(false), Value::Null));
    // Who vouches for it: the closest taste first, with their own score.
    let rec10: Vec<(&str, f64, Option<i64>)> = r[0]["recommenders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["name"].as_str().unwrap(), x["score"].as_f64().unwrap(), x["taste_match"].as_i64()))
        .collect();
    assert_eq!(rec10, [("Amy", 9.0, Some(100)), ("Ben", 8.0, Some(67))]);
    assert_eq!(r[0]["recommenders"][1]["usual"], json!(6.4));
    assert_eq!(r[3]["recommenders"][0]["taste_match"], Value::Null);

    // A friend you remove takes their picks with them.
    call(&st, "DELETE", "/friends/44", None).await;
    let (_, b) = call(&st, "GET", "/friends/taste?media_type=anime&recs=true", None).await;
    assert_eq!(ids(&b["recs"]), [10, 6, 13]);
    assert_eq!(b["below_threshold"], json!([]));
}

/// FR-162: only a friend's real favorites that suit you, one per series, with
/// one request for the series and none the second time.
#[tokio::test]
async fn friend_recs_keep_favorites_that_suit_you_one_per_series() {
    let fake = fake_anilist(|q, v| {
        if !q.contains("relations") {
            return (500, json!({}), None);
        }
        // 21 and 23 are both sequels around 22; 24 only shares a character with 21.
        let node = |id: i64, year: i64, edges: Value| json!({"id": id, "startDate": {"year": year, "month": 4, "day": null}, "relations": {"edges": edges}});
        let edge = |kind: &str, id: i64| json!({"relationType": kind, "node": {"id": id}});
        let all = [
            node(21, 2013, json!([edge("SEQUEL", 22), edge("CHARACTER", 24)])),
            node(23, 2020, json!([edge("PREQUEL", 22)])),
            node(24, 2010, json!([])),
        ];
        let asked = v["idIn"].as_array().unwrap().clone();
        let media: Vec<Value> = all.into_iter().filter(|m| asked.contains(&m["id"])).collect();
        (200, json!({"data": {"Page": {"media": media}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    for id in 1..=4 {
        mine(&st, id, "anime", "completed", Some(9.0), &["Action"]);
        mine(&st, 100 + id, "anime", "completed", Some(5.0), &["Horror"]);
    }
    let mut amy: Vec<FriendEntry> = (1000..1020).map(|id| their(id, "anime", "completed", Some(7.5), &["Action"])).collect();
    amy.extend([
        their(23, "anime", "completed", Some(10.0), &["Action"]),
        their(21, "anime", "completed", Some(9.0), &["Action"]),
        their(24, "anime", "completed", Some(9.0), &["Action"]),
        their(25, "anime", "completed", Some(8.0), &["Action"]), // ordinary for Amy, who gives 7.5
        their(26, "anime", "completed", Some(10.0), &["Horror"]), // you don't like Horror
    ]);
    st.db.replace_friend_list(&friend_list(42, "Amy", amy), &fresh()).unwrap();

    for _ in 0..2 {
        let (s, b) = call(&st, "GET", "/friends/taste?media_type=anime&recs=true", None).await;
        assert_eq!(s, 200, "{b}");
        assert_eq!(ids(&b["recs"]), [21, 24]);
    }
    let asked = fake.calls_containing("relations");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["idIn"], json!([23, 21, 24]));
    assert_eq!(fake.auths(), [None]); // never the token
}

#[tokio::test]
async fn friend_taste_checks_its_input() {
    let (_, st) = taste_fixture().await;
    assert_eq!(call(&st, "GET", "/friends/taste", None).await.0, 422);
    assert_eq!(call(&st, "GET", "/friends/taste?media_type=movie", None).await.0, 400);
    // No friends at all: empty, not an error.
    let st = offline_state().await;
    login(&st);
    let (s, b) = call(&st, "GET", "/friends/taste?media_type=anime&recs=true", None).await;
    assert_eq!((s, &b["leaderboard"], &b["recs"], &b["your_average"]), (200, &json!([]), &json!([]), &Value::Null));
}

// ------------------------------------------- dates and rewatch log (36) ----

#[test]
fn list_dates_round_trip_anilists_fuzzy_dates() {
    for ok in ["2026", "2026-02", "2024-02-29", "1900-01-01"] {
        assert!(db::valid_list_date(ok), "{ok}");
    }
    for bad in ["", "26", "2026-2-1", "2023-02-29", "2026-13", "2026-00-10", "1899", "2026-01-01T00:00", "abcd"] {
        assert!(!db::valid_list_date(bad), "{bad}");
    }
    let read = |v: Value| anilist::fuzzy_date(&v);
    assert_eq!(read(json!({"year": 2026, "month": 3, "day": 7})).as_deref(), Some("2026-03-07"));
    assert_eq!(read(json!({"year": 2026, "month": 3, "day": null})).as_deref(), Some("2026-03"));
    assert_eq!(read(json!({"year": 2026, "month": null, "day": null})).as_deref(), Some("2026"));
    assert_eq!(read(json!({"year": null, "month": null, "day": null})), None);
    assert_eq!(read(Value::Null), None);
    assert_eq!(anilist::fuzzy_date_input(Some("2026-03-07")), json!({"year": 2026, "month": 3, "day": 7}));
    assert_eq!(anilist::fuzzy_date_input(Some("2026")), json!({"year": 2026, "month": null, "day": null}));
    assert_eq!(anilist::fuzzy_date_input(None), json!({"year": null, "month": null, "day": null}));
}

#[test]
fn starting_and_finishing_stamp_todays_date_once() {
    let d = Db::open_in_memory().unwrap();
    let today = db::today();
    let dates = |id: i64| d.get_media_by_id(id).unwrap().unwrap().dates;

    // Planning or paused says nothing about dates.
    let planned = d.insert_or_update_media(&fields(1, "anime"), Some("planning")).unwrap();
    d.update_status(planned, "paused").unwrap();
    assert_eq!(dates(planned), db::ListDates::default());

    // Adding as Watching starts it; reaching the total finishes it.
    let id = d.insert_or_update_media(&fields(2, "anime"), Some("watching")).unwrap();
    assert_eq!(dates(id).started_at.as_deref(), Some(today.as_str()));
    d.update_progress(id, 12).unwrap();
    assert_eq!(dates(id).completed_at.as_deref(), Some(today.as_str()));

    // A date already there is never moved by a later status change.
    d.set_dates(id, &db::ListDates { started_at: Some("2020-05-01".into()), completed_at: Some("2020-06-01".into()) }).unwrap();
    d.update_status(id, "watching").unwrap();
    d.update_status(id, "completed").unwrap();
    assert_eq!(dates(id), db::ListDates { started_at: Some("2020-05-01".into()), completed_at: Some("2020-06-01".into()) });

    // Marking a manga Completed by hand finishes it; progress while
    // Reading starts one whose status was set before dates were kept.
    let manga = d.insert_or_update_media(&fields(3, "manga"), None).unwrap();
    d.update_status(manga, "completed").unwrap();
    assert_eq!(dates(manga), db::ListDates { started_at: None, completed_at: Some(today.clone()) });
    let reading = d.insert_or_update_media(&fields(4, "manga"), None).unwrap();
    d.update_status(reading, "reading").unwrap();
    d.set_dates(reading, &db::ListDates::default()).unwrap();
    d.update_progress(reading, 5).unwrap();
    assert_eq!(dates(reading).started_at.as_deref(), Some(today.as_str()));
}

#[test]
fn the_rewatch_log_dates_each_rewatch_and_shows_the_re_rate() {
    let d = Db::open_in_memory().unwrap();
    let today = db::today();
    let id = d.insert_or_update_media(&fields(5, "anime"), Some("completed")).unwrap();
    d.upsert_rating(id, &scores(7.0)).unwrap();
    assert_eq!(d.rewatch_log(id).unwrap().unwrap(), vec![]);
    assert_eq!(d.rewatch_log(999).unwrap(), None);

    // Starting a rewatch opens #1, dated today.
    d.update_status(id, "rewatching").unwrap();
    d.update_progress(id, 0).unwrap();
    let log = d.rewatch_log(id).unwrap().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].number, log[0].in_progress, log[0].started_at.as_deref(), log[0].finished_at.as_deref()), (1, true, Some(today.as_str()), None));
    assert_eq!((log[0].overall_before, log[0].overall_after), (Some(7.0), None));

    // Finishing it (FR-53) dates the finish; the title's own finish date stays.
    let finished_before = d.get_media_by_id(id).unwrap().unwrap().dates.completed_at;
    d.update_progress(id, 12).unwrap();
    let m = d.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.status.as_str(), m.repeat_count, m.dates.completed_at), ("completed", 1, finished_before));
    let log = d.rewatch_log(id).unwrap().unwrap();
    assert_eq!((log[0].in_progress, log[0].finished_at.as_deref()), (false, Some(today.as_str())));

    // Re-rating after it shows on that rewatch (backlog idea 5).
    d.upsert_rating(id, &scores(8.0)).unwrap();
    let log = d.rewatch_log(id).unwrap().unwrap();
    assert_eq!((log[0].overall_before, log[0].overall_after), (Some(7.0), Some(8.0)));

    // A count raised by hand (or by a Pull) lists the rewatch with no dates.
    d.update_repeat_count(id, 2).unwrap();
    let log = d.rewatch_log(id).unwrap().unwrap();
    assert_eq!(log.iter().map(|e| e.number).collect::<Vec<_>>(), [2, 1]);
    assert_eq!((log[0].started_at.as_ref(), log[0].finished_at.as_ref(), log[0].overall_before), (None, None, Some(8.0)));

    // Dates can be set on any listed rewatch, and only those.
    let set = d.set_rewatch_dates(id, 2, Some("2026-11-01"), Some("2026-11-20")).unwrap();
    let db::RewatchEdit::Saved(e) = set else { panic!("{set:?}") };
    assert_eq!((e.number, e.started_at.as_deref(), e.finished_at.as_deref()), (2, Some("2026-11-01"), Some("2026-11-20")));
    assert_eq!(d.set_rewatch_dates(id, 3, None, None).unwrap(), db::RewatchEdit::NoSuchRewatch);
    assert_eq!(d.set_rewatch_dates(id, 0, None, None).unwrap(), db::RewatchEdit::NoSuchRewatch);
    assert_eq!(d.set_rewatch_dates(999, 1, None, None).unwrap(), db::RewatchEdit::NoMedia);

    // Lowering the count drops the dates past it, so they can't come back
    // on a different rewatch later.
    d.update_repeat_count(id, 1).unwrap();
    d.update_repeat_count(id, 2).unwrap();
    assert_eq!(d.rewatch_log(id).unwrap().unwrap()[0].started_at, None);

    // Leaving Rewatching before it's done drops the open one too.
    d.update_status(id, "rewatching").unwrap();
    assert_eq!(d.rewatch_log(id).unwrap().unwrap().len(), 3);
    d.update_status(id, "completed").unwrap();
    assert_eq!(d.rewatch_log(id).unwrap().unwrap().len(), 2);

}

/// Run-through bug 1: a finished rewatch that wasn't re-rated, then "Keep
/// my scores". The log row says so (the frontend reads `kept` from here, not
/// from a device-local list), and a later re-rate or rewatch replaces it.
#[tokio::test]
async fn the_rewatch_log_shows_keep_my_scores_on_its_rewatch() {
    let st = offline_state().await;
    login(&st);
    let id = st.db.insert_or_update_media(&fields(8, "anime"), Some("completed")).unwrap();
    st.db.upsert_rating(id, &scores(7.0)).unwrap();
    st.db.update_status(id, "rewatching").unwrap();
    st.db.update_progress(id, 0).unwrap();
    st.db.update_progress(id, 12).unwrap();
    let log_path = format!("/media/{id}/rewatches");
    let row = || async { call(&st, "GET", &log_path, None).await.1["items"][0].clone() };

    // Finished, not re-rated ("Not now"): nothing kept yet.
    let r = row().await;
    assert_eq!((r["number"].as_i64(), r["in_progress"].as_bool(), r["kept"].as_bool()), (Some(1), Some(false), Some(false)));
    assert_eq!(r["overall_after"], Value::Null);

    // Keep my scores marks this rewatch's row.
    assert_eq!(call(&st, "POST", &format!("/rerate/{id}/keep"), None).await.0, 200);
    assert_eq!(row().await["kept"], json!(true));

    // The next rewatch is its own row; #1 keeps its mark until re-rated.
    st.db.update_status(id, "rewatching").unwrap();
    st.db.update_progress(id, 0).unwrap();
    let items = call(&st, "GET", &log_path, None).await.1["items"].clone();
    assert_eq!((items[0]["in_progress"].as_bool(), items[0]["kept"].as_bool(), items[1]["kept"].as_bool()), (Some(true), Some(false), Some(true)));
    st.db.update_progress(id, 12).unwrap();
    assert_eq!(row().await["kept"], json!(false));

    // A real re-rate shows as the re-rate, not as kept, even when the
    // stepper also tells the library the choice is settled.
    st.db.upsert_rating(id, &scores(8.0)).unwrap();
    call(&st, "POST", &format!("/rerate/{id}/keep"), None).await;
    let r = row().await;
    assert_eq!((r["kept"].as_bool(), r["overall_after"].as_f64()), (Some(false), Some(8.0)));
}

/// Run-through bug 1 came from a frontend global (`_rerateKept`) that one PR
/// removed and another still read, so the detail page threw on render. Every
/// underscore-named global the frontend uses must be declared somewhere in it.
#[test]
fn every_frontend_global_the_page_reads_is_declared() {
    let html = include_str!("../../frontend/index.html");
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let mut declared = std::collections::HashSet::new();
    let mut used = std::collections::BTreeSet::new();
    for line in html.lines() {
        let code = line.trim_start();
        if code.starts_with("//") || code.starts_with("/*") || code.starts_with('*') {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let starts = chars[i] == '_'
                && chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic())
                && (i == 0 || !(ident(chars[i - 1]) || matches!(chars[i - 1], '.' | '\'' | '"' | '-')));
            if !starts {
                i += 1;
                continue;
            }
            let end = (i..chars.len()).find(|&j| !ident(chars[j])).unwrap_or(chars.len());
            let name: String = chars[i..end].iter().collect();
            let before: String = chars[..i].iter().collect();
            let before = before.trim_end();
            let after: String = chars[end..].iter().collect();
            let after = after.trim_start();
            let assigns = after.starts_with('=') && !after.starts_with("==") && !after.starts_with("=>");
            // `let a=1,_b=2` declares _b too; a declaration starts the statement.
            let in_decl = ["let ", "const ", "var "].iter().any(|k| before.rsplit(';').next().unwrap_or("").contains(k));
            if before.ends_with("let") || before.ends_with("const") || before.ends_with("var") || before.ends_with("function")
                || (assigns && in_decl && before.ends_with(','))
            {
                declared.insert(name);
            } else {
                used.insert(name);
            }
            i = end;
        }
    }
    let missing: Vec<&String> = used.iter().filter(|n| !declared.contains(*n) && !n.ends_with('_')).collect();
    assert!(missing.is_empty(), "frontend/index.html uses globals it never declares: {missing:?}");
}

#[tokio::test]
async fn date_routes_validate_and_only_title_dates_push() {
    let st = offline_state().await;
    login(&st);
    let id = st.db.insert_or_update_media(&fields(6, "anime"), Some("completed")).unwrap();
    let dates_path = format!("/media/{id}/dates");
    let put = |body: Value| call(&st, "PUT", &dates_path, Some(body));

    for (body, why) in [
        (json!({"started_at": "2026-13-01"}), "must be a date"),
        (json!({"completed_at": "yesterday"}), "must be a date"),
        (json!({"started_at": "2026-05-02", "completed_at": "2026-05-01"}), "can't be after"),
        (json!({"started_at": "2026-06", "completed_at": "2026-05-20"}), "can't be after"),
    ] {
        let (s, b) = put(body.clone()).await;
        assert_eq!(s, 422, "{body}");
        assert!(b["detail"].as_str().unwrap().contains(why), "{b}");
    }
    assert_eq!(call(&st, "PUT", "/media/999/dates", Some(json!({}))).await.0, 404);

    let (s, b) = put(json!({"started_at": "2026-05-01", "completed_at": " "})).await;
    assert_eq!((s, b), (200, json!({"started_at": "2026-05-01", "completed_at": null, "changed": true})));
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!(m.dates, db::ListDates { started_at: Some("2026-05-01".into()), completed_at: None });
    // A change pushes (here AniList is unreachable, so it stays queued).
    assert_eq!(st.db.queued_pushes().unwrap(), vec![id]);
    drop(sync::push_lock(&st, id).await); // a push already running finishes first
    st.db.unqueue_push(id).unwrap();
    // The same dates again change nothing and push nothing.
    assert_eq!(put(json!({"started_at": "2026-05-01"})).await.1["changed"], false);

    // Part of a date is enough, and is only checked against that part.
    for body in [json!({"started_at": "2026", "completed_at": "2026-05-20"}), json!({"started_at": "2026-05-20", "completed_at": "2026-05"}), json!({"started_at": null, "completed_at": "2019"})] {
        let (s, b) = put(body.clone()).await;
        assert_eq!((s, &b["started_at"], &b["completed_at"]), (200, &body["started_at"], &body["completed_at"]));
    }
    assert_eq!(put(json!({"started_at": "2020", "completed_at": "2019-12"})).await.0, 422);
    drop(sync::push_lock(&st, id).await);

    // The rewatch log, local only.
    st.db.update_repeat_count(id, 1).unwrap();
    st.db.unqueue_push(id).unwrap();
    let (s, b) = call(&st, "GET", &format!("/media/{id}/rewatches"), None).await;
    assert_eq!(s, 200);
    assert_eq!(b["items"][0]["number"], 1);
    let rewatch_path = format!("/media/{id}/rewatches");
    let rewatch = |body: Value| call(&st, "PUT", &rewatch_path, Some(body));
    assert_eq!(rewatch(json!({"number": 2})).await.0, 404);
    assert_eq!(rewatch(json!({"number": 1, "started_at": "2026-09-09", "finished_at": "2026-09-01"})).await.0, 422);
    let (s, b) = rewatch(json!({"number": 1, "started_at": "2026-09-01", "finished_at": "2026-09-09"})).await;
    assert_eq!((s, &b["started_at"], &b["finished_at"]), (200, &json!("2026-09-01"), &json!("2026-09-09")));
    assert_eq!(call(&st, "GET", "/media/999/rewatches", None).await.0, 404);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new());

    // Status and progress answers carry the dates they may have stamped.
    let other = st.db.insert_or_update_media(&fields(7, "anime"), None).unwrap();
    let (_, b) = call(&st, "PUT", &format!("/media/{other}/status"), Some(json!({"status": "watching"}))).await;
    assert_eq!((&b["started_at"], &b["completed_at"]), (&json!(db::today()), &Value::Null));
    let (_, b) = call(&st, "PUT", &format!("/media/{other}/progress"), Some(json!({"progress": 12}))).await;
    assert_eq!(b["completed_at"], json!(db::today()));
}

/// A list entry with dates, as the Pull collection returns it.
fn dated_node(anilist_id: i64, updated_at: i64, started: Value, completed: Value) -> Value {
    let mut node = list_node(anilist_id, "ANIME", updated_at, 0.0);
    node["startedAt"] = started;
    node["completedAt"] = completed;
    node
}

#[tokio::test]
async fn pull_brings_anilists_dates_and_backfills_dates_never_kept_here() {
    // (updatedAt, startedAt, completedAt) of title 8 on AniList; title 9 is
    // on AniList with dates and also in the library from before dates.
    let remote = Arc::new(Mutex::new((1_700_000_000_i64, json!({"year": 2025, "month": 1, "day": 2}), json!({"year": null}))));
    let r = remote.clone();
    let fake = fake_anilist(move |q, v| {
        if q.contains("MediaListCollection") && v["type"] == "ANIME" {
            let (ts, s, c) = r.lock().unwrap().clone();
            let nine = dated_node(9, 1_700_000_000, json!({"year": 2024, "month": 3, "day": null}), json!({"year": 2024, "month": 4, "day": 1}));
            let ten = dated_node(10, 1_700_000_000, json!({"year": null}), json!({"year": null}));
            (200, collection(vec![dated_node(8, ts, s, c), nine, ten]), None)
        } else {
            (200, collection(vec![]), None)
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    // Title 9: in the library from before dates were kept, synced, then
    // finished here while offline, which stamped today; AniList has both
    // real dates.
    let nine = st.db.insert_or_update_media(&fields(9, "anime"), None).unwrap();
    st.db.set_last_synced(nine, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.update_status(nine, "completed").unwrap();
    assert_eq!(st.db.get_media_by_id(nine).unwrap().unwrap().dates.completed_at, Some(db::today()));
    // Title 10: same, but AniList has no dates: the stamp stays.
    let ten = st.db.insert_or_update_media(&fields(10, "anime"), None).unwrap();
    st.db.set_last_synced(ten, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.update_status(ten, "watching").unwrap();

    sync::pull(&st).await.unwrap();
    let eight = st.db.get_media_by_anilist_id(8).unwrap().unwrap();
    assert_eq!(eight.dates, db::ListDates { started_at: Some("2025-01-02".into()), completed_at: None });
    assert!(eight.dates_synced);
    // Local changed only, but the first comparison takes AniList's real
    // dates over the one stamped here.
    let m = st.db.get_media_by_id(nine).unwrap().unwrap();
    assert_eq!(m.dates, db::ListDates { started_at: Some("2024-03".into()), completed_at: Some("2024-04-01".into()) });
    assert!(m.dates_synced);
    let m = st.db.get_media_by_id(ten).unwrap().unwrap();
    assert_eq!(m.dates, db::ListDates { started_at: Some(db::today()), completed_at: None });

    // A later change on AniList (no local edit) replaces both dates, a
    // cleared one included.
    *remote.lock().unwrap() = (chrono::Utc::now().timestamp() + 3600, json!({"year": null}), json!({"year": 2026, "month": 2, "day": 3}));
    sync::pull(&st).await.unwrap();
    let eight = st.db.get_media_by_anilist_id(8).unwrap().unwrap();
    assert_eq!(eight.dates, db::ListDates { started_at: None, completed_at: Some("2026-02-03".into()) });
}

#[tokio::test]
async fn a_push_sends_only_the_dates_that_differ_from_anilists() {
    // AniList: started 2024-03 (month only), finished 2024-04-01, last
    // changed in 2023, before the sync.
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}},
                "MediaList": {"id": 1009, "status": "COMPLETED", "progress": 12, "repeat": 0, "score": 0, "updatedAt": 1_700_000_000,
                    "startedAt": {"year": 2024, "month": 3, "day": null}, "completedAt": {"year": 2024, "month": 4, "day": 1}}}}), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, "anime"), None).unwrap();
    st.db.set_anilist_list_entry_id(id, 1009).unwrap();
    st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
    // From before dates were kept: nothing known here yet, so nothing is
    // sent as cleared, and AniList's dates are kept here.
    st.db.update_repeat_count(id, 0).unwrap();
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    let sent = fake.calls_containing("SaveMediaListEntry");
    assert!(sent[0].get("startedAt").is_none() && sent[0].get("completedAt").is_none(), "{sent:?}");
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!(m.dates, db::ListDates { started_at: Some("2024-03".into()), completed_at: Some("2024-04-01".into()) });

    // Now known: changing the start and clearing the finish sends just those.
    st.db.set_dates(id, &db::ListDates { started_at: Some("2024-03-05".into()), completed_at: None }).unwrap();
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    let sent = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(sent[1]["startedAt"], json!({"year": 2024, "month": 3, "day": 5}));
    assert_eq!(sent[1]["completedAt"], json!({"year": null, "month": null, "day": null}));
}

// ============================ TESTER (PR 24) ============================

fn t_remote_entry(status: &str) -> Reply {
    (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}},
        "MediaList": {"id": 1009, "status": status, "progress": 12, "repeat": 0, "score": 0, "updatedAt": 1_700_000_000,
            "startedAt": {"year": 2019, "month": 1, "day": 1}, "completedAt": {"year": 2020, "month": 2, "day": 2}}}}), None)
}

/// Pre-feature row (dates_synced=0), Pull failed at launch (offline), user marks
/// a title Watching/Completed that AniList already has dates for. The push must
/// not overwrite AniList's real dates with today.
#[tokio::test]
async fn tester_unsynced_status_change_does_not_overwrite_anilist_dates() {
    for (al_status, local_status) in [("CURRENT", "completed")] {
        let fake = fake_anilist(move |q, _| if q.contains("MediaList(userId") { t_remote_entry(al_status) } else { save_ok() }).await;
        let st = state_with(&fake);
        login(&st);
        let id = st.db.insert_or_update_media(&fields(9, "anime"), None).unwrap();
        st.db.set_anilist_list_entry_id(id, 1009).unwrap();
        st.db.set_last_synced(id, "2026-01-01T00:00:00+00:00").unwrap();
        assert!(!st.db.get_media_by_id(id).unwrap().unwrap().dates_synced);
        st.db.update_status(id, local_status).unwrap();
        sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
        let sent = fake.calls_containing("SaveMediaListEntry");
        eprintln!("[{local_status}] sent startedAt={:?} completedAt={:?}", sent[0].get("startedAt"), sent[0].get("completedAt"));
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        eprintln!("[{local_status}] local after = {:?}", m.dates);
        assert!(sent[0].get("startedAt").is_none() && sent[0].get("completedAt").is_none(),
            "[{local_status}] overwrote AniList dates: {sent:?}");
    }
}

// ------------------------------------------- daily duel and achievements ----
// PRD 4.28 (backlog ideas 42 and 45).

use myanimerank_lib::daily;

#[tokio::test]
async fn daily_duel_keeps_one_pair_a_day_and_answers_once() {
    let st = offline_state().await;
    login(&st);
    let ids = seed_duel_library(&st);
    let (a, b, c) = (ids[0], ids[1], ids[2]);

    // Answering before it was ever shown is refused.
    let (status, _) = call(&st, "POST", "/daily/answer", Some(json!({"media_type": "anime", "result": "a"}))).await;
    assert_eq!(status, 409);

    let (status, first) = call(&st, "GET", "/daily?media_type=anime", None).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["answered"], false);
    assert_eq!(first["day"], daily::today());
    let pair = first["pair"].clone();
    assert!(pair.is_object(), "{first}");
    let pa = pair["a"]["id"].as_i64().unwrap();
    let pb = pair["b"]["id"].as_i64().unwrap();
    assert!([a, b, c].contains(&pa) && [a, b, c].contains(&pb) && pa != pb);
    // Blind like a round: no scores.
    assert!(pair["a"].get("rating").is_none());
    assert_eq!(first["streak"], json!({"current": 0, "best": 0, "today_done": false}));
    // Same pair all day.
    let (_, again) = call(&st, "GET", "/daily?media_type=anime", None).await;
    assert_eq!(again["pair"], pair);

    // Manga has one title rated here: no pair, nothing stored.
    let (_, manga) = call(&st, "GET", "/daily?media_type=manga", None).await;
    assert_eq!(manga["pair"], Value::Null);
    assert_eq!(manga["eligible"], 1);
    assert_eq!(call(&st, "POST", "/daily/answer", Some(json!({"media_type": "manga", "result": "a"}))).await.0, 409);
    assert_eq!(call(&st, "GET", "/daily?media_type=both", None).await.0, 400);

    // A bad answer is refused and leaves the day open.
    let (status, _) = call(&st, "POST", "/daily/answer", Some(json!({"media_type": "anime", "result": "maybe"}))).await;
    assert_eq!(status, 422);
    let (status, _) = call(&st, "POST", "/daily/answer", Some(json!({"media_type": "anime", "result": "tie", "margin": "way"}))).await;
    assert_eq!(status, 422);
    assert_eq!(st.db.duel_consistency("anime").unwrap()["total"], 0);

    // Answer: it's a This or That? answer with suggestions, and day one of a streak.
    let (status, out) = call(&st, "POST", "/daily/answer", Some(json!({"media_type": "anime", "result": "a", "margin": "way"}))).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["total"], 1);
    assert!(out["suggestions"].is_array());
    assert_eq!(out["streak"], json!({"current": 1, "best": 1, "today_done": true}));
    assert!(out["unlocked"].is_array());
    assert_eq!(st.db.duel_consistency("anime").unwrap()["total"], 1);
    // The pair is now on the 30-day cooldown for rounds.
    let since = "2000-01-01T00:00:00Z";
    assert!(st.db.duel_recent_pairs("anime", since).unwrap().contains(&duel::pair_key(pa, pb, pair["criterion"].as_str().unwrap())));

    // Once a day.
    let (status, _) = call(&st, "POST", "/daily/answer", Some(json!({"media_type": "anime", "result": "b"}))).await;
    assert_eq!(status, 409);
    assert_eq!(st.db.duel_consistency("anime").unwrap()["total"], 1);
    let (_, after) = call(&st, "GET", "/daily?media_type=anime", None).await;
    assert_eq!((after["answered"].as_bool(), after["result"].as_str()), (Some(true), Some("a")));
    assert_eq!(after["pair"], pair);
}

#[tokio::test]
async fn daily_duel_repicks_an_unanswered_pair_whose_title_was_deleted() {
    let st = offline_state().await;
    login(&st);
    seed_duel_library(&st);
    let (_, first) = call(&st, "GET", "/daily?media_type=anime", None).await;
    let gone = first["pair"]["a"]["id"].as_i64().unwrap();
    st.db.delete_media(gone).unwrap();
    let (_, again) = call(&st, "GET", "/daily?media_type=anime", None).await;
    let pair = &again["pair"];
    assert!(pair.is_object(), "{again}");
    assert!(pair["a"]["id"].as_i64() != Some(gone) && pair["b"]["id"].as_i64() != Some(gone));
}

#[tokio::test]
async fn streaks_and_achievements_are_earned_once_and_kept() {
    let st = offline_state().await;
    login(&st);
    let ids = seed_duel_library(&st);
    let today = chrono::NaiveDate::parse_from_str(&daily::today(), "%Y-%m-%d").unwrap();
    let pair = duel::Pair { criterion: "story".into(), a: ids[0], b: ids[1] };
    // Answered three days in a row ending yesterday, and once long before.
    for back in [1, 2, 3, 9] {
        let day = (today - chrono::Duration::days(back)).format("%Y-%m-%d").to_string();
        st.db.daily_set_pair(&day, "anime", &pair).unwrap();
        assert!(st.db.daily_mark_answered(&day, "anime", "skip").unwrap());
    }
    // Picked but never answered: doesn't count.
    let day = (today - chrono::Duration::days(4)).format("%Y-%m-%d").to_string();
    st.db.daily_set_pair(&day, "manga", &pair).unwrap();

    let (status, out) = call(&st, "GET", "/achievements", None).await;
    assert_eq!(status, 200, "{out}");
    // Yesterday's run is still alive today.
    assert_eq!(out["streak"], json!({"current": 3, "best": 3, "today_done": false}));
    let badge = |v: &Value, id: &str| v["badges"].as_array().unwrap().iter().find(|b| b["id"] == id).cloned().unwrap();
    assert_eq!(badge(&out, "streak_3")["unlocked"], true);
    assert_eq!(badge(&out, "streak_10")["unlocked"], false);
    assert_eq!(badge(&out, "streak_10")["progress"], 3);
    assert_eq!(badge(&out, "rated_10")["progress"], 4, "three anime and one manga rated here; the AniList-only one doesn't count");
    assert_eq!(out["new"], json!(["streak_3"]));
    assert_eq!(out["total"].as_u64(), Some(daily::BADGES.len() as u64));

    // Second look: nothing new, still earned, same date.
    let (_, again) = call(&st, "GET", "/achievements", None).await;
    assert_eq!(again["new"], json!([]));
    assert_eq!(badge(&again, "streak_3")["unlocked_at"], badge(&out, "streak_3")["unlocked_at"]);

    // Ten titles rated here earns "Getting started" from the next look on.
    for aid in 201..=206 {
        let id = st.db.insert_or_update_media(&fields(aid, "anime"), Some("completed")).unwrap();
        st.db.upsert_rating(id, &scores(6.0)).unwrap();
    }
    let (_, more) = call(&st, "GET", "/achievements", None).await;
    assert_eq!(more["new"], json!(["rated_10"]));
    assert_eq!(more["unlocked"], 2);
    // A deleted title takes its rating, not the badge.
    st.db.delete_media(ids[0]).unwrap();
    let (_, kept) = call(&st, "GET", "/achievements", None).await;
    assert_eq!(badge(&kept, "rated_10")["unlocked"], true);
    assert_eq!(badge(&kept, "rated_10")["progress"], 9);
    // ...nor the answered days.
    assert_eq!(kept["streak"]["best"], 3);
}

// ------------------------------------------------------- criteria vs. friends ----

/// A friend who scores in `format` with advanced scoring set as given, and a
/// list whose entries carry `advancedScores` in that format, as AniList sends
/// them (POINT_100 stays 0-100; Visuals is the default name for Animation/Art).
async fn critic_anilist(format: &'static str, anime_on: bool, manga_on: bool) -> Fake {
    fake_anilist_seeing_auth(move |q, v, auth| {
        assert!(auth.is_none(), "friend fetches never send the token");
        if q.contains("User(") {
            let cats = json!(["Story", "Characters", "Visuals", "Audio", "Enjoyment"]);
            let user = json!({"id": 300, "name": "critic", "avatar": {"large": null}, "mediaListOptions": {"scoreFormat": format,
                "animeList": {"advancedScoringEnabled": anime_on, "advancedScoring": cats},
                "mangaList": {"advancedScoringEnabled": manga_on, "advancedScoring": cats}}});
            return (200, json!({"data": {"User": user}}), None);
        }
        assert_eq!(v["userId"], 300);
        let scale = if format == "POINT_100" { 10.0 } else { 1.0 };
        let adv = |pairs: &[(&str, f64)]| Value::Object(pairs.iter().map(|(k, x)| (k.to_string(), json!(x * scale))).collect());
        let entry = |id: i64, t: &str, score: f64, a: Value| {
            let mut n = friend_node(id, t, "COMPLETED", json!(score));
            n["advancedScores"] = a;
            n
        };
        let anime = json!({"lists": [{"entries": [
            entry(1, "ANIME", 8.0, adv(&[("Story", 8.5), ("Characters", 7.0), ("Visuals", 9.0), ("Audio", 6.5), ("Enjoyment", 8.3)])),
            // Only some categories scored: the rest are 0 and left out.
            entry(2, "ANIME", 7.0, adv(&[("Story", 6.0), ("Characters", 0.0), ("Visuals", 0.0), ("Audio", 0.0), ("Enjoyment", 7.5)])),
            // Nothing scored by category.
            entry(3, "ANIME", 6.0, adv(&[("Story", 0.0), ("Characters", 0.0), ("Visuals", 0.0), ("Audio", 0.0), ("Enjoyment", 0.0)])),
        ]}]});
        let manga = json!({"lists": [{"entries": [
            // Manga has no Audio here: Visuals is Art.
            entry(10, "MANGA", 9.0, adv(&[("Story", 9.0), ("Characters", 8.0), ("Visuals", 7.0), ("Audio", 5.0), ("Enjoyment", 9.5)])),
        ]}]});
        (200, json!({"data": {"anime": anime, "manga": manga}}), None)
    })
    .await
}

#[tokio::test]
async fn a_friend_fetch_reads_advanced_scores_in_the_same_two_requests() {
    let fake = critic_anilist("POINT_100", true, true).await;
    let st = state_with(&fake);
    login(&st);
    let (s, b) = call(&st, "POST", "/friends", Some(json!({"username": "critic"}))).await;
    assert_eq!(s, 200, "{b}");
    let calls = fake.calls();
    assert_eq!(calls.len(), 2, "still two requests");
    assert!(calls[0].0.contains("advancedScoringEnabled"), "the lookup brings the list options");
    assert!(calls[1].0.contains("advancedScores"), "the lists bring the advanced scores");

    let crit = |t: &str| st.db.friend_entries(300, t).unwrap().into_iter().map(|e| (e.anilist_id, e.criteria)).collect::<Vec<_>>();
    let m = |pairs: &[(&str, f64)]| Some(pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect::<std::collections::BTreeMap<_, _>>());
    assert_eq!(crit("anime"), vec![
        // POINT_100's 85 is 8.5, and 83 stays 8.3 (kept exact, not snapped).
        (1, m(&[("story", 8.5), ("characters", 7.0), ("animation", 9.0), ("audio", 6.5), ("enjoyment", 8.3)])),
        (2, m(&[("story", 6.0), ("enjoyment", 7.5)])),
        (3, None),
    ]);
    assert_eq!(crit("manga"), vec![(10, m(&[("story", 9.0), ("characters", 8.0), ("animation", 7.0), ("enjoyment", 9.5)]))]);
}

#[tokio::test]
async fn advanced_scores_count_only_where_the_friend_has_advanced_scoring_on() {
    // Anime off, manga on.
    let fake = critic_anilist("POINT_10_DECIMAL", false, true).await;
    let st = state_with(&fake);
    login(&st);
    assert_eq!(call(&st, "POST", "/friends", Some(json!({"username": "critic"}))).await.0, 200);
    assert!(st.db.friend_entries(300, "anime").unwrap().iter().all(|e| e.criteria.is_none()));
    assert_eq!(st.db.friend_entries(300, "manga").unwrap()[0].criteria.as_ref().unwrap()["story"], 9.0);

    // A format with no advanced scoring at all (POINT_10) reads none, even switched on.
    let fake = critic_anilist("POINT_10", true, true).await;
    let st = state_with(&fake);
    login(&st);
    assert_eq!(call(&st, "POST", "/friends", Some(json!({"username": "critic"}))).await.0, 200);
    assert!(["anime", "manga"].iter().flat_map(|t| st.db.friend_entries(300, t).unwrap()).all(|e| e.criteria.is_none()));
}

fn crit_map(pairs: &[(&str, f64)]) -> Option<std::collections::BTreeMap<String, f64>> {
    Some(pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect())
}

#[tokio::test]
async fn comparison_lines_up_each_criterion_with_the_friends_advanced_scores() {
    let st = offline_state().await;
    login(&st);
    // Titles 1-6 rated here. Story: you're 1.0 above them on every title.
    // Audio: 0.0 gap on 1-5, and a 4.0 gap on 6. Characters: only 3 have theirs.
    let mut entries = Vec::new();
    for id in 1..=6 {
        let media = st.db.insert_or_update_media(&fields(id, "anime"), Some("completed")).unwrap();
        let audio_gap = if id == 6 { 4.0 } else { 0.0 };
        st.db.upsert_rating(media, &Scores { story: 8.0, characters: 7.0, animation: 7.0, audio: 9.0, enjoyment: 8.0 }).unwrap();
        let mut e = their(id, "anime", "completed", Some(7.0), &["Action"]);
        let mut c = vec![("story", 7.0), ("audio", 9.0 - audio_gap), ("enjoyment", 8.0), ("animation", 7.5)];
        if id <= 3 {
            c.push(("characters", 7.0));
        }
        e.criteria = crit_map(&c);
        entries.push(e);
    }
    // 7: seeded from AniList's overall only, so it has no criteria of yours to compare.
    st.db.import_remote_entry(&fields(7, "anime"), 1007, "completed", 12, 0, &Default::default(), Some(8.0), None, "2026-01-01T00:00:00.000000+00:00").unwrap();
    let mut seven = their(7, "anime", "completed", Some(2.0), &["Action"]);
    seven.criteria = crit_map(&[("story", 1.0), ("audio", 1.0), ("enjoyment", 1.0)]);
    entries.push(seven);
    st.db.replace_friend_list(&friend_list(42, "Pal", entries), "2026-01-01T00:00:00+00:00").unwrap();

    let (s, b) = call(&st, "GET", "/friends/42/compare?media_type=anime", None).await;
    assert_eq!(s, 200, "{b}");
    let c = &b["criteria"];
    assert_eq!(c["friend_scores_criteria"], true);
    let row = |k: &str| c["rows"].as_array().unwrap().iter().find(|r| r["key"] == k).unwrap().clone();
    let keys: Vec<&str> = c["rows"].as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert_eq!(keys, ["story", "characters", "animation", "audio", "enjoyment"], "the stepper's order");

    let story = row("story");
    assert_eq!((&story["shared"], &story["your_avg"], &story["their_avg"], &story["skew"], &story["match"]),
        (&json!(6), &json!(8.0), &json!(7.0), &json!(1.0), &json!(89)), "7 is left out: {story}");
    // Every gap is 1.0: the tie goes to the title you both liked more (all equal), then the lowest id.
    assert_eq!(story["biggest"]["anilist_id"], 1);
    assert_eq!((&story["biggest"]["yours"], &story["biggest"]["theirs"], &story["biggest"]["delta"]), (&json!(8.0), &json!(7.0), &json!(1.0)));

    // Under 5 titles: no match yet. All equal: no biggest gap.
    let characters = row("characters");
    assert_eq!((&characters["shared"], &characters["match"], &characters["biggest"]), (&json!(3), &Value::Null, &Value::Null));

    let audio = row("audio");
    assert_eq!((&audio["match"], &audio["biggest"]["anilist_id"], &audio["biggest"]["delta"]), (&json!(93), &json!(6), &json!(4.0)));
    assert_eq!(row("enjoyment")["match"], 100);
    assert_eq!(row("animation")["skew"], -0.5);
    assert_eq!((&c["closest"], &c["furthest"]), (&json!("enjoyment"), &json!("story")));

    // The shared row carries their criteria for the expanded view.
    let shared_one = b["shared"].as_array().unwrap().iter().find(|r| r["anilist_id"] == 1).unwrap().clone();
    assert_eq!(shared_one["their_criteria"], json!({"story": 7.0, "audio": 9.0, "enjoyment": 8.0, "animation": 7.5, "characters": 7.0}));

    // Manga: nothing of theirs carries criteria.
    let (_, m) = call(&st, "GET", "/friends/42/compare?media_type=manga", None).await;
    assert_eq!(m["criteria"]["friend_scores_criteria"], false);
    let manga_keys: Vec<&str> = m["criteria"]["rows"].as_array().unwrap().iter().map(|r| r["key"].as_str().unwrap()).collect();
    assert_eq!(manga_keys, ["story", "characters", "animation", "enjoyment"]);
    assert!(m["criteria"]["rows"].as_array().unwrap().iter().all(|r| r["shared"] == 0 && r["your_avg"].is_null()));
}

#[test]
fn a_friend_entry_table_from_before_criteria_gains_the_column_and_keeps_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let db = Db::open(&path).unwrap();
    db.replace_friend_list(&friend_list(42, "Pal", vec![their(1, "anime", "completed", Some(8.0), &["Action"])]), "2026-01-01T00:00:00+00:00").unwrap();
    drop(db);
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("ALTER TABLE friend_entry DROP COLUMN criteria; PRAGMA user_version = 4;").unwrap();
    drop(conn);
    let db = Db::open(&path).unwrap();
    let entries = db.friend_entries(42, "anime").unwrap();
    assert_eq!((entries.len(), entries[0].score, entries[0].criteria.clone()), (1, Some(8.0), None));
    assert_eq!(user_version(&path), db::SCHEMA_VERSION);
}

// ------------------------------------- Pick a manga and "something short" (PRD 4.28) ----

/// A manga with `relations`: (relationType, related id, its format, its type).
fn related_manga(id: i64, relations: &[(&str, i64, &str, &str)]) -> Value {
    let mut node = related(id, relations);
    node["type"] = json!("MANGA");
    node["format"] = json!("MANGA");
    node["episodes"] = Value::Null;
    node["chapters"] = json!(40);
    node
}

/// An anime of `episodes` episodes, `minutes` long each.
fn sized(id: i64, episodes: Option<i64>, minutes: Option<i64>) -> Value {
    let mut node = related(id, &[]);
    node["episodes"] = json!(episodes);
    node["duration"] = json!(minutes);
    node
}

fn add_manga(st: &Shared, anilist_id: i64, status: &str) {
    st.db.insert_or_update_media(&fields(anilist_id, "manga"), Some(status)).unwrap();
}

#[tokio::test]
async fn pick_a_manga_asks_anilist_for_manga_with_chapter_bounds() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    let filters = json!({"formats": ["MANGA", "ONE_SHOT"], "chapters_min": 1, "chapters_max": 10, "statuses": ["FINISHED"]});
    let (s, _) = call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "not_planning", "roll": 0.5, "filters": filters}))).await;
    assert_eq!(s, 200);
    let (q, v) = fake.calls()[0].clone();
    assert!(q.contains("media(type: MANGA,"), "{q}");
    assert!(!q.contains("type: ANIME"), "{q}");
    for (arg, want) in [("format_in", json!(["MANGA", "ONE_SHOT"])), ("chapters_greater", json!(0)), ("chapters_lesser", json!(11)), ("status_in", json!(["FINISHED"]))] {
        assert_eq!(pick_arg(&q, &v, arg), Some(want), "{arg}");
    }
    assert_eq!(pick_arg(&q, &v, "episodes_lesser"), None);
    // No media_type is still Pick an anime.
    call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert!(fake.calls()[1].0.contains("media(type: ANIME,"));
}

#[tokio::test]
async fn pick_a_manga_rejects_anime_only_filters_and_the_other_way_round() {
    let st = offline_state().await;
    login(&st);
    let with = |media_type: &str, filters: Value| json!({"media_type": media_type, "source": "planning", "roll": 0.5, "filters": filters});
    let bad = [
        json!({"media_type": "novel", "source": "planning", "roll": 0.5}),
        with("manga", json!({"formats": ["TV"]})),
        with("manga", json!({"season": "FALL"})),
        with("manga", json!({"episodes_max": 13})),
        with("manga", json!({"runtime_max": 120})),
        with("manga", json!({"chapters_min": 10, "chapters_max": 5})),
        with("manga", json!({"chapters_min": -1})),
        with("anime", json!({"formats": ["MANGA"]})),
        with("anime", json!({"chapters_max": 10})),
        with("anime", json!({"runtime_max": 0})),
    ];
    for body in bad {
        let (s, b) = call(&st, "POST", "/pick", Some(body.clone())).await;
        assert_eq!(s, 422, "{body} -> {b}");
    }
    let ok = with("manga", json!({"formats": ["NOVEL"], "chapters_max": 5, "year_min": 2000}));
    assert_eq!(call(&st, "POST", "/pick", Some(ok)).await.0, 200);
}

#[tokio::test]
async fn pick_a_manga_draws_from_planning_manga_or_manga_not_in_the_library() {
    let fake = fake_anilist(|q, v| pool_reply(3, q, v)).await;
    let st = state_with(&fake);
    login(&st);
    for (anilist_id, media_type, status) in [(1, "manga", "planning"), (2, "manga", "planning"), (3, "manga", "reading"), (4, "anime", "planning")] {
        st.db.insert_or_update_media(&fields(anilist_id, media_type), Some(status)).unwrap();
    }
    call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "planning", "roll": 0.5, "exclude": [2]}))).await;
    call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "not_planning", "roll": 0.5}))).await;
    let calls = fake.calls();
    assert_eq!(sorted_ids(pick_arg(&calls[0].0, &calls[0].1, "id_in")), [1]);
    assert_eq!(sorted_ids(pick_arg(&calls[1].0, &calls[1].1, "id_not_in")), [1, 2, 3]);
    // No Planning manga left: no AniList call.
    let (s, body) = call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "planning", "roll": 0.5, "exclude": [1, 2]}))).await;
    assert_eq!((s, &body["exhausted"], fake.calls().len()), (200, &json!(true), 2));
}

#[tokio::test]
async fn a_manga_sequel_waits_for_its_manga_or_novel_prequel() {
    for format in ["MANGA", "NOVEL"] {
        let catalog = vec![related_manga(20, &[]), related_manga(21, &[("PREQUEL", 99, format, "MANGA")])];
        let (_, st) = catalog_state(catalog, &[20, 21]).await;
        for i in 0..10 {
            let (s, body) = call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "not_planning", "roll": i as f64 / 10.0}))).await;
            assert_eq!((s, body["result"]["anilist_id"].as_i64()), (200, Some(20)), "{format} {body}");
        }
    }
    // Read (Completed or Rereading) lets it through; Reading doesn't.
    let catalog = vec![related_manga(21, &[("PREQUEL", 99, "MANGA", "MANGA")])];
    for (status, offered) in [("completed", true), ("rereading", true), ("reading", false), ("planning", false)] {
        let (_, st) = catalog_state(catalog.clone(), &[21]).await;
        add_manga(&st, 99, status);
        let (_, body) = call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "not_planning", "roll": 0.5}))).await;
        assert_eq!(body["result"]["anilist_id"].as_i64() == Some(21), offered, "prequel {status}: {body}");
    }
    // An anime prequel marked Completed doesn't count for a manga's manga prequel of the same id.
    let (_, st) = catalog_state(catalog, &[21]).await;
    add(&st, 99, "completed");
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "not_planning", "roll": 0.5}))).await;
    assert_eq!(body["blocked"], true, "{body}");
}

#[tokio::test]
async fn one_shot_and_anime_prequels_never_hold_a_manga_back() {
    let catalog = vec![related_manga(
        30,
        &[("PREQUEL", 31, "ONE_SHOT", "MANGA"), ("PREQUEL", 32, "TV", "ANIME"), ("SIDE_STORY", 33, "MANGA", "MANGA"), ("PARENT", 34, "MANGA", "MANGA")],
    )];
    let (fake, st) = catalog_state(catalog, &[30]).await;
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((body["result"]["anilist_id"].as_i64(), &body["next_up_for"]), (Some(30), &Value::Null));
    assert!(lookups(&fake).is_empty());
    // And a manga prequel never holds an anime back (FR-85 is unchanged).
    let catalog = vec![related(40, &[("PREQUEL", 41, "MANGA", "MANGA")])];
    let (_, st) = catalog_state(catalog, &[40]).await;
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5}))).await;
    assert_eq!(body["result"]["anilist_id"], 40);
}

#[tokio::test]
async fn a_manga_next_up_walks_back_the_manga_chain() {
    let chain = vec![
        related_manga(10, &[("SEQUEL", 11, "MANGA", "MANGA")]),
        related_manga(11, &[("PREQUEL", 10, "MANGA", "MANGA"), ("SEQUEL", 12, "MANGA", "MANGA")]),
        related_manga(12, &[("PREQUEL", 11, "MANGA", "MANGA")]),
    ];
    let (fake, st) = catalog_state(chain, &[12]).await;
    add_manga(&st, 10, "completed");
    let (_, body) = call(&st, "POST", "/pick", Some(json!({"media_type": "manga", "source": "not_planning", "roll": 0.5}))).await;
    assert_eq!((body["result"]["anilist_id"].as_i64(), &body["next_up_for"]["anilist_id"]), (Some(11), &json!(12)), "{body}");
    let lookup = fake.calls().into_iter().find(|(q, _)| q.contains("Media(id: $id")).unwrap().0;
    assert!(lookup.contains("Media(id: $id, type: MANGA)"), "{lookup}");
}

#[tokio::test]
async fn something_short_offers_only_titles_whose_whole_runtime_fits() {
    // 50: 12 x 24 min (288). 51: a 100-minute movie. 52: 4 x 25 (100). 53: unknown length. 54: 3 x 40 (120).
    let catalog = vec![sized(50, Some(12), Some(24)), sized(51, Some(1), Some(100)), sized(52, Some(4), Some(25)), sized(53, None, Some(24)), sized(54, Some(3), Some(40))];
    let (fake, st) = catalog_state(catalog, &[50, 51, 52, 53, 54]).await;
    let mut seen = std::collections::HashSet::new();
    for i in 0..20 {
        let body = json!({"source": "not_planning", "roll": i as f64 / 20.0, "filters": {"runtime_max": 120}});
        let (s, picked) = call(&st, "POST", "/pick", Some(body)).await;
        assert_eq!(s, 200, "{picked}");
        seen.insert(picked["result"]["anilist_id"].as_i64().unwrap());
    }
    assert_eq!(seen, std::collections::HashSet::from([51, 52, 54]));
    // AniList narrows by episode length: no episode can run longer than the whole limit.
    let (q, v) = fake.calls()[0].clone();
    assert_eq!(pick_arg(&q, &v, "duration_lesser"), Some(json!(121)));
    // Nothing short enough: no result, and not "blocked".
    let (_, st) = catalog_state(vec![sized(50, Some(12), Some(24))], &[50]).await;
    let (_, picked) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5, "filters": {"runtime_max": 60}}))).await;
    assert_eq!((&picked["result"], &picked["blocked"]), (&Value::Null, &json!(false)));
}

#[tokio::test]
async fn something_short_never_offers_a_long_next_up() {
    let mut chain = three_seasons();
    for node in chain.iter_mut() {
        node["duration"] = json!(24);
    }
    // S2 runs 12 x 24 = 288 minutes; S3 is a 2-episode special run.
    chain[2]["episodes"] = json!(2);
    let (_, st) = catalog_state(chain.clone(), &[12]).await;
    add(&st, 10, "completed");
    let (_, picked) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5, "filters": {"runtime_max": 60}}))).await;
    assert_eq!((&picked["result"], &picked["blocked"]), (&Value::Null, &json!(true)), "{picked}");
    // With room for S2 it's the next-up.
    let (_, st) = catalog_state(chain, &[12]).await;
    add(&st, 10, "completed");
    let (_, picked) = call(&st, "POST", "/pick", Some(json!({"source": "not_planning", "roll": 0.5, "filters": {"runtime_max": 300}}))).await;
    assert_eq!(picked["result"]["anilist_id"], 11, "{picked}");
}

#[tokio::test]
async fn wrap_lists_only_the_cards_that_show_and_adds_the_group_card() {
    let (fake, st) = group_fixture().await;
    let this_year = chrono::Datelike::year(&chrono::Local::now());

    let (s, w) = call(&st, "GET", "/wrap", None).await;
    assert_eq!(s, 200, "{w}");
    assert_eq!(w["year"], this_year);
    let cards: Vec<&str> = w["cards"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
    assert_eq!(cards.first(), Some(&"numbers"));
    assert_eq!(cards.get(1), Some(&"top"));
    assert_eq!(cards.last(), Some(&"share"));
    assert!(!cards.contains(&"group"), "no group asked for");
    assert_eq!(w["top"]["media_type"], "anime");

    // The group card uses the Group Consensus group; unknown ids are dropped.
    let (s, w) = call(&st, "GET", "/wrap?group=42,43,999", None).await;
    assert_eq!(s, 200, "{w}");
    let cards: Vec<&str> = w["cards"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
    assert!(cards.contains(&"group"), "{cards:?}");
    assert_eq!(w["group"]["names"], json!(["You", "Amy", "Ben"]));
    assert!(w["group"]["shared_all_time"].as_i64().unwrap() >= 1);
    assert!(w["share"].get("group").is_none());
    assert!(fake.calls().is_empty()); // stored data only

    let (s, w) = call(&st, "GET", "/wrap?group=999", None).await;
    assert_eq!(s, 200);
    assert_eq!(w["group"], Value::Null);

    let (_, w) = call(&st, "GET", &format!("/wrap?year={}", this_year - 1), None).await;
    assert_eq!((w["total"].as_i64(), w["cards"].as_array().map(Vec::len)), (Some(0), Some(0)));
    assert_eq!(call(&st, "GET", "/wrap?year=abc", None).await.0, 422);
    assert_eq!(call(&st, "GET", "/wrap?group=a,b", None).await.0, 422);
}

#[tokio::test]
async fn wrap_cover_fetches_only_anilist_images() {
    let st = offline_state().await;
    login(&st);
    for url in ["http://s4.anilist.co/x.jpg", "https://example.com/x.jpg", "https://127.0.0.1/x.jpg"] {
        let (s, _) = call(&st, "GET", &format!("/wrap/cover?url={}", url.replace(':', "%3A").replace('/', "%2F")), None).await;
        assert_eq!(s, 400, "{url}");
    }
    assert_eq!(call(&st, "GET", "/wrap/cover", None).await.0, 422);
}

// ------------------------------------------------- overlapping pushes (FR-58) ----

/// A fake AniList that behaves like the real one over time: every request
/// takes `delay`, a save stamps the entry's updatedAt with the server's clock
/// (`skew` seconds off ours, in whole seconds as AniList sends it), and a
/// lookup returns the latest stamp.
async fn slow_stamping_anilist(delay: Duration, skew: i64) -> Fake {
    slow_stamping_anilist_with(delay, skew, Arc::new(Mutex::new(1_700_000_000i64))).await
}

/// `slow_stamping_anilist` sharing its entry's updatedAt as `stamp`, so a
/// test can make a change "on AniList" by setting it.
async fn slow_stamping_anilist_with(delay: Duration, skew: i64, stamp: Arc<Mutex<i64>>) -> Fake {
    fake_anilist(move |q, _| {
        // Hand this worker's other tasks off while the request "takes" `delay`.
        tokio::task::block_in_place(|| std::thread::sleep(delay));
        let server_now = chrono::Utc::now().timestamp() + skew;
        if q.contains("SaveMediaListEntry") {
            *stamp.lock().unwrap() = server_now;
            (200, json!({"data": {"SaveMediaListEntry": {"id": 1009, "status": "CURRENT", "progress": 4, "updatedAt": server_now}}}), None)
        } else if q.contains("MediaList(userId") {
            on_list("POINT_10_DECIMAL", *stamp.lock().unwrap())
        } else {
            save_ok()
        }
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fast_repeated_edits_never_raise_a_false_conflict() {
    // Two clicks a fraction of a second apart: the second push's lookup lands
    // after the first push's save reached AniList. That save is our own, so
    // it must never read as "changed on AniList".
    // Every request takes 300 ms: the first push's save is in flight from
    // 300 to 600 ms, and the second click at 450 ms looks AniList up from 450
    // to 750 ms, so it sees the first save's stamp.
    let fake = slow_stamping_anilist(Duration::from_millis(300), 0).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    st.db.update_progress(id, 4).unwrap();
    sync::spawn_push(&st, id);
    tokio::time::sleep(Duration::from_millis(450)).await;
    st.db.update_progress(id, 5).unwrap();
    sync::spawn_push(&st, id);

    wait_for(|| fake.calls_containing("SaveMediaListEntry").len() >= 2).await;
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert!(!m.pending_conflict, "overlapping pushes of our own edits raised a conflict");
    let saves = fake.calls_containing("SaveMediaListEntry");
    assert_eq!(saves.len(), 2, "both edits push");
    assert_eq!(saves[1]["progress"], 5, "the second push carries the latest edit");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn our_own_save_never_reads_as_a_remote_change_when_anilists_clock_runs_ahead() {
    // AniList's clock is a few seconds ahead of this machine's: the updatedAt
    // it stamps on our save is later than the moment we recorded the sync.
    let fake = slow_stamping_anilist(Duration::ZERO, 5).await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_then_edited(&st, 9);
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    st.db.update_progress(id, 4).unwrap();
    let out = sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert!(out.get("conflict").is_none(), "second push saw a conflict: {out}");
    assert!(!st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);
    assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 2);
}

/// Someone changes the entry on AniList's website: AniList stamps it with
/// its own clock, `skew` seconds off ours.
fn change_on_anilist(stamp: &Mutex<i64>, skew: i64) {
    *stamp.lock().unwrap() = chrono::Utc::now().timestamp() + skew;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_anilist_change_is_flagged_however_far_ahead_or_behind_anilists_clock_is() {
    // Tester follow-up (PR #28): with AniList's clock ahead, a local edit
    // made within that many seconds of our last push read as "not changed
    // here", and the push overwrote the AniList change. With it behind, an
    // AniList change right after our push was missed. Each side is now
    // compared on its own clock.
    for skew in [30, 5, -5, -30] {
        let stamp = Arc::new(Mutex::new(1_700_000_000i64));
        let fake = slow_stamping_anilist_with(Duration::ZERO, skew, stamp.clone()).await;
        let st = state_with(&fake);
        login(&st);
        let id = synced_then_edited(&st, 9);
        sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
        // AniList's stamps are whole seconds: change it in a later second.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        change_on_anilist(&stamp, skew);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        st.db.update_progress(id, 4).unwrap();
        let out = sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
        assert_eq!(out["conflict"], true, "AniList {skew:+} s: the AniList change was not flagged");
        assert!(st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);
        assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 1, "AniList {skew:+} s: the AniList change was overwritten");
    }
}

#[test]
fn each_side_of_a_sync_is_compared_on_its_own_clock() {
    // Synced at 12:00:00 here, when AniList (30 s ahead) stamped 12:00:30.
    let (here, there) = (Some("2026-01-01T12:00:00+00:00"), Some("2026-01-01T12:00:30+00:00"));
    let check = |local: &str, remote: &str| db::detect_conflict_on_both_clocks(Some(local), Some(remote), here, there);
    use SyncOutcome as O;
    // A local edit 2 s later, AniList untouched: Local (Pull keeps it).
    assert_eq!(check("2026-01-01T12:00:02+00:00", "2026-01-01T12:00:30+00:00"), O::Local);
    // ...and an AniList change on top: Conflict, never Remote.
    assert_eq!(check("2026-01-01T12:00:02+00:00", "2026-01-01T12:00:31+00:00"), O::Conflict);
    // Only AniList changed: Remote.
    assert_eq!(check("2026-01-01T11:59:00+00:00", "2026-01-01T12:00:31+00:00"), O::Remote);
    // AniList's stamp of our own save is not a change.
    assert_eq!(check("2026-01-01T11:59:00+00:00", "2026-01-01T12:00:30+00:00"), O::None);
    // Without a remote stamp (synced before it existed) the old rule applies.
    assert_eq!(
        db::detect_conflict_on_both_clocks(Some("2026-01-01T11:59:00+00:00"), Some("2026-01-01T12:00:01+00:00"), here, None),
        O::Remote
    );
}

// ------------------------------------------- guess the community score ----
// PRD 4.33 (backlog idea 43).

fn seed_guess_library(st: &Shared, n: i64) {
    for id in 1..=n {
        st.db.insert_or_update_media(&MediaFields { avg_score: Some(6.0), ..fields(id, "anime") }, None).unwrap();
    }
}

fn guess_ids(round: &Value) -> Vec<i64> {
    round["titles"].as_array().unwrap().iter().map(|t| t["anilist_id"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn a_guess_round_from_the_library_uses_todays_averages_and_stores_nothing() {
    let fake = fake_anilist(|q, v| {
        assert!(q.contains("id_in"), "{q}");
        // 3 has lost its average since: the stored one stands in.
        let media: Vec<Value> = v["idIn"].as_array().unwrap().iter()
            .map(|id| json!({"id": id, "averageScore": if id == 3 { Value::Null } else { json!(82) }})).collect();
        (200, json!({"data": {"Page": {"media": media}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    seed_guess_library(&st, 10);
    // No average, and the other media type: neither is ever asked.
    st.db.insert_or_update_media(&fields(50, "anime"), None).unwrap();
    st.db.insert_or_update_media(&MediaFields { avg_score: Some(9.0), ..fields(60, "manga") }, None).unwrap();
    let rated = st.db.get_media_by_anilist_id(5).unwrap().unwrap().id;
    st.db.upsert_rating(rated, &scores(9.0)).unwrap();

    let (s, r) = call(&st, "GET", "/guess/round?media_type=anime&source=library&roll=0.4", None).await;
    assert_eq!(s, 200, "{r}");
    assert_eq!((&r["eligible"], &r["live"]), (&json!(10), &json!(true)));
    let mut ids = guess_ids(&r);
    ids.sort();
    assert_eq!(ids, (1..=10).collect::<Vec<_>>());
    for t in r["titles"].as_array().unwrap() {
        assert_eq!(t["avg_score"], json!(if t["anilist_id"] == 3 { 6.0 } else { 8.2 }));
        assert_eq!(t["your_score"], if t["anilist_id"] == 5 { json!(9.0) } else { Value::Null });
    }
    assert_eq!(fake.calls_containing("id_in").len(), 1);
    assert_eq!(st.db.get_media_by_anilist_id(1).unwrap().unwrap().fields.avg_score, Some(6.0));

    let (_, r) = call(&st, "GET", "/guess/round?media_type=manga&roll=0.4", None).await;
    assert_eq!(guess_ids(&r), [60]);
}

#[tokio::test]
async fn a_guess_round_falls_back_to_stored_averages_and_leaves_recent_titles_out() {
    let st = offline_state().await;
    login(&st);
    let (s, r) = call(&st, "GET", "/guess/round?media_type=anime&roll=0", None).await;
    assert_eq!((s, &r["titles"], &r["eligible"]), (200, &json!([]), &json!(0)));

    seed_guess_library(&st, 15);
    let (s, r) = call(&st, "GET", "/guess/round?media_type=anime&roll=0.9&exclude=1,2,3,4,5", None).await;
    assert_eq!((s, &r["live"]), (200, &json!(false)));
    let mut ids = guess_ids(&r);
    ids.sort();
    assert_eq!(ids, (6..=15).collect::<Vec<_>>());
    assert_eq!(r["titles"][0]["avg_score"], json!(6.0));

    for (path, code) in [
        ("/guess/round?roll=0.5", 422),
        ("/guess/round?media_type=both&roll=0.5", 400),
        ("/guess/round?media_type=anime&roll=0.5&source=friends", 400),
        ("/guess/round?media_type=anime", 422),
        ("/guess/round?media_type=anime&roll=1", 422),
        ("/guess/round?media_type=anime&roll=NaN", 422),
        ("/guess/round?media_type=anime&roll=0.5&exclude=1,x", 422),
    ] {
        assert_eq!(call(&st, "GET", path, None).await.0, code, "{path}");
    }
}

#[tokio::test]
async fn a_guess_round_from_the_catalog_skips_titles_on_the_list() {
    // Every page holds ids 1 to 14; the first 6 are on the list.
    let fake = fake_anilist(|q, _| {
        assert!(q.contains("averageScore_greater: 0") && q.contains("isAdult: false"), "{q}");
        let media: Vec<Value> = (1..=14).map(|id| media_node(id, "ANIME")).collect();
        (200, json!({"data": {"Page": {"media": media}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    seed_guess_library(&st, 6);
    let (s, r) = call(&st, "GET", "/guess/round?media_type=anime&source=catalog&roll=0.2", None).await;
    assert_eq!(s, 200, "{r}");
    let mut ids = guess_ids(&r);
    ids.sort();
    assert_eq!(ids, (7..=14).collect::<Vec<_>>());
    assert_eq!(r["titles"][0]["avg_score"], json!(7.5));
    // Short of a full round, it looked at a second page and no more.
    let pages = fake.calls_containing("averageScore_greater");
    assert_eq!(pages.len(), 2);
    assert!(pages.iter().all(|v| (1..=20).contains(&v["page"].as_i64().unwrap())));

    let st = offline_state().await;
    login(&st);
    let (s, _) = call(&st, "GET", "/guess/round?media_type=anime&source=catalog&roll=0.2", None).await;
    assert!(s >= 500, "{s}");
}

// --------------------------------- sequel radar, airing calendar (PRD 4.43) ----

fn sequel_node(id: i64, al_type: &str, status: &str, start: Value) -> Value {
    json!({
        "id": id, "type": al_type, "format": "TV", "status": status, "startDate": start,
        "title": {"romaji": format!("Title {id}"), "english": null, "native": null},
        "coverImage": {"large": null}, "nextAiringEpisode": null,
    })
}

/// A fake whose titles' relations and air dates can change between checks:
/// id -> its `Page.media` node, answered for the ids asked about.
async fn upcoming_state() -> (Fake, Arc<Mutex<std::collections::HashMap<i64, Value>>>, Shared) {
    let nodes = Arc::new(Mutex::new(std::collections::HashMap::<i64, Value>::new()));
    let seen = nodes.clone();
    let fake = fake_anilist(move |_, v| {
        let nodes = seen.lock().unwrap();
        let media: Vec<Value> =
            v["idIn"].as_array().into_iter().flatten().filter_map(|id| nodes.get(&id.as_i64()?).cloned()).collect();
        (200, json!({"data": {"Page": {"media": media}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    (fake, nodes, st)
}

fn with_relations(id: i64, al_type: &str, edges: &[(&str, Value)]) -> Value {
    let edges: Vec<Value> = edges.iter().map(|(r, n)| json!({"relationType": r, "node": n})).collect();
    json!({"id": id, "type": al_type, "relations": {"edges": edges}})
}

fn radar_ids(v: &Value) -> Vec<i64> {
    v["sequels"].as_array().unwrap().iter().map(|s| s["anilist_id"].as_i64().unwrap()).collect()
}

/// Two days on, so every title is due again.
fn later() -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() + chrono::Duration::days(2)
}

/// One check of everything that's due at `now`, as the route does it.
async fn check_sequels_at(st: &Shared, now: chrono::DateTime<chrono::Utc>) -> Value {
    let due = st.db.sequels_due(now).unwrap();
    let found = st.anilist.sequels(&due).await.unwrap();
    st.db.save_sequels(&due, &found, now).unwrap();
    st.db.upcoming(now).unwrap()
}

#[tokio::test]
async fn sequel_radar_lists_coming_sequels_of_rated_titles_only() {
    let (fake, nodes, st) = upcoming_state().await;
    add_title(&st, &fields(1, "anime"), "completed", Some(8.0));
    add_title(&st, &fields(2, "anime"), "completed", None); // not rated: never asked about
    add_title(&st, &fields(3, "manga"), "completed", Some(7.0));
    let soon = json!({"year": 2027, "month": 1, "day": 9});
    let mut music = sequel_node(15, "ANIME", "NOT_YET_RELEASED", soon.clone());
    music["format"] = json!("MUSIC");
    nodes.lock().unwrap().extend([
        (1, with_relations(1, "ANIME", &[
            ("SEQUEL", sequel_node(11, "ANIME", "NOT_YET_RELEASED", soon.clone())),
            ("SEQUEL", sequel_node(12, "ANIME", "FINISHED", json!({"year": 2020, "month": 1, "day": 1}))),
            ("SEQUEL", sequel_node(13, "ANIME", "CANCELLED", Value::Null)),
            ("SIDE_STORY", sequel_node(14, "ANIME", "NOT_YET_RELEASED", soon.clone())),
            ("SEQUEL", music),
            ("SEQUEL", sequel_node(16, "MANGA", "RELEASING", Value::Null)), // the other media type
        ])),
        (3, with_relations(3, "MANGA", &[("SEQUEL", sequel_node(31, "MANGA", "RELEASING", Value::Null))])),
    ]);

    let (s, before) = call(&st, "GET", "/upcoming", None).await;
    assert_eq!((s, radar_ids(&before), before["sequels_due"].as_bool()), (200, vec![], Some(true)));
    assert!(fake.calls().is_empty(), "GET never asks AniList");

    let (s, r) = call(&st, "POST", "/upcoming/sequels", None).await;
    assert_eq!((s, radar_ids(&r)), (200, vec![11, 31]));
    assert_eq!(fake.calls()[0].1["idIn"], json!([1, 3]));
    let first = &r["sequels"][0];
    assert_eq!((first["start_date"].as_str(), first["source"]["score"].as_f64()), (Some("2027-01-09"), Some(8.0)));
    assert!(r["sequels"].as_array().unwrap().iter().all(|s| s["news"].is_null()), "the first check is a baseline: {r}");

    // Nothing is due for a day: asking again sends nothing.
    assert_eq!(r["sequels_due"], false);
    call(&st, "POST", "/upcoming/sequels", None).await;
    assert_eq!(fake.calls().len(), 1);
}

#[tokio::test]
async fn sequel_radar_news_comes_once_and_follows_the_library() {
    let (_fake, nodes, st) = upcoming_state().await;
    let s1 = add_title(&st, &fields(1, "anime"), "completed", Some(8.0));
    add_title(&st, &fields(2, "anime"), "completed", Some(9.0));
    nodes.lock().unwrap().extend([(1, with_relations(1, "ANIME", &[])), (2, with_relations(2, "ANIME", &[]))]);
    assert_eq!(radar_ids(&check_sequels_at(&st, chrono::Utc::now()).await), Vec::<i64>::new());

    // Announced since: news, credited to the better-rated of its two sources.
    let s3 = |status: &str| ("SEQUEL", sequel_node(11, "ANIME", status, Value::Null));
    nodes.lock().unwrap().extend([(1, with_relations(1, "ANIME", &[s3("NOT_YET_RELEASED")])), (2, with_relations(2, "ANIME", &[s3("NOT_YET_RELEASED")]))]);
    let r = check_sequels_at(&st, later()).await;
    assert_eq!((radar_ids(&r), r["sequels"][0]["news"].as_str()), (vec![11], Some("announced")));
    assert_eq!(r["sequels"][0]["source"]["title"], "Title 2");

    // Shown once, then quiet, until it starts airing.
    let (s, r) = call(&st, "POST", "/upcoming/seen", Some(json!({"anilist_ids": [11]}))).await;
    assert_eq!((s, &r["sequels"][0]["news"]), (200, &Value::Null));
    nodes.lock().unwrap().extend([(1, with_relations(1, "ANIME", &[s3("RELEASING")])), (2, with_relations(2, "ANIME", &[s3("RELEASING")]))]);
    let day = chrono::Duration::days(2);
    let r = check_sequels_at(&st, later() + day).await;
    assert_eq!(r["sequels"][0]["news"], "released");

    // In Planning it stays; started, it's off the radar.
    let own = add_title(&st, &fields(11, "anime"), "planning", None);
    let r = st.db.upcoming(chrono::Utc::now()).unwrap();
    assert_eq!((r["sequels"][0]["in_planning"].as_bool(), r["sequels"][0]["news"].as_str()), (Some(true), Some("released")));
    st.db.update_status(own, "watching").unwrap();
    assert_eq!(radar_ids(&st.db.upcoming(chrono::Utc::now()).unwrap()), Vec::<i64>::new());
    st.db.delete_media(own).unwrap();

    // Hidden stays hidden through later checks, and comes back on request.
    let (s, r) = call(&st, "PUT", "/upcoming/sequels/11", Some(json!({"hidden": true}))).await;
    assert_eq!((s, r["sequels"][0]["hidden"].as_bool()), (200, Some(true)));
    let r = check_sequels_at(&st, later() + day * 2).await;
    assert_eq!((r["sequels"][0]["hidden"].as_bool(), &r["sequels"][0]["news"]), (Some(true), &Value::Null));
    let (_, r) = call(&st, "PUT", "/upcoming/sequels/11", Some(json!({"hidden": false}))).await;
    assert_eq!(r["sequels"][0]["hidden"], false);
    assert_eq!(call(&st, "PUT", "/upcoming/sequels/999", Some(json!({"hidden": true}))).await.0, 404);

    // With neither source in the library any more there's nothing to follow.
    st.db.delete_media(s1).unwrap();
    assert_eq!(radar_ids(&st.db.upcoming(chrono::Utc::now()).unwrap()), vec![11]);
    let s2 = st.db.get_media_by_anilist_id(2).unwrap().unwrap().id;
    st.db.delete_media(s2).unwrap();
    assert_eq!(radar_ids(&st.db.upcoming(chrono::Utc::now()).unwrap()), Vec::<i64>::new());
}

#[tokio::test]
async fn sequel_radar_checks_fifty_titles_a_request_and_a_failure_loses_nothing() {
    let up = Arc::new(Mutex::new(false));
    let up2 = up.clone();
    let fake = fake_anilist(move |_, _| if *up2.lock().unwrap() { (200, json!({"data": {"Page": {"media": []}}}), None) } else { (500, json!({}), None) }).await;
    let st = state_with(&fake);
    login(&st);
    for id in 1..=60 {
        add_title(&st, &fields(id, "anime"), "completed", Some(7.0));
    }
    assert_eq!(call(&st, "POST", "/upcoming/sequels", None).await.0, 502);
    assert_eq!(st.db.sequels_due(chrono::Utc::now()).unwrap().len(), 50, "still due after a failure");
    *up.lock().unwrap() = true;
    let (_, r) = call(&st, "POST", "/upcoming/sequels", None).await;
    assert_eq!(r["sequels_due"], true, "ten left");
    let (_, r) = call(&st, "POST", "/upcoming/sequels", None).await;
    assert_eq!(r["sequels_due"], false);
    let asked: Vec<usize> = fake.calls().iter().map(|(_, v)| v["idIn"].as_array().unwrap().len()).collect();
    assert_eq!(asked[asked.len() - 2..], [50, 10]);
}

#[tokio::test]
async fn airing_calendar_lists_what_you_watch_by_when_it_airs() {
    let (fake, nodes, st) = upcoming_state().await;
    for (id, status) in [(1, "watching"), (2, "rewatching"), (3, "watching"), (4, "watching"), (5, "planning")] {
        add_title(&st, &fields(id, "anime"), status, None);
    }
    add_title(&st, &fields(6, "manga"), "reading", None);
    let now = chrono::Utc::now();
    let show = |id: i64, status: &str, next: Value| (id, json!({"id": id, "status": status, "nextAiringEpisode": next}));
    let airs = now.timestamp() + 3600;
    nodes.lock().unwrap().extend([
        show(1, "RELEASING", json!({"episode": 8, "airingAt": airs + 86400})),
        show(2, "RELEASING", json!({"episode": 3, "airingAt": airs})),
        show(3, "RELEASING", Value::Null), // on a break
        show(4, "FINISHED", Value::Null),  // nothing left to air
    ]);
    let (s, r) = call(&st, "POST", "/upcoming/airing", None).await;
    assert_eq!(s, 200);
    assert_eq!(fake.calls()[0].1["idIn"], json!([1, 2, 3, 4]));
    let list: Vec<(i64, Option<i64>)> =
        r["airing"].as_array().unwrap().iter().map(|a| (a["anilist_id"].as_i64().unwrap(), a["next_episode"].as_i64())).collect();
    assert_eq!(list, [(2, Some(3)), (1, Some(8)), (3, None)]);
    assert_eq!((&r["airing_due"], &r["airing_unchecked"]), (&json!(false), &json!([])));

    // Due again once an episode has aired, after six hours, and for a show just started.
    let due = |minutes: i64| !st.db.airing_due(now + chrono::Duration::minutes(minutes)).unwrap().is_empty();
    assert_eq!([due(30), due(61), due(6 * 60 + 1)], [false, true, true]);
    add_title(&st, &fields(7, "anime"), "watching", None);
    let before = st.db.upcoming(now).unwrap();
    assert_eq!((&before["airing_due"], &before["airing_unchecked"]), (&json!(true), &json!([7])));
    call(&st, "POST", "/upcoming/airing", None).await;
    call(&st, "POST", "/upcoming/airing", None).await;
    assert_eq!(fake.calls().len(), 2, "a show AniList doesn't answer for isn't asked about every time");

    // One title, not started yet: for the weekly planner.
    nodes.lock().unwrap().extend([show(5, "FINISHED", Value::Null)]);
    for (id, status) in [(5, json!("FINISHED")), (8, Value::Null)] {
        let (s, r) = call(&st, "POST", &format!("/upcoming/airing/{id}"), None).await;
        assert_eq!((s, &r["airing_status"]), (200, &status), "{id}");
    }
}

// -------------------------------------------------- on this day (PRD 4.66) ----

fn on(year: i32, month: u32, day: u32) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn dated(st: &Shared, n: i64, media_type: &str, overall: Option<f64>, started: Option<&str>, finished: Option<&str>) -> i64 {
    let id = add_title(st, &fields(n, media_type), "completed", overall);
    st.db.set_dates(id, &db::ListDates { started_at: started.map(Into::into), completed_at: finished.map(Into::into) }).unwrap();
    id
}

/// (media id, date, started, finished, rewatch) of each item.
fn moments(v: &Value) -> Vec<(i64, String, bool, bool, i64)> {
    let of = |i: &Value| {
        (i["media_id"].as_i64().unwrap(), i["date"].as_str().unwrap().to_string(), i["started"] == true, i["finished"] == true, i["rewatch"].as_i64().unwrap())
    };
    v["items"].as_array().unwrap().iter().map(of).collect()
}

#[tokio::test]
async fn on_this_day_lists_past_years_latest_first_and_skips_what_has_no_day() {
    let st = offline_state().await;
    let low = dated(&st, 1, "anime", Some(6.0), Some("2023-03-01"), Some("2023-03-14"));
    let high = dated(&st, 2, "manga", Some(9.0), Some("2022-01-05"), Some("2023-03-14"));
    let begun = dated(&st, 3, "anime", Some(10.0), Some("2023-03-14"), Some("2023-04"));
    let film = dated(&st, 4, "anime", None, Some("2025-03-14"), Some("2025-03-14"));
    dated(&st, 5, "anime", None, Some("2024-03"), Some("2024"));
    dated(&st, 6, "anime", None, None, Some("2026-03-14")); // this year
    let r = st.db.on_this_day(on(2026, 3, 14), None).unwrap();
    assert_eq!((&r["today"], &r["day"]), (&json!("2026-03-14"), &json!("03-14")));
    assert_eq!(
        moments(&r),
        [
            (film, "2025-03-14".into(), true, true, 0),
            (high, "2023-03-14".into(), false, true, 0),
            (low, "2023-03-14".into(), false, true, 0),
            (begun, "2023-03-14".into(), true, false, 0),
        ]
    );
    // The nearest other days with something, going round at the year's end.
    assert_eq!((&r["prev"], &r["next"]), (&json!("03-01"), &json!("01-05")));
    let r = st.db.on_this_day(on(2026, 3, 14), Some("01-05")).unwrap();
    assert_eq!((moments(&r).len(), &r["prev"], &r["next"]), (1, &json!("03-14"), &json!("03-01")));
    let r = st.db.on_this_day(on(2026, 3, 14), Some("07-01")).unwrap();
    assert_eq!((moments(&r).len(), &r["prev"], &r["next"]), (0, &json!("03-14"), &json!("01-05")));
}

#[tokio::test]
async fn on_this_day_has_rewatches_too() {
    let st = offline_state().await;
    let id = dated(&st, 1, "manga", None, None, Some("2020-05-02"));
    st.db.update_repeat_count(id, 2).unwrap();
    st.db.set_rewatch_dates(id, 1, Some("2022-05-01"), Some("2022-05-02")).unwrap();
    st.db.set_rewatch_dates(id, 2, Some("2024-05-02"), Some("2024-05")).unwrap();
    let r = st.db.on_this_day(on(2026, 5, 2), None).unwrap();
    assert_eq!(
        moments(&r),
        [(id, "2024-05-02".into(), true, false, 2), (id, "2022-05-02".into(), false, true, 1), (id, "2020-05-02".into(), false, true, 0)]
    );
}

#[tokio::test]
async fn a_leap_day_is_shown_on_the_28th_in_other_years() {
    let st = offline_state().await;
    let leap = dated(&st, 1, "anime", None, None, Some("2024-02-29"));
    let before = dated(&st, 2, "anime", None, None, Some("2023-02-28"));
    let ids = |r: &Value| moments(r).iter().map(|m| m.0).collect::<Vec<_>>();
    let r = st.db.on_this_day(on(2027, 2, 28), None).unwrap();
    assert_eq!((ids(&r), &r["prev"], &r["next"]), (vec![leap, before], &Value::Null, &Value::Null));
    assert_eq!(st.db.on_this_day(on(2027, 1, 1), Some("02-29")).unwrap()["day"], "02-28");
    assert_eq!(st.db.on_this_day(on(2027, 1, 1), None).unwrap()["next"], "02-28");
    assert!(ids(&st.db.on_this_day(on(2027, 3, 1), None).unwrap()).is_empty());
    // A leap year has both days.
    let r = st.db.on_this_day(on(2028, 2, 28), None).unwrap();
    assert_eq!((ids(&r), &r["next"]), (vec![before], &json!("02-29")));
    assert_eq!(ids(&st.db.on_this_day(on(2028, 2, 29), None).unwrap()), [leap]);
}

#[tokio::test]
async fn on_this_day_is_today_unless_asked_and_refuses_what_is_no_day() {
    let st = offline_state().await;
    login(&st);
    let (s, r) = call(&st, "GET", "/on-this-day", None).await;
    assert_eq!((s, &r["today"], &r["items"], &r["next"]), (200, &json!(db::today()), &json!([]), &Value::Null));
    assert_eq!(call(&st, "GET", "/on-this-day?day=02-29", None).await.0, 200);
    for bad in ["02-30", "13-01", "2-3", "", "2024-01-01", "today", "%C3%A9-01"] {
        assert_eq!(call(&st, "GET", &format!("/on-this-day?day={bad}"), None).await.0, 422, "{bad}");
    }
}

// ------------------------------------------------ stalled shows (PRD 4.63) ----

fn stalled_ids(v: &Value) -> Vec<i64> {
    v["stalled"].as_array().unwrap().iter().map(|s| s["anilist_id"].as_i64().unwrap()).collect()
}

/// A finished show of 12 episodes each, left at episode 4 as many days ago.
async fn stalled_state(shows: &[(i64, &str, i64)]) -> (Fake, Shared, Vec<i64>) {
    let (fake, nodes, st) = upcoming_state().await;
    let mut ids = Vec::new();
    for &(n, status, days) in shows {
        let id = add_title(&st, &MediaFields { episodes: Some(12), ..fields(n, "anime") }, status, None);
        st.db.update_progress(id, 4).unwrap();
        st.db.set_active(id, &(chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339()).unwrap();
        nodes.lock().unwrap().insert(n, json!({"id": n, "status": "FINISHED", "nextAiringEpisode": null, "endDate": {"year": 2020, "month": 3, "day": 27}}));
        ids.push(id);
    }
    call(&st, "POST", "/upcoming/airing", None).await;
    (fake, st, ids)
}

#[tokio::test]
async fn stalled_shows_are_the_ones_youre_watching_and_left() {
    let (_fake, st, ids) =
        stalled_state(&[(1, "watching", 90), (2, "watching", 5), (3, "rewatching", 30), (4, "paused", 90), (5, "dropped", 90)]).await;
    let (_, r) = call(&st, "GET", "/upcoming", None).await;
    assert_eq!(stalled_ids(&r), [3, 1], "left last first");
    let row = &r["stalled"][1];
    assert_eq!((&row["media_id"], &row["progress"], &row["left"], &row["finished"]), (&json!(ids[0]), &json!(4), &json!(8), &json!(true)));

    // A score or a note isn't watching it; an episode is.
    st.db.upsert_rating(ids[0], &scores(8.0)).unwrap();
    st.db.set_notes(ids[0], "slow start", "").unwrap();
    assert_eq!(stalled_ids(&call(&st, "GET", "/upcoming", None).await.1), [3, 1]);
    st.db.update_progress(ids[0], 5).unwrap();
    assert_eq!(stalled_ids(&call(&st, "GET", "/upcoming", None).await.1), [3]);
}

#[tokio::test]
async fn a_show_youre_still_watching_leaves_the_stalled_list_and_nothing_else_changes() {
    let (fake, st, ids) = stalled_state(&[(1, "watching", 90), (2, "planning", 90)]).await;
    let (before, calls) = (st.db.get_media_by_id(ids[0]).unwrap(), fake.calls().len());
    let path = format!("/upcoming/stalled/{}", ids[0]);
    let (s, r) = call(&st, "PUT", &path, Some(json!({"kept": true}))).await;
    assert_eq!((s, stalled_ids(&r)), (200, vec![]));
    assert_eq!(stalled_ids(&st.db.upcoming(chrono::Utc::now() + chrono::Duration::days(22)).unwrap()), [1], "three weeks later");
    let (_, r) = call(&st, "PUT", &path, Some(json!({"kept": false}))).await;
    assert_eq!(stalled_ids(&r), [1]);
    assert_eq!((st.db.get_media_by_id(ids[0]).unwrap(), st.db.queued_pushes().unwrap(), fake.calls().len()), (before, vec![], calls));
    for id in [ids[1], 999] {
        assert_eq!(call(&st, "PUT", &format!("/upcoming/stalled/{id}"), Some(json!({"kept": true}))).await.0, 404);
    }
}

#[tokio::test]
async fn undoing_a_change_to_a_stalled_show_makes_it_stalled_again() {
    let (_fake, st, ids) = stalled_state(&[(1, "watching", 90), (2, "watching", 60)]).await;
    let listed = || stalled_ids(&st.db.upcoming(chrono::Utc::now()).unwrap());
    let (_, edit) = st.db.update_statuses(&ids, "paused").unwrap();
    assert_eq!(listed(), Vec::<i64>::new());
    st.db.revert_edit(edit.unwrap(), false, None).unwrap();
    assert_eq!(listed(), [2, 1]);

    st.db.update_progress(ids[0], 5).unwrap();
    assert_eq!(listed(), [2]);
    let plus_one = st.db.edits(None, 1).unwrap()["edits"][0]["id"].as_i64().unwrap();
    st.db.revert_edit(plus_one, false, None).unwrap();
    assert_eq!(listed(), [2, 1]);
    st.db.revert_edit(plus_one, true, None).unwrap();
    assert_eq!(listed(), [2]);

    // And with a Pause after it, whichever is undone first. Put back, the +1
    // counts again.
    let (_, pause) = st.db.update_statuses(&ids[..1], "paused").unwrap();
    let pause = pause.unwrap();
    for order in [[plus_one, pause], [pause, plus_one]] {
        for id in order {
            assert_eq!(listed(), [2]);
            st.db.revert_edit(id, false, None).unwrap();
        }
        assert_eq!(listed(), [2, 1], "undone in the order {order:?}");
        st.db.revert_edit(plus_one, true, None).unwrap();
        assert_eq!(listed(), [2]);
        st.db.revert_edit(pause, true, None).unwrap();
    }
    st.db.revert_edit(plus_one, false, None).unwrap();
    st.db.revert_edit(plus_one, true, None).unwrap();
    st.db.revert_edit(pause, false, None).unwrap();
    assert_eq!(listed(), [2], "the +1 stands");
}

#[test]
fn an_older_library_knows_when_each_title_was_last_touched() {
    for (version, older) in [(14, "ALTER TABLE criteria_conflict DROP COLUMN overall;"), (15, "")] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let db = Db::open(&path).unwrap();
        let ids: Vec<i64> = (1..=2).map(|n| db.insert_or_update_media(&fields(n, "anime"), Some("watching")).unwrap()).collect();
        drop(db);
        // The first came with a Pull in June, last changed there in January; the
        // second was changed here since.
        let old = format!(
            "{older} ALTER TABLE media DROP COLUMN active_at; ALTER TABLE media DROP COLUMN kept_at; ALTER TABLE airing DROP COLUMN ended_on;
             ALTER TABLE edit_title DROP COLUMN active_before; PRAGMA user_version = {version};
             UPDATE media SET updated_at = '2026-06-01T00:00:00+00:00', last_synced_at = '2026-06-01T00:00:00+00:00', remote_synced_at = '2026-01-01T00:00:00+00:00';
             UPDATE media SET updated_at = '2026-07-01T00:00:00+00:00' WHERE anilist_id = 2;"
        );
        rusqlite::Connection::open(&path).unwrap().execute_batch(&old).unwrap();

        let db = Db::open(&path).unwrap();
        assert_eq!((kinds(&db.list_backups().unwrap()), user_version(&path)), (vec![Kind::Migration], db::SCHEMA_VERSION), "from {version}");
        drop(db);
        let conn = rusqlite::Connection::open(&path).unwrap();
        let at = |id: i64| conn.query_row("SELECT active_at FROM media WHERE id = ?", [id], |r| r.get::<_, String>(0)).unwrap();
        assert_eq!([at(ids[0]), at(ids[1])], ["2026-01-01T00:00:00+00:00", "2026-07-01T00:00:00+00:00"], "from {version}");
        for (table, col) in [("media", "kept_at"), ("airing", "ended_on"), ("edit_title", "active_before"), ("criteria_conflict", "overall")] {
            assert!(has_column(&path, table, col), "{table}.{col} from {version}");
        }
    }
}

#[tokio::test]
async fn sequel_radar_lists_a_late_link_to_a_running_sequel_without_news() {
    let (_fake, nodes, st) = upcoming_state().await;
    add_title(&st, &fields(1, "manga"), "completed", Some(8.0));
    nodes.lock().unwrap().insert(1, with_relations(1, "MANGA", &[]));
    check_sequels_at(&st, chrono::Utc::now()).await;
    let next_year = chrono::Datelike::year(&chrono::Utc::now()) + 1; // after the check on any day
    nodes.lock().unwrap().insert(1, with_relations(1, "MANGA", &[
        ("SEQUEL", sequel_node(11, "MANGA", "RELEASING", json!({"year": 2008, "month": 3, "day": 1}))),
        ("SEQUEL", sequel_node(12, "MANGA", "HIATUS", json!({"year": 2009, "month": 3, "day": 1}))),
        ("SEQUEL", sequel_node(13, "MANGA", "RELEASING", json!({"year": next_year, "month": 1, "day": 1}))),
    ]));
    let r = check_sequels_at(&st, later()).await;
    let news: Vec<Option<&str>> = r["sequels"].as_array().unwrap().iter().map(|s| s["news"].as_str()).collect();
    assert_eq!((radar_ids(&r), news), (vec![11, 12, 13], vec![None, None, Some("released")]));
}

// ------------------------------------------------------- notes (35) ----
// PRD 4.44: a title's note, synced with AniList's list-entry notes.

/// The one title (AniList id 9) of a fake account, as AniList has it.
#[derive(Clone)]
struct NoteEntry {
    notes: Value,
    progress: i64,
    updated_at: i64,
    listed: bool,
}

/// A fake AniList that keeps that entry, saves included. Each save stamps a
/// newer updatedAt, like AniList.
async fn note_anilist(notes: Value) -> (Fake, Arc<Mutex<NoteEntry>>) {
    let entry = Arc::new(Mutex::new(NoteEntry { notes, progress: 3, updated_at: 1_700_000_000, listed: true }));
    let e = entry.clone();
    let fake = fake_anilist(move |q, v| {
        let mut e = e.lock().unwrap();
        if q.contains("SaveMediaListEntry") {
            e.listed = true;
            e.updated_at += 10;
            e.progress = v["progress"].as_i64().unwrap();
            if let Some(n) = v.get("notes") {
                e.notes = if n == "" { Value::Null } else { n.clone() };
            }
            return (200, json!({"data": {"SaveMediaListEntry": {"id": 1009, "notes": e.notes, "updatedAt": e.updated_at}}}), None);
        }
        if q.contains("MediaListCollection") {
            assert!(q.contains(" notes "), "{q}");
            if v["type"] != "ANIME" || !e.listed {
                return (200, collection(vec![]), None);
            }
            let mut node = list_node(9, "ANIME", e.updated_at, 0.0);
            node["id"] = json!(1009);
            node["progress"] = json!(e.progress);
            node["notes"] = e.notes.clone();
            return (200, collection(vec![node]), None);
        }
        let viewer = json!({"id": 1, "name": "t", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}});
        if q.contains("MediaList(userId") {
            if !e.listed {
                return (404, json!({"data": null, "errors": [{"message": "Not Found.", "status": 404}]}), None);
            }
            return (200, json!({"data": {"Viewer": viewer, "MediaList": {"id": 1009, "status": "CURRENT", "progress": e.progress,
                "repeat": 0, "score": 0, "notes": e.notes, "updatedAt": e.updated_at}}}), None);
        }
        (200, json!({"data": {"Viewer": viewer}}), None)
    })
    .await;
    (fake, entry)
}

/// The note changed on AniList's site.
fn note_on_anilist(entry: &Mutex<NoteEntry>, notes: Value) {
    let mut e = entry.lock().unwrap();
    e.notes = notes;
    e.updated_at += 1000;
}

/// (note here, waiting on a conflict)
fn note_here(st: &Shared, id: i64) -> (String, bool) {
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    (m.notes, m.pending_conflict)
}

fn write_note(st: &Shared, id: i64, notes: &str) {
    let expected = note_here(st, id).0;
    assert_eq!(st.db.set_notes(id, notes, &expected).unwrap(), db::NotesEdit::Saved);
}

/// Title 9 in sync with a fake AniList that has `notes` for it.
async fn note_synced(notes: Value) -> (Fake, Arc<Mutex<NoteEntry>>, Shared, i64) {
    let (fake, entry) = note_anilist(notes).await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    let id = st.db.get_media_by_anilist_id(9).unwrap().unwrap().id;
    (fake, entry, st, id)
}

/// Title 9 as a library from before notes has it: synced, no note known.
fn title_from_before_notes(st: &Shared) -> i64 {
    let id = st.db.insert_or_update_media(&fields(9, "anime"), Some("watching")).unwrap();
    st.db.set_anilist_list_entry_id(id, 1009).unwrap();
    st.db.update_progress(id, 3).unwrap();
    st.db.set_synced(id, &db::now_iso(), Some("2023-11-14T22:13:20+00:00")).unwrap();
    id
}

fn notes_sent(fake: &Fake) -> Vec<Value> {
    fake.calls_containing("SaveMediaListEntry").iter().map(|v| v.get("notes").cloned().unwrap_or(json!("(not sent)"))).collect()
}

#[tokio::test]
async fn notes_come_in_with_a_pull_and_later_changes_follow_even_a_cleared_one() {
    let (fake, entry, st, id) = note_synced(json!("Best OP &#x1f525;\r\nIt&#039;s a rewatch")).await;
    assert_eq!(note_here(&st, id), ("Best OP \u{1f525}\nIt's a rewatch".into(), false));
    note_on_anilist(&entry, json!("changed on the site"));
    assert_eq!(sync::pull(&st).await.unwrap()["updated"], 1);
    assert_eq!(note_here(&st, id).0, "changed on the site");
    note_on_anilist(&entry, Value::Null);
    sync::pull(&st).await.unwrap();
    assert_eq!(note_here(&st, id), ("".into(), false));
    assert!(notes_sent(&fake).is_empty());
}

#[tokio::test]
async fn a_library_from_before_notes_takes_anilists_on_the_first_pull_or_push() {
    for pull in [true, false] {
        let (fake, entry) = note_anilist(json!("already on AniList")).await;
        let st = state_with(&fake);
        login(&st);
        let id = title_from_before_notes(&st);
        if pull {
            // Nothing else changed on AniList, so only the note comes in.
            assert_eq!(sync::pull(&st).await.unwrap()["updated"], 1);
        } else {
            st.db.update_progress(id, 4).unwrap();
            sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
            assert_eq!(notes_sent(&fake), vec![json!("(not sent)")]);
        }
        assert_eq!(note_here(&st, id), ("already on AniList".into(), false), "pull {pull}");
        assert_eq!(entry.lock().unwrap().notes, "already on AniList");
    }
}

#[tokio::test]
async fn a_note_written_before_anilists_was_ever_read_is_a_conflict_not_an_overwrite() {
    for pull in [true, false] {
        let (fake, entry) = note_anilist(json!("already on AniList")).await;
        let st = state_with(&fake);
        login(&st);
        let id = title_from_before_notes(&st);
        write_note(&st, id, "written here");
        if pull {
            let conflicts = sync::pull(&st).await.unwrap()["conflicts"].clone();
            assert_eq!((&conflicts[0]["local"]["notes"], &conflicts[0]["remote"]["notes"]), (&json!("written here"), &json!("already on AniList")));
        } else {
            assert_eq!(sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap()["conflict"], true);
            // Nor by a push that skips the conflict check.
            sync::push_now(&st, id, None, Priority::Interactive).await.unwrap();
            assert_eq!(notes_sent(&fake), vec![json!("(not sent)")]);
        }
        assert_eq!(note_here(&st, id), ("written here".into(), true), "pull {pull}");
        assert_eq!(entry.lock().unwrap().notes, "already on AniList");
    }
}

#[tokio::test]
async fn a_note_written_here_reaches_anilist_and_comes_back_unchanged() {
    let (fake, entry, st, id) = note_synced(Value::Null).await;
    let text = "Peak \u{1f525} \u{2764}\u{fe0f}\n5 < 6 & \"quotes\"";
    write_note(&st, id, text);
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    // Emoji go as character references: AniList stores them raw as "??".
    assert_eq!(notes_sent(&fake), vec![json!("Peak &#x1f525; \u{2764}\u{fe0f}\n5 < 6 & \"quotes\"")]);
    sync::pull(&st).await.unwrap();
    assert_eq!(note_here(&st, id), (text.into(), false));
    // An unchanged note isn't sent again; a cleared one is.
    st.db.update_progress(id, 5).unwrap();
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    write_note(&st, id, "");
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(notes_sent(&fake)[1..], [json!("(not sent)"), json!("")]);
    assert_eq!(entry.lock().unwrap().notes, Value::Null);
}

#[tokio::test]
async fn a_note_changed_on_both_sides_waits_for_the_user() {
    for (winner, kept) in [("local", "mine"), ("remote", "theirs")] {
        for pull in [true, false] {
            let (_fake, entry, st, id) = note_synced(json!("first")).await;
            write_note(&st, id, "mine");
            note_on_anilist(&entry, json!("theirs"));
            if pull {
                sync::pull(&st).await.unwrap();
            } else {
                sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
            }
            assert_eq!(note_here(&st, id), ("mine".into(), true));
            assert_eq!(entry.lock().unwrap().notes, "theirs");
            let (_, listed) = call(&st, "GET", "/sync/pending-conflicts", None).await;
            assert_eq!(listed["conflicts"][0]["remote"]["notes"], "theirs");

            let (s, _) = call(&st, "POST", &format!("/sync/resolve/{id}"), Some(json!({"winner": winner}))).await;
            assert_eq!(s, 200);
            assert_eq!(note_here(&st, id), (kept.into(), false), "{winner}, pull {pull}");
            assert_eq!(entry.lock().unwrap().notes, kept);
            assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
        }
    }
}

#[tokio::test]
async fn keeping_mine_never_replaces_a_note_anilist_got_after_the_user_was_asked() {
    let (_fake, entry, st, id) = note_synced(json!("first")).await;
    write_note(&st, id, "mine");
    note_on_anilist(&entry, json!("theirs"));
    sync::pull(&st).await.unwrap();
    note_on_anilist(&entry, json!("theirs, longer"));
    sync::resolve(&st, id, "local").await.unwrap();
    assert_eq!(note_here(&st, id), ("mine".into(), true));
    assert_eq!(entry.lock().unwrap().notes, "theirs, longer");
}

#[tokio::test]
async fn a_conflict_over_something_else_still_brings_anilists_new_note() {
    let (_fake, entry, st, id) = note_synced(json!("first")).await;
    st.db.update_progress(id, 7).unwrap();
    entry.lock().unwrap().progress = 5;
    note_on_anilist(&entry, json!("theirs"));
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(note_here(&st, id), ("theirs".into(), true));
    // Keeping this app's progress doesn't cost the new note.
    sync::resolve(&st, id, "local").await.unwrap();
    let e = entry.lock().unwrap();
    assert_eq!((&e.notes, e.progress), (&json!("theirs"), 7));
}

#[tokio::test]
async fn a_pull_answered_before_a_push_does_not_undo_the_pushed_note() {
    let (_fake, entry, st, id) = note_synced(json!("first")).await;
    let before = entry.lock().unwrap().clone();
    write_note(&st, id, "mine");
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    *entry.lock().unwrap() = before;
    sync::pull(&st).await.unwrap();
    assert_eq!(note_here(&st, id), ("mine".into(), false));
}

#[tokio::test]
async fn a_title_not_on_the_list_is_added_with_its_note() {
    let (fake, entry) = note_anilist(Value::Null).await;
    entry.lock().unwrap().listed = false;
    let st = state_with(&fake);
    login(&st);
    let id = st.db.insert_or_update_media(&fields(9, "anime"), Some("watching")).unwrap();
    write_note(&st, id, "mine");
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    assert_eq!(notes_sent(&fake), vec![json!("mine")]);
}

#[tokio::test]
async fn notes_route_checks_what_it_saves() {
    let (_fake, entry, st, id) = note_synced(json!("first")).await;
    let path = format!("/media/{id}/notes");
    let (s, b) = call(&st, "PUT", &path, Some(json!({"notes": "  two\r\nlines \n", "expected": "first"}))).await;
    assert_eq!((s, b), (200, json!({"notes": "two\nlines", "changed": true})));
    wait_for(|| entry.lock().unwrap().notes == "two\nlines").await;
    let (_, row) = call(&st, "GET", &format!("/media/{id}"), None).await;
    assert_eq!(row["notes"], "two\nlines");
    // Written over a note that has since changed: refused, nothing lost.
    let (s, _) = call(&st, "PUT", &path, Some(json!({"notes": "stale", "expected": "first"}))).await;
    assert_eq!((s, note_here(&st, id).0), (409, "two\nlines".into()));
    // An emoji takes 9 of AniList's 6000 characters.
    for (notes, status) in [("a".repeat(6000), 200), ("a".repeat(6001), 422), ("\u{1f525}".repeat(667), 422)] {
        let expected = note_here(&st, id).0;
        assert_eq!(call(&st, "PUT", &path, Some(json!({"notes": notes, "expected": expected}))).await.0, status);
    }
    assert_eq!(call(&st, "PUT", "/media/999/notes", Some(json!({"notes": "x", "expected": ""}))).await.0, 404);
}

#[test]
fn a_library_from_before_notes_gains_them_empty_and_never_compared() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let id = Db::open(&path).unwrap().insert_or_update_media(&fields(9, "anime"), Some("watching")).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("ALTER TABLE media DROP COLUMN notes; ALTER TABLE media DROP COLUMN notes_synced; ALTER TABLE media DROP COLUMN notes_conflict; PRAGMA user_version = 9;")
        .unwrap();
    let db = Db::open(&path).unwrap();
    let m = db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.notes.as_str(), m.notes_synced), ("", None));
    assert_eq!(user_version(&path), db::SCHEMA_VERSION);
}

// Signing in to another account (PRD FR-234).

fn sign_in(st: &Shared, user: i64) {
    st.db.save_auth("test-token", None, user, "someone", Some("POINT_10_DECIMAL")).unwrap();
}

#[tokio::test]
async fn another_accounts_list_is_never_overwritten_unseen() {
    for edit_first in [false, true] {
        for my_note in ["", "account A's note"] {
            let (fake, entry, st, id) = note_synced(json!(my_note)).await;
            // An edit still waiting to go to account A when it's signed out.
            st.db.update_progress(id, 5).unwrap();
            st.db.queue_push(id).unwrap();
            st.db.set_push_rejected(id, Some("x")).unwrap();
            st.db.clear_auth().unwrap();
            // Account B: same title, changed long before A's last sync.
            *entry.lock().unwrap() = NoteEntry { notes: json!("B's note"), progress: 9, updated_at: 1_600_000_000, listed: true };
            sign_in(&st, 2);
            assert!(st.db.queued_pushes().unwrap().is_empty());
            let m = st.db.get_media_by_id(id).unwrap().unwrap();
            assert_eq!((m.progress, m.notes.as_str(), m.push_rejected, m.anilist_list_entry_id), (5, my_note, None, None));

            if edit_first {
                st.db.update_progress(id, 6).unwrap();
                assert_eq!(sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap()["conflict"], true);
            } else {
                assert_eq!(sync::pull(&st).await.unwrap()["conflicts"][0]["remote"]["progress"], 9);
            }
            // With no note here, B's comes in; with one, the user picks.
            let shown = if my_note.is_empty() { "B's note" } else { my_note };
            assert_eq!(note_here(&st, id), (shown.into(), true), "edit first {edit_first}");
            assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
            sync::resolve(&st, id, "remote").await.unwrap();
            let m = st.db.get_media_by_id(id).unwrap().unwrap();
            assert_eq!((m.progress, m.notes.as_str(), m.pending_conflict), (9, "B's note", false));
        }
    }
}

#[tokio::test]
async fn a_title_that_is_the_same_on_another_account_asks_nothing() {
    let (_fake, _entry, st, id) = note_synced(json!("same")).await;
    st.db.clear_auth().unwrap();
    sign_in(&st, 2);
    assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
    // In sync with the new account from here on.
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.pending_conflict, m.last_synced_at.is_some(), m.anilist_list_entry_id), (false, true, Some(1009)));
    st.db.update_progress(id, 6).unwrap();
    assert!(sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap()["synced_at"].is_string());
}

#[tokio::test]
async fn signing_back_in_to_the_same_account_keeps_its_sync_state_and_sends_waiting_edits() {
    let (fake, entry, st, id) = note_synced(json!("first")).await;
    write_note(&st, id, "mine");
    st.db.queue_push(id).unwrap();
    let before = st.db.get_media_by_id(id).unwrap().unwrap();
    st.db.clear_auth().unwrap();
    sign_in(&st, 1);
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap(), before);
    assert_eq!(st.db.queued_pushes().unwrap(), vec![id]);
    assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
    assert_eq!(sync::retry_pushes(&st, std::time::Duration::ZERO).await, 1);
    assert_eq!(notes_sent(&fake), vec![json!("mine")]);
    assert_eq!(entry.lock().unwrap().notes, "mine");
}

#[tokio::test]
async fn a_push_that_outlives_its_account_records_nothing_for_the_next_one() {
    let slot: Arc<Mutex<Option<Shared>>> = Default::default();
    let s = slot.clone();
    let fake = fake_anilist(move |q, _| {
        if q.contains("MediaList(userId") {
            return on_list("POINT_10_DECIMAL", 1_700_000_000);
        }
        // Account B signs in while A's save is on its way.
        sign_in(s.lock().unwrap().as_ref().unwrap(), 2);
        save_ok()
    })
    .await;
    let st = state_with(&fake);
    *slot.lock().unwrap() = Some(st.clone());
    login(&st);
    let id = synced_then_edited(&st, 9);
    assert!(sync::push_now_guarded(&st, id, Priority::Interactive).await.is_err());
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.last_synced_at, m.anilist_list_entry_id), (None, None));
    slot.lock().unwrap().take();
}

#[test]
fn an_older_library_remembers_the_account_it_is_signed_in_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let db = Db::open(&path).unwrap();
    db.save_auth("t", None, 1, "a", None).unwrap();
    let id = db.insert_or_update_media(&fields(9, "anime"), Some("watching")).unwrap();
    db.set_synced(id, &db::now_iso(), None).unwrap();
    drop(db);
    let side = |sql: &str| rusqlite::Connection::open(&path).unwrap().execute_batch(sql).unwrap();
    side("DROP TABLE sync_account; PRAGMA user_version = 9;");
    let db = Db::open(&path).unwrap();
    assert_eq!(db.sync_account().unwrap(), Some(1));
    assert!(db.get_media_by_id(id).unwrap().unwrap().last_synced_at.is_some());
    drop(db);
    // Switched meanwhile by a version that doesn't keep track.
    side("UPDATE anilist_auth SET anilist_user_id = 2;");
    let db = Db::open(&path).unwrap();
    assert_eq!(db.sync_account().unwrap(), Some(2));
    assert!(db.get_media_by_id(id).unwrap().unwrap().last_synced_at.is_none());
}

// ------------------------------------------------------- bulk edit (4.48) ----

/// A title on AniList since 2023, synced and untouched since.
fn synced_title(st: &Shared, anilist_id: i64, media_type: &str, status: &str, progress: i64) -> i64 {
    let id = st.db.insert_or_update_media(&fields(anilist_id, media_type), Some("planning")).unwrap();
    st.db.apply_remote_entry(id, status, progress, 0, &Default::default(), None, None, "2026-01-01T00:00:00+00:00").unwrap();
    st.db.set_anilist_list_entry_id(id, 1000 + anilist_id).unwrap();
    id
}

async fn set_statuses(st: &Shared, ids: &[i64], status: &str) -> (u16, Value) {
    call(st, "PUT", "/library/status", Some(json!({"ids": ids, "status": status}))).await
}

async fn unsent(st: &Shared) -> Value {
    call(st, "GET", "/sync/unsent", None).await.1
}

/// Each title gets exactly what a change on its own page does to it.
#[tokio::test]
async fn bulk_status_does_to_each_title_what_its_own_page_does() {
    for (media_type, statuses) in [("anime", ANIME_STATUSES), ("manga", MANGA_STATUSES)] {
        for status in statuses {
            let (one, many) = (offline_state().await, offline_state().await);
            let mut ids = Vec::new();
            for st in [&one, &many] {
                login(st);
                ids = statuses.iter().zip(1..).map(|(from, n)| synced_title(st, n, media_type, from, 5)).collect();
            }
            for &id in &ids {
                if one.db.get_media_by_id(id).unwrap().unwrap().status == status {
                    continue;
                }
                one.db.update_status(id, status).unwrap();
                if status.starts_with("re") && status != "reading" {
                    one.db.update_progress(id, 0).unwrap(); // the page does, once you confirm
                }
            }
            let (code, b) = set_statuses(&many, &ids, status).await;
            assert_eq!((code, b["changed"].as_array().unwrap().len()), (200, 5), "{media_type} {status}: {b}");
            for &id in &ids {
                let [a, b] = [&one, &many].map(|st| {
                    let m = st.db.get_media_by_id(id).unwrap().unwrap();
                    let rewatches = json!(st.db.rewatch_log(id).unwrap());
                    (m.status, m.progress, m.repeat_count, m.dates.started_at, m.dates.completed_at, rewatches)
                });
                assert_eq!(a, b, "{media_type} to {status}");
            }
        }
    }
}

#[tokio::test]
async fn bulk_status_changes_all_or_nothing_and_leaves_out_what_has_it_already() {
    let st = offline_state().await;
    login(&st);
    let anime = synced_title(&st, 1, "anime", "planning", 0);
    let manga = synced_title(&st, 2, "manga", "planning", 0);
    let paused = synced_title(&st, 3, "anime", "paused", 4);
    let (code, b) = set_statuses(&st, &[anime, manga], "watching").await;
    assert_eq!(code, 422);
    assert!(b["detail"].as_str().unwrap().contains("'reading'"), "{b}");
    assert_eq!(st.db.get_media_by_id(anime).unwrap().unwrap().status, "planning");
    assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new());

    // Twice, gone, or paused already: only the change itself counts.
    let (code, b) = set_statuses(&st, &[anime, anime, 999, paused], "paused").await;
    assert_eq!((code, b["changed"].as_array().unwrap().len()), (200, 1), "{b}");
    assert_eq!((&b["changed"][0]["id"], &b["changed"][0]["status"]), (&json!(anime), &json!("paused")));
    assert_eq!(st.db.queued_pushes().unwrap(), vec![anime]);
    assert_eq!(st.db.get_media_by_id(paused).unwrap().unwrap().updated_at.as_deref(), Some("2026-01-01T00:00:00+00:00"));
}

/// AniList takes some, refuses one, and has a change of its own to another:
/// the rest still go out, and the app can tell which didn't.
#[tokio::test]
async fn bulk_status_says_which_titles_anilist_does_not_have() {
    let fake = fake_anilist(|q, v| match (q.contains("MediaList(userId"), v["mediaId"].as_i64()) {
        (true, Some(3)) => on_list("POINT_10_DECIMAL", 1_900_000_000), // changed there since
        (true, _) => on_list("POINT_10_DECIMAL", 1_700_000_000),
        (false, Some(2)) => (400, json!({"data": null, "errors": [{"message": "Not this one", "status": 400}]}), None),
        _ => save_ok(),
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let ids: Vec<i64> = (1..=4).map(|n| synced_title(&st, n, "anime", "watching", 3)).collect();
    // Refused before: only what happens now counts.
    st.db.set_push_rejected(ids[0], Some("an old refusal")).unwrap();
    let (_, b) = set_statuses(&st, &ids, "dropped").await;
    assert_eq!(b["changed"].as_array().unwrap().len(), 4);
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    assert_eq!(unsent(&st).await, json!({"waiting": [], "refused": [{"id": ids[1], "reason": "Not this one"}], "conflicts": [ids[2]], "sign_in_refused": false}));
    let sent: Vec<Value> = fake.calls_containing("SaveMediaListEntry").iter().map(|v| json!([v["mediaId"], v["status"]])).collect();
    assert_eq!(sent, vec![json!([1, "DROPPED"]), json!([2, "DROPPED"]), json!([4, "DROPPED"])]);
}

/// Every title is looked up right before its own save, not all of them
/// first: a change made on AniList while a long list goes out is found.
#[tokio::test]
async fn bulk_status_looks_each_title_up_right_before_saving_it() {
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let ids: Vec<i64> = (1..=4).map(|n| synced_title(&st, n, "anime", "watching", 3)).collect();
    set_statuses(&st, &ids, "paused").await;
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    let order: Vec<(bool, i64)> = fake.calls().iter().map(|(q, v)| (q.contains("SaveMediaListEntry"), v["mediaId"].as_i64().unwrap())).collect();
    assert_eq!(order, (1..=4).flat_map(|n| [(false, n), (true, n)]).collect::<Vec<_>>());
}

/// Told to slow down, it stops at once, loses nothing, and the retries pick
/// the rest up. Each title is saved once.
#[tokio::test]
async fn bulk_status_stops_on_a_429_and_the_retries_send_the_rest() {
    let limited = Arc::new(Mutex::new(false));
    let on = limited.clone();
    let saves = Arc::new(Mutex::new(0));
    let fake = fake_anilist(move |q, _| {
        if *on.lock().unwrap() {
            return (429, json!({"data": null, "errors": [{"message": "Too Many Requests.", "status": 429}]}), Some("60"));
        }
        if q.contains("MediaList(userId") {
            return on_list("POINT_10_DECIMAL", 1_700_000_000);
        }
        *saves.lock().unwrap() += 1;
        *on.lock().unwrap() = *saves.lock().unwrap() == 2;
        save_ok()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let ids = {
        let st = state_at(&fake, &path);
        login(&st);
        let ids: Vec<i64> = (1..=5).map(|n| synced_title(&st, n, "anime", "watching", 3)).collect();
        set_statuses(&st, &ids, "paused").await;
        wait_for(|| fake.calls().len() == 5).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fake.calls().len(), 5, "one 429 is enough");
        assert_eq!(unsent(&st).await, json!({"waiting": ids[2..], "refused": [], "conflicts": [], "sign_in_refused": false}));
        ids
    };
    // The app closes and opens again, and AniList answers.
    *limited.lock().unwrap() = false;
    let st = state_at(&fake, &path);
    assert_eq!(sync::retry_pushes(&st, Duration::from_millis(10)).await, 3);
    assert_eq!(unsent(&st).await["waiting"], json!([]));
    let sent: Vec<i64> = fake.calls_containing("SaveMediaListEntry").iter().map(|v| v["mediaId"].as_i64().unwrap()).collect();
    assert_eq!(sent, vec![1, 2, 3, 4, 5]);
    assert!(ids.iter().all(|&id| st.db.get_media_by_id(id).unwrap().unwrap().status == "paused"));
}

/// A long list never takes the budget you need: background priority.
#[tokio::test]
async fn bulk_status_leaves_room_in_the_request_budget() {
    let fake = fake_anilist(|q, _| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }).await;
    let st = state_with(&fake);
    login(&st);
    let ids: Vec<i64> = (1..=40).map(|n| synced_title(&st, n, "anime", "watching", 3)).collect();
    set_statuses(&st, &ids, "paused").await;
    // A title needs two requests, and the odd one left over isn't started.
    let share = Priority::Background.share() / 2 * 2;
    wait_for(|| fake.calls().len() >= share).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(fake.calls().len(), share);
    assert_eq!(unsent(&st).await["waiting"].as_array().unwrap().len(), 40 - share / 2);
}

/// The budget runs out between a title's look-up and its save, and the title
/// changes on AniList before there's room again. However the push started, the
/// look-up waits too, so the change is found and nothing is overwritten (FR-58).
#[tokio::test]
async fn a_push_never_looks_a_title_up_without_room_to_save_it() {
    let window = Duration::from_millis(1500);
    let share = Priority::Background.share();
    for (how, used, titles) in [("bulk", share - 1, 1), ("duel", share - 3, 3), ("edit", limiter::BUDGET - 1, 1)] {
        let changed = Arc::new(Mutex::new(false));
        let now = changed.clone();
        let fake = fake_anilist(move |q, _| {
            if q.contains("MediaList(userId") {
                on_list("POINT_10_DECIMAL", if *now.lock().unwrap() { 1_900_000_000 } else { 1_700_000_000 })
            } else if q.contains("SaveMediaListEntry") {
                save_ok()
            } else {
                (200, json!({"data": {"Page": {"studios": []}}}), None)
            }
        })
        .await;
        let st = state_windowed(&fake, window);
        let ids: Vec<i64> = (1..=titles).map(|n| synced_title(&st, n, "anime", "watching", 3)).collect();
        for &id in &ids {
            st.db.upsert_rating(id, &scores(7.0)).unwrap();
        }
        fill(&st.anilist, used, Duration::ZERO).await;
        let (code, b) = match how {
            "bulk" => set_statuses(&st, &ids, "paused").await,
            "duel" => {
                let changes: Vec<Value> = ids.iter().map(|id| json!({"media_id": id, "criterion": "story", "from": 7.0, "to": 8.0})).collect();
                call(&st, "POST", "/duel/apply", Some(json!({"changes": changes}))).await
            }
            _ => call(&st, "PUT", &format!("/media/{}/status", ids[0]), Some(json!({"status": "paused"}))).await,
        };
        assert_eq!(code, 200, "{how}: {b}");
        tokio::time::sleep(Duration::from_millis(400)).await;
        let saved = fake.calls_containing("SaveMediaListEntry").len();
        assert_eq!(fake.calls_containing("MediaList(userId").len(), saved, "{how}: looked up with no room for the save");
        *changed.lock().unwrap() = true;
        for _ in 0..4 {
            wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
        }
        assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), saved, "{how}: overwrote the change on AniList");
        assert_eq!(unsent(&st).await["conflicts"].as_array().unwrap().len(), ids.len() - saved, "{how}");
    }
}

/// A 429 that another request gets between the two: the save doesn't wait it
/// out on an old look-up. An edit looks again, a bulk edit leaves it queued.
#[tokio::test]
async fn a_push_paused_after_its_look_up_looks_again_before_saving() {
    for bulk in [false, true] {
        let app: Arc<std::sync::OnceLock<Shared>> = Default::default();
        let (theirs, looked) = (app.clone(), Arc::new(Mutex::new(0)));
        let fake = fake_anilist(move |q, _| {
            if !q.contains("MediaList(userId") {
                return save_ok();
            }
            let mut looked = looked.lock().unwrap();
            *looked += 1;
            if *looked == 1 {
                theirs.get().unwrap().anilist.limiter().pause(Duration::from_millis(300));
            }
            on_list("POINT_10_DECIMAL", 1_700_000_000)
        })
        .await;
        let st = state_windowed(&fake, Duration::from_millis(1000));
        assert!(app.set(st.clone()).is_ok());
        let id = synced_title(&st, 1, "anime", "watching", 3);
        if bulk {
            set_statuses(&st, &[id], "paused").await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(fake.calls().len(), 1);
            assert_eq!(unsent(&st).await["waiting"], json!([id]));
            tokio::time::sleep(Duration::from_millis(700)).await;
            assert_eq!(sync::retry_pushes(&st, Duration::ZERO).await, 1);
        } else {
            call(&st, "PUT", &format!("/media/{id}/status"), Some(json!({"status": "paused"}))).await;
            wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
        }
        let saves: Vec<bool> = fake.calls().iter().map(|(q, _)| q.contains("SaveMediaListEntry")).collect();
        assert_eq!(saves, [false, false, true], "bulk: {bulk}");
let snap = st.anilist.limiter().snapshot();
        assert_eq!(snap["used"].as_u64().unwrap() + snap["remaining"].as_u64().unwrap(), limiter::BUDGET as u64, "every held turn was given back");
    }
}

#[tokio::test]
async fn unsent_says_when_anilist_no_longer_takes_the_sign_in() {
    let signed_out = Arc::new(Mutex::new(true));
    let out = signed_out.clone();
    let fake = fake_anilist(move |q, _| {
        if *out.lock().unwrap() {
            return (401, json!({"data": null, "errors": [{"message": "Invalid token", "status": 401}]}), None);
        }
        if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { save_ok() }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let ids: Vec<i64> = (1..=3).map(|n| synced_title(&st, n, "anime", "watching", 3)).collect();
    set_statuses(&st, &ids, "paused").await;
    wait_for(|| st.sign_in_refused.load(std::sync::atomic::Ordering::SeqCst)).await;
    let b = unsent(&st).await;
    assert_eq!((&b["waiting"], &b["sign_in_refused"]), (&json!(ids), &json!(true)));
    assert_eq!(fake.calls().len(), 1, "the others would get the same answer");
    *signed_out.lock().unwrap() = false;
    assert_eq!(sync::retry_pushes(&st, Duration::ZERO).await, 3);
    let b = unsent(&st).await;
    assert_eq!((&b["waiting"], &b["sign_in_refused"]), (&json!([]), &json!(false)));
}

/// On the list as far as this app knew, but removed there since: that takes a
/// third request, which the turns held for the first try don't cover.
#[tokio::test]
async fn a_title_removed_on_anilist_is_still_pushed_and_gives_every_turn_back() {
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            (404, json!({"data": {"Viewer": null, "MediaList": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)
        } else if q.contains("Viewer") {
            (200, json!({"data": {"Viewer": {"id": 1, "name": "me", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}}}), None)
        } else {
            save_ok()
        }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let id = synced_title(&st, 1, "anime", "watching", 3);
    set_statuses(&st, &[id], "paused").await;
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 1);
    let snap = st.anilist.limiter().snapshot();
    let sent = fake.calls().len();
    assert_eq!((snap["used"].as_u64(), snap["remaining"].as_u64()), (Some(sent as u64), Some((limiter::BUDGET - sent) as u64)), "{snap}");
}

/// How many saves went out with `token`.
fn saves_as(fake: &Fake, token: &str) -> usize {
    let bearer = format!("Bearer {token}");
    fake.calls().iter().zip(fake.auths()).filter(|((q, _), auth)| q.contains("SaveMediaListEntry") && auth.as_deref() == Some(&bearer)).count()
}

/// A change waiting for request budget when someone else signs in is never
/// sent as them, whichever way it was made. `token-b` doesn't have the title,
/// so a push would add it to their list. Signing back in to the first account
/// doesn't bring an edit back either, as the switch dropped it; an answer to
/// a question about that account's list still counts there.
///
/// The budget is held, not used up, so a change waits until the test lets it
/// go, however slow the computer is.
#[tokio::test]
async fn a_change_that_waits_never_goes_to_the_next_account() {
    let work = ["status", "progress", "rating", "bulk", "duel", "off list", "forced", "behind another", "resolve", "keep rating"];
    let runs = work.into_iter().flat_map(|how| [(how, false), (how, true)]).map(|(how, back)| async move {
        let fake = fake_anilist_seeing_auth(|q, _, auth| {
            if q.contains("MediaList(userId") && auth == Some("Bearer token-b") {
                (404, json!({"data": {"Viewer": null, "MediaList": null}, "errors": [{"message": "Not Found.", "status": 404}]}), None)
            } else if q.contains("MediaList(userId") {
                on_list("POINT_10_DECIMAL", 1_700_000_000)
            } else if q.contains("SaveMediaListEntry") {
                save_ok()
            } else {
                (200, json!({"data": {"Viewer": {"id": 2, "name": "b", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}, "Page": {"studios": []}}}), None)
            }
        })
        .await;
        let st = AppState::new(Db::open_in_memory().unwrap(), AniList::with_window(&fake.url, limiter::WINDOW), Config { client_id: "1".into() });
        st.db.save_auth("token-a", None, 1, "a", Some("POINT_10_DECIMAL")).unwrap();
        let id = if how == "off list" {
            st.db.insert_or_update_media(&fields(1, "anime"), Some("watching")).unwrap()
        } else {
            synced_title(&st, 1, "anime", "watching", 3)
        };
        st.db.upsert_rating(id, &scores(7.0)).unwrap();
        if how == "keep rating" {
            st.db.save_criteria_conflict(id, &scores(6.0), None).unwrap();
        }
        let budget = st.anilist.holding(Priority::Interactive, limiter::BUDGET - 1).await.unwrap();
        let request = |method: &'static str, path: String, body: Value| {
            let st = st.clone();
            tokio::spawn(async move { call(&st, method, &path, Some(body)).await })
        };
        let waiting = || {
            let snap = st.anilist.limiter().snapshot();
            snap["queued"].as_object().unwrap().values().map(|n| n.as_u64().unwrap()).sum::<u64>()
        };
        let status = || request("PUT", format!("/media/{id}/status"), json!({"status": "paused"}));
        let mut asked = vec![match how {
            "progress" => request("PUT", format!("/media/{id}/progress"), json!({"progress": 4})),
            "rating" => request("PUT", format!("/media/{id}/rating"), json!({"story": 8.0, "characters": 8.0, "animation": 8.0, "audio": 8.0, "enjoyment": 8.0})),
            "bulk" => request("PUT", "/library/status".into(), json!({"ids": [id], "status": "paused"})),
            "duel" => request("POST", "/duel/apply".into(), json!({"changes": [{"media_id": id, "criterion": "story", "from": 7.0, "to": 8.0}]})),
            "resolve" => request("POST", format!("/sync/resolve/{id}"), json!({"winner": "local"})),
            "keep rating" => request("POST", format!("/sync/criteria-conflicts/{id}"), json!({"winner": "local"})),
            _ => status(),
        }];
        until(&format!("{how}: waits for budget"), || waiting() == 1).await;
        if how == "forced" || how == "behind another" {
            asked.push(if how == "forced" { request("POST", format!("/sync/push/{id}"), json!({})) } else { request("PUT", format!("/media/{id}/progress"), json!({"progress": 4})) });
        }
        // The second one waits for the first, which the budget doesn't show.
        // All of this runs on one thread, and nothing before that wait needs
        // the network or a timer, so a few turns take it there.
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!((waiting(), fake.calls_containing("SaveMediaListEntry").len()), (1, 0), "{how}: still waiting");
        st.db.clear_auth().unwrap();
        st.db.save_auth("token-b", None, 2, "b", Some("POINT_10_DECIMAL")).unwrap();
        if back {
            st.db.save_auth("token-a2", None, 1, "a", Some("POINT_10_DECIMAL")).unwrap();
        }
        drop(budget);
        for a in asked {
            let (code, _) = tokio::time::timeout(Duration::from_secs(60), a).await.expect("an answer").unwrap();
            assert!(code != 404, "{how}: a wrong path would test nothing");
        }
        // Pushes go on after the answer: until none waits, holds a turn or is
        // on its way, and none follows.
        let mut idle = 0;
        until(&format!("{how}: everything is done"), || {
            let snap = st.anilist.limiter().snapshot();
            let out: u64 = snap["in_flight"].as_object().unwrap().values().map(|n| n.as_u64().unwrap()).sum();
            let held = limiter::BUDGET as u64 - snap["used"].as_u64().unwrap() - snap["remaining"].as_u64().unwrap();
            idle = if waiting() + out + held == 0 { idle + 1 } else { 0 };
            idle == 20
        })
        .await;
        assert_eq!(saves_as(&fake, "token-b"), 0, "{how}: went to the next account");
        if !["forced", "resolve", "keep rating"].contains(&how) {
            assert_eq!(saves_as(&fake, "token-a2"), 0, "{how}: was dropped");
        }
        assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new(), "{how}: nor will the retries send it");
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.push_rejected, m.pending_conflict), (None, false), "{how}");
        let used = st.anilist.limiter().snapshot();
        assert_eq!(used["used"].as_u64().unwrap() + used["remaining"].as_u64().unwrap(), limiter::BUDGET as u64, "{how}: every held turn was given back");
    });
    let mut all = tokio::task::JoinSet::new();
    runs.for_each(|run| {
        all.spawn(run);
    });
    while let Some(run) = all.join_next().await {
        run.unwrap();
    }
}

/// The same when the switch comes while the look-up is on its way and gets no
/// answer: it isn't queued again for the account that's signed in by then.
#[tokio::test]
async fn a_push_that_fails_after_a_switch_is_not_queued_for_the_next_account() {
    for (status, retry) in [(500, false), (500, true), (400, false), (429, false)] {
        let slot: Arc<Mutex<Option<Shared>>> = Default::default();
        let s = slot.clone();
        let fake = fake_anilist(move |_, _| {
            sign_in(s.lock().unwrap().as_ref().unwrap(), 2);
            (status, json!({"data": null, "errors": [{"message": "No", "status": status}]}), Some("0.05"))
        })
        .await;
        let st = state_with(&fake);
        *slot.lock().unwrap() = Some(st.clone());
        login(&st);
        let id = synced_then_edited(&st, 9);
        st.db.queue_push(id).unwrap();
        if retry {
            sync::retry_pushes(&st, Duration::ZERO).await;
        } else {
            assert!(sync::push_now_guarded(&st, id, Priority::Interactive).await.is_err());
        }
        assert_eq!(fake.calls().len(), 1, "{status}");
        assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new(), "{status}");
        assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().push_rejected, None, "{status}");
        slot.lock().unwrap().take();
    }
}

/// Logging out and back in to the same account loses nothing: the change
/// waits on the queue and goes out with the new sign-in.
#[tokio::test]
async fn a_change_that_waits_through_a_new_sign_in_to_the_same_account_still_goes_out() {
    let window = Duration::from_millis(1000);
    let fake = fake_anilist(|q, _| {
        if q.contains("MediaList(userId") {
            on_list("POINT_10_DECIMAL", 1_700_000_000)
        } else if q.contains("SaveMediaListEntry") {
            save_ok()
        } else {
            (200, json!({"data": {"Page": {"studios": []}}}), None)
        }
    })
    .await;
    for logged_out in [false, true] {
        let st = AppState::new(Db::open_in_memory().unwrap(), AniList::with_window(&fake.url, window), Config { client_id: "1".into() });
        st.db.save_auth("old", None, 1, "a", Some("POINT_10_DECIMAL")).unwrap();
        let id = synced_title(&st, 1, "anime", "watching", 3);
        fill(&st.anilist, limiter::BUDGET - 1, Duration::ZERO).await;
        let before = saves_as(&fake, "new");
        set_statuses(&st, &[id], "paused").await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        st.db.clear_auth().unwrap();
        if logged_out {
            tokio::time::sleep(window * 2).await; // its turn came and went
            assert_eq!(st.db.queued_pushes().unwrap(), [id]);
        }
        st.db.save_auth("new", None, 1, "a", Some("POINT_10_DECIMAL")).unwrap();
        if logged_out {
            assert_eq!(sync::retry_pushes(&st, Duration::ZERO).await, 1);
        } else {
            wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
        }
        assert_eq!((saves_as(&fake, "new") - before, saves_as(&fake, "old")), (1, 0), "logged out: {logged_out}");
        assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new());
    }
}

/// "Keep this app's" on differing ratings looks the title up and saves it like
/// any push: with no room for both it waits first, so progress changed on
/// AniList meanwhile stays, and only the rating is sent.
#[tokio::test]
async fn keeping_my_rating_never_overwrites_what_changed_on_anilist_while_it_waited() {
    let (fake, entry) = rated_entry(1).await;
    let st = state_windowed(&fake, Duration::from_millis(1500));
    let id = never_compared(&st);
    st.db.set_synced(id, &db::now_iso(), Some("2023-11-14T22:13:20+00:00")).unwrap();
    assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
    let used = st.anilist.limiter().snapshot()["used"].as_u64().unwrap() as usize;
    fill(&st.anilist, limiter::BUDGET - 1 - used, Duration::ZERO).await;
    let asked = tokio::spawn({
        let st = st.clone();
        async move { keep_my_rating(&st, id).await }
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(fake.calls_containing("MediaList(userId").len(), 0, "looked up with no room for the save");
    {
        let mut e = entry.lock().unwrap();
        (e.progress, e.updated_at) = (21, 1_700_001_000);
    }
    assert_eq!(asked.await.unwrap(), 200);
    assert_eq!(fake.calls_containing("SaveMediaListEntry"), [json!({"mediaId": 7, "score": 7.9, "advancedScores": [8.5, 8.0, 8.0, 7.0, 8.0]})]);
    assert_eq!(entry.lock().unwrap().progress, 21);
    sync::pull(&st).await.unwrap();
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().progress, 21);
}

// ------------------------------------- taste profile and map (PRD 4.52) ----

/// A title with these genres and tags, scored unless `score` is None.
fn taste_title(st: &Shared, id: i64, genres: &[&str], tags: &[&str], score: Option<f64>, more: impl Fn(&mut db::MediaFields)) -> i64 {
    let mut f = fields(id, "anime");
    f.genres = genres.iter().map(|s| s.to_string()).collect();
    f.tags = tags.iter().map(|s| s.to_string()).collect();
    more(&mut f);
    let media = st.db.insert_or_update_media(&f, Some("completed")).unwrap();
    if let Some(s) = score {
        st.db.upsert_rating(media, &scores(s)).unwrap();
    }
    media
}

#[tokio::test]
async fn taste_detail_finds_leanings_the_best_mix_and_what_length_suits_you() {
    let st = offline_state().await;
    login(&st);
    let (_, i) = call(&st, "GET", "/insights", None).await;
    assert_eq!(i["taste_detail"]["anime"]["count"], 0);
    assert_eq!(i["taste_detail"]["anime"]["baseline"], Value::Null);

    let mut id = 0;
    let mut add = |n: usize, genres: &[&str], score: f64, episodes: i64, format: &str| {
        for _ in 0..n {
            id += 1;
            taste_title(&st, id, genres, &["Everywhere"], Some(score), |f| {
                f.episodes = Some(episodes);
                f.format = Some(format.into());
                f.avg_score = Some(score - 1.0);
            });
        }
    };
    add(3, &["Drama", "Mystery"], 9.5, 12, "TV");
    add(3, &["Drama"], 7.0, 24, "TV");
    add(2, &["Mystery"], 7.0, 1, "MOVIE");
    let (_, i) = call(&st, "GET", "/insights", None).await;
    let d = &i["taste_detail"]["anime"];
    assert_eq!((&d["range"], &d["crowd"]), (&Value::Null, &Value::Null), "eight titles are too few: {d}");
    add(4, &["Ecchi"], 4.0, 13, "TV");
    add(1, &["Sports"], 10.0, 100, "OVA");

    let (_, i) = call(&st, "GET", "/insights", None).await;
    let d = &i["taste_detail"]["anime"];
    // 28.5 + 21 + 14 + 16 + 10 over 13 titles.
    assert!((d["baseline"].as_f64().unwrap() - 89.5 / 13.0).abs() < 1e-9, "{d}");
    let names = |k: &str| d[k].as_array().unwrap().iter().map(|l| l["label"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    // Sports has one title, and every title has the tag Everywhere.
    assert_eq!(names("likes"), ["Mystery", "Drama"]);
    assert_eq!(names("dislikes"), ["Ecchi"]);
    assert_eq!(d["dislikes"][0]["avg_overall"], 4.0);
    assert_eq!(d["mix"], json!({"genres": ["Drama", "Mystery"], "count": 3, "avg_overall": 9.5, "apart": [7.0, 7.0]}));
    assert_eq!(d["range"], json!({"low": 4.0, "high": 9.5}));
    assert!((d["crowd"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    // The OVA and the 100 episodes are one title each.
    assert_eq!(names("formats"), ["TV", "MOVIE"]);
    let lengths: Vec<_> = d["lengths"].as_array().unwrap().iter().map(|l| (l["from"].clone(), l["to"].clone(), l["count"].clone())).collect();
    assert_eq!(lengths, [(json!(1), json!(1), json!(2)), (json!(2), json!(13), json!(7)), (json!(14), json!(26), json!(3))]);
    assert_eq!(i["taste_detail"]["manga"]["count"], 0);
}

#[tokio::test]
async fn taste_map_keeps_alike_titles_together_and_leaves_out_planned_ones() {
    let st = offline_state().await;
    login(&st);
    let kinds: [(&[&str], &[&str]); 3] =
        [(&["Mystery", "Thriller"], &["Detective", "Crime"]), (&["Sports"], &["School Club", "Volleyball"]), (&["Romance", "Drama"], &["Coming of Age"])];
    let mut kind_of = std::collections::HashMap::new();
    for n in 0..7 {
        let (genres, tags) = kinds[n % 3];
        kind_of.insert(taste_title(&st, n as i64 + 1, genres, tags, Some(5.0 + n as f64 % 3.0), |_| {}), n % 3);
    }
    let blank = taste_title(&st, 90, &[], &[], Some(8.0), |_| {});
    let planned = taste_title(&st, 91, &["Sports"], &[], None, |_| {});
    st.db.update_status(planned, "planning").unwrap();

    let (code, m) = call(&st, "GET", "/taste-map?media_type=anime", None).await;
    assert_eq!((code, &m["count"], &m["min_titles"], &m["unplaced"]), (200, &json!(7), &json!(8), &json!(1)));
    assert_eq!(m["groups"], json!([]), "seven titles are too few");

    for n in 7..60 {
        let (genres, tags) = kinds[n % 3];
        kind_of.insert(taste_title(&st, n as i64 + 1, genres, tags, (n % 10 != 0).then_some(5.0 + n as f64 % 3.0), |_| {}), n % 3);
    }
    let (_, m) = call(&st, "GET", "/taste-map?media_type=anime", None).await;
    let groups = m["groups"].as_array().unwrap();
    let ids = |g: &Value| g["titles"].as_array().unwrap().iter().map(|t| t["media_id"].as_i64().unwrap()).collect::<Vec<_>>();
    let mut placed: Vec<i64> = groups.iter().flat_map(ids).collect();
    placed.sort_unstable();
    let mut mine: Vec<i64> = kind_of.keys().copied().collect();
    mine.sort_unstable();
    assert_eq!(placed, mine, "every title once, without {blank} and {planned}");
    let mut names = std::collections::HashSet::new();
    for g in groups {
        let kinds: std::collections::HashSet<_> = ids(g).iter().map(|id| kind_of[id]).collect();
        assert_eq!(kinds.len(), 1, "a group mixes kinds: {g}");
        assert!(names.insert(g["name"].clone()), "two groups are called {}", g["name"]);
        let rated: Vec<f64> = ids(g).iter().filter_map(|id| Some(st.db.get_media_by_id(*id).unwrap()?.rating?.overall)).collect();
        assert_eq!(g["rated"], rated.len());
        assert!((g["avg_overall"].as_f64().unwrap() - rated.iter().sum::<f64>() / rated.len() as f64).abs() < 1e-9);
    }
    assert_eq!(call(&st, "GET", "/taste-map?media_type=anime", None).await.1, m, "the same library gives the same map");
    let (_, manga) = call(&st, "GET", "/taste-map?media_type=manga", None).await;
    assert_eq!((&manga["count"], &manga["baseline"]), (&json!(0), &Value::Null));
    assert_eq!(call(&st, "GET", "/taste-map?media_type=film", None).await.0, 422);
    assert_eq!(call(&st, "GET", "/taste-map", None).await.0, 422);
}

/// Mixed-up libraries of every size: nothing lies on top of anything else or
/// off the map, and the grouping is quick.
#[tokio::test]
async fn taste_map_draws_nothing_over_anything_else() {
    let st = offline_state().await;
    login(&st);
    let genres = ["Action", "Comedy", "Drama", "Fantasy", "Horror", "Mystery", "Romance", "Sci-Fi", "Sports", "Thriller"];
    let tags = ["Magic", "School", "Mecha", "Time Loop", "Travel", "War", "Music", "Isekai", "Detective", "Urban", "Tragedy", "Found Family"];
    let mut seed = 11u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut id = 0;
    for size in [8, 9, 20, 81, 260] {
        while id < size {
            id += 1;
            let g = [genres[next(10)], genres[next(10)]];
            let t = [tags[next(12)], tags[next(12)], tags[next(12)]];
            taste_title(&st, id, &g, &t, Some(6.0), |_| {});
        }
        let m = st.db.taste_map("anime").unwrap();
        let n = |v: &Value| v.as_f64().unwrap();
        let (width, height, dot) = (n(&m["width"]), n(&m["height"]), n(&m["dot"]));
        let groups = m["groups"].as_array().unwrap();
        assert!((2..=12).contains(&groups.len()), "{size}: {} groups", groups.len());
        // Its name takes 190 by 60 above each circle.
        let boxes: Vec<[f64; 4]> = groups
            .iter()
            .map(|g| {
                let (x, y, r) = (n(&g["x"]), n(&g["y"]), n(&g["radius"]));
                [x - r.max(95.0), y - r - 60.0, x + r.max(95.0), y + r]
            })
            .collect();
        for (i, a) in boxes.iter().enumerate() {
            assert!(a[0] >= -1.0 && a[1] >= -1.0 && a[2] <= width + 1.0 && a[3] <= height + 1.0, "{size}: {a:?} is off the map");
            for b in &boxes[i + 1..] {
                assert!(a[0] >= b[2] || b[0] >= a[2] || a[1] >= b[3] || b[1] >= a[3], "{size}: {a:?} covers {b:?}");
            }
        }
        for g in groups {
            let dots: Vec<(f64, f64)> = g["titles"].as_array().unwrap().iter().map(|t| (n(&t["x"]), n(&t["y"]))).collect();
            for (i, a) in dots.iter().enumerate() {
                assert!((a.0 - n(&g["x"])).hypot(a.1 - n(&g["y"])) + dot / 2.0 <= n(&g["radius"]), "{size}: a dot leaves its circle");
                assert!(dots[i + 1..].iter().all(|b| (a.0 - b.0).hypot(a.1 - b.1) >= dot), "{size}: dots overlap");
            }
        }
    }
}

// ------------------------------------------------------- friend codes ----
// PRD 4.57 and 4.58. Two apps that share nothing but the messages between them.

/// AniList with every title there is, by id: below 5000 an anime, above a manga.
async fn code_anilist() -> Fake {
    fake_anilist(|q, v| {
        let node = |id: i64| media_node(id, if id < 5000 { "ANIME" } else { "MANGA" });
        if q.contains("id_in: $idIn") {
            let nodes: Vec<Value> = v["idIn"].as_array().unwrap().iter().filter_map(Value::as_i64).filter(|id| *id != 404).map(node).collect();
            return (200, json!({"data": {"Page": {"media": nodes}}}), None);
        }
        match v["id"].as_i64() {
            Some(404) | None => (404, json!({"data": null, "errors": [{"message": "Not Found.", "status": 404}]}), None),
            Some(id) => (200, json!({"data": {"Media": node(id)}}), None),
        }
    })
    .await
}

/// An app signed in as `name`, friends with `friend`, whose list has `seen`.
fn app_of(fake: &Fake, name: &str, friend: (i64, &str), seen: &[i64]) -> Shared {
    let st = state_with(fake);
    st.db.save_auth("test-token", None, 1, name, Some("POINT_10_DECIMAL")).unwrap();
    let list = seen.iter().map(|id| their(*id, "anime", "completed", None, &["Action"])).collect();
    st.db.replace_friend_list(&friend_list(friend.0, friend.1, list), &db::now_iso()).unwrap();
    st
}

async fn open_code(st: &Shared, text: &str) -> (u16, Value) {
    call(st, "POST", "/friend-codes/open", Some(json!({"text": text}))).await
}

/// Erik's app, after sending Aiko a duel about titles 1 to 4, and that duel.
async fn sent_duel(fake: &Fake) -> (Shared, Value) {
    let erik = app_of(fake, "Erik", (42, "Aiko"), &[1, 2, 3, 4, 9]);
    for (id, score) in [(1, 8.0), (2, 8.0), (3, 7.5), (4, 7.0), (5, 8.0)] {
        mine(&erik, id, "anime", "completed", Some(score), &["Action"]);
    }
    let answers = json!([
        {"a": 1, "b": 2, "criterion": "story", "result": "a", "margin": "way"},
        {"a": 3, "b": 4, "criterion": "audio", "result": "skip"},
        {"a": 3, "b": 1, "criterion": "audio", "result": "b"},
        {"a": 2, "b": 4, "criterion": "enjoyment", "result": "tie"},
    ]);
    let (status, duel) = call(&erik, "POST", "/friend-duels", Some(json!({"friend_id": 42, "media_type": "anime", "answers": answers}))).await;
    assert_eq!(status, 200, "{duel}");
    (erik, duel)
}

#[tokio::test]
async fn a_friend_duel_goes_there_and_back_and_touches_nothing_else() {
    let fake = code_anilist().await;
    let (erik, sent) = sent_duel(&fake).await;
    assert_eq!((sent["state"].as_str(), sent["friend"]["anilist_user_id"].as_i64()), (Some("waiting"), Some(42)));
    // The skipped pair isn't asked.
    assert_eq!(sent["pairs"].as_array().unwrap().len(), 3);
    let challenge = sent["message"].as_str().unwrap();
    assert!(challenge.starts_with("Erik challenges you"), "{challenge}");
    assert_eq!(fake.calls().len(), 0);

    // Aiko has one of the titles; the rest come from AniList in one request.
    let aiko = app_of(&fake, "Aiko", (41, "Erik"), &[]);
    mine(&aiko, 1, "anime", "completed", Some(6.0), &["Action"]);
    let library = call(&aiko, "GET", "/library", None).await;
    let (status, got) = open_code(&aiko, challenge).await;
    assert_eq!((status, got["kind"].as_str(), got["duel"]["state"].as_str()), (200, Some("duel"), Some("to_answer")), "{got}");
    assert_eq!(fake.calls().len(), 1);
    let duel = &got["duel"];
    assert_eq!((duel["friend"]["name"].as_str(), duel["friend"]["anilist_user_id"].as_i64()), (Some("Erik"), Some(41)));
    assert_eq!((duel["pairs"][0]["a"]["anilist_id"].as_i64(), duel["pairs"][0]["criterion"].as_str()), (Some(1), Some("story")));
    assert!(duel["pairs"][1]["a"]["title"].is_string());
    // Erik's picks stay hidden until Aiko has answered.
    assert!(duel["pairs"].as_array().unwrap().iter().all(|p| p["theirs"].is_null() && p["same"].is_null()), "{duel}");
    assert!(duel["message"].is_null());
    // Opening it again is the same duel, from the library alone.
    assert_eq!(open_code(&aiko, challenge).await.1["duel"]["id"], duel["id"]);
    assert_eq!(fake.calls().len(), 1);

    let path = format!("/friend-duels/{}/answers", duel["id"]);
    let answers = |list: Value| Some(json!({ "answers": list }));
    assert_eq!(call(&aiko, "POST", &path, answers(json!([{"result": "a"}]))).await.0, 422);
    assert_eq!(call(&aiko, "POST", &path, answers(json!([{"result": "a"}, {"result": "x"}, {"result": "tie"}]))).await.0, 422);
    let full = json!([{"result": "a"}, {"result": "a", "margin": "clearly"}, {"result": "skip"}]);
    let (status, done) = call(&aiko, "POST", &path, answers(full.clone())).await;
    assert_eq!((status, done["state"].as_str(), done["agreed"].as_i64(), done["total"].as_i64()), (200, Some("done"), Some(1), Some(2)), "{done}");
    assert_eq!(done["pairs"][0]["theirs"], json!({"result": "a", "margin": "way"}));
    // The first answers stand.
    assert_eq!(call(&aiko, "POST", &path, answers(full)).await.0, 409);
    assert_eq!(open_code(&aiko, challenge).await.1["duel"]["state"], "done");

    // Back to Erik, who sees the same from the other side.
    let reply = done["message"].as_str().unwrap();
    let (status, back) = open_code(&erik, reply).await;
    assert_eq!((status, back["kind"].as_str(), back["duel"]["id"].as_i64()), (200, Some("answers"), sent["id"].as_i64()), "{back}");
    assert_eq!((back["duel"]["state"].as_str(), back["duel"]["agreed"].as_i64(), back["duel"]["total"].as_i64()), (Some("done"), Some(1), Some(2)));
    assert_eq!(back["duel"]["pairs"][1]["theirs"], json!({"result": "a", "margin": "clearly"}));
    assert_eq!(back["duel"]["pairs"][1]["mine"], json!({"result": "b", "margin": "slightly"}));

    // No score, status or This or That answer moved in either app, and
    // nothing was sent to AniList.
    assert_eq!(call(&aiko, "GET", "/library", None).await, library);
    for st in [&erik, &aiko] {
        assert!(st.db.duel_wins("anime").unwrap().is_empty());
        assert!(st.db.queued_pushes().unwrap().is_empty());
    }
    assert!(fake.calls_containing("mutation").is_empty());
}

#[tokio::test]
async fn a_duel_sent_to_two_friends_keeps_each_ones_answers() {
    let fake = code_anilist().await;
    let (erik, sent) = sent_duel(&fake).await;
    let mut replies = Vec::new();
    for (name, result) in [("Ben", "b"), ("aiko", "a")] {
        let st = app_of(&fake, name, (41, "Erik"), &[]);
        let (_, got) = open_code(&st, sent["message"].as_str().unwrap()).await;
        let picks = json!({"answers": [{"result": result}, {"result": result}, {"result": result}]});
        let (_, done) = call(&st, "POST", &format!("/friend-duels/{}/answers", got["duel"]["id"]), Some(picks)).await;
        replies.push(done["message"].as_str().unwrap().to_string());
    }
    let ben = open_code(&erik, &replies[0]).await.1;
    assert_eq!((ben["duel"]["friend"]["name"].as_str(), ben["duel"]["pairs"][0]["theirs"]["result"].as_str()), (Some("Ben"), Some("b")));
    // Aiko's is still waiting, then filled in whatever case their name comes in.
    let (_, all) = call(&erik, "GET", "/friend-codes", None).await;
    let states: Vec<_> = all["duels"].as_array().unwrap().iter().map(|d| (d["friend"]["name"].as_str().unwrap(), d["state"].as_str().unwrap())).collect();
    assert_eq!(states, [("Ben", "done"), ("Aiko", "waiting")]);
    let aiko = open_code(&erik, &replies[1]).await.1;
    assert_eq!((aiko["duel"]["id"].as_i64(), aiko["duel"]["pairs"][0]["theirs"]["result"].as_str()), (sent["id"].as_i64(), Some("a")));
    assert_eq!(call(&erik, "GET", "/friend-codes", None).await.1["duels"].as_array().unwrap().len(), 2);

    // Removed here: the answers have nothing to go with.
    for d in all["duels"].as_array().unwrap() {
        assert_eq!(call(&erik, "DELETE", &format!("/friend-duels/{}", d["id"]), None).await.0, 200);
    }
    let (status, e) = open_code(&erik, &replies[0]).await;
    assert_eq!(status, 404, "{e}");
}

#[tokio::test]
async fn a_duel_round_asks_about_titles_you_rated_and_the_friend_has_seen_once() {
    let fake = code_anilist().await;
    let (erik, sent) = sent_duel(&fake).await;
    let round = call(&erik, "GET", "/friends/42/duel-round?media_type=anime", None).await;
    assert_eq!((round.0, round.1["shared"].as_i64()), (200, Some(4)), "{}", round.1);
    let asked = |v: &Value| -> Vec<(i64, i64, String)> {
        v["pairs"].as_array().unwrap().iter().map(|p| duel::pair_key(p["a"]["anilist_id"].as_i64().unwrap(), p["b"]["anilist_id"].as_i64().unwrap(), p["criterion"].as_str().unwrap())).collect()
    };
    let (new, before) = (asked(&round.1), asked(&sent));
    assert!(!new.is_empty());
    assert!(new.iter().all(|(a, b, _)| *a <= 4 && *b <= 4), "{new:?}");
    assert!(new.iter().all(|p| !before.contains(p)), "{new:?} repeats {before:?}");
    assert!(!round.1.to_string().contains("rating"), "scores stay out of it");

    let manga = call(&erik, "GET", "/friends/42/duel-round?media_type=manga", None).await;
    assert_eq!((manga.0, manga.1["shared"].as_i64(), manga.1["pairs"].as_array().unwrap().len()), (200, Some(0), 0));
    assert_eq!(call(&erik, "GET", "/friends/42/duel-round", None).await.0, 422);
    assert_eq!(call(&erik, "GET", "/friends/7/duel-round?media_type=anime", None).await.0, 404);
}

#[tokio::test]
async fn a_duel_that_makes_no_sense_isnt_made() {
    let fake = code_anilist().await;
    let (erik, _) = sent_duel(&fake).await;
    let one = |a: i64, b: i64, criterion: &str, result: &str| json!([{"a": a, "b": b, "criterion": criterion, "result": result}]);
    for (why, media_type, answers) in [
        ("no answers", "anime", json!([])),
        ("only skips", "anime", one(1, 2, "story", "skip")),
        ("itself", "anime", one(1, 1, "story", "a")),
        ("not in the library", "anime", one(1, 77, "story", "a")),
        ("the other media type", "manga", one(1, 2, "story", "a")),
        ("no such criterion", "anime", one(1, 2, "overall", "a")),
        ("more than a code holds", "anime", Value::Array(vec![one(1, 2, "story", "a")[0].clone(); 26])),
    ] {
        let body = json!({"friend_id": 42, "media_type": media_type, "answers": answers});
        assert_eq!(call(&erik, "POST", "/friend-duels", Some(body)).await.0, 422, "{why}");
    }
    assert_eq!(call(&erik, "GET", "/friend-codes", None).await.1["duels"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_recommendation_arrives_with_its_note_as_plain_text() {
    let fake = code_anilist().await;
    let erik = app_of(&fake, "Erik", (42, "Aiko"), &[]);
    mine(&erik, 1, "anime", "completed", Some(9.0), &["Action"]);
    let recommend = |note: &str, id: i64| Some(json!({"anilist_id": id, "note": note}));
    let note = "The <b>ending</b>! 🔥\n\nNo spoilers.";
    let (status, made) = call(&erik, "POST", "/recommendations", recommend(&format!("  {note}\r\n"), 1)).await;
    assert_eq!(status, 200, "{made}");
    // Nothing is kept or looked up to make one of a title you have.
    assert_eq!((fake.calls().len(), call(&erik, "GET", "/friend-codes", None).await.1["recommendations"].clone()), (0, json!([])));
    assert_eq!(call(&erik, "POST", "/recommendations", recommend(&"a".repeat(281), 1)).await.0, 422);
    assert_eq!(call(&erik, "POST", "/recommendations", recommend("", 404)).await.0, 404);
    assert_eq!(call(&erik, "POST", "/recommendations", recommend("", -1)).await.0, 422);

    let aiko = app_of(&fake, "Aiko", (41, "Erik"), &[]);
    let (status, got) = open_code(&aiko, made["message"].as_str().unwrap()).await;
    let rec = &got["recommendation"];
    assert_eq!((status, got["kind"].as_str(), rec["note"].as_str()), (200, Some("recommendation"), Some(note)), "{got}");
    assert_eq!((rec["anilist_id"].as_i64(), rec["media_type"].as_str(), rec["friend"]["anilist_user_id"].as_i64()), (Some(1), Some("anime"), Some(41)));
    // It's a suggestion: the library is as it was.
    assert_eq!(call(&aiko, "GET", "/library", None).await.1["results"], json!([]));

    // The same title again takes the new note, and stays one row.
    let again = call(&erik, "POST", "/recommendations", recommend("", 1)).await.1;
    open_code(&aiko, again["message"].as_str().unwrap()).await;
    let recs = call(&aiko, "GET", "/friend-codes", None).await.1["recommendations"].clone();
    assert_eq!((recs.as_array().unwrap().len(), recs[0]["note"].as_str()), (1, Some("")));
    let path = format!("/recommendations/{}", recs[0]["id"]);
    assert_eq!(call(&aiko, "DELETE", &path, None).await.0, 200);
    assert_eq!(call(&aiko, "DELETE", &path, None).await.0, 404);
}

#[tokio::test]
async fn a_code_that_cant_be_used_says_why_and_keeps_nothing() {
    let fake = code_anilist().await;
    let (erik, sent) = sent_duel(&fake).await;
    let aiko = app_of(&fake, "Aiko", (41, "Erik"), &[]);
    let challenge = sent["message"].as_str().unwrap();
    let encode = |code: &Code| friend_codes::encode(code);
    let gone = Code::Recommendation { from: "Erik".into(), anilist_id: 404, note: String::new() };
    let pair = |a, b| vec![Question { criterion: "story".to_string(), a, b }];
    let duel_of = |a, b| Code::Duel {
        id: "0123456789ab".into(),
        from: "Erik".into(),
        media_type: "anime".into(),
        questions: pair(a, b),
        picks: vec![Pick { result: duel::Outcome::Tie, margin: None }],
    };
    let stranger = Code::Answers { id: "0123456789ab".into(), from: "Erik".into(), picks: vec![Pick { result: duel::Outcome::Tie, margin: None }] };
    for (text, status, says) in [
        ("hi there".to_string(), 422, "no code"),
        (challenge[..challenge.len() - 9].to_string(), 422, "incomplete"),
        (challenge.replace("MAR-1-", "MAR-2-"), 422, "Update the app"),
        ("x".repeat(20_001), 422, "too long"),
        (encode(&gone), 404, "AniList doesn't have"),
        (encode(&duel_of(1, 404)), 404, "every title"),
        (encode(&duel_of(1, 5001)), 404, "every title"),
        (encode(&stranger), 404, "isn't in this library"),
    ] {
        let (got, body) = open_code(&aiko, &text).await;
        assert_eq!(got, status, "{says}: {body}");
        assert!(body["detail"].as_str().unwrap().contains(says), "{says}: {body}");
    }
    assert_eq!(call(&aiko, "GET", "/friend-codes", None).await.1, json!({"duels": [], "recommendations": []}));
    // Your own code, pasted into your own app.
    let (status, body) = open_code(&erik, challenge).await;
    assert_eq!((status, body["detail"].as_str().unwrap().contains("you made")), (409, true), "{body}");
    // Answers with the wrong number of picks.
    let id = st_duel_id(&erik);
    let short = Code::Answers { id, from: "Aiko".into(), picks: vec![Pick { result: duel::Outcome::Tie, margin: None }] };
    assert_eq!(open_code(&erik, &encode(&short)).await.0, 422);
    assert_eq!(call(&erik, "GET", "/friend-codes", None).await.1["duels"][0]["state"], "waiting");
    // You can't answer your own.
    let own = format!("/friend-duels/{}/answers", sent["id"]);
    assert_eq!(call(&erik, "POST", &own, Some(json!({"answers": [{"result": "a"}, {"result": "a"}, {"result": "a"}]}))).await.0, 409);
}

fn st_duel_id(st: &Shared) -> String {
    st.db.friend_duels().unwrap()[0].duel_id.clone()
}

// ------------------------------------------------- add many titles (4.59) ----

/// Answers `media(id_in:)` with whichever of `ids` were asked for, and lets
/// every title be saved as new.
fn catalog_by_ids(ids: Vec<(i64, &'static str)>) -> impl Fn(&str, &Value) -> Reply + Send + Sync + 'static {
    move |q, v| {
        if q.contains("id_in: $idIn") {
            let asked: Vec<i64> = v["idIn"].as_array().unwrap().iter().map(|i| i.as_i64().unwrap()).collect();
            assert!(asked.len() <= 50, "AniList sends 50 at most");
            let media: Vec<Value> = ids.iter().filter(|(id, _)| asked.contains(id)).map(|(id, t)| media_node(*id, t)).collect();
            return (200, json!({"data": {"Page": {"media": media}}}), None);
        }
        if q.contains("MediaList(userId") {
            return (404, json!({"data": null, "errors": [{"message": "Not Found.", "status": 404}]}), None);
        }
        if q.contains("Viewer") {
            return (200, json!({"data": {"Viewer": {"id": 1, "name": "me", "mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}}}), None);
        }
        save_ok()
    }
}

#[tokio::test]
async fn adding_many_counts_what_is_finished_stamps_no_date_and_sends_each_once() {
    let fake = fake_anilist(catalog_by_ids(vec![(1, "ANIME"), (2, "ANIME"), (3, "ANIME"), (4, "MANGA")])).await;
    let st = state_with(&fake);
    login(&st);
    let mine = synced_title(&st, 2, "anime", "paused", 5);
    // Twice, mine already, a manga, and one AniList doesn't have.
    let body = json!({"media_type": "anime", "ids": [3, 1, 3, 2, 4, 99], "status": "completed"});
    let (code, b) = call(&st, "POST", "/library/add", Some(body)).await;
    assert_eq!((code, &b["missing"]), (200, &json!([4, 99])), "{b}");
    let added: Vec<Value> = b["added"].as_array().unwrap().iter().map(|m| json!([m["anilist_id"], m["status"], m["progress"], m["completed_at"]])).collect();
    assert_eq!(added, vec![json!([3, "completed", 12, null]), json!([1, "completed", 12, null])]);
    let kept = st.db.get_media_by_id(mine).unwrap().unwrap();
    assert_eq!((kept.status.as_str(), kept.progress), ("paused", 5));
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    let sent: Vec<Value> = fake
        .calls_containing("SaveMediaListEntry")
        .iter()
        .map(|v| json!([v["mediaId"], v["status"], v["progress"], v["completedAt"] == json!({"year": null, "month": null, "day": null})]))
        .collect();
    assert_eq!(sent, vec![json!([3, "COMPLETED", 12, true]), json!([1, "COMPLETED", 12, true])]);
}

#[tokio::test]
async fn adding_many_asks_for_fifty_at_a_time() {
    let ids: Vec<i64> = (1..=120).collect();
    let fake = fake_anilist(catalog_by_ids(ids.iter().map(|&i| (i, "MANGA")).collect())).await;
    let st = state_with(&fake);
    login(&st);
    let (code, b) = call(&st, "POST", "/library/add", Some(json!({"media_type": "manga", "ids": ids, "status": "planning"}))).await;
    assert_eq!((code, b["added"].as_array().unwrap().len()), (200, 120));
    assert_eq!(b["added"][0]["progress"], 0);
    assert_eq!(fake.calls_containing("id_in: $idIn").len(), 3);
}

/// The second page fails: nothing of the first is kept either.
#[tokio::test]
async fn adding_many_adds_all_or_nothing() {
    let answer = catalog_by_ids((1..=80).map(|i| (i, "ANIME")).collect());
    let fake = fake_anilist(move |q, v| {
        if v["idIn"].as_array().is_some_and(|ids| ids.len() < 50) { (500, json!({}), None) } else { answer(q, v) }
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let add = |ids: Vec<i64>, status: &'static str| json!({"media_type": "anime", "ids": ids, "status": status});
    let (code, _) = call(&st, "POST", "/library/add", Some(add((1..=80).collect(), "completed"))).await;
    assert_eq!(code, 502);
    for (ids, status) in [(vec![1], "reading"), (vec![1], "rewatching"), ((1..=501).collect(), "planning")] {
        assert_eq!(call(&st, "POST", "/library/add", Some(add(ids, status))).await.0, 422, "{status}");
    }
    assert!(st.db.get_library(None, None, "title").unwrap().is_empty());
    assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new());
}

/// The look for titles of the same name fails: once is made up for, and when
/// it keeps failing the matches stand, unticked, without a search for each.
#[tokio::test]
async fn names_keep_their_matches_when_the_same_name_check_fails() {
    for (failures, unchecked, asked) in [(0, 0, 2), (1, 0, 3), (99, 60, 2)] {
        let left = Mutex::new(failures);
        let fake = fake_anilist(move |q, v| {
            if q.contains("relations") {
                let mut left = left.lock().unwrap();
                if *left > 0 {
                    *left -= 1;
                    return (500, json!({"data": null, "errors": [{"message": "Internal Server Error", "status": 500}]}), None);
                }
                return (200, json!({"data": {"Page": {"media": []}}}), None);
            }
            let page = v["page"].as_i64().unwrap();
            let titles = (1..=50).map(|i| {
                let mut m = media_node(page * 100 + i, "ANIME");
                m["title"]["romaji"] = json!(format!("Show {page} {i}"));
                m
            });
            (200, json!({"data": {"Page": {"media": titles.collect::<Vec<_>>()}}}), None)
        })
        .await;
        let st = state_with(&fake);
        login(&st);
        let names: Vec<String> = (0..60).map(|i| format!("show {} {}", i / 50 + 1, i % 50 + 1)).collect();
        let (code, b) = call(&st, "POST", "/catalog/match", Some(json!({"media_type": "anime", "names": names, "search": false}))).await;
        assert_eq!(code, 200, "{b}");
        let r = b["results"].as_array().unwrap();
        let count = |key: &str, is: bool| r.iter().filter(|r| r[key] == is).count();
        assert_eq!(r.iter().filter(|r| r["match"].is_object()).count(), 60, "{failures}");
        assert_eq!((count("unchecked", true), count("sure", true)), (unchecked, 60 - unchecked), "{failures}");
        assert_eq!(fake.calls().iter().filter(|(q, _)| q.contains("relations")).count(), asked, "{failures}");
    }
}

/// AniList dates a finished title by the day it's saved, maybe even when told
/// there's no date. Added as Completed, one by one or many at once, a title
/// ends up without one on both sides, also when clearing it fails at first. A
/// date you set, and finishing a title here, are left alone.
#[tokio::test]
async fn a_title_added_as_completed_gets_no_finish_date_from_anilist() {
    // (takes an empty date, how often clearing fails, one by one)
    for (takes_empty, failures, single) in [(true, 0, false), (false, 0, false), (false, 1, false), (false, 0, true)] {
        let case = format!("{takes_empty} {failures} {single}");
        let entry: Arc<Mutex<Option<Value>>> = Default::default();
        let failing = Arc::new(Mutex::new(failures));
        let (e, f) = (entry.clone(), failing.clone());
        let fake = fake_anilist(move |q, v| {
            let mut entry = e.lock().unwrap();
            if q.contains("SaveMediaListEntry") {
                let empty = json!({"year": null, "month": null, "day": null});
                if v.get("status").is_none() && *f.lock().unwrap() > 0 {
                    *f.lock().unwrap() -= 1;
                    return (500, json!({"data": null, "errors": [{"message": "Internal Server Error", "status": 500}]}), None);
                }
                let mut now = entry.clone().unwrap_or(json!({"id": 555, "score": 0, "repeat": 0, "startedAt": empty, "completedAt": empty, "updatedAt": 1_700_000_000}));
                for (key, value) in v.as_object().unwrap() {
                    now[key] = value.clone();
                }
                let told = v.get("completedAt").is_some();
                if v["status"] == "COMPLETED" && now["completedAt"]["year"].is_null() && !(told && takes_empty) {
                    now["completedAt"] = anilist::fuzzy_date_input(Some(&db::today()));
                }
                now["updatedAt"] = json!(now["updatedAt"].as_i64().unwrap() + 1);
                *entry = Some(now.clone());
                return (200, json!({"data": {"SaveMediaListEntry": now}}), None);
            }
            if q.contains("MediaList(userId") {
                if let Some(now) = entry.clone() {
                    return (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}, "MediaList": now}}), None);
                }
            }
            if q.contains("Media(id: $id)") {
                return (200, json!({"data": {"Media": media_node(1, "ANIME")}}), None);
            }
            catalog_by_ids(vec![(1, "ANIME")])(q, v)
        })
        .await;
        let st = state_with(&fake);
        login(&st);
        let (code, b) = if single {
            call(&st, "POST", "/media", Some(json!({"anilist_id": 1, "media_type": "anime", "title": "One", "status": "completed"}))).await
        } else {
            call(&st, "POST", "/library/add", Some(json!({"media_type": "anime", "ids": [1], "status": "completed"}))).await
        };
        assert_eq!(code, 200, "{case}: {b}");
        let id = st.db.get_media_by_anilist_id(1).unwrap().unwrap().id;
        if failures > 0 {
            wait_for(|| *failing.lock().unwrap() == 0).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(st.db.queued_pushes().unwrap(), [id], "{case}: still to be cleared");
            sync::retry_pushes(&st, Duration::ZERO).await;
        }
        wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
        let finished = |of: &Arc<Mutex<Option<Value>>>| anilist::fuzzy_date(&of.lock().unwrap().as_ref().unwrap()["completedAt"]);
        let here = || st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((finished(&entry), here().dates.completed_at, here().pending_conflict), (None, None, false), "{case}");
        if takes_empty {
            assert_eq!(fake.calls_containing("SaveMediaListEntry").len(), 1, "{case}: no save more than before");
        }

        // One you set stays, and so does today's when you finish it here.
        for (date, status) in [(Some("2020-05-01"), "completed"), (None, "completed")] {
            st.db.update_status(id, "watching").unwrap();
            st.db.set_dates(id, &db::ListDates { started_at: None, completed_at: date.map(Into::into) }).unwrap();
            st.db.update_status(id, status).unwrap();
            sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
            let want = date.map_or_else(db::today, Into::into);
            assert_eq!((finished(&entry), here().dates.completed_at), (Some(want.clone()), Some(want)), "{case}");
        }
    }
}

/// AniList dates the new entry itself, and then it's edited on AniList's site
/// before the app has cleared that date: a date set there is never erased.
#[tokio::test]
async fn a_date_set_on_anilist_before_the_clearing_save_stays() {
    // (the edit comes after a failed clearing, or else while it waits; the date set)
    for (after_failure, edited) in [(false, Some("2019-05-01")), (false, None), (true, Some("2019-05-01"))] {
        let entry: Arc<Mutex<Option<Value>>> = Default::default();
        let e = entry.clone();
        let edit = move |entry: &mut Value| {
            entry["progress"] = json!(7);
            entry["updatedAt"] = json!(1_700_000_500);
            if edited.is_some() {
                entry["completedAt"] = anilist::fuzzy_date_input(edited);
            }
        };
        let fake = fake_anilist(move |q, v| {
            let mut entry = e.lock().unwrap();
            if q.contains("SaveMediaListEntry") {
                let mut now = entry.clone().unwrap_or(json!({"id": 555, "score": 0, "repeat": 0, "updatedAt": 1_700_000_000}));
                for (key, value) in v.as_object().unwrap() {
                    now[key] = value.clone();
                }
                if v.get("status").is_some() {
                    now["completedAt"] = anilist::fuzzy_date_input(Some(&db::today()));
                }
                let answer = now.clone();
                if v.get("status").is_some() && !after_failure {
                    edit(&mut now);
                }
                *entry = Some(now);
                return (200, json!({"data": {"SaveMediaListEntry": answer}}), None);
            }
            if let (true, Some(now)) = (q.contains("MediaList(userId"), entry.as_mut()) {
                if after_failure && now["progress"] != 7 {
                    edit(now);
                    return (500, json!({"data": null, "errors": [{"message": "Internal Server Error", "status": 500}]}), None);
                }
                return (200, json!({"data": {"Viewer": {"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}}, "MediaList": now}}), None);
            }
            catalog_by_ids(vec![(1, "ANIME")])(q, v)
        })
        .await;
        let st = state_with(&fake);
        login(&st);
        let (code, _) = call(&st, "POST", "/library/add", Some(json!({"media_type": "anime", "ids": [1], "status": "completed"}))).await;
        assert_eq!(code, 200);
        let id = st.db.get_media_by_anilist_id(1).unwrap().unwrap().id;
        if after_failure {
            wait_for(|| entry.lock().unwrap().as_ref().is_some_and(|e| e["progress"] == 7)).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            sync::retry_pushes(&st, Duration::ZERO).await;
        }
        wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
        let now = entry.lock().unwrap().clone().unwrap();
        assert_eq!((anilist::fuzzy_date(&now["completedAt"]).as_deref(), &now["progress"]), (edited, &json!(7)), "{after_failure} {edited:?}");
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!(m.pending_conflict, after_failure, "asks when it can't tell");
        if !after_failure {
            assert_eq!(m.remote_synced_at.as_deref().map(|t| t.starts_with("2023-11-14T22:13:20")), Some(true), "the next Pull finds the edit");
        }
    }
}

/// AniList's search finds nothing when a word is wrong or misses its
/// apostrophe: then each half of the name is tried, and the answer is only
/// offered.
#[tokio::test]
async fn a_name_with_a_wrong_word_is_searched_by_its_halves() {
    let fake = fake_anilist(|q, v| {
        let named = |id: i64, name: &str| {
            let mut m = media_node(id, "ANIME");
            m["title"]["english"] = json!(name);
            m
        };
        let found = match v["q"].as_str() {
            Some("reborn as a goblin") => vec![named(7, "So What's Wrong with Getting Reborn as a Goblin?")],
            // An adult title, which AniList leaves out only when asked to.
            Some("Breaking") if !q.contains("isAdult: false") => vec![named(8, "Breaking Bed")],
            _ => vec![],
        };
        (200, json!({"data": {"Page": {"media": found}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    for (name, found, asked) in [("so whats wrong with being reborn as a goblin", json!(7), 2), ("there is no such show", Value::Null, 3), ("Breaking Bad", Value::Null, 3)] {
        let before = fake.calls().len();
        let (code, b) = call(&st, "POST", "/catalog/match", Some(json!({"media_type": "anime", "names": [name], "search": true}))).await;
        let r = &b["results"][0];
        assert_eq!((code, &r["match"]["anilist_id"], &r["sure"]), (200, &found, &json!(false)), "{b}");
        assert_eq!(fake.calls().len() - before, asked, "{name}");
    }
}

/// The search boxes: the closest titles whole, the nearest first, and no
/// adult ones.
#[tokio::test]
async fn a_search_that_finds_nothing_offers_the_closest_titles() {
    let fake = fake_anilist(|q, v| {
        let named = |id: i64, name: &str| {
            let mut m = media_node(id, "MANGA");
            m["title"]["english"] = json!(name);
            m
        };
        let goblin = named(7, "So What's Wrong with Getting Reborn as a Goblin?");
        let other = named(5, "What's Wrong with Being Reborn as a Goblin King?");
        let found = match (v["q"].as_str(), v["idIn"].is_null()) {
            (Some("reborn as a goblin"), _) => vec![other, goblin],
            (Some("Breaking"), _) if !q.contains("isAdult: false") => vec![named(8, "Breaking Bed")],
            (None, false) => vec![other, goblin],
            _ => vec![],
        };
        (200, json!({"data": {"Page": {"media": found}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    for (q, found, asked) in [("so%20whats%20wrong%20with%20getting%20reborn%20as%20a%20goblin", vec![7, 5], 3), ("Breaking%20Bad", vec![], 2)] {
        let before = fake.calls().len();
        let (code, b) = call(&st, "GET", &format!("/search/near?q={q}&type=manga"), None).await;
        let ids: Vec<i64> = b["results"].as_array().unwrap().iter().map(|t| t["anilist_id"].as_i64().unwrap()).collect();
        assert_eq!((code, ids), (200, found), "{b}");
        assert_eq!(fake.calls().len() - before, asked, "{q}");
    }
    assert_eq!(call(&st, "GET", "/search/near?q=x&type=film", None).await.0, 400);
}

/// Another account signs in while the titles are being read from AniList:
/// they aren't put on its queue. Logged out and in again as the same one, they
/// are added and sent.
#[tokio::test]
async fn adding_many_never_reaches_an_account_that_signs_in_meanwhile() {
    for (user, code) in [(2, 409), (1, 200)] {
        let slot: Arc<Mutex<Option<Shared>>> = Default::default();
        let s = slot.clone();
        let answer = catalog_by_ids(vec![(1, "ANIME")]);
        let fake = fake_anilist(move |q, v| {
            if q.contains("id_in: $idIn") {
                let st = s.lock().unwrap().clone().unwrap();
                st.db.clear_auth().unwrap();
                sign_in(&st, user);
            }
            answer(q, v)
        })
        .await;
        let st = state_with(&fake);
        *slot.lock().unwrap() = Some(st.clone());
        sign_in(&st, 1);
        let (got, b) = call(&st, "POST", "/library/add", Some(json!({"media_type": "anime", "ids": [1], "status": "completed"}))).await;
        assert_eq!(got, code, "{b}");
        if code == 409 {
            assert!(st.db.get_media_by_anilist_id(1).unwrap().is_none());
            assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new());
            assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
        } else {
            wait_for(|| !fake.calls_containing("SaveMediaListEntry").is_empty()).await;
        }
        slot.lock().unwrap().take();
    }
}

/// Many titles on their way when another account signs in: what's left is
/// dropped with the queue, stays in the library, and is never sent as them.
#[tokio::test]
async fn titles_still_waiting_are_never_sent_to_the_next_account() {
    let window = Duration::from_millis(1000);
    let ids: Vec<i64> = (1..=30).collect();
    let fake = fake_anilist(catalog_by_ids(ids.iter().map(|&i| (i, "ANIME")).collect())).await;
    let st = AppState::new(Db::open_in_memory().unwrap(), AniList::with_window(&fake.url, window), Config { client_id: "1".into() });
    st.db.save_auth("token-a", None, 1, "a", Some("POINT_10_DECIMAL")).unwrap();
    let (code, _) = call(&st, "POST", "/library/add", Some(json!({"media_type": "anime", "ids": ids, "status": "completed"}))).await;
    assert_eq!(code, 200);
    wait_for(|| saves_as(&fake, "token-a") > 0).await;
    st.db.clear_auth().unwrap();
    st.db.save_auth("token-b", None, 2, "b", Some("POINT_10_DECIMAL")).unwrap();
    assert!(saves_as(&fake, "token-a") < 30, "some were still waiting");
    tokio::time::sleep(window * 3).await;
    sync::retry_pushes(&st, Duration::ZERO).await;
    assert_eq!(saves_as(&fake, "token-b"), 0);
    assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new());
    assert_eq!(st.db.get_library(None, None, "title").unwrap().len(), 30);
}

/// Added on AniList's site since the last Pull: that entry isn't written over.
#[tokio::test]
async fn adding_many_never_overwrites_an_entry_anilist_has() {
    let answer = catalog_by_ids(vec![(1, "ANIME")]);
    let fake = fake_anilist(move |q, v| if q.contains("MediaList(userId") { on_list("POINT_10_DECIMAL", 1_700_000_000) } else { answer(q, v) }).await;
    let st = state_with(&fake);
    login(&st);
    let (_, b) = call(&st, "POST", "/library/add", Some(json!({"media_type": "anime", "ids": [1], "status": "planning"}))).await;
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    assert_eq!(unsent(&st).await["conflicts"], json!([b["added"][0]["id"]]));
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
}

#[tokio::test]
async fn names_are_matched_among_popular_titles_first_and_then_searched() {
    let fake = fake_anilist(|q, v| {
        let named = |id: i64, name: &str| {
            let mut m = media_node(id, "ANIME");
            m["title"]["romaji"] = json!(name);
            m["synonyms"] = json!([format!("Alias {id}")]);
            m["startDate"] = json!({"year": 2001});
            m["popularity"] = json!(1_000_000 - id);
            m
        };
        if q.contains("relations") {
            // Too little known for the popular pages: "Show 1 9" again, in
            // common only through a manga, and two that don't matter.
            let near = |mut m: Value, further: Vec<Value>| {
                m["relations"] = json!({"nodes": further});
                m
            };
            let mut manga = named(800, "Show 1 9");
            manga["type"] = json!("MANGA");
            let mut adult = named(803, "Show 1 9");
            adult["isAdult"] = json!(true);
            let around = vec![near(manga, vec![named(109, "Show 1 9"), named(801, "Show 1 9 (2016)")]), near(named(802, "Show 1 9 Specials"), vec![]), near(adult, vec![])];
            let asked = v["idIn"].as_array().unwrap().iter();
            let media: Vec<Value> = asked.map(|id| json!({"relations": {"nodes": if id == 109 { around.clone() } else { vec![] }}})).collect();
            return (200, json!({"data": {"Page": {"media": media}}}), None);
        }
        let media = match (v["q"].as_str(), v["page"].as_i64()) {
            (Some("rare season 2"), _) => vec![named(900, "Rare Season 2")],
            (Some(_), _) => vec![],
            (_, Some(page)) => (1..=50)
                .map(|i| match page * 100 + i {
                    105 => named(105, "Neo Comet"),
                    205 => named(205, "Comet: The Movie"),
                    id => named(id, &format!("Show {page} {i}")),
                })
                .collect(),
            _ => panic!("unexpected request: {q}"),
        };
        (200, json!({"data": {"Page": {"media": media}}}), None)
    })
    .await;
    let st = state_with(&fake);
    login(&st);
    let look_up = |names: Value, search: bool| json!({"media_type": "anime", "names": names, "search": search});
    let (_, b) = call(&st, "POST", "/catalog/match", Some(look_up(json!(["show 2 7", "alias 101", "Rare s2"]), false))).await;
    let ids: Vec<&Value> = b["results"].as_array().unwrap().iter().map(|r| &r["match"]["anilist_id"]).collect();
    assert_eq!(ids, [&json!(207), &json!(101), &Value::Null], "{b}");
    // Three names cost three requests at most and one for titles of the same
    // name, and the pages are kept.
    assert_eq!(fake.calls().len(), 4);
    // Kept with how popular each is: the series is better known than the film.
    let (_, b) = call(&st, "POST", "/catalog/match", Some(look_up(json!(["comet", "", ""]), false))).await;
    assert_eq!((&b["results"][0]["match"]["anilist_id"], &b["results"][0]["sure"]), (&json!(105), &json!(false)), "{b}");
    assert_eq!(fake.calls().len(), 4);
    // Another title has this one's name, so it's yours to choose.
    let (_, b) = call(&st, "POST", "/catalog/match", Some(look_up(json!(["show 1 9", "show 1 9 (2016)", ""]), false))).await;
    let r = &b["results"];
    let others: Vec<&Value> = r[0]["others"].as_array().unwrap().iter().map(|o| &o["anilist_id"]).collect();
    assert_eq!((&r[0]["match"]["anilist_id"], &r[0]["sure"], others), (&json!(109), &json!(false), vec![&json!(801)]), "{b}");
    assert_eq!((&r[1]["match"]["anilist_id"], &r[1]["sure"]), (&json!(801), &json!(true)), "{b}");
    assert_eq!(fake.calls().len(), 5);
    let (_, page) = call(&st, "GET", "/catalog/popular?media_type=anime&page=2", None).await;
    assert_eq!((page["results"].as_array().unwrap().len(), &page["has_more"]), (50, &json!(true)));
    assert_eq!(fake.calls().len(), 5);

    let (_, b) = call(&st, "POST", "/catalog/match", Some(look_up(json!(["Rare s2"]), true))).await;
    assert_eq!((&b["results"][0]["match"]["anilist_id"], &b["results"][0]["sure"]), (&json!(900), &json!(true)));
    let (_, b) = call(&st, "POST", "/catalog/match", Some(look_up(json!(["nothing"]), true))).await;
    assert_eq!(b["results"][0]["match"], Value::Null);
    assert_eq!(call(&st, "POST", "/catalog/match", Some(look_up(json!(["a", "b"]), true))).await.0, 422);
    assert_eq!(call(&st, "GET", "/catalog/popular?media_type=anime&page=101", None).await.0, 422);
}

// ------------------------------------------------ checking AniList (FR-335) ----

/// An AniList account whose lists a test can change: AniList id -> its entry.
type Lists = Arc<Mutex<std::collections::BTreeMap<i64, Value>>>;

/// Answers Pull, a check (newest first, as many as asked for), a push's
/// look-up, and saves, which are applied with a later updatedAt.
async fn account(lists: Lists) -> Fake {
    fake_anilist(move |q, v| {
        let mut lists = lists.lock().unwrap();
        let newest = |lists: &std::collections::BTreeMap<i64, Value>| {
            let mut all: Vec<Value> = lists.values().cloned().collect();
            all.sort_by_key(|e| std::cmp::Reverse(e["updatedAt"].as_i64()));
            all
        };
        let options = json!({"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL"}});
        if q.contains("SaveMediaListEntry") {
            let id = v["mediaId"].as_i64().unwrap();
            let at = newest(&lists)[0]["updatedAt"].as_i64().unwrap() + 1;
            let entry = lists.get_mut(&id).unwrap();
            for key in ["status", "progress", "repeat"] {
                entry[key] = v[key].clone();
            }
            entry["updatedAt"] = json!(at);
            return (200, json!({"data": {"SaveMediaListEntry": entry}}), None);
        }
        if q.contains("mediaList(userId") {
            let mut entries = newest(&lists);
            entries.truncate(v["perPage"].as_u64().unwrap() as usize);
            return (200, json!({"data": {"Viewer": options, "Page": {"mediaList": entries}}}), None);
        }
        if q.contains("MediaList(userId") {
            return (200, json!({"data": {"Viewer": options, "MediaList": lists[&v["mediaId"].as_i64().unwrap()]}}), None);
        }
        let entries: Vec<_> = lists.values().filter(|e| e["media"]["type"] == v["type"]).cloned().collect();
        (200, json!({"data": {"MediaListCollection": {"user": options, "lists": [{"entries": entries}]}}}), None)
    })
    .await
}

const T0: i64 = 1_700_000_000;

fn lists_of(entries: Vec<Value>) -> Lists {
    Arc::new(Mutex::new(entries.into_iter().map(|e| (e["media"]["id"].as_i64().unwrap(), e)).collect()))
}

/// Changes an entry the way an extension would.
fn log_elsewhere(lists: &Lists, id: i64, status: &str, progress: i64, at: i64) {
    let mut lists = lists.lock().unwrap();
    let entry = lists.get_mut(&id).unwrap();
    entry["status"] = json!(status);
    entry["progress"] = json!(progress);
    entry["updatedAt"] = json!(at);
}

fn local_id(st: &Shared, anilist_id: i64) -> i64 {
    st.db.get_media_by_anilist_id(anilist_id).unwrap().unwrap().id
}

#[tokio::test]
async fn a_check_brings_in_what_changed_elsewhere_for_one_request() {
    let lists = lists_of(vec![list_node(1, "ANIME", T0, 0.0), list_node(2, "MANGA", T0 + 5, 0.0)]);
    let fake = account(lists.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let st = state_at(&fake, &dir.path().join("library.db"));
    login(&st);
    sync::pull(&st).await.unwrap();
    let sent = fake.calls().len();

    // Nothing new: 204, so no window reloads.
    assert_eq!(call(&st, "POST", "/sync/check", None).await, (204, Value::Null));
    assert_eq!(fake.calls().len(), sent + 1);

    log_elsewhere(&lists, 1, "CURRENT", 4, T0 + 100);
    log_elsewhere(&lists, 2, "COMPLETED", 40, T0 + 101);
    lists.lock().unwrap().insert(3, list_node(3, "ANIME", T0 + 102, 0.0));
    let (status, got) = call(&st, "POST", "/sync/check", None).await;
    let (one, two, three) = (local_id(&st, 1), local_id(&st, 2), local_id(&st, 3));
    assert_eq!((status, got), (200, json!({"changed": [three, two, one], "finished": [two], "conflicts": [], "criteria_conflicts": []})));
    assert_eq!(fake.calls().len(), sent + 2);
    let m = st.db.get_media_by_id(one).unwrap().unwrap();
    assert_eq!((m.status.as_str(), m.progress), ("watching", 4));
    assert!(sync::check(&st).await.unwrap().is_none());

    // Pull's own backups aren't pushed out by checks.
    assert_eq!(kinds(&st.db.list_backups().unwrap()), vec![Kind::Pull]);
    // Taking a change in is no edit: nothing goes back.
    assert!(st.db.queued_pushes().unwrap().is_empty());
}

#[tokio::test]
async fn a_check_reads_both_lists_after_many_changes_or_a_failed_first_pull() {
    let count = sync::CHECK_ENTRIES as i64 + 5;
    let lists = lists_of((1..=count).map(|i| list_node(i, "ANIME", T0 + i, 0.0)).collect());
    let fake = account(lists.clone()).await;
    let st = state_with(&fake);
    login(&st);
    // No Pull got through yet, so this one is.
    let got = sync::check(&st).await.unwrap().unwrap();
    assert_eq!(got["changed"].as_array().unwrap().len(), count as usize);
    assert_eq!(fake.calls_containing("MediaListCollection").len(), 2);

    for i in 1..=count {
        log_elsewhere(&lists, i, "CURRENT", 7, T0 + 1000 + i);
    }
    let got = sync::check(&st).await.unwrap().unwrap();
    assert_eq!(got["changed"].as_array().unwrap().len(), count as usize);
    assert_eq!(fake.calls_containing("MediaListCollection").len(), 4);
    // And back to one request.
    assert!(sync::check(&st).await.unwrap().is_none());
    assert_eq!(fake.calls_containing("MediaListCollection").len(), 4);
}

/// AniList can have taken an earlier +1 whose answer isn't in yet. Beside the
/// next one, still waiting here, that's no change made there.
#[tokio::test]
async fn a_check_leaves_a_title_with_an_edit_on_its_way_to_its_push() {
    let lists = lists_of(vec![list_node(1, "ANIME", T0, 0.0)]);
    let fake = account(lists.clone()).await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    let id = local_id(&st, 1);

    st.db.update_progress(id, 5).unwrap();
    log_elsewhere(&lists, 1, "CURRENT", 4, T0 + 100);
    for queued in [true, false] {
        // Queued, or its push running right now.
        let turn = if queued { st.db.queue_push(id).unwrap(); None } else { st.db.unqueue_push(id).unwrap(); Some(sync::push_lock(&st, id).await) };
        assert!(sync::check(&st).await.unwrap().is_none(), "queued: {queued}");
        drop(turn);
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.progress, m.pending_conflict), (5, false), "queued: {queued}");
    }
    // The push compares both sides itself.
    sync::push_now_guarded(&st, id, Priority::Interactive).await.unwrap();
    let m = st.db.get_media_by_id(id).unwrap().unwrap();
    assert_eq!((m.progress, m.pending_conflict), (5, true));
    assert!(fake.calls_containing("SaveMediaListEntry").is_empty());
    // It waits for the answer, however often AniList is checked.
    log_elsewhere(&lists, 1, "CURRENT", 6, T0 + 200);
    assert!(sync::check(&st).await.unwrap().is_none());
    assert_eq!(st.db.get_media_by_id(id).unwrap().unwrap().progress, 5);
}

#[tokio::test]
async fn our_own_saves_are_no_news_to_a_check() {
    let lists = lists_of(vec![list_node(1, "ANIME", T0, 0.0)]);
    let fake = account(lists.clone()).await;
    let st = state_with(&fake);
    login(&st);
    sync::pull(&st).await.unwrap();
    let id = local_id(&st, 1);
    assert_eq!(call(&st, "PUT", &format!("/media/{id}/progress"), Some(json!({"progress": 6}))).await.0, 200);
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    assert_eq!(lists.lock().unwrap()[&1]["progress"], 6);
    assert!(sync::check(&st).await.unwrap().is_none());
    // A real change right after it is.
    log_elsewhere(&lists, 1, "CURRENT", 7, T0 + 500);
    assert_eq!(sync::check(&st).await.unwrap().unwrap()["changed"], json!([id]));
}

/// A backup is restored to undo something: a check only brings in what's new
/// since, and leaves the rest to the next Pull. The title AniList changed last
/// is no exception, nor one changed here, nor when both lists are read.
#[tokio::test]
async fn a_check_does_not_undo_a_restored_backup() {
    let count = sync::CHECK_ENTRIES as i64 + 5;
    let mut entries = vec![list_node(1, "ANIME", T0, 0.0), list_node(2, "MANGA", T0 + 5, 0.0), list_node(3, "ANIME", T0, 0.0)];
    entries.extend((10..10 + count).map(|i| list_node(i, "ANIME", T0, 0.0)));
    let lists = lists_of(entries);
    let fake = account(lists.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let st = state_at(&fake, &dir.path().join("library.db"));
    login(&st);
    sync::pull(&st).await.unwrap();
    let progress = |id| st.db.get_media_by_anilist_id(id).unwrap().unwrap().progress;
    let backup = st.db.backup(Kind::Manual).unwrap();

    log_elsewhere(&lists, 1, "CURRENT", 9, T0 + 100);
    log_elsewhere(&lists, 2, "CURRENT", 9, T0 + 200);
    sync::check(&st).await.unwrap().unwrap();
    let three = local_id(&st, 3);
    assert_eq!(call(&st, "PUT", &format!("/media/{three}/progress"), Some(json!({"progress": 9}))).await.0, 200);
    wait_for(|| st.db.queued_pushes().unwrap().is_empty()).await;
    assert_eq!((progress(1), progress(2), progress(3)), (9, 9, 9));

    st.db.restore_backup(backup.file_name().unwrap().to_str().unwrap()).unwrap();
    assert!(sync::check(&st).await.unwrap().is_none());
    assert_eq!((progress(1), progress(2), progress(3)), (3, 3, 3));

    for i in 10..10 + count {
        log_elsewhere(&lists, i, "CURRENT", 7, T0 + 1000 + i);
    }
    assert_eq!(sync::check(&st).await.unwrap().unwrap()["changed"].as_array().unwrap().len(), count as usize);
    assert_eq!((progress(1), progress(2), progress(3)), (3, 3, 3));
    // A new change is news again.
    log_elsewhere(&lists, 2, "CURRENT", 10, T0 + 9000);
    sync::check(&st).await.unwrap().unwrap();
    assert_eq!((progress(1), progress(2)), (3, 10));
}

/// AniList has taken the first +1, whose push still waits for the answer, and
/// the second is queued behind it. Reading both lists then, in a check after a
/// failed launch Pull or in a Pull, is no reason for a conflict either.
#[tokio::test]
async fn reading_both_lists_leaves_a_title_that_is_being_pushed() {
    for pull in [false, true] {
        let lists = lists_of(vec![list_node(1, "ANIME", T0, 0.0)]);
        let fake = account(lists.clone()).await;
        let st = state_with(&fake);
        login(&st);
        sync::pull(&st).await.unwrap();
        *st.lists_read.lock().unwrap() = None;
        let id = local_id(&st, 1);
        let first = sync::push_lock(&st, id).await;
        st.db.update_progress(id, 5).unwrap();
        st.db.queue_push(id).unwrap();
        log_elsewhere(&lists, 1, "CURRENT", 4, T0 + 100);
        if pull {
            assert_eq!(sync::pull(&st).await.unwrap()["conflicts"], json!([]));
        } else {
            assert!(sync::check(&st).await.unwrap().is_none());
        }
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.progress, m.pending_conflict, st.db.queued_pushes().unwrap()), (5, false, vec![id]), "pull: {pull}");
        // The first push records its save, and the second goes out.
        st.db.set_synced(id, &db::now_iso(), Some(&chrono::DateTime::from_timestamp(T0 + 100, 0).unwrap().to_rfc3339())).unwrap();
        drop(first);
        sync::retry_pushes(&st, Duration::from_millis(1)).await;
        assert_eq!(lists.lock().unwrap()[&1]["progress"], 5, "pull: {pull}");
        assert!(!st.db.get_media_by_id(id).unwrap().unwrap().pending_conflict);
    }
}

/// A Pull reads the lists, waits for a save that's on its way, and only then
/// gets to the title: what it read is from before that save, also when both
/// fall in the same second on AniList's clock.
#[tokio::test]
async fn a_pull_never_takes_back_what_was_saved_while_it_waited() {
    for save_at in [T0, T0 + 50] {
        let fake = fake_anilist(|q, v| {
            let entries = if q.contains("MediaListCollection") && v["type"] == "ANIME" {
                vec![advanced_node(1, "ANIME", T0, 7.9, anilist_enjoyment_7_5())]
            } else {
                vec![]
            };
            (200, collection_with(entries, "POINT_10_DECIMAL", true), None)
        })
        .await;
        let st = state_with(&fake);
        login(&st);
        sync::pull(&st).await.unwrap();
        let id = local_id(&st, 1);
        let push = sync::push_lock(&st, id).await;
        let mine = scores(3.0);
        let edit = db::ListDates { started_at: Some("2026-01-02".into()), completed_at: None };
        let pull = tokio::spawn({
            let st = st.clone();
            async move { sync::pull(&st).await.unwrap() }
        });
        wait_for(|| fake.calls_containing("MediaListCollection").len() >= 3).await;
        tokio::time::sleep(Duration::from_millis(100)).await; // it has the list now
        st.db.upsert_rating(id, &mine).unwrap();
        st.db.update_progress(id, 6).unwrap();
        st.db.set_dates(id, &edit).unwrap();
        st.db.take_notes(id, "mine", None).unwrap();
        // The save goes through, and is recorded as a push does.
        let at = chrono::DateTime::from_timestamp(save_at, 0).unwrap().to_rfc3339();
        st.db.set_criteria_synced(id, &mine).unwrap();
        st.db.set_synced(id, &db::now_iso(), Some(&at)).unwrap();
        drop(push);
        let got = pull.await.unwrap();
        assert_eq!((&got["updated"], &got["conflicts"], &got["criteria_conflicts"]), (&json!(0), &json!([]), &json!([])));
        let m = st.db.get_media_by_id(id).unwrap().unwrap();
        assert_eq!((m.rating.unwrap().scores(), m.progress, m.dates, m.notes.as_str()), (mine, 6, edit, "mine"), "saved at {save_at}");
        assert_eq!(m.remote_synced_at.as_deref(), Some(at.as_str()));
    }
}

#[tokio::test]
async fn a_failed_check_changes_nothing_and_the_next_one_catches_up() {
    let lists = lists_of(vec![list_node(1, "ANIME", T0, 0.0)]);
    let fake = account(lists.clone()).await;
    let st = state_with(&fake);
    assert_eq!(call(&st, "POST", "/sync/check", None).await.0, 401);
    login(&st);
    sync::pull(&st).await.unwrap();
    log_elsewhere(&lists, 1, "COMPLETED", 12, T0 + 100);
    let broken = lists.lock().unwrap().insert(2, json!({"id": 5, "updatedAt": T0 + 101, "media": {"id": 2, "type": "NOVEL"}}));
    assert!(broken.is_none());
    assert!(sync::check(&st).await.is_err());
    assert_eq!(st.db.get_media_by_anilist_id(1).unwrap().unwrap().progress, 3);
    lists.lock().unwrap().remove(&2);
    assert_eq!(sync::check(&st).await.unwrap().unwrap()["finished"], json!([local_id(&st, 1)]));
}

// ------------------------------------------------- smart lists (PRD 4.55) ----

#[tokio::test]
async fn smart_lists_are_kept_edited_and_deleted_without_asking_anilist() {
    let fake = code_anilist().await;
    let st = app_of(&fake, "Erik", (42, "Aiko"), &[]);
    mine(&st, 1, "anime", "completed", None, &["Action"]);
    let before = st.db.get_media_by_anilist_id(1).unwrap();
    assert_eq!(call(&st, "GET", "/smart-lists", None).await, (200, json!({"lists": []})));

    let short = json!({"media_type": "anime", "name": "  Short ones ", "rules": {"rated": false, "length_max": 12}});
    let (status, made) = call(&st, "POST", "/smart-lists", Some(short)).await;
    assert_eq!((status, &made["name"], &made["rules"]["rated"], &made["rules"]["length_max"]), (200, &json!("Short ones"), &json!(false), &json!(12)), "{made}");
    // Without a name the page shows the rules in words.
    let (status, manga) = call(&st, "POST", "/smart-lists", Some(json!({"media_type": "manga", "rules": {"statuses": ["reading"], "sort": "length"}}))).await;
    assert_eq!((status, &manga["name"]), (200, &json!("")), "{manga}");
    assert_eq!(call(&st, "GET", "/smart-lists", None).await.1["lists"], json!([made, manga]));

    let path = format!("/smart-lists/{}", made["id"]);
    let edit = |media_type: &str| Some(json!({"media_type": media_type, "name": "Movies", "rules": {"formats": ["MOVIE"]}}));
    let (status, edited) = call(&st, "PUT", &path, edit("anime")).await;
    assert_eq!((status, &edited["id"], &edited["name"], &edited["rules"]["rated"]), (200, &made["id"], &json!("Movies"), &Value::Null), "{edited}");
    // An anime list stays one.
    assert_eq!(call(&st, "PUT", &path, edit("manga")).await.0, 404);

    assert_eq!(call(&st, "DELETE", &path, None).await.0, 200);
    assert_eq!(call(&st, "DELETE", &path, None).await.0, 404);
    assert_eq!(call(&st, "PUT", &path, edit("anime")).await.0, 404);
    assert_eq!(call(&st, "GET", "/smart-lists", None).await.1["lists"], json!([manga]));
    assert_eq!((fake.calls().len(), st.db.get_media_by_anilist_id(1).unwrap(), st.db.queued_pushes().unwrap()), (0, before, vec![]));
}

#[tokio::test]
async fn a_smart_list_that_makes_no_sense_isnt_saved() {
    let fake = code_anilist().await;
    let st = app_of(&fake, "Erik", (42, "Aiko"), &[]);
    let long = "é".repeat(61);
    for (why, media_type, name, rules) in [
        ("no rules", "anime", "All", json!({})),
        ("only an order", "anime", "All", json!({"sort": "score"})),
        ("a manga status", "anime", "x", json!({"statuses": ["reading"]})),
        ("no such order", "anime", "x", json!({"rated": true, "sort": "luck"})),
        ("a score on unrated titles", "anime", "x", json!({"rated": false, "score_min": 8})),
        ("a range typed backwards", "anime", "x", json!({"length_min": 20, "length_max": 10})),
        ("an empty genre", "anime", "x", json!({"genres": [""]})),
        ("words for a number", "anime", "x", json!({"length_max": "twelve"})),
        ("a long name", "anime", &long, json!({"rated": true})),
    ] {
        let body = json!({"media_type": media_type, "name": name, "rules": rules});
        assert_eq!(call(&st, "POST", "/smart-lists", Some(body)).await.0, 422, "{why}");
    }
    let body = json!({"media_type": "novel", "name": "x", "rules": {"rated": true}});
    assert_eq!(call(&st, "POST", "/smart-lists", Some(body)).await.0, 400);
    let body = json!({"media_type": "anime", "name": "é".repeat(60), "rules": {"rated": true}});
    assert_eq!(call(&st, "POST", "/smart-lists", Some(body)).await.0, 200);
    assert_eq!(st.db.smart_lists().unwrap().len(), 1);
}

#[test]
fn an_older_library_gets_its_smart_lists_after_a_backup() {
    // From before undo history (12), and from after it (13).
    let before_undo = "DROP TABLE edit_title; DROP TABLE edit; DROP TABLE rating_cleared; ALTER TABLE rating_history DROP COLUMN account;";
    for (version, undo) in [(12, before_undo), (13, "")] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.db");
        let db = Db::open(&path).unwrap();
        let id = db.insert_or_update_media(&fields(1, "anime"), Some("completed")).unwrap();
        db.upsert_rating(id, &scores(8.0)).unwrap();
        let before = db.get_media_by_id(id).unwrap();
        drop(db);
        let old = format!("DROP TABLE smart_list; {undo} PRAGMA user_version = {version};");
        rusqlite::Connection::open(&path).unwrap().execute_batch(&old).unwrap();

        let db = Db::open(&path).unwrap();
        assert_eq!((kinds(&db.list_backups().unwrap()), user_version(&path)), (vec![Kind::Migration], db::SCHEMA_VERSION), "from {version}");
        assert_eq!((db.smart_lists().unwrap(), db.get_media_by_id(id).unwrap()), (vec![], before), "from {version}");
        assert!(has_column(&path, "rating_history", "account"), "from {version}");
    }
}
