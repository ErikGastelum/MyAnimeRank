//! Watch order (PRD 4.67): a series in the order to watch or read it, and
//! which title is next for you.
//!
//! AniList has no watch order, so this one is worked out: the chain and side
//! entries the franchise view walks (franchise.rs), by release date. Pure
//! functions over that walk and your library rows; nothing is stored.

use std::collections::HashMap;

use chrono::NaiveDate;
use serde_json::{json, Value};

use crate::anilist::{series_order, Series};
use crate::db::Media;
use crate::franchise::with_library;

const SEEN: [&str; 3] = ["completed", "rewatching", "rereading"];
const IN_PROGRESS: [&str; 2] = ["watching", "reading"];
/// Formats too small to hold up the series: one you passed over isn't next.
const MINOR: [&str; 3] = ["OVA", "SPECIAL", "ONE_SHOT"];
/// Formats a series of its own comes in, as opposed to a film or an OVA that
/// belongs to one.
const SERIES: [&str; 5] = ["TV", "TV_SHORT", "ONA", "MANGA", "NOVEL"];

fn text<'a>(e: &'a Value, key: &str) -> &'a str {
    e[key].as_str().unwrap_or_default()
}

fn id_of(e: &Value) -> i64 {
    e["anilist_id"].as_i64().unwrap_or_default()
}

/// FR-396: the title whose series to show instead, when `series` is only a
/// film, OVA or special beside one: AniList links those to their series by
/// PARENT alone.
pub fn parent(series: &Series) -> Option<i64> {
    if series.entries.iter().any(|e| SERIES.contains(&text(e, "format"))) {
        return None;
    }
    let is_parent = |e: &&Value| series.relations.get(&id_of(e)).is_some_and(|r| r.contains("PARENT"));
    series.side_entries.iter().find(is_parent).map(id_of)
}

/// FR-395: what an entry is to the series. A chain entry is part of it unless
/// AniList calls it a summary of another; of several relations beside the
/// chain, the one that says most about whether to watch it counts.
fn role(series: &Series, id: i64, in_chain: bool) -> &'static str {
    let is = |relation: &str| series.relations.get(&id).is_some_and(|r| r.contains(relation));
    if is("SUMMARY") {
        "recap"
    } else if in_chain {
        "main"
    } else if is("SIDE_STORY") {
        "optional"
    } else if is("PARENT") {
        "main_series"
    } else if is("SPIN_OFF") {
        "spin_off"
    } else {
        "other_version"
    }
}

/// The `watch_order` of GET /media/{id}/franchise: every entry in release
/// order with its role, and what's next. `opened` is the title it was asked for.
pub fn build(opened: i64, series: &Series, rows: &HashMap<i64, Media>) -> Value {
    let all = || series.entries.iter().map(|e| (true, e)).chain(series.side_entries.iter().map(|e| (false, e)));
    let adult = |e: &Value| e["is_adult"] == true;
    let opened_adult = all().any(|(_, e)| id_of(e) == opened && adult(e));
    let mut entries: Vec<Value> = all()
        .filter(|(_, e)| text(e, "format") != "MUSIC" || id_of(e) == opened)
        // An adult title shows when it's yours, or when you came from one.
        .filter(|(_, e)| !adult(e) || opened_adult || rows.contains_key(&id_of(e)))
        .map(|(in_chain, e)| {
            let mut out = with_library(e.clone(), rows.get(&id_of(e)));
            out["role"] = json!(role(series, id_of(e), in_chain));
            out
        })
        .collect();
    entries.sort_by_key(series_order);
    prequels_first(series, &mut entries);
    // FR-395: versions of the same part, among the entries of the series.
    let main: Vec<i64> = entries.iter().filter(|e| e["role"] == "main").map(id_of).collect();
    for e in &mut entries {
        let id = id_of(e);
        let versions: Vec<i64> = main.iter().copied().filter(|v| main.contains(&id) && series.versions.contains(&(id, *v))).collect();
        e["versions"] = json!(versions);
    }
    json!({ "next": next(series, &entries), "entries": entries })
}

/// FR-395: release order, except that a prequel goes before its sequel when
/// their dates don't tell them apart: within a month of each other, or not
/// known well enough. One made long after stays where it came out.
fn prequels_first(series: &Series, entries: &mut Vec<Value>) {
    // A loop of prequels would go round for ever.
    for _ in 0..entries.len() {
        let place = |id: i64| entries.iter().position(|e| id_of(e) == id);
        let wrong = series.sequels.iter().find_map(|&(before, after)| {
            let (b, a) = (place(before)?, place(after)?);
            (a < b && close(&entries[a], &entries[b])).then_some((a, b))
        });
        let Some((a, b)) = wrong else { return };
        entries[a..=b].rotate_right(1);
    }
}

fn close(a: &Value, b: &Value) -> bool {
    let part = |e: &Value, key: &str| e["start_date"][key].as_i64();
    let day = |e: &Value| NaiveDate::from_ymd_opt(part(e, "year")? as i32, part(e, "month")? as u32, part(e, "day")? as u32);
    match (day(a), day(b)) {
        (Some(x), Some(y)) => (x - y).num_days().abs() <= 31,
        _ => {
            part(a, "year") == part(b, "year")
                && (part(a, "month").is_none() || part(b, "month").is_none() || part(a, "month") == part(b, "month"))
        }
    }
}

/// FR-397: where you are. Null while part of the series couldn't be read,
/// since what's missing may come first.
fn next(series: &Series, entries: &[Value]) -> Value {
    if series.error.is_some() {
        return Value::Null;
    }
    let chain: Vec<&Value> = entries.iter().filter(|e| e["role"] == "main" && e["airing_status"] != "CANCELLED").collect();
    let status = |e: &Value, among: &[&str]| among.contains(&text(e, "status"));
    let found = |kind: &str, e: &Value, later: bool| json!({"kind": kind, "anilist_id": e["anilist_id"], "later_seen": later, "left": []});
    if let Some(e) = chain.iter().rev().find(|e| status(e, &IN_PROGRESS)) {
        return found("continue", e, false);
    }
    let seen: Vec<i64> = chain.iter().filter(|e| status(e, &SEEN)).map(|e| id_of(e)).collect();
    let last = chain.iter().rposition(|e| status(e, &SEEN));
    let only_minor = chain.iter().all(|e| MINOR.contains(&text(e, "format")));
    let mut waiting = None;
    for (i, e) in chain.iter().enumerate() {
        let passed = last.is_some_and(|l| i < l);
        let minor = MINOR.contains(&text(e, "format")) && !only_minor;
        if status(e, &SEEN) || covered(series, id_of(e), &seen) || (minor && (passed || last.is_none())) {
            continue;
        }
        if status(e, &["dropped"]) {
            if passed || minor {
                continue;
            }
            return found("dropped", e, false);
        }
        if e["airing_status"] == "NOT_YET_RELEASED" {
            waiting = waiting.or(Some(*e));
            continue;
        }
        return found(if last.is_none() { "start" } else { "next" }, e, passed);
    }
    // What's out and still unseen here was dropped or gone past.
    let left: Vec<i64> = chain
        .iter()
        .filter(|e| !status(e, &SEEN) && e["airing_status"] != "NOT_YET_RELEASED" && !covered(series, id_of(e), &seen))
        .map(|e| id_of(e))
        .collect();
    let mut out = match waiting {
        Some(e) => found("waiting", e, false),
        None if chain.is_empty() => return Value::Null,
        None => json!({"kind": "done", "anilist_id": null, "later_seen": false}),
    };
    out["left"] = json!(left);
    out
}

/// FR-398: whether you've seen another version of `id`, as a film of a season,
/// and nothing that follows needs this one: whatever does has another prequel
/// you've seen, or is a version of something you've seen itself.
fn covered(series: &Series, id: i64, seen: &[i64]) -> bool {
    let version_seen = |id: i64| seen.iter().any(|s| series.versions.contains(&(id, *s)));
    version_seen(id)
        && series
            .sequels
            .iter()
            .filter(|(from, _)| *from == id)
            .all(|(_, after)| version_seen(*after) || seen.contains(after) || seen.iter().any(|s| series.sequels.contains(&(*s, *after))))
}
