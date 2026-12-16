//! Calibration (backlog ideas 11 and 12): the one-number calibration health
//! on Insights (FR-137, FR-138), and the cross-genre anchor fallback for the
//! rating stepper (FR-139, FR-140). Everything here is a pure function over
//! rows `Db` has already read; nothing touches the database or AniList.

use std::collections::HashSet;

use serde_json::{json, Value};

/// FR-137: under this many answered This or That? picks, agreement is noise.
pub const MIN_PICKS: i64 = 5;
/// FR-137: under this many re-scored titles, drift is noise.
pub const MIN_RESCORED: usize = 3;
/// FR-137: an average drift this big (in overall points) or more scores 0.
pub const DRIFT_FLOOR: f64 = 2.0;
/// FR-137: a title counts as "moved" when it sits this far from its first score.
pub const MOVED: f64 = 1.0;
/// FR-137: the weight of agreement when both parts are there; drift gets the rest.
pub const AGREEMENT_WEIGHT: f64 = 0.6;
/// FR-137: how many of the biggest moves the card lists.
pub const BIGGEST_MOVES: usize = 3;

/// FR-139: the stepper's "near" window around the score being placed.
pub const ANCHOR_NEAR: f64 = 1.5;
/// FR-139: fewer same-genre titles than this within ANCHOR_NEAR is too few.
pub const ANCHOR_SPARSE: usize = 3;

/// One rated title's overall when it was first scored and now (FR-96 history).
#[derive(Debug, Clone)]
pub struct Drift {
    pub media_id: i64,
    pub title: Option<String>,
    pub title_english: Option<String>,
    pub cover_url: Option<String>,
    pub first: f64,
    pub current: f64,
    /// Snapshots in score history; 1 means it was never re-scored.
    pub snapshots: i64,
}

fn round(x: f64, dp: i32) -> f64 {
    let f = 10f64.powi(dp);
    (x * f).round() / f
}

/// The words beside the number.
pub fn label(score: i64) -> &'static str {
    match score {
        90.. => "Very consistent",
        75..=89 => "Mostly consistent",
        60..=74 => "Some drift",
        _ => "Needs a recalibration",
    }
}

/// FR-137/FR-138: calibration health for one media type.
///
/// Two parts, each 0 to 1:
/// - agreement: the share of answered This or That? picks that matched your
///   scores (FR-94), once there are MIN_PICKS of them;
/// - stability: 1 - (average drift / DRIFT_FLOOR), floored at 0, where drift
///   is how far a re-scored title's overall now sits from its first score.
///   Only titles with at least two history snapshots count, once there are
///   MIN_RESCORED of them. A title never revisited says nothing about drift.
///
/// The health is their weighted mean (AGREEMENT_WEIGHT to agreement) as a
/// whole number 0 to 100, or just the part that is there. With neither, it is
/// null and `reason` says what's missing.
pub fn health(agreed: i64, total: i64, drift: &[Drift]) -> Value {
    let agreement = (total >= MIN_PICKS).then(|| agreed as f64 / total as f64);

    let rescored: Vec<&Drift> = drift.iter().filter(|d| d.snapshots >= 2).collect();
    let changes: Vec<f64> = rescored.iter().map(|d| (d.current - d.first).abs()).collect();
    let avg_drift = (!changes.is_empty()).then(|| changes.iter().sum::<f64>() / changes.len() as f64);
    let stability = (rescored.len() >= MIN_RESCORED)
        .then(|| avg_drift.map(|a| (1.0 - a / DRIFT_FLOOR).max(0.0)))
        .flatten();
    let moved = changes.iter().filter(|c| **c + 1e-9 >= MOVED).count();

    let blended = match (agreement, stability) {
        (Some(a), Some(s)) => Some(AGREEMENT_WEIGHT * a + (1.0 - AGREEMENT_WEIGHT) * s),
        (Some(a), None) => Some(a),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    };
    let score = blended.map(|b| (b * 100.0).round() as i64);

    let mut biggest: Vec<&Drift> = rescored.iter().copied().filter(|d| (d.current - d.first).abs() >= 0.05).collect();
    biggest.sort_by(|a, b| {
        (b.current - b.first).abs().total_cmp(&(a.current - a.first).abs()).then(a.media_id.cmp(&b.media_id))
    });
    let biggest: Vec<Value> = biggest
        .into_iter()
        .take(BIGGEST_MOVES)
        .map(|d| {
            json!({
                "media_id": d.media_id, "title": d.title, "title_english": d.title_english,
                "cover_url": d.cover_url, "first": d.first, "current": d.current,
                "delta": round(d.current - d.first, 2),
            })
        })
        .collect();

    json!({
        "score": score,
        "label": score.map(label),
        "reason": if score.is_none() { Some("not_enough_data") } else { None },
        "agreement": {
            "agreed": agreed, "total": total,
            "share": agreement.map(|a| round(a, 4)),
            "min_picks": MIN_PICKS,
        },
        "drift": {
            "rated": drift.len(),
            "rescored": rescored.len(),
            "moved": moved,
            "avg_change": avg_drift.map(|a| round(a, 2)),
            "stability": stability.map(|s| round(s, 4)),
            "min_rescored": MIN_RESCORED,
            "biggest": biggest,
        },
    })
}

fn score_of(a: &Value) -> f64 {
    a["score"].as_f64().unwrap_or(0.0)
}

/// FR-139: the cross-genre fallback. `genre` is the shared-genre anchor list
/// and `all` the same-media-type one (GET /media/{id}/anchors with scope genre
/// and all). When fewer than ANCHOR_SPARSE shared-genre titles sit within
/// ANCHOR_NEAR of `value`, the closest other-genre titles inside that window
/// are added, just enough to make ANCHOR_SPARSE near titles (ties: higher
/// score first, then lower id), each marked `"cross_genre": true`. Returns
/// the merged list, sorted by score high to low as the route always is, and
/// how many were added. Never adds anything when the genre list is enough.
pub fn anchor_fallback(genre: Vec<Value>, all: Vec<Value>, value: f64) -> (Vec<Value>, usize) {
    let near = |a: &Value| (score_of(a) - value).abs() <= ANCHOR_NEAR + 1e-9;
    let near_count = genre.iter().filter(|a| near(a)).count();
    if near_count >= ANCHOR_SPARSE {
        return (genre, 0);
    }
    let in_genre: HashSet<i64> = genre.iter().filter_map(|a| a["id"].as_i64()).collect();
    let mut others: Vec<Value> =
        all.into_iter().filter(|a| a["id"].as_i64().is_some_and(|id| !in_genre.contains(&id)) && near(a)).collect();
    others.sort_by(|a, b| {
        (score_of(a) - value)
            .abs()
            .total_cmp(&(score_of(b) - value).abs())
            .then(score_of(b).total_cmp(&score_of(a)))
            .then(a["id"].as_i64().cmp(&b["id"].as_i64()))
    });
    others.truncate(ANCHOR_SPARSE - near_count);
    let added = others.len();
    let mut merged = genre;
    for mut o in others {
        o["cross_genre"] = json!(true);
        merged.push(o);
    }
    merged.sort_by(|a, b| score_of(b).total_cmp(&score_of(a)));
    (merged, added)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(id: i64, first: f64, current: f64, snapshots: i64) -> Drift {
        Drift { media_id: id, title: Some(format!("T{id}")), title_english: None, cover_url: None, first, current, snapshots }
    }

    fn a(id: i64, score: f64) -> Value {
        json!({"id": id, "score": score})
    }

    #[test]
    fn no_data_means_no_number() {
        let h = health(2, 4, &[d(1, 7.0, 7.0, 1), d(2, 6.0, 8.0, 2)]);
        assert_eq!(h["score"], Value::Null);
        assert_eq!(h["reason"], "not_enough_data");
        assert_eq!(h["agreement"]["share"], Value::Null);
        assert_eq!(h["drift"]["rescored"], 1);
        assert_eq!(h["drift"]["stability"], Value::Null);
    }

    #[test]
    fn agreement_alone_is_the_number() {
        let h = health(8, 10, &[]);
        assert_eq!(h["score"], 80);
        assert_eq!(h["label"], "Mostly consistent");
    }

    #[test]
    fn drift_alone_ignores_titles_never_rescored() {
        // Three re-scored titles moved 0.5, 1.0 and 0 -> average 0.5 -> 75.
        let rows = [d(1, 7.0, 7.5, 2), d(2, 8.0, 7.0, 3), d(3, 6.0, 6.0, 2), d(4, 5.0, 5.0, 1)];
        let h = health(0, 0, &rows);
        assert_eq!(h["score"], 75);
        assert_eq!(h["drift"]["rated"], 4);
        assert_eq!(h["drift"]["rescored"], 3);
        assert_eq!(h["drift"]["moved"], 1);
        assert_eq!(h["drift"]["avg_change"], 0.5);
        // Biggest moves skip the unmoved one, largest first.
        let ids: Vec<i64> = h["drift"]["biggest"].as_array().unwrap().iter().map(|b| b["media_id"].as_i64().unwrap()).collect();
        assert_eq!(ids, vec![2, 1]);
        assert_eq!(h["drift"]["biggest"][0]["delta"], -1.0);
    }

    #[test]
    fn both_parts_blend_sixty_forty_and_drift_floors_at_zero() {
        let rows = [d(1, 3.0, 9.0, 2), d(2, 9.0, 3.0, 2), d(3, 5.0, 8.0, 2)];
        let h = health(9, 10, &rows);
        // stability 0 (average move 5.0 > 2.0), agreement 0.9 -> 54.
        assert_eq!(h["drift"]["stability"], 0.0);
        assert_eq!(h["score"], 54);
        assert_eq!(h["label"], "Needs a recalibration");
        assert_eq!(health(10, 10, &[d(1, 7.0, 7.0, 2), d(2, 7.0, 7.0, 2), d(3, 7.0, 7.0, 2)])["score"], 100);
    }

    #[test]
    fn labels_have_their_cutoffs() {
        assert_eq!(label(100), "Very consistent");
        assert_eq!(label(90), "Very consistent");
        assert_eq!(label(89), "Mostly consistent");
        assert_eq!(label(75), "Mostly consistent");
        assert_eq!(label(74), "Some drift");
        assert_eq!(label(60), "Some drift");
        assert_eq!(label(59), "Needs a recalibration");
        assert_eq!(label(0), "Needs a recalibration");
    }

    #[test]
    fn fallback_does_nothing_when_the_genre_is_enough() {
        let genre = vec![a(1, 8.0), a(2, 7.0), a(3, 6.5)];
        let all = vec![a(1, 8.0), a(2, 7.0), a(3, 6.5), a(9, 7.5)];
        let (list, added) = anchor_fallback(genre.clone(), all, 7.5);
        assert_eq!((list, added), (genre, 0));
    }

    #[test]
    fn fallback_tops_up_with_the_closest_other_genres_inside_the_window() {
        // One same-genre title near 7.0 (7.5); 3.0 is far and doesn't count.
        let genre = vec![a(1, 7.5), a(2, 3.0)];
        let all = vec![a(1, 7.5), a(2, 3.0), a(10, 9.0), a(11, 6.5), a(12, 7.0), a(13, 8.5), a(14, 4.0)];
        let (list, added) = anchor_fallback(genre, all, 7.0);
        assert_eq!(added, 2);
        let ids: Vec<i64> = list.iter().map(|x| x["id"].as_i64().unwrap()).collect();
        // 12 (0.0 away) and 11 (0.5 away) beat 13 (1.5 away); 10 and 14 are outside.
        assert_eq!(ids, vec![1, 12, 11, 2]);
        assert_eq!(list[1]["cross_genre"], true);
        assert_eq!(list[2]["cross_genre"], true);
        assert_eq!(list[0].get("cross_genre"), None);
    }

    #[test]
    fn fallback_window_edge_counts_and_ties_go_to_the_higher_score() {
        let (list, added) = anchor_fallback(vec![], vec![a(5, 6.5), a(6, 8.5), a(7, 5.0), a(8, 9.0)], 7.5);
        // 6.5 and 8.5 are both 1.0 away (8.5 first); 9.0 is exactly 1.5 away and counts; 5.0 is 2.5 away.
        assert_eq!(added, 3);
        let ids: Vec<i64> = list.iter().map(|x| x["id"].as_i64().unwrap()).collect();
        assert_eq!(ids, vec![8, 6, 5]);
    }

    #[test]
    fn fallback_with_nothing_near_adds_nothing() {
        let (list, added) = anchor_fallback(vec![a(1, 2.0)], vec![a(1, 2.0), a(2, 9.5)], 6.0);
        assert_eq!(added, 0);
        assert_eq!(list.len(), 1);
    }
}
