//! Taste leaderboard and friend recommendations (backlog ideas 30 and 26,
//! PRD 4.26): every friend ranked by how close their taste is to yours, and
//! one list of what your friends finished and loved that you haven't seen,
//! with the closer tastes counting for more.
//!
//! Everything here is a pure function over rows already stored: your library
//! and the friends' public lists (PRD 4.12). `Db::friend_circle` loads them;
//! nothing here touches the database or AniList, and nothing it computes is
//! ever written anywhere. Unlike Group consensus (4.20), which is about a
//! group you pick for one watch, this always covers every visible friend and
//! is about you alone.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::db::{round1, Friend, FriendEntry, Media, FINISHED, HIGHLY_RATED, MIN_OVERLAP_FOR_MATCH};

/// FR-163: a friend whose taste match is unknown (under 5 shared titles)
/// still counts, as much as a friend with a 50% match would.
pub const UNKNOWN_MATCH_WEIGHT: f64 = 0.25;
/// FR-163: your own average counts as this many extra votes, pulling every
/// fit toward it, the more so the less weight is behind a title.
pub const PRIOR_WEIGHT: f64 = 0.5;
/// FR-163: your average when you've rated nothing of that type yet.
const DEFAULT_PRIOR: f64 = 7.0;

/// FR-74 between your scores and one friend's list: (overlap, taste match
/// when overlap is 5 or more, skew = mean(yours - theirs) when overlap > 0).
pub fn taste_match(yours: &HashMap<i64, f64>, theirs: &[FriendEntry]) -> (usize, Option<i64>, Option<f64>) {
    let pairs: Vec<(f64, f64)> = theirs.iter().filter_map(|e| Some((*yours.get(&e.anilist_id)?, e.score?))).collect();
    let n = pairs.len();
    if n == 0 {
        return (0, None, None);
    }
    let mean_gap = pairs.iter().map(|(a, b)| round1(a - b).abs()).sum::<f64>() / n as f64;
    let skew = pairs.iter().map(|(a, b)| a - b).sum::<f64>() / n as f64;
    (n, (n >= MIN_OVERLAP_FOR_MATCH).then(|| (100.0 * (1.0 - mean_gap / 9.0)).round() as i64), Some(skew))
}

/// FR-163: how much one friend's word counts: their match squared, so a 90%
/// friend counts about twice a 65% one.
pub fn friend_weight(taste_match: Option<i64>) -> f64 {
    taste_match.map_or(UNKNOWN_MATCH_WEIGHT, |m| (m.clamp(0, 100) as f64 / 100.0).powi(2))
}

struct Rec {
    friend: usize,
    score: f64,
    adjusted: f64,
    weight: f64,
}

struct Candidate<'a> {
    entry: &'a FriendEntry,
    media_id: Option<i64>,
    planned: bool,
    recs: Vec<Rec>,
}

/// PRD 4.26 for one media type. `yours` is your library of that type,
/// `friends` every visible friend with their stored list of that type.
pub fn build(media_type: &str, yours: &[Media], friends: &[(Friend, Vec<FriendEntry>)]) -> Value {
    let your_scores: HashMap<i64, f64> =
        yours.iter().filter_map(|m| Some((m.fields.anilist_id, m.rating.as_ref()?.overall.clamp(1.0, 10.0)))).collect();
    let your_status: HashMap<i64, (&str, i64)> = yours.iter().map(|m| (m.fields.anilist_id, (m.status.as_str(), m.id))).collect();

    // FR-161: every friend whose list has been fetched at least once.
    let fetched: Vec<&(Friend, Vec<FriendEntry>)> = friends.iter().filter(|(f, _)| f.fetched_at.is_some()).collect();
    let matches: Vec<(usize, Option<i64>, Option<f64>)> = fetched.iter().map(|(_, list)| taste_match(&your_scores, list)).collect();

    let mut board: Vec<(i64, usize, &Friend, Value)> = Vec::new();
    let mut below = Vec::new();
    for (i, (f, list)) in fetched.iter().enumerate() {
        let (overlap, m, skew) = matches[i];
        let row = json!({
            "anilist_user_id": f.anilist_user_id, "name": f.name, "avatar_url": f.avatar_url,
            "fetched_at": f.fetched_at, "overlap": overlap, "taste_match": m,
            "skew": skew.map(|k| round1(k) + 0.0), "rated": list.iter().filter(|e| e.score.is_some()).count(),
        });
        match m {
            Some(m) => board.push((m, overlap, f, row)),
            None => below.push(row),
        }
    }
    // Closest taste first, then more shared titles behind it, then name.
    board.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(a.2.name.to_lowercase().cmp(&b.2.name.to_lowercase()))
            .then(a.2.anilist_user_id.cmp(&b.2.anilist_user_id))
    });
    let leaderboard: Vec<Value> = board
        .into_iter()
        .enumerate()
        .map(|(i, (.., mut row))| {
            row["rank"] = json!(i + 1);
            row
        })
        .collect();

    // FR-162: each friend's FR-77 "they've completed, you haven't" list,
    // merged into one.
    let mut candidates: HashMap<i64, Candidate> = HashMap::new();
    for (i, (_, list)) in fetched.iter().enumerate() {
        let (_, m, skew) = matches[i];
        for e in list {
            let Some(score) = e.score.filter(|s| *s >= HIGHLY_RATED) else { continue };
            let mine = your_status.get(&e.anilist_id);
            if !FINISHED.contains(&e.status.as_str()) || mine.is_some_and(|(s, _)| *s != "planning") {
                continue;
            }
            // FR-163: a friend with a known match is read on your scale (a
            // harsh friend's 8 is your 9); otherwise their score as given.
            let adjusted = match (m, skew) {
                (Some(_), Some(skew)) => (score + skew).clamp(1.0, 10.0),
                _ => score,
            };
            candidates
                .entry(e.anilist_id)
                .or_insert_with(|| Candidate { entry: e, media_id: mine.map(|m| m.1), planned: mine.is_some(), recs: Vec::new() })
                .recs
                .push(Rec { friend: i, score, adjusted, weight: friend_weight(m) });
        }
    }
    let rated: Vec<f64> = your_scores.values().copied().collect();
    let prior = if rated.is_empty() { DEFAULT_PRIOR } else { rated.iter().sum::<f64>() / rated.len() as f64 };
    let mut recs: Vec<(f64, usize, Option<i64>, i64, Value)> = candidates
        .into_iter()
        .map(|(id, mut c)| {
            let w: f64 = c.recs.iter().map(|r| r.weight).sum();
            let fit = (c.recs.iter().map(|r| r.weight * r.adjusted).sum::<f64>() + PRIOR_WEIGHT * prior) / (w + PRIOR_WEIGHT);
            // Who vouches for it: the closest taste first, then the higher score.
            c.recs.sort_by(|a, b| {
                b.weight.total_cmp(&a.weight).then(b.score.total_cmp(&a.score)).then(fetched[a.friend].0.name.cmp(&fetched[b.friend].0.name))
            });
            let e = c.entry;
            let row = json!({
                "anilist_id": id, "media_id": c.media_id, "media_type": media_type,
                "title": e.title, "title_english": e.title_english, "cover_url": e.cover_url,
                "fit": round1(fit.clamp(1.0, 10.0)), "planned": c.planned,
                "recommenders": c.recs.iter().map(|r| {
                    let f = &fetched[r.friend].0;
                    json!({"anilist_user_id": f.anilist_user_id, "name": f.name, "avatar_url": f.avatar_url,
                           "score": r.score, "taste_match": matches[r.friend].1})
                }).collect::<Vec<_>>(),
            });
            (fit, c.recs.len(), e.popularity, id, row)
        })
        .collect();
    // Best fit, then more friends behind it, then the more popular title
    // (unknown least), then id.
    recs.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)).then(a.3.cmp(&b.3)));

    json!({
        "media_type": media_type,
        "min_overlap": MIN_OVERLAP_FOR_MATCH,
        "your_rated": rated.len(),
        "your_average": (!rated.is_empty()).then(|| round1(prior)),
        "leaderboard": leaderboard,
        "below_threshold": below,
        // A private list that was never fetched isn't waiting on a fetch.
        "private": friends.iter().filter(|(f, _)| f.fetched_at.is_none() && f.list_status == "private").count(),
        "not_fetched": friends.iter().filter(|(f, _)| f.fetched_at.is_none() && f.list_status != "private").count(),
        "recs": recs.into_iter().map(|r| r.4).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: i64, score: Option<f64>) -> FriendEntry {
        FriendEntry {
            anilist_id: id,
            media_type: "anime".into(),
            status: "completed".into(),
            score,
            title: None,
            title_english: None,
            cover_url: None,
            genres: vec![],
            popularity: None,
            progress: None,
            criteria: None,
        }
    }

    #[test]
    fn taste_match_needs_five_shared_titles() {
        let yours: HashMap<i64, f64> = (1..=5).map(|i| (i, 8.0)).collect();
        let four: Vec<FriendEntry> = (1..=4).map(|i| entry(i, Some(7.0))).collect();
        assert_eq!(taste_match(&yours, &four), (4, None, Some(1.0)));
        let mut five = four.clone();
        five.push(entry(5, Some(7.0)));
        five.push(entry(6, Some(2.0))); // not yours: never counts
        five.push(entry(1, None)); // unscored: never counts
        // Mean gap 1: 100 × (1 − 1/9) = 88.9, rounded.
        assert_eq!(taste_match(&yours, &five), (5, Some(89), Some(1.0)));
    }

    #[test]
    fn closer_taste_counts_for_more() {
        assert_eq!(friend_weight(Some(100)), 1.0);
        assert!((friend_weight(Some(90)) - 0.81).abs() < 1e-9);
        assert_eq!(friend_weight(None), friend_weight(Some(50)));
    }
}
