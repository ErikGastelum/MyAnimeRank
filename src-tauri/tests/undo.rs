//! Undo history (PRD 4.53): what's logged, what an undo puts back, and that it
//! holds against AniList: a change made there is never overwritten, and a Pull
//! or a check doesn't bring back what was undone.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use axum::response::IntoResponse;
use http_body_util::BodyExt;
use myanimerank_lib::anilist::AniList;
use myanimerank_lib::config::Config;
use myanimerank_lib::db::{Db, ListDates, Media, MediaFields, Scores};
use myanimerank_lib::{api, sync, AppState, Shared};
use serde_json::{json, Value};
use tower::ServiceExt;

const CATEGORIES: [&str; 5] = ["Story", "Characters", "Visuals", "Audio", "Enjoyment"];

/// An account's anime list on AniList, which the app reads and saves to, and
/// which can be edited there with `edit`.
#[derive(Clone)]
struct List {
    entries: Arc<Mutex<BTreeMap<i64, Value>>>,
    saves: Arc<Mutex<Vec<Value>>>,
    down: Arc<Mutex<bool>>,
}

impl List {
    fn new(ids: impl IntoIterator<Item = i64>) -> List {
        let none = json!({"year": null, "month": null, "day": null});
        let entry = |id: i64| {
            json!({
                "id": 1000 + id, "status": "CURRENT", "progress": 3, "repeat": 0, "score": 0.0, "notes": null, "updatedAt": 1_700_000_000,
                "advancedScores": CATEGORIES.map(|c| (c.to_string(), 0.0)).into_iter().collect::<BTreeMap<_, _>>(),
                "startedAt": {"year": 2023, "month": 1, "day": 2}, "completedAt": none,
                "media": {
                    "id": id, "type": "ANIME", "title": {"romaji": format!("Title {id}"), "english": null, "native": null},
                    "coverImage": {"large": null}, "genres": ["Action"], "tags": [], "studios": {"nodes": []}, "seasonYear": 2020,
                    "season": null, "format": "TV", "episodes": 12, "chapters": null, "volumes": null, "duration": null,
                    "description": null, "averageScore": 75,
                },
            })
        };
        List {
            entries: Arc::new(Mutex::new(ids.into_iter().map(|id| (id, entry(id))).collect())),
            saves: Default::default(),
            down: Default::default(),
        }
    }

    fn get(&self, id: i64, key: &str) -> Value {
        self.entries.lock().unwrap()[&id][key].clone()
    }

    /// Someone changes the entry on AniList's site.
    fn edit(&self, id: i64, changes: Value) {
        let mut entries = self.entries.lock().unwrap();
        let at = entries.values().map(|e| e["updatedAt"].as_i64().unwrap()).max().unwrap() + 1;
        let entry = entries.get_mut(&id).unwrap();
        for (k, v) in changes.as_object().unwrap() {
            if k == "advancedScores" && v.is_array() {
                entry[k] = json!(CATEGORIES.iter().zip(v.as_array().unwrap()).collect::<BTreeMap<_, _>>());
            } else if k != "mediaId" {
                entry[k] = v.clone();
            }
        }
        entry["updatedAt"] = json!(at);
    }

    fn saves(&self) -> usize {
        self.saves.lock().unwrap().len()
    }

    fn answer(&self, q: &str, v: &Value) -> (u16, Value) {
        if *self.down.lock().unwrap() {
            return (500, json!({"data": null, "errors": [{"message": "Internal Server Error", "status": 500}]}));
        }
        let list = json!({"advancedScoring": CATEGORIES, "advancedScoringEnabled": true});
        let options = json!({"mediaListOptions": {"scoreFormat": "POINT_10_DECIMAL", "animeList": list, "mangaList": list}});
        let data = if q.contains("SaveMediaListEntry") {
            self.saves.lock().unwrap().push(v.clone());
            let id = v["mediaId"].as_i64().unwrap();
            self.edit(id, v.clone());
            json!({"SaveMediaListEntry": self.entries.lock().unwrap()[&id]})
        } else if q.contains("MediaListCollection") {
            let entries: Vec<Value> = if v["type"] == "ANIME" { self.entries.lock().unwrap().values().cloned().collect() } else { vec![] };
            json!({"MediaListCollection": {"user": options, "lists": [{"entries": entries}]}})
        } else if q.contains("UPDATED_TIME_DESC") {
            let mut entries: Vec<Value> = self.entries.lock().unwrap().values().cloned().collect();
            entries.sort_by_key(|e| -e["updatedAt"].as_i64().unwrap());
            entries.truncate(v["perPage"].as_u64().unwrap() as usize);
            json!({"Viewer": options, "Page": {"mediaList": entries}})
        } else if q.contains("MediaList(userId") {
            json!({"Viewer": options, "MediaList": self.entries.lock().unwrap()[&v["mediaId"].as_i64().unwrap()]})
        } else {
            return (404, json!({"data": null, "errors": [{"message": "Not Found.", "status": 404}]}));
        };
        (200, json!({"data": data}))
    }
}

/// The app, signed in and in step with a list of these titles.
/// Its request budget (FR-86) is full again after a moment, not a minute.
async fn app(ids: impl IntoIterator<Item = i64>) -> (List, Shared) {
    let list = List::new(ids);
    let answers = list.clone();
    let router = axum::Router::new().fallback(move |body: String| {
        let answers = answers.clone();
        async move {
            let body: Value = serde_json::from_str(&body).unwrap();
            let (status, json) = answers.answer(body["query"].as_str().unwrap(), &body["variables"]);
            (axum::http::StatusCode::from_u16(status).unwrap(), axum::Json(json)).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let st = AppState::new(Db::open_in_memory().unwrap(), AniList::with_window(&url, Duration::from_millis(200)), Config { client_id: "1".into() });
    st.db.save_auth("test-token", None, 1, "tester", Some("POINT_10_DECIMAL")).unwrap();
    sync::pull(&st).await.unwrap();
    (list, st)
}

async fn call(st: &Shared, method: &str, path: &str, body: Value) -> (u16, Value) {
    let req = Request::builder().method(method).uri(path).body(Body::from(body.to_string())).unwrap();
    let resp = api::router(st.clone()).oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn put(st: &Shared, id: i64, what: &str, body: Value) {
    let (code, b) = call(st, "PUT", &format!("/media/{id}/{what}"), body).await;
    assert_eq!(code, 200, "{b}");
}

/// Until every push has gone through.
async fn sent(st: &Shared) {
    for _ in 0..250 {
        if st.db.queued_pushes().unwrap().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("still queued: {:?}", st.db.queued_pushes());
}

fn title(st: &Shared, anilist_id: i64) -> Media {
    st.db.get_media_by_anilist_id(anilist_id).unwrap().unwrap()
}

async fn edits(st: &Shared) -> Vec<Value> {
    call(st, "GET", "/edits", Value::Null).await.1["edits"].as_array().unwrap().clone()
}

async fn revert(st: &Shared, edit: &Value, how: &str) -> Value {
    let (code, b) = call(st, "POST", &format!("/edits/{}/{how}", edit["id"]), json!({})).await;
    assert_eq!(code, 200, "{b}");
    b
}

/// Undoes the newest change.
async fn undo(st: &Shared) -> Value {
    revert(st, &edits(st).await[0], "undo").await
}

/// What an undo has to bring back: all but the times.
fn shape(m: &Media, st: &Shared) -> Value {
    let rating = m.rating.as_ref().map(|r| (r.overall, r.story, r.source.clone()));
    json!([m.status, m.progress, m.repeat_count, m.dates, m.notes, rating, st.db.rewatch_log(m.id).unwrap()])
}

fn scores(v: f64) -> Value {
    json!({"story": v, "characters": v, "animation": v, "audio": v, "enjoyment": v})
}

#[tokio::test]
async fn every_kind_of_change_is_logged_undone_and_redone_here_and_on_anilist() {
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    assert_eq!(edits(&st).await, Vec::<Value>::new(), "what a Pull brings in isn't a change of yours");
    put(&st, id, "rating", scores(7.0)).await;
    sent(&st).await;
    let steps = [
        ("progress", json!({"progress": 4}), "progress"),
        ("progress", json!({"progress": 12}), "progress"), // finishes it, with a date
        ("rating", scores(9.0), "rating"),
        ("notes", json!({"notes": "so good", "expected": ""}), "notes"),
        ("status", json!({"status": "rewatching"}), "status"),
        ("progress", json!({"progress": 5}), "progress"),
        ("progress", json!({"progress": 12}), "progress"), // counts the rewatch
        ("rewatches", json!({"number": 1, "started_at": "2026-01-01", "finished_at": "2026-02-02"}), "rewatch"),
        ("dates", json!({"started_at": "2020-01-01", "completed_at": "2020-02"}), "dates"),
        ("repeat", json!({"repeat_count": 0}), "repeat"), // drops the rewatch's dates
        ("status", json!({"status": "dropped"}), "status"),
    ];
    let remote = |list: &List| {
        let mut e = list.entries.lock().unwrap()[&1].clone();
        e["updatedAt"] = Value::Null;
        e["notes"] = json!(e["notes"].as_str().unwrap_or_default());
        e
    };
    let mut was = vec![(shape(&title(&st, 1), &st), remote(&list))];
    for (what, body, action) in &steps {
        put(&st, id, what, body.clone()).await;
        sent(&st).await;
        assert_eq!(edits(&st).await[0]["action"], *action);
        was.push((shape(&title(&st, 1), &st), remote(&list)));
    }
    let log: Vec<Value> = edits(&st).await.into_iter().take(steps.len()).collect();
    for (i, e) in log.iter().enumerate() {
        let b = revert(&st, e, "undo").await;
        assert_eq!((b["changed"].as_array().unwrap().len(), &b["edit"]["undone"]), (1, &json!(1)), "{b}");
        sent(&st).await;
        let (here, there) = &was[was.len() - 2 - i];
        assert_eq!((&shape(&title(&st, 1), &st), &remote(&list)), (here, there), "undoing {}", e["action"]);
    }
    for (i, e) in log.iter().rev().enumerate() {
        revert(&st, e, "redo").await;
        sent(&st).await;
        let (here, there) = &was[i + 1];
        assert_eq!((&shape(&title(&st, 1), &st), &remote(&list)), (here, there), "redoing {}", e["action"]);
    }
    assert!(!title(&st, 1).pending_conflict);
}

#[tokio::test]
async fn a_bulk_edit_is_one_change_and_leaves_out_what_changed_since() {
    let (list, st) = app(1..=30).await;
    let ids: Vec<i64> = (1..=30).map(|n| title(&st, n).id).collect();
    let (_, b) = call(&st, "PUT", "/library/status", json!({"ids": ids, "status": "completed"})).await;
    let log = edits(&st).await;
    assert_eq!((log.len(), &log[0]["id"], &log[0]["count"], &log[0]["can_undo"]), (1, &b["edit"], &json!(30), &json!(30)));
    assert_eq!(log[0]["titles"].as_array().unwrap().len(), 3, "the list names a few");
    // None of it has to have gone out yet. One was changed again meanwhile, one deleted.
    put(&st, ids[0], "status", json!({"status": "paused"})).await;
    st.db.delete_media(ids[1]).unwrap();
    let b = revert(&st, &log[0], "undo").await;
    assert_eq!((b["changed"].as_array().unwrap().len(), &b["skipped"]), (28, &json!([{"media_id": ids[0], "why": "later"}])));
    assert_eq!(b["edit"]["titles"].as_array().unwrap().len(), 29, "all of them here");
    for n in 3..=30 {
        let m = title(&st, n);
        assert_eq!((m.status.as_str(), m.progress, m.dates.completed_at), ("watching", 3, None));
        assert!(st.db.push_queued_at(m.id).unwrap().is_some() || list.get(n, "status") == "CURRENT", "{n} is on its way");
    }
    // Once the later change is undone too, this one can be for that title.
    undo(&st).await;
    let b = revert(&st, &log[0], "undo").await;
    assert_eq!((&b["changed"], &b["edit"]["can_undo"], &b["edit"]["can_redo"]), (&json!([ids[0]]), &json!(0), &json!(29)));
    // And one title alone put back.
    let (_, b) = call(&st, "POST", &format!("/edits/{}/redo", log[0]["id"]), json!({"media_ids": [ids[5]]})).await;
    assert_eq!((&b["changed"], title(&st, 6).status.as_str(), title(&st, 7).status.as_str()), (&json!([ids[5]]), "completed", "watching"));
}

#[tokio::test]
async fn a_change_made_on_anilist_since_is_never_overwritten() {
    // Brought in already: there's nothing left to undo.
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "progress", json!({"progress": 4})).await;
    sent(&st).await;
    list.edit(1, json!({"progress": 8}));
    sync::check(&st).await.unwrap().unwrap();
    assert_eq!(edits(&st).await[0]["titles"][0]["blocked"], "changed");
    let b = undo(&st).await;
    assert_eq!((&b["changed"], &b["skipped"][0]["why"]), (&json!([]), &json!("changed")));
    assert_eq!((title(&st, 1).progress, list.get(1, "progress")), (8, json!(8)));

    // Not seen here yet: the push finds it and asks.
    put(&st, id, "progress", json!({"progress": 9})).await;
    sent(&st).await;
    list.edit(1, json!({"progress": 11}));
    assert_eq!(undo(&st).await["changed"], json!([id]));
    sent(&st).await;
    assert_eq!((title(&st, 1).progress, title(&st, 1).pending_conflict, list.get(1, "progress")), (8, true, json!(11)));
}

#[tokio::test]
async fn a_pull_or_a_check_around_an_undo_does_not_bring_the_change_back() {
    for whole in [true, false] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        for (what, body) in [("rating", scores(8.0)), ("progress", json!({"progress": 5})), ("rating", scores(9.5))] {
            put(&st, id, what, body).await;
            sent(&st).await;
        }
        let look = || async {
            if whole { sync::pull(&st).await.map(|_| ()) } else { sync::check(&st).await.map(|_| ()) }
        };
        // While AniList can't be reached, the undo waits; then it answers a
        // look first, with what it had before the undo.
        *list.down.lock().unwrap() = true;
        for e in &edits(&st).await[..2] {
            assert_eq!(revert(&st, e, "undo").await["changed"], json!([id]));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        *list.down.lock().unwrap() = false;
        let undone = |st: &Shared| {
            let m = title(st, 1);
            (m.rating.unwrap().overall, m.progress, m.pending_conflict)
        };
        look().await.unwrap();
        assert_eq!(undone(&st), (8.0, 3, false), "before it went out");
        sync::retry_pushes(&st, Duration::ZERO).await;
        sent(&st).await;
        look().await.unwrap();
        assert_eq!(undone(&st), (8.0, 3, false), "and after");
        assert_eq!((list.get(1, "score"), list.get(1, "progress"), list.get(1, "advancedScores")["Story"].clone()), (json!(8.0), json!(3), json!(8.0)));
    }
}

/// Undoing a first rating takes it off AniList too, and until it's off there a
/// Pull doesn't take it for news.
#[tokio::test]
async fn undoing_a_first_rating_unrates_the_title_everywhere() {
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    list.edit(1, json!({"notes": "from the site"}));
    sync::pull(&st).await.unwrap();
    put(&st, id, "rating", scores(8.5)).await;
    sent(&st).await;
    assert_eq!((list.get(1, "score"), list.get(1, "advancedScores")["Audio"].clone()), (json!(8.5), json!(8.5)));

    *list.down.lock().unwrap() = true;
    undo(&st).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    *list.down.lock().unwrap() = false;
    assert_eq!(call(&st, "GET", &format!("/media/{id}/rating/history"), Value::Null).await.1["history"], json!([]));
    sync::pull(&st).await.unwrap();
    assert_eq!(title(&st, 1).rating, None, "AniList still has it, but the undo is on its way");
    sync::retry_pushes(&st, Duration::ZERO).await;
    sent(&st).await;
    assert_eq!((list.get(1, "score"), list.get(1, "advancedScores")["Audio"].clone()), (json!(0.0), json!(0.0)));
    assert_eq!(list.get(1, "notes"), "from the site");
    sync::pull(&st).await.unwrap();
    assert_eq!((title(&st, 1).rating, title(&st, 1).pending_conflict), (None, false));

    // Redone, it's rated again on both sides, and stays so.
    let e = edits(&st).await;
    assert_eq!((&e[0]["can_undo"], &e[0]["can_redo"]), (&json!(0), &json!(1)));
    revert(&st, &e[0], "redo").await;
    sent(&st).await;
    sync::pull(&st).await.unwrap();
    assert_eq!((title(&st, 1).rating.unwrap().overall, list.get(1, "score")), (8.5, json!(8.5)));
    // An ordinary edit of an unrated title still says nothing about scores.
    let saves = list.saves();
    undo(&st).await;
    sent(&st).await;
    put(&st, id, "progress", json!({"progress": 4})).await;
    sent(&st).await;
    let all = list.saves.lock().unwrap();
    assert_eq!((all[saves]["score"].clone(), all.last().unwrap().get("score")), (json!(0.0), None));
}

/// An overall AniList had, rated in the app and undone, by the history or by
/// the score history's own undo: the criteria sent meanwhile go again.
#[tokio::test]
async fn undoing_a_rating_over_an_anilist_overall_clears_the_criteria_it_sent() {
    for by_score_history in [false, true] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        list.edit(1, json!({"score": 7.3}));
        sync::pull(&st).await.unwrap();
        put(&st, id, "rating", scores(9.0)).await;
        sent(&st).await;
        if by_score_history {
            assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await.0, 200);
            assert_eq!(edits(&st).await[0]["action"], "restore");
        } else {
            undo(&st).await;
        }
        sent(&st).await;
        sync::pull(&st).await.unwrap();
        let r = title(&st, 1).rating.unwrap();
        assert_eq!((r.overall, r.source.as_str()), (7.3, "anilist"));
        assert_eq!((list.get(1, "score"), list.get(1, "advancedScores")["Story"].clone()), (json!(7.3), json!(0.0)));
    }
}

#[tokio::test]
async fn starting_a_rewatch_from_a_title_is_one_change() {
    let (_list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "progress", json!({"progress": 12})).await;
    let before = shape(&title(&st, 1), &st);
    put(&st, id, "status", json!({"status": "rewatching"})).await;
    put(&st, id, "progress", json!({"progress": 0})).await;
    assert_eq!(edits(&st).await.len(), 2);
    undo(&st).await;
    assert_eq!(shape(&title(&st, 1), &st), before);
    // A count set back to 0 by hand is its own.
    put(&st, id, "progress", json!({"progress": 0})).await;
    assert_eq!(edits(&st).await[0]["action"], "progress");
}

#[tokio::test]
async fn a_round_of_score_suggestions_is_one_change() {
    let (_list, st) = app([1, 2]).await;
    let ids = [title(&st, 1).id, title(&st, 2).id];
    for id in ids {
        put(&st, id, "rating", scores(7.0)).await;
    }
    let change = |id: i64| json!({"media_id": id, "criterion": "story", "from": 7.0, "to": 8.0});
    for path in ["/duel/apply", "/reorder/apply"] {
        call(&st, "POST", path, json!({"changes": ids.map(change)})).await;
        let e = &edits(&st).await[0];
        assert_eq!((&e["action"], &e["count"]), (&json!(path[1..].split('/').next().unwrap()), &json!(2)));
        undo(&st).await;
        assert!(ids.iter().all(|&id| st.db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().story == 7.0));
    }
}

#[tokio::test]
async fn scores_wait_while_anilists_are_asked_about() {
    let (_list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "rating", scores(7.0)).await;
    st.db.save_criteria_conflict(id, &Scores { story: 5.0, characters: 5.0, animation: 5.0, audio: 5.0, enjoyment: 5.0 }, None).unwrap();
    assert_eq!(undo(&st).await["skipped"][0]["why"], "asked");
    assert!(title(&st, 1).rating.is_some());
}

#[tokio::test]
async fn the_log_comes_in_pages_and_forgets_after_a_while() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let db = Db::open(&path).unwrap();
    let f = MediaFields { anilist_id: 1, media_type: "anime".into(), title: Some("One".into()), ..Default::default() };
    let id = db.insert_or_update_media(&f, Some("watching")).unwrap();
    for n in 1..=5 {
        db.update_progress(id, n).unwrap();
    }
    let ids = |v: &Value| v["edits"].as_array().unwrap().iter().map(|e| e["id"].as_i64().unwrap()).collect::<Vec<_>>();
    let first = db.edits(None, 3).unwrap();
    assert_eq!((ids(&first).len(), &first["has_more"]), (3, &json!(true)));
    let rest = db.edits(ids(&first).last().copied(), 3).unwrap();
    assert_eq!((ids(&rest).len(), &rest["has_more"]), (2, &json!(false)));
    assert_eq!(first["edits"][1]["titles"][0]["blocked"], "later");
    // Added again as something else, from a search, is a change of status.
    db.insert_or_update_media(&f, Some("paused")).unwrap();
    assert_eq!(db.edits(None, 1).unwrap()["edits"][0]["titles"][0]["after"], json!({"status": "paused"}));
    db.set_dates(id, &ListDates { started_at: Some("2020".into()), completed_at: None }).unwrap();

    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute("UPDATE edit SET created_at = '2020-01-01T00:00:00+00:00' WHERE id <= ?", [ids(&rest)[0]]).unwrap();
    drop(side);
    drop(db);
    assert_eq!(ids(&Db::open(&path).unwrap().edits(None, 50).unwrap()).len(), 5);
    let db = Db::open(&path).unwrap();
    db.delete_media(id).unwrap();
    assert_eq!(db.edits(None, 50).unwrap(), json!({"edits": [], "has_more": false}));
    assert_eq!(db.revert_edit(1, false, None).unwrap(), None);
}

/// Scores taken back for one account say nothing about another's list.
#[tokio::test]
async fn another_accounts_scores_are_not_cleared() {
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "rating", scores(8.0)).await;
    sent(&st).await;
    *list.down.lock().unwrap() = true;
    undo(&st).await;
    st.db.save_auth("other", None, 2, "other", Some("POINT_10_DECIMAL")).unwrap();
    assert_eq!(st.db.rating_cleared_at(id).unwrap(), None);
}

fn blocks(log: &[Value]) -> Vec<Option<&str>> {
    log.iter().map(|e| e["titles"][0]["blocked"].as_str()).collect()
}

/// Dates typed for a rewatch are only kept here. The change that made room for
/// them doesn't mention them, so it can't take them with it.
#[tokio::test]
async fn rewatch_dates_are_not_lost_with_the_count_they_belong_to() {
    let (_list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "repeat", json!({"repeat_count": 1})).await;
    put(&st, id, "rewatches", json!({"number": 1, "started_at": "2024-05-01", "finished_at": "2024-06-01"})).await;
    let with_dates = shape(&title(&st, 1), &st);
    let log = edits(&st).await;
    assert_eq!(blocks(&log), [None, Some("later")]);
    let b = revert(&st, &log[1], "undo").await;
    assert_eq!((&b["changed"], &b["skipped"][0]["why"], shape(&title(&st, 1), &st)), (&json!([]), &json!("later"), with_dates.clone()));

    // In turn, both ways: the dates can't go in before there's a rewatch.
    revert(&st, &log[0], "undo").await;
    revert(&st, &log[1], "undo").await;
    assert_eq!(blocks(&edits(&st).await), [Some("earlier"), None]);
    assert_eq!(revert(&st, &log[0], "redo").await["changed"], json!([]));
    revert(&st, &log[1], "redo").await;
    revert(&st, &log[0], "redo").await;
    assert_eq!(shape(&title(&st, 1), &st), with_dates);

    // Nor those of a rewatch that was only started.
    put(&st, id, "progress", json!({"progress": 12})).await;
    put(&st, id, "status", json!({"status": "rewatching"})).await;
    put(&st, id, "rewatches", json!({"number": 2, "started_at": "2025-05-01", "finished_at": null})).await;
    assert_eq!(blocks(&edits(&st).await)[..2], [None, Some("later")]);
}

/// The same value again isn't the same change: undoing the first of them would
/// go past the others.
#[tokio::test]
async fn a_value_set_again_later_is_undone_in_turn() {
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    for p in [4, 5, 4] {
        put(&st, id, "progress", json!({"progress": p})).await;
    }
    assert_eq!(blocks(&edits(&st).await), [None, Some("later"), Some("later")]);
    for v in [7.0, 8.0, 7.0] {
        put(&st, id, "rating", scores(v)).await;
    }
    assert_eq!(blocks(&edits(&st).await)[..3], [None, Some("later"), Some("later")]);
    let log = edits(&st).await;
    for e in &log {
        assert_eq!(revert(&st, e, "undo").await["changed"], json!([id]));
    }
    assert_eq!((title(&st, 1).progress, title(&st, 1).rating), (3, None));
    for e in log.iter().rev() {
        assert_eq!(revert(&st, e, "redo").await["changed"], json!([id]));
    }
    assert_eq!((title(&st, 1).progress, title(&st, 1).rating.unwrap().overall), (4, 7.0));

    // A later one that AniList has gone over can't be undone first, so nobody is told to.
    sent(&st).await;
    list.edit(1, json!({"progress": 9}));
    sync::check(&st).await.unwrap().unwrap();
    let log = edits(&st).await;
    assert!(log.iter().filter(|e| e["action"] == "progress").all(|e| e["titles"][0]["blocked"] == "changed"));
}

/// An undone score is as old as it was, and as far behind the rewatches: it
/// stays in its year's review, and a re-rate it was due comes back.
#[tokio::test]
async fn a_score_put_back_keeps_its_date_and_its_rewatch() {
    for by_score_history in [false, true] {
        let (_list, st) = app([1]).await;
        let id = title(&st, 1).id;
        put(&st, id, "rating", scores(7.0)).await;
        let first = title(&st, 1).rating.unwrap().updated_at;
        put(&st, id, "repeat", json!({"repeat_count": 1})).await;
        assert_eq!(st.db.rerate_due().unwrap().len(), 1);
        put(&st, id, "rating", scores(9.0)).await;
        let second = title(&st, 1).rating.unwrap().updated_at;
        assert_eq!(st.db.rerate_due().unwrap().len(), 0);
        let log = edits(&st).await;
        // Back, forward and back again: the score history's undo does both ways.
        for (how, at, due) in [("undo", &first, 1), ("redo", &second, 0), ("undo", &first, 1)] {
            if by_score_history {
                assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await.0, 200);
            } else {
                revert(&st, &log[0], how).await;
            }
            assert_eq!((&title(&st, 1).rating.unwrap().updated_at, st.db.rerate_due().unwrap().len()), (at, due), "{how}");
        }
    }

    // A first score taken back and put back is a first score, of its own day.
    let (_list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "rating", scores(7.0)).await;
    let history = || async { call(&st, "GET", &format!("/media/{id}/rating/history"), Value::Null).await.1["history"][0].clone() };
    let (was, log) = (history().await, edits(&st).await);
    revert(&st, &log[0], "undo").await;
    revert(&st, &log[0], "redo").await;
    let is = history().await;
    assert_eq!((&is["changed_at"], &is["cause"]), (&was["changed_at"], &was["cause"]));
    assert_eq!(json!(title(&st, 1).rating.unwrap().updated_at), was["changed_at"]);
}

/// A score from AniList counts for the year the title was finished there
/// (Year in Review), also after a rescore of it was undone.
#[tokio::test]
async fn a_pulled_score_put_back_stays_in_the_year_it_was_finished() {
    for by_score_history in [false, true] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        list.edit(1, json!({"score": 7.3, "status": "COMPLETED", "progress": 12, "completedAt": {"year": 2021, "month": 5, "day": 4}}));
        sync::pull(&st).await.unwrap();
        let total = |year: i32| st.db.get_year_review(year, 2026).unwrap()["anime"]["count"].clone();
        assert_eq!(total(2021), json!(1));
        put(&st, id, "rating", scores(9.0)).await;
        assert_eq!(total(2021), json!(0));
        if by_score_history {
            call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await;
        } else {
            undo(&st).await;
        }
        assert_eq!(total(2021), json!(1));
    }
}

/// Taking a first score back empties the score history. Not when AniList's
/// scores are in it, which the entry says nothing about.
#[tokio::test]
async fn a_first_score_stays_when_the_history_has_anilists_scores() {
    let (_list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "rating", scores(7.0)).await;
    for v in [8.0, 7.0] {
        let s = Scores { story: v, characters: v, animation: v, audio: v, enjoyment: v };
        st.db.set_criteria_from_anilist(id, &s, None).unwrap();
    }
    assert_eq!(blocks(&edits(&st).await), [Some("changed")]);
}

/// Whatever was changed before it, in whatever order: an undo or a redo that's
/// offered changes what its entry names and nothing else, and the other one
/// takes it right back.
#[tokio::test]
async fn no_undo_touches_what_its_entry_does_not_name() {
    let (_list, st) = app([1]).await;
    let id = title(&st, 1).id;
    let mut seed: u64 = 7;
    let mut pick = |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    let fields = |st: &Shared| {
        let m = title(st, 1);
        let rating = m.rating.map(|r| json!([r.story, r.overall, r.source, r.updated_at]));
        // Those with dates: it lists every rewatch counted.
        let log: Vec<Value> = json!(st.db.rewatch_log(id).unwrap()).as_array().unwrap().iter()
            .map(|r| json!([r["number"], r["started_at"], r["finished_at"]]))
            .filter(|r| r[1] != Value::Null || r[2] != Value::Null)
            .collect();
        json!({"status": m.status, "progress": m.progress, "repeat_count": m.repeat_count, "started_at": m.dates.started_at,
            "completed_at": m.dates.completed_at, "notes": m.notes, "rating": rating, "rewatches": log, "due": st.db.rerate_due().unwrap().len()})
    };
    let theirs = st.anilist.get_media_list_collection("test-token", 1, "anime").await.unwrap().remove(0);
    let mut reverted = 0;
    for _ in 0..600 {
        let day = |n: u64| format!("2024-0{}-01", n + 1);
        match pick(10) {
            0 => drop(st.db.update_status(id, ["watching", "rewatching", "completed", "paused"][pick(4) as usize]).unwrap()),
            1 => drop(st.db.update_progress(id, [0, 5, 12][pick(3) as usize]).unwrap()),
            2 => drop(st.db.update_repeat_count(id, pick(4) as i64).unwrap()),
            3 => drop(st.db.set_rewatch_dates(id, 1 + pick(3) as i64, Some(&day(pick(3))), Some(&day(3 + pick(3))))),
            4 => drop(st.db.set_dates(id, &ListDates { started_at: Some(day(pick(3))), completed_at: Some(day(3 + pick(3))) }).unwrap()),
            5 => put(&st, id, "rating", scores(6.0 + pick(3) as f64)).await,
            6 => {
                let v = pick(4) as f64;
                let mut entry = theirs.clone();
                (entry.progress, entry.score) = (pick(4) as i64, Some(if v > 0.0 { v + 5.0 } else { v }));
                st.db.take_anilist_side(id, &entry, entry.score, &myanimerank_lib::db::now_iso()).unwrap();
            }
            _ => {
                // One of the last few, whether it can be or not.
                let log = edits(&st).await;
                if log.is_empty() {
                    continue;
                }
                let e = &log[pick(log.len().min(8) as u64) as usize];
                let t = &e["titles"][0];
                let (how, back) = if t["undone"] == true { ("redo", "undo") } else { ("undo", "redo") };
                let was = fields(&st);
                let b = revert(&st, e, how).await;
                assert_eq!(b["changed"].as_array().unwrap().len(), t["blocked"].is_null() as usize, "{how} {t}");
                let is = fields(&st);
                for (k, v) in was.as_object().unwrap() {
                    // Whether a re-rate is due goes by all three.
                    let named = match k.as_str() {
                        "due" => ["rating", "repeat_count", "status"].iter().any(|k| t["after"].get(k).is_some()),
                        k => t["after"].get(k).is_some(),
                    };
                    assert!(named || is[k] == *v, "{how} of {t} changed {k}: {v} to {}", is[k]);
                }
                if t["blocked"].is_null() {
                    revert(&st, e, back).await;
                    assert_eq!(fields(&st), was, "{how} and {back} of {t}");
                    reverted += 1;
                    if pick(2) == 0 {
                        revert(&st, e, how).await;
                    }
                }
            }
        }
    }
    assert!(reverted > 50, "{reverted}");
}

/// Someone else signs in on the same library: what was changed before isn't
/// theirs to undo, or their AniList would get another person's old values.
#[tokio::test]
async fn another_accounts_changes_are_not_undone() {
    let (list, st) = app([1, 2, 3]).await;
    let id = title(&st, 1).id;
    let sign_in = |user: i64| st.db.save_auth("test-token", None, user, "someone", Some("POINT_10_DECIMAL")).unwrap();
    put(&st, id, "notes", json!({"notes": "private", "expected": ""})).await;
    put(&st, id, "notes", json!({"notes": "", "expected": "private"})).await;
    put(&st, id, "progress", json!({"progress": 4})).await;
    for v in [6.0, 8.0] {
        put(&st, id, "rating", scores(v)).await;
    }
    sent(&st).await;
    let both = [title(&st, 2).id, title(&st, 3).id];
    call(&st, "PUT", "/library/status", json!({"ids": both, "status": "paused"})).await;
    sent(&st).await;
    // Signed out, the app answers nothing. A change on its way in just then
    // still belongs to the account the library is in step with.
    st.db.clear_auth().unwrap();
    assert_eq!(call(&st, "GET", "/edits", Value::Null).await.0, 401);
    st.db.update_status(both[0], "dropped").unwrap();
    sign_in(1);
    let theirs = edits(&st).await;
    assert_eq!(theirs.len(), 7);
    revert(&st, &theirs[0], "undo").await;
    let scored = call(&st, "GET", &format!("/media/{id}/rating/history"), Value::Null).await.1["history"].clone();
    assert_eq!(scored.as_array().unwrap().len(), 2);

    sign_in(2);
    let was = (list.saves(), shape(&title(&st, 1), &st), shape(&title(&st, 2), &st));
    assert_eq!(edits(&st).await, Vec::<Value>::new());
    for e in &theirs {
        assert_eq!(call(&st, "GET", &format!("/edits/{}", e["id"]), Value::Null).await.0, 404);
        for how in ["undo", "redo"] {
            assert_eq!(call(&st, "POST", &format!("/edits/{}/{how}", e["id"]), json!({})).await.0, 404);
        }
    }
    // Nor by the score history's own undo and restore.
    let history = || async { call(&st, "GET", &format!("/media/{id}/rating/history"), Value::Null).await.1["history"].as_array().unwrap().len() };
    assert_eq!(history().await, 0);
    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await.0, 409);
    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/restore"), json!({"history_id": scored[1]["id"]})).await.0, 409);
    assert_eq!((list.saves(), shape(&title(&st, 1), &st), shape(&title(&st, 2), &st)), was);
    assert_eq!(st.db.queued_pushes().unwrap(), Vec::<i64>::new());

    // Their own changes are, and lead back no further than to them.
    let change = |v: f64| st.db.upsert_rating(id, &Scores { story: v, characters: v, animation: v, audio: v, enjoyment: v });
    change(5.0).unwrap();
    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await.0, 409);
    change(9.0).unwrap();
    assert_eq!((edits(&st).await.len(), history().await), (2, 2));
    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await.1["rating"]["overall"], json!(5.0));

    // Back with the first account, its changes are there again, but not to go
    // over what the other one changed since.
    sign_in(1);
    let log = edits(&st).await;
    assert_eq!(log.iter().map(|e| &e["id"]).collect::<Vec<_>>(), theirs.iter().map(|e| &e["id"]).collect::<Vec<_>>());
    let rated: Vec<&Value> = log.iter().filter(|e| e["action"] == "rating").map(|e| &e["titles"][0]["blocked"]).collect();
    assert_eq!(rated, [&json!("changed"), &json!("changed")]);
    assert_eq!(log[1]["can_undo"], 2, "nobody touched the bulk edit's titles");
    // The score history goes back to this account's own latest first.
    assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await.1["rating"]["overall"], json!(8.0));
}

/// A library from before accounts were kept: its scores are the account's it
/// syncs with, not whoever's signs in next.
#[test]
fn older_score_history_belongs_to_the_account_it_synced_with() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let id = {
        let db = Db::open(&path).unwrap();
        db.save_auth("t", None, 1, "tester", None).unwrap();
        let id = db.insert_or_update_media(&MediaFields { anilist_id: 1, media_type: "anime".into(), title: Some("One".into()), ..Default::default() }, Some("completed")).unwrap();
        for v in [6.0, 7.0] {
            db.upsert_rating(id, &Scores { story: v, characters: v, animation: v, audio: v, enjoyment: v }).unwrap();
        }
        id
    };
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("ALTER TABLE rating_history DROP COLUMN account; DROP TABLE edit_title; DROP TABLE edit; DROP TABLE rating_cleared; PRAGMA user_version = 12;")
        .unwrap();
    for _ in 0..2 {
        let db = Db::open(&path).unwrap();
        assert_eq!(db.rating_history(id).unwrap().unwrap().len(), 2);
    }
    let db = Db::open(&path).unwrap();
    db.save_auth("t", None, 2, "other", None).unwrap();
    assert_eq!(db.rating_history(id).unwrap().unwrap().len(), 0);
    drop(db);
    assert_eq!(Db::open(&path).unwrap().rating_history(id).unwrap().unwrap().len(), 0, "not claimed on the next start either");
}

/// Changes both sides of title 1 and picks AniList's.
async fn use_anilists(list: &List, st: &Shared, there: Value) -> Value {
    let id = title(st, 1).id;
    let down = |v: bool| *list.down.lock().unwrap() = v;
    down(true);
    put(st, id, "status", json!({"status": "paused"})).await;
    put(st, id, "notes", json!({"notes": "mine, longer", "expected": title(st, 1).notes})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    down(false);
    list.edit(1, there);
    assert_eq!(sync::pull(st).await.unwrap()["conflicts"].as_array().unwrap().len(), 1);
    let was = shape(&title(st, 1), st);
    let (code, b) = call(st, "POST", &format!("/sync/resolve/{id}"), json!({"winner": "remote"})).await;
    assert_eq!(code, 200, "{b}");
    was
}

/// Everything AniList has empty is empty here after "Use AniList's", and the
/// next edit sends none of what was here. All of it can be put back.
#[tokio::test]
async fn using_anilists_side_takes_what_is_empty_there_too() {
    let empty = json!({"year": null, "month": null, "day": null});
    let nothing = json!({"score": 0.0, "advancedScores": [0.0, 0.0, 0.0, 0.0, 0.0], "notes": null, "startedAt": empty, "completedAt": empty, "progress": 7});
    // AniList can also keep the criteria of a score that was removed there.
    let left_behind = json!({"score": 0.0, "notes": null, "startedAt": empty, "completedAt": empty, "progress": 7});
    for (there, left) in [(nothing, 0.0), (left_behind, 4.0)] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        for v in [3.0, 4.0] {
            put(&st, id, "rating", scores(v)).await;
        }
        put(&st, id, "notes", json!({"notes": "mine", "expected": ""})).await;
        put(&st, id, "dates", json!({"started_at": "2023-01-02", "completed_at": "2024-01-02"})).await;
        sent(&st).await;
        let was = use_anilists(&list, &st, there).await;
        let m = title(&st, 1);
        let unrated = || (title(&st, 1).rating, list.get(1, "score"));
        assert_eq!((m.progress, m.dates, m.notes.as_str(), m.pending_conflict), (7, ListDates::default(), "", false));
        assert_eq!(unrated(), (None, json!(0.0)));

        // Nothing comes back by a Pull, also after another change there.
        sync::pull(&st).await.unwrap();
        list.edit(1, json!({"repeat": 1}));
        sync::pull(&st).await.unwrap();
        sync::pull(&st).await.unwrap();
        assert_eq!((title(&st, 1).repeat_count, unrated()), (1, (None, json!(0.0))));
        list.edit(1, json!({"repeat": 0}));
        sync::pull(&st).await.unwrap();
        put(&st, id, "progress", json!({"progress": 8})).await;
        sent(&st).await;
        assert_eq!((list.get(1, "progress"), unrated(), list.get(1, "notes")), (json!(8), (None, json!(0.0)), Value::Null));
        assert_eq!(list.get(1, "advancedScores")["Story"], json!(left), "not this app's to clear");
        sync::pull(&st).await.unwrap();
        assert_eq!(unrated(), (None, json!(0.0)));
        // No score, so none in the year's changes; the score history has them.
        assert_eq!(st.db.score_changes("2000", "3000", None).unwrap().len(), 0);
        let history = || async { call(&st, "GET", &format!("/media/{id}/rating/history"), Value::Null).await.1["history"].as_array().unwrap().len() };
        assert_eq!(history().await, 2);

        undo(&st).await; // the progress
        sent(&st).await;
        let log = edits(&st).await;
        assert_eq!((&log[1]["action"], &log[1]["can_undo"]), (&json!("conflict"), &json!(1)));
        for _ in 0..2 {
            revert(&st, &log[1], "undo").await;
            sent(&st).await;
            assert_eq!((shape(&title(&st, 1), &st), history().await), (was.clone(), 2));
            assert_eq!((list.get(1, "score"), list.get(1, "advancedScores")["Story"].clone(), list.get(1, "notes")), (json!(4.0), json!(4.0), json!("mine, longer")));
            revert(&st, &log[1], "redo").await;
            sent(&st).await;
            assert_eq!((unrated(), list.get(1, "advancedScores")["Story"].clone(), history().await), ((None, json!(0.0)), json!(0.0), 2));
        }
        // Or just the score, from its history.
        assert_eq!(call(&st, "POST", &format!("/media/{id}/rating/undo"), Value::Null).await.1["rating"]["overall"], json!(4.0));
        sent(&st).await;
        assert_eq!((list.get(1, "score"), list.get(1, "progress"), history().await), (json!(4.0), json!(7), 2));
    }
}

/// A new score after that is a first score: taken back, it leaves the scores
/// from before in the history, the same one given again included.
#[tokio::test]
async fn a_score_given_after_using_anilists_none_is_undone_on_its_own() {
    for v in [4.0, 9.0] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        put(&st, id, "rating", scores(4.0)).await;
        sent(&st).await;
        let was = use_anilists(&list, &st, json!({"score": 0.0, "advancedScores": [0.0, 0.0, 0.0, 0.0, 0.0]})).await;
        put(&st, id, "rating", scores(v)).await;
        let rated = title(&st, 1).rating;
        let overalls = || async {
            let b = call(&st, "GET", &format!("/media/{id}/rating/history"), Value::Null).await.1;
            b["history"].as_array().unwrap().iter().map(|h| h["overall"].as_f64().unwrap()).collect::<Vec<_>>()
        };
        let both = overalls().await;
        let log = edits(&st).await;
        for _ in 0..2 {
            revert(&st, &log[0], "undo").await;
            assert_eq!((title(&st, 1).rating, overalls().await), (None, vec![4.0]));
            revert(&st, &log[0], "redo").await;
            assert_eq!((title(&st, 1).rating, overalls().await), (rated.clone(), both.clone()));
        }
        revert(&st, &log[0], "undo").await;
        revert(&st, &log[1], "undo").await;
        assert_eq!((shape(&title(&st, 1), &st), overalls().await), (was, vec![4.0]));
        sent(&st).await;
        assert_eq!(list.get(1, "score"), json!(4.0));
    }
}

/// AniList has a score but no criteria: the ones here belong to another score,
/// so they aren't sent with it. With the same score they stay.
#[tokio::test]
async fn using_anilists_score_never_sends_criteria_of_another_one() {
    for (there, kept) in [(8.0, false), (4.0, true)] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        put(&st, id, "rating", scores(4.0)).await;
        sent(&st).await;
        let was = use_anilists(&list, &st, json!({"score": there, "advancedScores": [0.0, 0.0, 0.0, 0.0, 0.0], "progress": 7})).await;
        let r = title(&st, 1).rating.unwrap();
        assert_eq!((r.overall, r.story, r.source.as_str()), (there, there, if kept { "app" } else { "anilist" }));
        put(&st, id, "progress", json!({"progress": 8})).await;
        sent(&st).await;
        assert_eq!((list.get(1, "score"), list.get(1, "advancedScores")["Story"].clone()), (json!(there), json!(if kept { 4.0 } else { 0.0 })));
        undo(&st).await;
        let log = edits(&st).await;
        revert(&st, &log[1], "undo").await;
        sent(&st).await;
        assert_eq!((shape(&title(&st, 1), &st), list.get(1, "score")), (was, json!(4.0)));
    }
}

/// Scored on AniList after its "no score" was taken here: that comes in, also
/// with criteria left there from before.
#[tokio::test]
async fn a_score_given_on_anilist_after_its_none_was_taken_comes_in() {
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "rating", scores(4.0)).await;
    sent(&st).await;
    use_anilists(&list, &st, json!({"score": 0.0})).await;
    list.edit(1, json!({"score": 9.0, "advancedScores": [9.0, 9.0, 9.0, 9.0, 9.0]}));
    sync::pull(&st).await.unwrap();
    assert_eq!(title(&st, 1).rating.unwrap().overall, 9.0);

    // Only the overall, by a Pull or as the answer to another conflict.
    for conflict in [false, true] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        put(&st, id, "rating", scores(4.0)).await;
        sent(&st).await;
        use_anilists(&list, &st, json!({"score": 0.0})).await;
        if conflict {
            use_anilists(&list, &st, json!({"score": 9.0})).await;
        } else {
            list.edit(1, json!({"score": 9.0}));
        }
        for progress in [5, 6] {
            sync::pull(&st).await.unwrap();
            assert_eq!(title(&st, 1).rating.unwrap().overall, 9.0);
            put(&st, id, "progress", json!({"progress": progress})).await;
            sent(&st).await;
            assert_eq!((list.get(1, "score"), list.get(1, "advancedScores")["Story"].clone()), (json!(9.0), json!(4.0)));
        }
    }
}

/// Criteria AniList has without an overall, which this app never had: they're
/// the rating, as in a Pull, and never cleared there.
#[tokio::test]
async fn criteria_only_anilist_has_are_taken_not_cleared() {
    for rated in [false, true] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        if rated {
            put(&st, id, "rating", scores(4.0)).await;
            sent(&st).await;
        }
        list.edit(1, json!({"score": 0.0, "advancedScores": [8.0, 8.0, 8.0, 8.0, 8.0]}));
        put(&st, id, "progress", json!({"progress": 5})).await;
        for _ in 0..100 {
            if title(&st, 1).pending_conflict { break }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (code, b) = call(&st, "POST", &format!("/sync/resolve/{id}"), json!({"winner": "remote"})).await;
        assert_eq!(code, 200, "{b}");
        assert_eq!(title(&st, 1).rating.unwrap().overall, 8.0);
        if !rated {
            // Undone, it's unrated here and AniList keeps them, also later.
            let log = edits(&st).await;
            revert(&st, &log[0], "undo").await;
            sent(&st).await;
            sync::pull(&st).await.unwrap();
            assert_eq!((title(&st, 1).rating, list.get(1, "advancedScores")["Story"].clone()), (None, json!(8.0)));
            revert(&st, &log[0], "redo").await;
            sent(&st).await;
            assert_eq!(title(&st, 1).rating.unwrap().overall, 8.0);
        }
        put(&st, id, "progress", json!({"progress": 6})).await;
        sent(&st).await;
        assert_eq!(list.get(1, "advancedScores")["Story"], json!(8.0));
    }
}

/// An ordinary Pull still keeps a score that was removed on AniList.
#[tokio::test]
async fn a_pull_keeps_a_score_removed_on_anilist() {
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    put(&st, id, "rating", scores(4.0)).await;
    sent(&st).await;
    list.edit(1, json!({"score": 0.0, "advancedScores": [0.0, 0.0, 0.0, 0.0, 0.0], "progress": 7}));
    sync::pull(&st).await.unwrap();
    assert_eq!((title(&st, 1).progress, title(&st, 1).rating.unwrap().overall), (7, 4.0));
}

/// AniList's overall set apart from its criteria: "Use AniList's" keeps both
/// as they are there, by a sync conflict and by the question about criteria.
#[tokio::test]
async fn using_anilists_keeps_an_overall_its_criteria_dont_match() {
    for (here, by_question) in [(Some(4.0), false), (Some(7.0), false), (None, false), (Some(7.0), true)] {
        let (list, st) = app([1]).await;
        let id = title(&st, 1).id;
        if let Some(v) = here {
            put(&st, id, "rating", scores(v)).await;
            sent(&st).await;
        }
        if by_question {
            *list.down.lock().unwrap() = true;
            put(&st, id, "rating", scores(6.0)).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            *list.down.lock().unwrap() = false;
        }
        let there = json!({"score": 9.0, "advancedScores": [4.0, 4.0, 4.0, 4.0, 4.0], "progress": 7});
        if by_question {
            list.edit(1, there);
            sync::pull(&st).await.unwrap();
            let asked = call(&st, "GET", "/sync/criteria-conflicts", Value::Null).await.1["criteria_conflicts"][0].clone();
            assert_eq!(asked["overall"], json!({"local": 6.0, "anilist": 9.0}));
            assert_eq!(call(&st, "POST", &format!("/sync/criteria-conflicts/{id}"), json!({"winner": "anilist"})).await.0, 200);
            let r = title(&st, 1).rating.unwrap();
            assert_eq!((r.overall, r.story), (9.0, 4.0));
            assert_eq!(call(&st, "POST", &format!("/sync/criteria-conflicts/{id}"), json!({"winner": "anilist"})).await.0, 404);
            call(&st, "POST", &format!("/sync/resolve/{id}"), json!({"winner": "remote"})).await;
        } else {
            use_anilists(&list, &st, there).await;
        }
        let now = || {
            let r = title(&st, 1).rating.unwrap();
            (r.overall, r.story, r.source, list.get(1, "score"), list.get(1, "advancedScores")["Story"].clone())
        };
        let want = (9.0, 4.0, "app".to_string(), json!(9.0), json!(4.0));
        assert_eq!(now(), want, "{here:?} {by_question}");
        for progress in [8, 9] {
            put(&st, id, "progress", json!({"progress": progress})).await;
            sent(&st).await;
            sync::pull(&st).await.unwrap();
            assert_eq!(now(), want, "{here:?} {by_question}");
        }
        assert!(!title(&st, 1).pending_conflict);
    }
}

/// The same by an ordinary Pull, which asks nothing: the next edit sends back
/// what AniList has, not the mean of its criteria.
#[tokio::test]
async fn a_pull_keeps_an_overall_its_criteria_dont_match() {
    for (case, score, want) in [
        ("new", 9.0, 9.0),
        ("unrated", 9.0, 9.0),
        ("copied", 9.0, 9.0),
        ("real", 9.0, 9.0),
        // Something else changed here too: asked about, its rating taken.
        ("conflict", 9.0, 9.0),
        // No overall there: worked out from the criteria.
        ("new", 0.0, 4.0),
        ("real", 0.0, 4.0),
    ] {
        let (list, st) = app([1]).await;
        let n = if case == "new" { 2 } else { 1 };
        match case {
            "new" => {
                let entry = List::new([2]).entries.lock().unwrap()[&2].clone();
                list.entries.lock().unwrap().insert(2, entry);
            }
            "copied" => {
                list.edit(1, json!({"score": 6.0}));
                sync::pull(&st).await.unwrap();
                assert_eq!(title(&st, 1).rating.unwrap().source, "anilist");
            }
            "real" | "conflict" => {
                put(&st, title(&st, 1).id, "rating", scores(7.0)).await;
                sent(&st).await;
            }
            _ => {}
        }
        if case == "conflict" {
            *list.down.lock().unwrap() = true;
            put(&st, title(&st, 1).id, "status", json!({"status": "paused"})).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            *list.down.lock().unwrap() = false;
        }
        list.edit(n, json!({"score": score, "advancedScores": [4.0, 4.0, 4.0, 4.0, 4.0], "progress": 7}));
        let out = sync::pull(&st).await.unwrap();
        assert_eq!(out["conflicts"].as_array().unwrap().len(), usize::from(case == "conflict"), "{case}");
        assert_eq!(out["criteria_conflicts"], json!([]), "{case}");
        let here = || {
            let r = title(&st, n).rating.unwrap();
            (r.overall, r.story, r.source)
        };
        assert_eq!(here(), (want, 4.0, "app".to_string()), "{case}");
        if case == "conflict" {
            continue;
        }
        put(&st, title(&st, n).id, "progress", json!({"progress": 8})).await;
        sent(&st).await;
        assert_eq!((list.get(n, "score"), list.get(n, "advancedScores")["Story"].clone()), (json!(want), json!(4.0)), "{case}");
        sync::pull(&st).await.unwrap();
        assert_eq!(here(), (want, 4.0, "app".to_string()), "{case}");
    }
}

/// Sync starting over, as after another account: the same criteria with
/// another overall are asked about, unless the overall is only rounded.
#[tokio::test]
async fn an_overall_set_apart_is_asked_about_when_sync_starts_over() {
    for (there, asked) in [(9.0, 1), (4.1, 0), (0.0, 0)] {
        let (list, st) = app([1]).await;
        put(&st, title(&st, 1).id, "rating", scores(4.0)).await;
        sent(&st).await;
        st.db.save_auth("test-token", None, 2, "another", Some("POINT_10_DECIMAL")).unwrap();
        list.edit(1, json!({"score": there}));
        assert_eq!(title(&st, 1).last_synced_at, None);
        assert_eq!(sync::pull(&st).await.unwrap()["conflicts"].as_array().unwrap().len(), asked, "{there}");
        assert_eq!(title(&st, 1).rating.unwrap().overall, 4.0);
        assert_eq!(list.get(1, "score"), json!(there));
    }
}

/// A title whose overall came in as the mean of AniList's criteria, as from a
/// version before a Pull kept AniList's own: 4 here, `there` on AniList.
async fn came_in_wrong(there: f64) -> (List, Shared, i64) {
    let (list, st) = app([1]).await;
    let id = title(&st, 1).id;
    list.edit(1, json!({"score": 4.0, "advancedScores": [4.0, 4.0, 4.0, 4.0, 4.0]}));
    sync::pull(&st).await.unwrap();
    let at = list.get(1, "updatedAt");
    list.edit(1, json!({"score": there}));
    list.entries.lock().unwrap().get_mut(&1).unwrap()["updatedAt"] = at;
    (list, st, id)
}

fn asked(st: &Shared) -> Option<(f64, f64, f64)> {
    let m = title(st, 1);
    m.score_check.map(|q| (q.here, q.anilist, m.rating.unwrap().overall))
}

async fn settle(st: &Shared, id: i64, shown: f64, winner: &str) -> Value {
    let (code, b) = call(st, "POST", "/sync/scores", json!({"titles": [{"id": id, "anilist": shown}], "winner": winner})).await;
    assert_eq!(code, 200, "{b}");
    b
}

#[tokio::test]
async fn a_score_that_came_in_wrong_is_asked_about_and_settled_either_way() {
    for winner in ["anilist", "local"] {
        let (list, st, id) = came_in_wrong(9.0).await;
        sync::pull(&st).await.unwrap();
        assert_eq!(asked(&st), Some((4.0, 9.0, 4.0)), "nothing changed by itself");
        // Until it's answered, no edit sends the 4, and no Pull takes the 9.
        put(&st, id, "progress", json!({"progress": 5})).await;
        sent(&st).await;
        assert_eq!((list.get(1, "progress"), list.get(1, "score")), (json!(5), json!(9.0)));
        list.edit(1, json!({"progress": 6}));
        sync::pull(&st).await.unwrap();
        assert_eq!((title(&st, 1).progress, asked(&st)), (6, Some((4.0, 9.0, 4.0))));

        // Another score than the one that was shown settles nothing.
        assert_eq!(settle(&st, id, 8.0, winner).await["changed"], json!([]));
        let rated_at = title(&st, 1).rating.unwrap().updated_at;
        let got = settle(&st, id, 9.0, winner).await;
        assert_eq!(got["changed"], json!([id]));
        sent(&st).await;
        let want = if winner == "anilist" { 9.0 } else { 4.0 };
        let now = |st: &Shared| {
            let r = title(st, 1).rating.unwrap();
            (r.overall, r.story, title(st, 1).score_check.is_some())
        };
        assert_eq!((now(&st), list.get(1, "score")), ((want, 4.0, false), json!(want)));
        sync::pull(&st).await.unwrap();
        assert_eq!(now(&st), (want, 4.0, false), "not asked again");

        assert_eq!(title(&st, 1).rating.unwrap().updated_at, rated_at, "no new rating");
        let edit = edits(&st).await[0].clone();
        assert_eq!((&edit["action"], &edit["id"]), (&json!("score_check"), &got["edit"]));
        for _ in 0..2 {
            revert(&st, &edit, "undo").await;
            sent(&st).await;
            assert_eq!((asked(&st), list.get(1, "score")), (Some((4.0, 9.0, 4.0)), json!(9.0)), "{winner}: as before the answer");
            sync::pull(&st).await.unwrap();
            assert_eq!(asked(&st), Some((4.0, 9.0, 4.0)), "{winner}");
            revert(&st, &edit, "redo").await;
            sent(&st).await;
            assert_eq!((now(&st), list.get(1, "score")), ((want, 4.0, false), json!(want)), "{winner}");
        }
        assert!(!title(&st, 1).pending_conflict);
    }
}

/// Rating the title answers it, also with the scores it has, and Undo asks again.
#[tokio::test]
async fn a_new_rating_settles_a_score_to_check() {
    for v in [4.0, 7.0] {
        let (list, st, id) = came_in_wrong(9.0).await;
        sync::pull(&st).await.unwrap();
        put(&st, id, "rating", scores(v)).await;
        sent(&st).await;
        assert_eq!((asked(&st), list.get(1, "score")), (None, json!(v)));
        let edit = undo(&st).await;
        sent(&st).await;
        assert_eq!((asked(&st), list.get(1, "score")), (Some((4.0, 9.0, 4.0)), json!(9.0)), "{v}: {edit}");
    }
}

#[tokio::test]
async fn a_score_to_check_follows_what_anilist_has() {
    let (list, st, id) = came_in_wrong(9.0).await;
    sync::pull(&st).await.unwrap();
    // A new score set there is an answer too.
    list.edit(1, json!({"score": 8.0}));
    sync::pull(&st).await.unwrap();
    assert_eq!((title(&st, 1).rating.unwrap().overall, asked(&st)), (8.0, None));
    // Another account has nothing to do with it.
    let (_list, st2, _) = came_in_wrong(9.0).await;
    sync::pull(&st2).await.unwrap();
    assert!(asked(&st2).is_some());
    st2.db.save_auth("test-token", None, 2, "another", Some("POINT_10_DECIMAL")).unwrap();
    assert_eq!(asked(&st2), None);
    assert!(st.db.delete_media(id).unwrap());
}

/// Scores that differ for another reason aren't listed.
#[tokio::test]
async fn only_scores_that_came_in_wrong_are_asked_about() {
    // Off by rounding.
    let (_list, st, _) = came_in_wrong(4.1).await;
    sync::pull(&st).await.unwrap();
    assert_eq!(asked(&st), None);
    // Rated here.
    let (list, st) = app([1]).await;
    put(&st, title(&st, 1).id, "rating", scores(4.0)).await;
    sent(&st).await;
    let at = list.get(1, "updatedAt");
    list.edit(1, json!({"score": 9.0}));
    list.entries.lock().unwrap().get_mut(&1).unwrap()["updatedAt"] = at;
    sync::pull(&st).await.unwrap();
    assert_eq!(asked(&st), None);
    // A change here that AniList doesn't have yet.
    let (list, st, id) = came_in_wrong(9.0).await;
    *list.down.lock().unwrap() = true;
    put(&st, id, "progress", json!({"progress": 5})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    *list.down.lock().unwrap() = false;
    sync::pull(&st).await.unwrap();
    assert_eq!(asked(&st), None);
}

/// An open question from before AniList's overall was kept still has an answer.
#[test]
fn a_question_from_an_older_library_still_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("library.db");
    let s = |v: f64| Scores { story: v, characters: v, animation: v, audio: v, enjoyment: v };
    let id = {
        let db = Db::open(&path).unwrap();
        let id = db.insert_or_update_media(&MediaFields { anilist_id: 1, media_type: "anime".into(), title: Some("One".into()), ..Default::default() }, Some("completed")).unwrap();
        db.upsert_rating(id, &s(7.0)).unwrap();
        db.save_criteria_conflict(id, &s(4.0), Some(9.0)).unwrap();
        id
    };
    rusqlite::Connection::open(&path).unwrap().execute_batch("ALTER TABLE criteria_conflict DROP COLUMN overall; PRAGMA user_version = 14;").unwrap();
    let db = Db::open(&path).unwrap();
    assert_eq!(db.list_backups().unwrap().len(), 1);
    assert_eq!(db.get_criteria_conflicts().unwrap()[0].get("overall"), None);
    assert!(db.take_criteria_conflict(id).unwrap());
    assert_eq!(db.get_media_by_id(id).unwrap().unwrap().rating.unwrap().overall, 4.0);
}
