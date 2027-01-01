//! Undo history (PRD 4.53, backlog idea 68): a log of the changes you made to
//! your titles, each of which can be taken back, and put back again.
//!
//! Every write that is an edit of yours reads the title before (`state`) and
//! logs what differs after (`record`), in its own transaction. One action is
//! one `edit`, however many titles it changed. What a Pull or a check brings
//! in from AniList isn't logged; picking AniList's side of a conflict is.
//!
//! An undo writes the old values as an edit made now, so it goes to AniList
//! through the same queue and the same look at the entry first (FR-58) as any
//! other. It never goes over something newer: a title is only changed while
//! everything the edit wrote is still as the edit left it.
//!
//! An edit belongs to the AniList account the library synced with when it was
//! made (`db::OWN`), also when that was signed out at the time. Under another
//! account it's neither listed nor undone: it would put one person's old
//! values on another's list. It's back when its own account is.

use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::db::{now_iso, ts_after, Db, DbResult, HistoryCause, ScoreCheck, OWN};

/// How long a change stays in the log.
pub const KEPT_DAYS: i64 = 90;
/// Starting a rewatch from a title's page is two requests, the status and then
/// progress 0. Within this time they're one change.
const REWATCH_START: Duration = Duration::seconds(10);

/// Everything about a title an edit can change, by name.
pub type State = Map<String, Value>;

/// None when there is no such title. An unrated title can have a score history
/// (`Db::take_anilist_side`); `HISTORY` says how far it goes, for `record`.
pub fn state(conn: &Connection, media_id: i64) -> DbResult<Option<State>> {
    let row = conn
        .query_row(
            "SELECT status, progress, repeat_count, started_at, completed_at, notes FROM media WHERE id = ?",
            [media_id],
            |r| {
                Ok(json!({
                    "status": r.get::<_, String>(0)?,
                    "progress": r.get::<_, i64>(1)?,
                    "repeat_count": r.get::<_, i64>(2)?,
                    "started_at": r.get::<_, Option<String>>(3)?,
                    "completed_at": r.get::<_, Option<String>>(4)?,
                    "notes": r.get::<_, String>(5)?,
                }))
            },
        )
        .optional()?;
    let Some(Value::Object(mut state)) = row else { return Ok(None) };
    let rating = Db::rating_for(conn, media_id)?.map(|r| {
        json!({
            "story": r.story, "characters": r.characters, "animation": r.animation, "audio": r.audio,
            "enjoyment": r.enjoyment, "overall": r.overall, "source": r.source, "rated_at": r.updated_at,
        })
    });
    if let Some(mut rating) = rating {
        // Which score history entry it is, and the rewatch it was made after.
        let made = conn
            .query_row("SELECT id, repeat_count FROM rating_history WHERE media_id = ? ORDER BY id DESC LIMIT 1", [media_id], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .optional()?;
        rating["history_id"] = json!(made.map(|m| m.0));
        rating["rated_repeat"] = json!(made.map(|m| m.1));
        state.insert("rating".into(), rating);
    } else {
        state.insert("rating".into(), Value::Null);
        state.insert(HISTORY.into(), json!(last_history(conn, media_id)?));
    }
    let mut stmt = conn.prepare_cached("SELECT number, started_at, finished_at FROM rewatch WHERE media_id = ? ORDER BY number")?;
    let rewatches = stmt
        .query_map([media_id], |r| Ok(json!([r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?])))?
        .collect::<DbResult<Vec<Value>>>()?;
    state.insert("rewatches".into(), Value::Array(rewatches));
    let asked = crate::db::score_check(conn, media_id)?;
    state.insert(SCORE_CHECK.into(), json!(asked));
    Ok(Some(state))
}

/// Not a field: in the state of an unrated title, and then in the rating it
/// got, the newest score history entry from before that.
const HISTORY: &str = "history_before";

/// In the state of a title, which of two overalls is right while that's asked
/// (`db::score_check`).
const SCORE_CHECK: &str = "score_check";

fn last_history(conn: &Connection, media_id: i64) -> DbResult<Option<i64>> {
    conn.query_row("SELECT MAX(id) FROM rating_history WHERE media_id = ?", [media_id], |r| r.get(0))
}

/// Whether two values of a field are the same. For a rating that's the scores:
/// when they were given isn't a change of its own.
fn same(a: &Value, b: &Value) -> bool {
    match (a.as_object(), b.as_object()) {
        (Some(a), Some(b)) => a.iter().all(|(k, v)| matches!(k.as_str(), "rated_at" | "history_id" | "rated_repeat" | HISTORY) || b.get(k) == Some(v)),
        _ => a == b,
    }
}

/// Logs what an edit did to a title, given how it was `before`: nothing when
/// it's the same now, or was only just added. `edit` is the log entry the
/// action already has, for one that changes several titles; the first of them
/// makes it. Call it in the transaction that made the change, after it.
pub fn record(conn: &Connection, action: &str, media_id: i64, before: Option<State>, edit: &mut Option<i64>) -> DbResult<()> {
    let (Some(mut before), Some(mut after)) = (before, state(conn, media_id)?) else { return Ok(()) };
    after.remove(HISTORY);
    if let (Some(kept), Some(Value::Object(rating))) = (before.remove(HISTORY), after.get_mut("rating")) {
        rating.insert(HISTORY.into(), kept);
    }
    let (before, after): (State, State) = {
        let moved: Vec<&String> = after.keys().filter(|k| !same(&before[*k], &after[*k])).collect();
        let only = |s: &State| moved.iter().map(|k| (k.to_string(), s[*k].clone())).collect();
        (only(&before), only(&after))
    };
    if after.is_empty() {
        return Ok(());
    }
    if edit.is_none() && action == "progress" && joins_rewatch(conn, media_id, &before, &after)? {
        return Ok(());
    }
    let id = match *edit {
        Some(id) => id,
        None => {
            prune(conn)?;
            conn.execute(&format!("INSERT INTO edit (action, created_at, account) VALUES (?, ?, {OWN})"), params![action, now_iso()])?;
            *edit.insert(conn.last_insert_rowid())
        }
    };
    conn.execute(
        "INSERT INTO edit_title (edit_id, media_id, before, after, active_before) SELECT ?1, id, ?3, ?4, active_at FROM media WHERE id = ?2",
        params![id, media_id, text(&before), text(&after)],
    )?;
    if is_activity(&after) {
        conn.execute("UPDATE media SET active_at = (SELECT created_at FROM edit WHERE id = ?) WHERE id = ?", [id, media_id])?;
    }
    Ok(())
}

/// Whether a change says you're watching or reading it (stalled.rs).
fn is_activity(changed: &State) -> bool {
    changed.contains_key("progress") || changed.contains_key("status")
}

/// An undone change wasn't watching: a stalled show is stalled again, unless
/// something else happened to it since. Put back, it counts as of when it was
/// made. Later changes to the title, which can be undone after this one, go
/// back to what is left without it, or with it again.
fn revert_activity(tx: &Connection, edit_id: i64, media_id: i64, redo: bool) -> DbResult<()> {
    let at = if redo { "MAX(COALESCE(m.active_at, ''), e.created_at)" } else { "t.active_before" };
    tx.execute(
        &format!(
            "UPDATE media SET active_at = COALESCE((SELECT {at} FROM edit_title t JOIN edit e ON e.id = t.edit_id JOIN media m ON m.id = t.media_id
                 WHERE t.edit_id = ?1 AND t.media_id = ?2 AND (?3 OR m.active_at <= e.created_at)), active_at) WHERE id = ?2"
        ),
        params![edit_id, media_id, redo],
    )?;
    let (to, which) = if redo { ("e.created_at", "<") } else { ("t.active_before", "=") };
    tx.execute(
        &format!(
            "UPDATE edit_title SET active_before = {to} FROM edit_title t JOIN edit e ON e.id = t.edit_id
             WHERE t.edit_id = ?1 AND t.media_id = ?2 AND t.active_before IS NOT NULL
               AND edit_title.media_id = ?2 AND edit_title.edit_id > ?1 AND edit_title.active_before {which} e.created_at"
        ),
        params![edit_id, media_id],
    )?;
    Ok(())
}

/// Puts progress going back to 0 with the start of the rewatch it belongs to.
fn joins_rewatch(conn: &Connection, media_id: i64, before: &State, after: &State) -> DbResult<bool> {
    if after.len() != 1 || after.get("progress") != Some(&json!(0)) {
        return Ok(false);
    }
    let last = conn
        .query_row(
            &format!(
                "SELECT t.edit_id, e.created_at, t.before, t.after FROM edit_title t JOIN edit e ON e.id = t.edit_id
                 WHERE t.media_id = ? AND t.undone = 0 AND e.action = 'status' AND e.account IS {OWN} ORDER BY t.edit_id DESC LIMIT 1"
            ),
            [media_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, parse(r.get(2)?), parse(r.get(3)?))),
        )
        .optional()?;
    let Some((id, at, mut was, mut is)) = last else { return Ok(false) };
    let newest: i64 = conn.query_row("SELECT MAX(edit_id) FROM edit_title WHERE media_id = ?", [media_id], |r| r.get(0))?;
    let starts = matches!(is.get("status").and_then(Value::as_str), Some("rewatching" | "rereading"));
    if id != newest || !starts || is.contains_key("progress") || !ts_after(&at, &ago(REWATCH_START)) {
        return Ok(false);
    }
    was.insert("progress".into(), before["progress"].clone());
    is.insert("progress".into(), json!(0));
    conn.execute(
        "UPDATE edit_title SET before = ?, after = ? WHERE edit_id = ? AND media_id = ?",
        params![text(&was), text(&is), id, media_id],
    )?;
    Ok(true)
}

/// Drops what's older than `KEPT_DAYS`.
pub fn prune(conn: &Connection) -> DbResult<()> {
    conn.execute("DELETE FROM edit WHERE created_at < ?", [ago(Duration::days(KEPT_DAYS))])?;
    Ok(())
}

fn ago(d: Duration) -> String {
    (Utc::now() - d).to_rfc3339_opts(SecondsFormat::Micros, false)
}

fn text(s: &State) -> String {
    serde_json::to_string(s).unwrap_or_default()
}

fn parse(s: String) -> State {
    serde_json::from_str(&s).unwrap_or_default()
}

/// One title of an edit, with whether it can be taken back (or put back, when
/// it's undone already) right now.
struct Changed {
    edit_id: i64,
    media_id: i64,
    before: State,
    after: State,
    undone: bool,
    /// Why not, when it can't.
    blocked: Option<&'static str>,
    title: Value,
}

impl Changed {
    fn json(&self) -> Value {
        let mut v = self.title.clone();
        v["media_id"] = json!(self.media_id);
        v["before"] = json!(self.before);
        v["after"] = json!(self.after);
        v["undone"] = json!(self.undone);
        v["blocked"] = json!(self.blocked);
        v
    }
}

/// Every title of an edit; none for another account's.
fn titles_of(conn: &Connection, edit_id: i64) -> DbResult<Vec<Changed>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT t.media_id, t.before, t.after, t.undone, m.anilist_id, m.media_type, m.title, m.title_english, m.cover_url
         FROM edit_title t JOIN media m ON m.id = t.media_id JOIN edit e ON e.id = t.edit_id
         WHERE t.edit_id = ? AND e.account IS {OWN} ORDER BY t.rowid",
    ))?;
    let mut titles = stmt
        .query_map([edit_id], |r| {
            Ok(Changed {
                edit_id,
                media_id: r.get(0)?,
                before: parse(r.get(1)?),
                after: parse(r.get(2)?),
                undone: r.get(3)?,
                blocked: None,
                title: json!({
                    "anilist_id": r.get::<_, i64>(4)?, "media_type": r.get::<_, String>(5)?, "title": r.get::<_, Option<String>>(6)?,
                    "title_english": r.get::<_, Option<String>>(7)?, "cover_url": r.get::<_, Option<String>>(8)?,
                }),
            })
        })?
        .collect::<DbResult<Vec<_>>>()?;
    for t in &mut titles {
        t.blocked = blocked(conn, t)?;
    }
    Ok(titles)
}

/// Why a title of an edit can't be taken back (or put back) right now:
/// - `later`: a change further up the log wrote the same thing since, or
///   something that would be lost with it; that one has to be undone first.
/// - `earlier`: it builds on a change before it that is undone; that one has
///   to be put back first.
/// - `changed`: it's no longer what this edit left, by AniList or otherwise.
/// - `asked`: which scores to keep, yours or AniList's, is an open question.
fn blocked(conn: &Connection, t: &Changed) -> DbResult<Option<&'static str>> {
    let Some(now) = state(conn, t.media_id)? else { return Ok(Some("changed")) };
    let (left, to) = if t.undone { (&t.before, &t.after) } else { (&t.after, &t.before) };
    let mut keys: Vec<&str> = left.iter().filter(|(k, v)| !now.get(*k).is_some_and(|n| same(n, v))).map(|(k, _)| k.as_str()).collect();
    let mut stands = keys.is_empty();
    if stands && drops_rewatches(&now, to) {
        keys = vec!["rewatches", "repeat_count", "status"];
        stands = false;
    }
    if stands {
        keys = left.keys().map(String::as_str).collect();
    }
    // The newest later change of each of these that stands. It can only be
    // undone first while it still is what it left itself.
    let (mut newer, mut first) = (false, false);
    let mut open = keys.clone();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT t.after, e.account IS {OWN} FROM edit_title t JOIN edit e ON e.id = t.edit_id
         WHERE t.media_id = ? AND t.edit_id > ? AND t.undone = 0 ORDER BY t.edit_id DESC"
    ))?;
    let mut rows = stmt.query([t.media_id, t.edit_id])?;
    while let (false, Some(row)) = (open.is_empty() || first, rows.next()?) {
        // One made under another account can't be undone here first.
        let (after, own) = (parse(row.get(0)?), row.get::<_, bool>(1)?);
        open.retain(|k| {
            let Some(v) = after.get(*k) else { return true };
            newer = true;
            first |= own && now.get(*k).is_some_and(|n| same(n, v));
            false
        });
    }
    if first {
        return Ok(Some("later"));
    }
    if !stands || newer {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT t.after FROM edit_title t JOIN edit e ON e.id = t.edit_id
             WHERE t.media_id = ? AND t.edit_id < ? AND t.undone = 1 AND e.account IS {OWN}"
        ))?;
        let mut rows = stmt.query([t.media_id, t.edit_id])?;
        while let (true, Some(row)) = (t.undone, rows.next()?) {
            let after = parse(row.get(0)?);
            if keys.iter().any(|k| after.contains_key(*k)) {
                return Ok(Some("earlier"));
            }
        }
        return Ok(Some("changed"));
    }
    // Asking again is about the rating it was about.
    let about = to.get(SCORE_CHECK).filter(|q| q.is_object() && !left.contains_key("rating"));
    if about.is_some_and(|q| q["here"] != now["rating"]["overall"]) {
        return Ok(Some("changed"));
    }
    if left.contains_key("rating") {
        // Taking a first score back drops the score history since, which can
        // hold scores from AniList that no entry here knows of.
        let foreign = "SELECT 1 FROM rating_history WHERE media_id = ? AND id > ? AND id IS NOT ? AND cause IN ('pull', 'conflict') LIMIT 1";
        let (kept, own) = (left["rating"][HISTORY].as_i64().unwrap_or(0), left["rating"]["history_id"].as_i64());
        if to["rating"].is_null() && !t.undone && conn.query_row(foreign, params![t.media_id, kept, own], |_| Ok(())).optional()?.is_some() {
            return Ok(Some("changed"));
        }
        let asked = conn.query_row("SELECT 1 FROM criteria_conflict WHERE media_id = ?", [t.media_id], |_| Ok(())).optional()?;
        return Ok(asked.map(|_| "asked"));
    }
    Ok(None)
}

/// Whether going from `now` to `to` would drop the dates of a rewatch (see
/// `db::prune_rewatches`) without the edit saying so.
fn drops_rewatches(now: &State, to: &State) -> bool {
    let kept = |of: &dyn Fn(&str) -> Value| {
        of("repeat_count").as_i64().unwrap_or(0) + matches!(of("status").as_str(), Some("rewatching" | "rereading")) as i64
    };
    let had = kept(&|k| now[k].clone());
    let left = kept(&|k| to.get(k).unwrap_or(&now[k]).clone());
    let numbers = |log: &Value| log.as_array().into_iter().flatten().filter_map(|r| r[0].as_i64()).collect::<Vec<_>>();
    match to.get("rewatches") {
        Some(log) => numbers(log).into_iter().any(|n| n > left),
        None => numbers(&now["rewatches"]).into_iter().any(|n| n > left && n <= had),
    }
}

/// How many titles an entry in the list names; `Db::edit` has them all.
const LISTED_TITLES: usize = 3;

fn edit_json(id: i64, action: &str, at: &str, titles: &[Changed], listed: usize) -> Value {
    let count = |undone: bool| titles.iter().filter(|t| t.undone == undone && t.blocked.is_none()).count();
    json!({
        "id": id, "action": action, "created_at": at, "count": titles.len(),
        "undone": titles.iter().filter(|t| t.undone).count(),
        "can_undo": count(false), "can_redo": count(true),
        "titles": titles.iter().take(listed).map(Changed::json).collect::<Vec<_>>(),
    })
}

/// What `Db::revert_edit` did.
#[derive(Debug, Default, PartialEq)]
pub struct Reverted {
    pub changed: Vec<i64>,
    /// The changed ones AniList has to hear about, on the push queue already.
    /// Rewatch dates are only kept here.
    pub to_push: Vec<i64>,
    /// Title id and why it was left as it is (see `blocked`).
    pub skipped: Vec<(i64, &'static str)>,
}

impl Db {
    /// The log, newest first: `limit` entries older than `before`, and whether
    /// there are more.
    pub fn edits(&self, before: Option<i64>, limit: usize) -> DbResult<Value> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT id, action, created_at FROM edit e WHERE id < ? AND account IS {OWN} AND EXISTS (SELECT 1 FROM edit_title t WHERE t.edit_id = e.id)
             ORDER BY id DESC LIMIT ?",
        ))?;
        let mut rows = stmt
            .query_map(params![before.unwrap_or(i64::MAX), limit as i64 + 1], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })?
            .collect::<DbResult<Vec<_>>>()?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let edits = rows
            .iter()
            .map(|(id, action, at)| Ok(edit_json(*id, action, at, &titles_of(&conn, *id)?, LISTED_TITLES)))
            .collect::<DbResult<Vec<_>>>()?;
        Ok(json!({"edits": edits, "has_more": more}))
    }

    /// One entry with all its titles; None when it's gone.
    pub fn edit(&self, id: i64) -> DbResult<Option<Value>> {
        let conn = self.conn();
        let row = conn
            .query_row("SELECT action, created_at FROM edit WHERE id = ?", [id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .optional()?;
        let Some((action, at)) = row else { return Ok(None) };
        let titles = titles_of(&conn, id)?;
        Ok((!titles.is_empty()).then(|| edit_json(id, &action, &at, &titles, usize::MAX)))
    }

    /// Takes an edit back, or with `redo` puts it back, for `only` these of its
    /// titles or all of them. A title that can't be is left out and reported;
    /// the others change together or not at all. None when there's no such
    /// edit.
    pub fn revert_edit(&self, id: i64, redo: bool, only: Option<&[i64]>) -> DbResult<Option<Reverted>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let titles = titles_of(&tx, id)?;
        if titles.is_empty() {
            return Ok(None);
        }
        // Taking back "Use AniList's" on a title without a score here: AniList's
        // stays there, as with "Keep this app's". It was never this app's.
        let theirs = !redo && tx.query_row("SELECT action = 'conflict' FROM edit WHERE id = ?", [id], |r| r.get(0))?;
        let mut done = Reverted::default();
        let now = now_iso();
        for t in titles.iter().filter(|t| t.undone == redo && only.is_none_or(|ids| ids.contains(&t.media_id))) {
            if let Some(why) = t.blocked {
                done.skipped.push((t.media_id, why));
                continue;
            }
            let (to, left, side) = if redo { (&t.after, &t.before, "before") } else { (&t.before, &t.after, "after") };
            // The same scores can have been saved again since, which dates them
            // later: that date is what the way back leads to.
            if let Some(now) = state(&tx, t.media_id)?.filter(|_| left.contains_key("rating")) {
                let mut left = left.clone();
                let mut rating = now["rating"].clone();
                if let (Some(rating), Some(kept)) = (rating.as_object_mut(), left["rating"].get(HISTORY)) {
                    rating.insert(HISTORY.into(), kept.clone());
                }
                left.insert("rating".into(), rating);
                tx.execute(&format!("UPDATE edit_title SET {side} = ? WHERE edit_id = ? AND media_id = ?"), params![text(&left), id, t.media_id])?;
            }
            // A first score taken back takes the score history since with it:
            // the title wasn't rated, as far as your stats go. Putting back
            // that AniList had no score leaves it: those were real scores.
            if !redo && to.get("rating").is_some_and(Value::is_null) {
                let kept = left["rating"][HISTORY].as_i64().unwrap_or(0);
                tx.execute("DELETE FROM rating_history WHERE media_id = ? AND id > ?", [t.media_id, kept])?;
            }
            write(&tx, t.media_id, to, &now)?;
            if is_activity(to) {
                revert_activity(&tx, id, t.media_id, redo)?;
            }
            if theirs && to.get("rating").is_some_and(Value::is_null) {
                unmark_cleared(&tx, t.media_id)?;
            }
            tx.execute("UPDATE edit_title SET undone = ? WHERE edit_id = ? AND media_id = ?", params![!redo, id, t.media_id])?;
            done.changed.push(t.media_id);
            if to.keys().any(|k| k != "rewatches") {
                tx.execute("UPDATE media SET updated_at = ? WHERE id = ?", params![now, t.media_id])?;
                tx.execute("INSERT OR REPLACE INTO push_queue (media_id, queued_at) VALUES (?, ?)", params![t.media_id, now])?;
                done.to_push.push(t.media_id);
            }
        }
        tx.commit()?;
        Ok(Some(done))
    }

    // ------------------------------------------------ scores taken back ----

    /// When the scores this title had here were taken back, while AniList may
    /// still have them. None once it's rated again.
    pub fn rating_cleared_at(&self, media_id: i64) -> DbResult<Option<String>> {
        self.conn()
            .query_row(
                "SELECT cleared_at FROM rating_cleared c WHERE media_id = ?
                 AND NOT EXISTS (SELECT 1 FROM rating r WHERE r.media_id = c.media_id AND r.source = 'app')",
                [media_id],
                |r| r.get(0),
            )
            .optional()
    }

    /// AniList has let go of them too, unless they were taken back again since
    /// `cleared_at`.
    pub fn settle_cleared_rating(&self, media_id: i64, cleared_at: &str) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM criteria_synced WHERE media_id = ?", [media_id])?;
        tx.execute("DELETE FROM rating_cleared WHERE media_id = ? AND cleared_at = ?", params![media_id, cleared_at])?;
        tx.commit()
    }
}

/// Sets the parts of a title that `to` names.
fn write(tx: &Connection, media_id: i64, to: &State, now: &str) -> DbResult<()> {
    for (key, value) in to {
        match key.as_str() {
            "status" | "started_at" | "completed_at" | "notes" => {
                tx.execute(&format!("UPDATE media SET {key} = ? WHERE id = ?"), params![value.as_str(), media_id])?;
            }
            "progress" | "repeat_count" => {
                tx.execute(&format!("UPDATE media SET {key} = ? WHERE id = ?"), params![value.as_i64(), media_id])?;
            }
            "rewatches" => {
                tx.execute("DELETE FROM rewatch WHERE media_id = ?", [media_id])?;
                for r in value.as_array().into_iter().flatten() {
                    tx.execute(
                        "INSERT INTO rewatch (media_id, number, started_at, finished_at) VALUES (?, ?, ?, ?)",
                        params![media_id, r[0].as_i64(), r[1].as_str(), r[2].as_str()],
                    )?;
                }
            }
            "rating" => write_rating(tx, media_id, value, now)?,
            SCORE_CHECK => {}
            other => log::error!("undo history: nothing is called {other}"),
        }
    }
    // After the rating, as any new one settles it.
    if let Some(asked) = to.get(SCORE_CHECK) {
        crate::db::set_score_check(tx, media_id, asked["here"].as_f64().zip(asked["anilist"].as_f64()).map(|(here, anilist)| ScoreCheck { here, anilist }))?;
    }
    crate::db::prune_rewatches(tx, media_id)
}

/// Null takes the rating away. The log still has the scores.
fn write_rating(tx: &Connection, media_id: i64, r: &Value, now: &str) -> DbResult<()> {
    let was = Db::rating_for(tx, media_id)?;
    let was_app = was.as_ref().is_some_and(|r| r.source == "app");
    if r.is_null() {
        tx.execute("DELETE FROM rating WHERE media_id = ?", [media_id])?;
        return mark_cleared(tx, media_id, now);
    }
    let score = |k: &str| r[k].as_f64();
    let source = r["source"].as_str().unwrap_or("app");
    // The scores are as old as they were: Year in Review goes by that date.
    let rated_at = r["rated_at"].as_str().unwrap_or(now);
    tx.execute(
        "INSERT INTO rating (media_id, story, characters, animation, audio, enjoyment, overall, updated_at, source)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(media_id) DO UPDATE SET story = ?2, characters = ?3, animation = ?4, audio = ?5,
            enjoyment = ?6, overall = ?7, updated_at = ?8, source = ?9",
        params![media_id, score("story"), score("characters"), score("animation"), score("audio"), score("enjoyment"), score("overall"), rated_at, source],
    )?;
    follow_source(tx, media_id, was_app, source, now)?;
    let any = |sql: &str, id: i64| tx.query_row(sql, [id], |r| r.get::<_, i64>(0)).optional();
    let from = r["history_id"].as_i64().map(|id| any("SELECT id FROM rating_history WHERE id = ?", id)).transpose()?.flatten();
    // A first score put back is a first score again.
    let first = was.is_none() && from.is_none();
    let (cause, at) = if first { (HistoryCause::Rating, rated_at) } else { (HistoryCause::Undo, now) };
    crate::db::record_history(tx, media_id, cause, from, r["rated_repeat"].as_i64(), at)?;
    Ok(())
}

/// After a rating was put back to an earlier one. Criteria copied from
/// AniList's overall aren't real, so they're never sent; but the real ones
/// they replace may be on AniList, where the next Pull would find them.
pub fn follow_source(tx: &Connection, media_id: i64, was_app: bool, source: &str, now: &str) -> DbResult<()> {
    if source == "app" {
        unmark_cleared(tx, media_id)
    } else if was_app {
        mark_cleared(tx, media_id, now)
    } else {
        Ok(())
    }
}

fn mark_cleared(tx: &Connection, media_id: i64, now: &str) -> DbResult<()> {
    tx.execute("INSERT OR REPLACE INTO rating_cleared (media_id, cleared_at) VALUES (?, ?)", params![media_id, now])?;
    Ok(())
}

/// The title has a rating again that says it all.
pub fn unmark_cleared(tx: &Connection, media_id: i64) -> DbResult<()> {
    tx.execute("DELETE FROM rating_cleared WHERE media_id = ?", [media_id])?;
    Ok(())
}
