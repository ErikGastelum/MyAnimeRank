//! Predicted score (backlog idea 24): before you start a title, a guess at
//! the overall you'll give it, from three signals the library already
//! stores, each pulled toward your own average:
//!
//! - **Similar titles**: your overalls for the rated titles of the same
//!   media type that share the most genres, tags and studios with it.
//! - **Community**: AniList's average score, shifted by how far above or
//!   below the community you usually score.
//! - **Friends**: the scores of friends whose taste matches yours (FR-74),
//!   each shifted by how much harsher or kinder than you they score.
//!
//! Everything here is a pure function over rows `Db` already fetched; the
//! prediction that was shown before you started a title is kept in the
//! `prediction` table so you can see afterwards how close it got.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use serde_json::{json, Value};

use crate::db::{round1, Media, MediaFields};

/// Under this many rated titles of the same media type there's no
/// "your taste" to predict from yet.
pub const MIN_RATED: usize = 5;
/// A neighbour needs at least this similarity to count.
const MIN_SIMILARITY: f64 = 0.2;
/// At most this many similar titles feed the guess.
const MAX_NEIGHBOURS: usize = 8;
/// The calibration against the community needs this many titles with both
/// your score and AniList's average; below it the offset is taken as 0.
const MIN_COMMUNITY_PAIRS: usize = 5;
/// FR-74's own threshold: under this many shared titles a taste match is
/// noise, so that friend is left out.
pub const MIN_FRIEND_OVERLAP: usize = 5;
/// A friend's taste match must be above this to count at all; at 100 they
/// count fully.
const MIN_FRIEND_MATCH: f64 = 60.0;

/// How much each signal can weigh against your average (which always
/// weighs `BASELINE_WEIGHT`).
const BASELINE_WEIGHT: f64 = 0.5;
const SIMILAR_MAX_WEIGHT: f64 = 2.0;
const COMMUNITY_WEIGHT: f64 = 1.0;
const FRIENDS_MAX_WEIGHT: f64 = 2.0;

/// One friend who scored the title, and how their scores line up with yours
/// on the titles you both rated (same media type).
#[derive(Debug, Clone)]
pub struct FriendSignal {
    pub anilist_user_id: i64,
    pub name: String,
    pub avatar_url: Option<String>,
    /// Their score for the title, 1.0-10.0.
    pub score: f64,
    /// (yours, theirs) for every title you both scored.
    pub shared: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Prediction {
    /// 1.0-10.0, one decimal.
    pub predicted: f64,
    /// "low", "medium" or "high": how much real signal is behind it.
    pub confidence: &'static str,
    /// Your average overall for this media type: where the guess starts.
    pub your_average: f64,
    /// The signals that moved it, strongest first; each with its own
    /// estimate and its share of the final blend (0-1).
    pub signals: Vec<Value>,
}

/// Why there's no prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoPrediction {
    /// Fewer than MIN_RATED rated titles of this media type.
    TooFewRated,
}

/// How much each facet counts towards two titles being alike.
pub const GENRE_WEIGHT: f64 = 0.5;
pub const TAG_WEIGHT: f64 = 0.35;
pub const STUDIO_WEIGHT: f64 = 0.15;

fn set(xs: &[String]) -> HashSet<String> {
    xs.iter().map(|s| s.to_lowercase()).collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    inter / union
}

/// 0-1: how alike two titles are by genres (half), tags and studios. A
/// facet the target has nothing for is left out and the rest share its
/// weight, so a title with no tags yet is matched on genres and studios.
pub fn similarity(target: &MediaFields, other: &MediaFields) -> f64 {
    let facets = [
        (GENRE_WEIGHT, set(&target.genres), set(&other.genres)),
        (TAG_WEIGHT, set(&target.tags), set(&other.tags)),
        (STUDIO_WEIGHT, set(&target.producers), set(&other.producers)),
    ];
    let mut total = 0.0;
    let mut score = 0.0;
    for (w, t, o) in &facets {
        if t.is_empty() {
            continue;
        }
        total += w;
        score += w * jaccard(t, o);
    }
    if total == 0.0 { 0.0 } else { score / total }
}

/// FR-74's taste match, 0-100, and how much higher you score than them on
/// average; None under MIN_FRIEND_OVERLAP shared titles.
pub fn taste_match(shared: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = shared.len();
    if n < MIN_FRIEND_OVERLAP {
        return None;
    }
    let mean_gap = shared.iter().map(|(y, t)| round1(y - t).abs()).sum::<f64>() / n as f64;
    let skew = shared.iter().map(|(y, t)| y - t).sum::<f64>() / n as f64;
    Some(((100.0 * (1.0 - mean_gap / 9.0)).round(), skew))
}

fn title_row(m: &Media, sim: f64) -> Value {
    json!({
        "media_id": m.id, "anilist_id": m.fields.anilist_id, "title": m.fields.title,
        "title_english": m.fields.title_english, "cover_url": m.fields.cover_url,
        "overall": m.rating.as_ref().map(|r| r.overall), "similarity": (sim * 100.0).round() / 100.0,
    })
}

/// The guess for `target` from your rated titles (`library`: any media
/// type, any status; only rated ones of the target's type count, and never
/// the target itself) and the friends who scored it.
pub fn predict(target: &MediaFields, library: &[Media], friends: &[FriendSignal]) -> Result<Prediction, NoPrediction> {
    let rated: Vec<(&Media, f64)> = library
        .iter()
        .filter(|m| m.fields.media_type == target.media_type && m.fields.anilist_id != target.anilist_id)
        .filter_map(|m| Some((m, m.rating.as_ref()?.overall)))
        .collect();
    if rated.len() < MIN_RATED {
        return Err(NoPrediction::TooFewRated);
    }
    let mu = rated.iter().map(|(_, s)| s).sum::<f64>() / rated.len() as f64;

    // (kind, estimate, weight, detail)
    let mut parts: Vec<(&str, f64, f64, Value)> = vec![("baseline", mu, BASELINE_WEIGHT, json!({}))];

    // Similar titles.
    let mut neighbours: Vec<(&Media, f64, f64)> = rated
        .iter()
        .map(|(m, s)| (*m, *s, similarity(target, &m.fields)))
        .filter(|(_, _, sim)| *sim >= MIN_SIMILARITY)
        .collect();
    neighbours.sort_by(|a, b| b.2.total_cmp(&a.2).then(b.1.total_cmp(&a.1)).then(a.0.id.cmp(&b.0.id)));
    neighbours.truncate(MAX_NEIGHBOURS);
    if !neighbours.is_empty() {
        let wsum: f64 = neighbours.iter().map(|(_, _, sim)| sim * sim).sum();
        let est = neighbours.iter().map(|(_, s, sim)| s * sim * sim).sum::<f64>() / wsum;
        let strength = neighbours.iter().map(|(_, _, sim)| sim).sum::<f64>().min(3.0) / 3.0;
        let titles: Vec<Value> = neighbours.iter().take(3).map(|(m, _, sim)| title_row(m, *sim)).collect();
        parts.push(("similar", est, SIMILAR_MAX_WEIGHT * strength, json!({"titles": titles, "count": neighbours.len()})));
    }

    // Community, calibrated to how you score against it.
    if let Some(community) = target.avg_score.filter(|a| *a > 0.0) {
        let pairs: Vec<f64> = rated
            .iter()
            .filter_map(|(m, s)| m.fields.avg_score.filter(|a| *a > 0.0).map(|a| s - a))
            .collect();
        let offset = if pairs.len() >= MIN_COMMUNITY_PAIRS { pairs.iter().sum::<f64>() / pairs.len() as f64 } else { 0.0 };
        parts.push((
            "community",
            community + offset,
            COMMUNITY_WEIGHT,
            json!({"community": community, "offset": round1(offset), "calibrated_on": pairs.len()}),
        ));
    }

    // Friends whose taste matches yours.
    let mut used: Vec<(f64, f64, Value)> = friends
        .iter()
        .filter_map(|f| {
            let (matched, skew) = taste_match(&f.shared)?;
            if matched <= MIN_FRIEND_MATCH {
                return None;
            }
            let w = ((matched - MIN_FRIEND_MATCH) / (100.0 - MIN_FRIEND_MATCH)).powi(2);
            let est = f.score + skew;
            Some((w, est, json!({
                "anilist_user_id": f.anilist_user_id, "name": f.name, "avatar_url": f.avatar_url,
                "score": f.score, "taste_match": matched as i64, "adjusted": round1(est.clamp(1.0, 10.0)),
            })))
        })
        .collect();
    if !used.is_empty() {
        used.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.total_cmp(&a.1)));
        let wsum: f64 = used.iter().map(|u| u.0).sum();
        let est = used.iter().map(|u| u.0 * u.1).sum::<f64>() / wsum;
        let weight = (wsum * 1.5).min(FRIENDS_MAX_WEIGHT);
        parts.push(("friends", est, weight, json!({"friends": used.into_iter().map(|u| u.2).collect::<Vec<_>>()})));
    }

    let total: f64 = parts.iter().map(|p| p.2).sum();
    let blended = parts.iter().map(|p| p.1 * p.2).sum::<f64>() / total;
    let signal = total - BASELINE_WEIGHT;
    let confidence = if signal >= 3.0 {
        "high"
    } else if signal >= 1.5 {
        "medium"
    } else {
        "low"
    };
    parts.sort_by(|a, b| b.2.total_cmp(&a.2));
    let signals = parts
        .into_iter()
        .map(|(kind, est, w, mut detail)| {
            detail["kind"] = json!(kind);
            detail["estimate"] = json!(round1(est.clamp(1.0, 10.0)));
            detail["share"] = json!((w / total * 100.0).round() / 100.0);
            detail
        })
        .collect();
    Ok(Prediction { predicted: round1(blended.clamp(1.0, 10.0)), confidence, your_average: round1(mu), signals })
}

/// Statuses that mean you've started a title: the moment its prediction is
/// kept for the before/after comparison.
pub const STARTED: [&str; 7] = ["watching", "reading", "completed", "rewatching", "rereading", "paused", "dropped"];

/// How close the kept predictions got, over every title that has both a
/// kept prediction and a score given after it. `rows` is
/// (media, predicted, first score after the prediction).
pub fn accuracy(rows: &[(Media, f64, f64)]) -> Value {
    let n = rows.len();
    if n == 0 {
        return json!({"count": 0, "mean_error": null, "within_half": null, "within_one": null, "bias": null, "titles": []});
    }
    let errs: Vec<f64> = rows.iter().map(|(_, p, a)| round1(a - p)).collect();
    let mae = errs.iter().map(|e| e.abs()).sum::<f64>() / n as f64;
    let bias = errs.iter().sum::<f64>() / n as f64;
    let within = |d: f64| (errs.iter().filter(|e| e.abs() <= d + 1e-9).count() as f64 / n as f64 * 100.0).round() as i64;
    let mut titles: Vec<(f64, Value)> = rows
        .iter()
        .zip(&errs)
        .map(|((m, p, a), e)| {
            (e.abs(), json!({
                "media_id": m.id, "anilist_id": m.fields.anilist_id, "media_type": m.fields.media_type,
                "title": m.fields.title, "title_english": m.fields.title_english, "cover_url": m.fields.cover_url,
                "predicted": p, "actual": a, "diff": e,
            }))
        })
        .collect();
    // Biggest surprises first.
    titles.sort_by(|a, b| b.0.total_cmp(&a.0));
    json!({
        "count": n,
        "mean_error": round1(mae),
        "within_half": within(0.5),
        "within_one": within(1.0),
        "bias": round1(bias),
        "titles": titles.into_iter().take(10).map(|t| t.1).collect::<Vec<_>>(),
    })
}

/// (yours, theirs) for every title both of you scored: `yours` maps
/// anilist_id to your overall, `theirs` is a friend's (anilist_id, score).
pub fn shared_pairs(yours: &HashMap<i64, f64>, theirs: &[(i64, f64)]) -> Vec<(f64, f64)> {
    theirs.iter().filter_map(|(id, s)| Some((*yours.get(id)?, *s))).collect()
}
