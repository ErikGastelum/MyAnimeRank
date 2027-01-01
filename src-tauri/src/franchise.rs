//! Franchise view (backlog idea 16, PRD 4.24) and adaptation face-off
//! (backlog idea 10, PRD 4.25).
//!
//! Both read the franchise Rate Series already walks (FR-44, FR-69): the
//! chain, its side entries, and the other media type's entries one
//! ADAPTATION or SOURCE edge away. Everything here is a pure function over
//! that walk and your library rows; nothing is stored, and nothing changes a
//! score. The franchise ranks one media type only, and a face-off only puts
//! an anime beside a manga to look at: anime and manga never anchor against
//! each other (PRD section 3).

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::anilist::Series;
use crate::db::{round1, Media, Rating};

/// FR-157: the criteria an anime and a manga both have, in stepper order.
/// Animation and Art are different things, and manga have no Audio.
pub const SHARED_CRITERIA: [&str; 3] = ["story", "characters", "enjoyment"];

/// FR-158: under this gap in shared average, a face-off is a draw.
pub const DRAW_MARGIN: f64 = 0.25;

fn rating_json(r: &Rating) -> Value {
    json!({
        "story": r.story, "characters": r.characters, "animation": r.animation,
        "audio": r.audio, "enjoyment": r.enjoyment, "overall": r.overall, "source": r.source,
    })
}

/// A walked entry with your library state on it.
pub(crate) fn with_library(mut entry: Value, row: Option<&Media>) -> Value {
    entry["media_id"] = json!(row.map(|m| m.id));
    entry["in_library"] = json!(row.is_some());
    entry["status"] = json!(row.map(|m| m.status.clone()));
    entry["rating"] = row.and_then(|m| m.rating.as_ref()).map(rating_json).unwrap_or(Value::Null);
    entry
}

/// The face-off between one anime and one manga. `criteria` is null unless
/// both have real criteria (FR-82: a score only copied from AniList's overall
/// has none to compare).
pub fn faceoff(anime: Option<&Rating>, manga: Option<&Rating>) -> Value {
    let (Some(a), Some(m)) = (anime.filter(|r| r.source == "app"), manga.filter(|r| r.source == "app")) else {
        return json!({"criteria": null, "anime_shared": null, "manga_shared": null, "winner": null});
    };
    let criteria: Vec<Value> = SHARED_CRITERIA
        .iter()
        .map(|c| {
            let (av, mv) = (a.criterion(c).unwrap_or(0.0), m.criterion(c).unwrap_or(0.0));
            json!({"criterion": c, "anime": av, "manga": mv, "diff": round1(av - mv)})
        })
        .collect();
    let shared = |r: &Rating| SHARED_CRITERIA.iter().map(|c| r.criterion(c).unwrap_or(0.0)).sum::<f64>() / SHARED_CRITERIA.len() as f64;
    let (a_avg, m_avg) = (shared(a), shared(m));
    let winner = if (a_avg - m_avg).abs() < DRAW_MARGIN {
        "draw"
    } else if a_avg > m_avg {
        "anime"
    } else {
        "manga"
    };
    json!({
        "criteria": criteria,
        "anime_shared": round1(a_avg),
        "manga_shared": round1(m_avg),
        "winner": winner,
    })
}

/// GET /media/{id}/franchise's body. `rows` holds your library rows by
/// AniList id, for every id the walk reached that you have.
pub fn build(media_type: &str, anilist_id: i64, series: Series, rows: &HashMap<i64, Media>) -> Value {
    let row = |e: &Value| e["anilist_id"].as_i64().and_then(|id| rows.get(&id));
    // FR-153: the chain first, then the side entries, each in release order;
    // that order is also the tie-break for equal overalls.
    let mut members: Vec<Value> = series
        .entries
        .iter()
        .map(|e| ("main", e))
        .chain(series.side_entries.iter().map(|e| ("side", e)))
        .map(|(part, e)| {
            let mut out = with_library(e.clone(), row(e));
            out["part"] = json!(part);
            out
        })
        .collect();
    let overall = |e: &Value| e["rating"]["overall"].as_f64();
    let mut order: Vec<usize> = (0..members.len()).collect();
    // Stable, so equal overalls keep release order.
    order.sort_by(|&a, &b| match (overall(&members[a]), overall(&members[b])) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    let mut rank = 0;
    for &i in &order {
        if overall(&members[i]).is_some() {
            rank += 1;
            members[i]["rank"] = json!(rank);
        } else {
            members[i]["rank"] = Value::Null;
        }
    }
    let entries: Vec<Value> = order.into_iter().map(|i| members[i].clone()).collect();

    let adaptations: Vec<Value> = series.adaptations.iter().map(|e| with_library(e.clone(), row(e))).collect();

    // FR-157: one face-off per edge, anime on the left whichever side the
    // franchise is.
    let rating = |id: i64| rows.get(&id).and_then(|m| m.rating.as_ref());
    let pos = |list: &[Value], id: i64| list.iter().position(|e| e["anilist_id"] == id).unwrap_or(usize::MAX);
    let mut links = series.adaptation_links.clone();
    links.sort_by_key(|&(member, other)| (pos(&series.entries, member), pos(&series.adaptations, other)));
    let faceoffs: Vec<Value> = links
        .iter()
        .map(|&(member, other)| {
            let (anime, manga) = if media_type == "anime" { (member, other) } else { (other, member) };
            let mut f = faceoff(rating(anime), rating(manga));
            f["anime_anilist_id"] = json!(anime);
            f["manga_anilist_id"] = json!(manga);
            f
        })
        .collect();

    json!({
        "media_type": media_type,
        "anilist_id": anilist_id,
        "entries": entries,
        "adaptations": adaptations,
        "faceoffs": faceoffs,
        "partial": series.error.is_some(),
        "error": series.error,
    })
}
