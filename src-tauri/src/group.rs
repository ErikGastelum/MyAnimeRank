//! Group consensus (backlog idea 31, PRD 4.20): you and a few friends get one
//! combined ranking, the titles that split the group most, how well the group
//! agrees, and what none of you has seen yet that would suit all of you.
//!
//! Everything here is a pure function over rows already stored: your library
//! and the friends' public lists (PRD 4.12). `Db::group_consensus` loads them;
//! nothing here touches the database or AniList, and nothing it computes is
//! ever written anywhere.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::db::{round1, Friend, FriendEntry, Media};

/// FR-132: how many friends one group can hold (you come on top).
pub const MAX_FRIENDS: usize = 8;
/// FR-133: a title needs at least this many of the group's scores to rank.
pub const MIN_RATERS: usize = 2;
/// FR-133: how much a point of disagreement (standard deviation) costs.
pub const DISAGREEMENT_WEIGHT: f64 = 0.5;
/// FR-134: how many "splits the group" titles are listed.
pub const DIVISIVE_N: usize = 5;
/// FR-134: as FR-74, under this many shared titles a pair's match is noise.
pub const MIN_OVERLAP_FOR_MATCH: usize = 5;
/// FR-135: how many "new to all of you" picks are listed.
pub const WATCH_N: usize = 30;
/// FR-135: a member's genre lean needs this many rated titles in the genre.
pub const MIN_GENRE_TITLES: usize = 2;
/// FR-135: the group's genre lean moves a pick at most this far.
pub const MAX_LEAN: f64 = 1.5;
/// FR-135: the prior the outside friends' average is pulled toward counts as
/// this many extra scores.
const PRIOR_WEIGHT: f64 = 1.0;

/// What one title is, from whichever side knew it first (your library wins,
/// so it carries your media id and the community score).
struct Title {
    media_id: Option<i64>,
    title: Option<String>,
    title_english: Option<String>,
    cover_url: Option<String>,
    genres: Vec<String>,
    popularity: Option<i64>,
    /// AniList's average, 1-10; only titles in your library have it.
    community: Option<f64>,
}

/// One person in the group: their status and score per title.
struct Member {
    friend_id: Option<i64>,
    name: String,
    avatar_url: Option<String>,
    fetched_at: Option<String>,
    list: HashMap<i64, (String, Option<f64>)>,
}

impl Member {
    fn score(&self, id: i64) -> Option<f64> {
        self.list.get(&id).and_then(|(_, s)| *s)
    }

    /// FR-135: on their list with any status but Planning.
    fn has_seen(&self, id: i64) -> bool {
        self.list.get(&id).is_some_and(|(status, _)| status != "planning")
    }

    fn plans(&self, id: i64) -> bool {
        self.list.get(&id).is_some_and(|(status, _)| status == "planning")
    }

    fn rated(&self) -> impl Iterator<Item = (i64, f64)> + '_ {
        self.list.iter().filter_map(|(id, (_, s))| s.map(|s| (*id, s)))
    }
}

fn mean(xs: &[f64]) -> f64 {
    xs.iter().sum::<f64>() / xs.len() as f64
}

/// Population standard deviation.
fn std_dev(xs: &[f64]) -> f64 {
    let m = mean(xs);
    (xs.iter().map(|x| (x - m).powi(2)).sum::<f64>() / xs.len() as f64).sqrt()
}

/// FR-133: what a title needs to rank: 2 scores, or half the group when
/// that's more (rounded up).
pub fn min_raters(group_size: usize) -> usize {
    MIN_RATERS.max(group_size.div_ceil(2))
}

/// FR-133: the group's average, minus half a point per point of standard
/// deviation, so a title everyone likes beats one that splits the room.
pub fn consensus_score(scores: &[f64]) -> f64 {
    mean(scores) - DISAGREEMENT_WEIGHT * std_dev(scores)
}

/// FR-134: FR-74's taste match between two members, None under 5 shared.
fn pair_match(a: &Member, b: &Member) -> (usize, Option<i64>) {
    let gaps: Vec<f64> = a.rated().filter_map(|(id, x)| Some(round1(x - b.score(id)?).abs())).collect();
    let n = gaps.len();
    (n, (n >= MIN_OVERLAP_FOR_MATCH).then(|| (100.0 * (1.0 - mean(&gaps) / 9.0)).round() as i64))
}

/// FR-135: how much each genre lifts or sinks one member's scores against
/// their own average, for genres with at least 2 rated titles.
fn genre_lean(m: &Member, titles: &HashMap<i64, Title>) -> HashMap<String, f64> {
    let rated: Vec<(i64, f64)> = m.rated().collect();
    if rated.is_empty() {
        return HashMap::new();
    }
    let avg = mean(&rated.iter().map(|r| r.1).collect::<Vec<_>>());
    let mut by_genre: HashMap<&str, Vec<f64>> = HashMap::new();
    for (id, s) in &rated {
        for g in titles.get(id).map(|t| t.genres.as_slice()).unwrap_or_default() {
            by_genre.entry(g.as_str()).or_default().push(*s);
        }
    }
    by_genre
        .into_iter()
        .filter(|(_, v)| v.len() >= MIN_GENRE_TITLES)
        .map(|(g, v)| (g.to_string(), mean(&v) - avg))
        .collect()
}

fn title_row(id: i64, media_type: &str, t: &Title) -> Value {
    json!({
        "anilist_id": id, "media_id": t.media_id, "media_type": media_type,
        "title": t.title, "title_english": t.title_english, "cover_url": t.cover_url,
    })
}

/// PRD 4.20 for one media type. `yours` is your library of that type,
/// `friends` the chosen friends (in the order picked) with their stored list
/// of that type, `outsiders` every other visible friend's entries of that
/// type (FR-135's "friends outside the group").
pub fn build(media_type: &str, yours: &[Media], friends: &[(Friend, Vec<FriendEntry>)], outsiders: &[FriendEntry]) -> Value {
    let mut titles: HashMap<i64, Title> = HashMap::new();
    for m in yours {
        titles.insert(m.fields.anilist_id, Title {
            media_id: Some(m.id),
            title: m.fields.title.clone(),
            title_english: m.fields.title_english.clone(),
            cover_url: m.fields.cover_url.clone(),
            genres: m.fields.genres.clone(),
            popularity: m.fields.popularity,
            community: m.fields.avg_score,
        });
    }
    for e in friends.iter().flat_map(|(_, list)| list.iter()).chain(outsiders) {
        titles.entry(e.anilist_id).or_insert_with(|| Title {
            media_id: None,
            title: e.title.clone(),
            title_english: e.title_english.clone(),
            cover_url: e.cover_url.clone(),
            genres: e.genres.clone(),
            popularity: e.popularity,
            community: None,
        });
    }

    // You first, then the friends in the order they were picked.
    let mut members = vec![Member {
        friend_id: None,
        name: "You".into(),
        avatar_url: None,
        fetched_at: None,
        list: yours
            .iter()
            .map(|m| (m.fields.anilist_id, (m.status.clone(), m.rating.as_ref().map(|r| r.overall.clamp(1.0, 10.0)))))
            .collect(),
    }];
    for (f, list) in friends {
        members.push(Member {
            friend_id: Some(f.anilist_user_id),
            name: f.name.clone(),
            avatar_url: f.avatar_url.clone(),
            fetched_at: f.fetched_at.clone(),
            list: list.iter().map(|e| (e.anilist_id, (e.status.clone(), e.score))).collect(),
        });
    }
    let n = members.len();
    let need = min_raters(n);

    // FR-133/FR-134: every title at least two of you scored.
    let mut ids: Vec<i64> = members.iter().flat_map(|m| m.rated().map(|r| r.0)).collect::<HashSet<_>>().into_iter().collect();
    ids.sort_unstable();
    struct Ranked {
        id: i64,
        rated: Vec<f64>,
        mean: f64,
        spread: f64,
        consensus: f64,
        row: Value,
    }
    let mut ranked: Vec<Ranked> = ids
        .iter()
        .filter_map(|&id| {
            let scores: Vec<Option<f64>> = members.iter().map(|m| m.score(id)).collect();
            let rated: Vec<f64> = scores.iter().flatten().copied().collect();
            if rated.len() < MIN_RATERS {
                return None;
            }
            let (lo, hi) = rated.iter().fold((f64::MAX, f64::MIN), |(lo, hi), s| (lo.min(*s), hi.max(*s)));
            let (avg, consensus) = (mean(&rated), consensus_score(&rated));
            let mut row = title_row(id, media_type, &titles[&id]);
            row["scores"] = json!(scores);
            row["raters"] = json!(rated.len());
            row["mean"] = json!(round1(avg));
            row["spread"] = json!(round1(hi - lo));
            row["consensus"] = json!(round1(consensus));
            Some(Ranked { id, mean: avg, spread: hi - lo, consensus, rated, row })
        })
        .collect();

    // FR-134: biggest spread first, ties to the title the group liked more.
    let mut split: Vec<&Ranked> = ranked.iter().filter(|r| r.spread > 0.0).collect();
    split.sort_by(|a, b| b.spread.total_cmp(&a.spread).then(b.mean.total_cmp(&a.mean)).then(a.id.cmp(&b.id)));
    let divisive: Vec<Value> = split.into_iter().take(DIVISIVE_N).map(|r| r.row.clone()).collect();

    // FR-133: consensus first, then more of the group behind it, then the
    // plain average, then id.
    ranked.retain(|r| r.rated.len() >= need);
    ranked.sort_by(|a, b| {
        b.consensus
            .total_cmp(&a.consensus)
            .then(b.rated.len().cmp(&a.rated.len()))
            .then(b.mean.total_cmp(&a.mean))
            .then(a.id.cmp(&b.id))
    });

    // FR-134: every pair's taste match, and the group's harmony.
    let mut pairs = Vec::new();
    for i in 0..n {
        for j in i + 1..n {
            let (shared, matched) = pair_match(&members[i], &members[j]);
            pairs.push((i, j, shared, matched));
        }
    }
    let matched: Vec<(usize, usize, i64)> = pairs.iter().filter_map(|&(i, j, _, m)| Some((i, j, m?))).collect();
    let harmony = (!matched.is_empty()).then(|| (matched.iter().map(|p| p.2 as f64).sum::<f64>() / matched.len() as f64).round() as i64);
    let pair_json = |&(i, j, m): &(usize, usize, i64)| json!({"a": members[i].name, "b": members[j].name, "match": m});
    // Ties go to the pair listed first (you, then the order picked).
    let closest = matched.iter().fold(None::<&(usize, usize, i64)>, |best, p| match best {
        Some(b) if b.2 >= p.2 => Some(b),
        _ => Some(p),
    });
    let furthest = matched.iter().fold(None::<&(usize, usize, i64)>, |best, p| match best {
        Some(b) if b.2 <= p.2 => Some(b),
        _ => Some(p),
    });

    // FR-135: what nobody in the group has seen. Candidates are titles friends
    // outside the group scored, and titles on anyone's Planning list.
    let mut outside: HashMap<i64, Vec<f64>> = HashMap::new();
    for e in outsiders {
        if let Some(s) = e.score {
            outside.entry(e.anilist_id).or_default().push(s);
        }
    }
    let all_group_scores: Vec<f64> = members.iter().flat_map(|m| m.rated().map(|r| r.1)).collect();
    let prior = if all_group_scores.is_empty() { 7.0 } else { mean(&all_group_scores) };
    let leans: Vec<HashMap<String, f64>> = members.iter().map(|m| genre_lean(m, &titles)).collect();
    let group_lean = |genre: &str| {
        let v: Vec<f64> = leans.iter().filter_map(|l| l.get(genre).copied()).collect();
        (!v.is_empty()).then(|| mean(&v))
    };
    let mut candidates: Vec<i64> = outside
        .keys()
        .copied()
        .chain(members.iter().flat_map(|m| m.list.iter().filter(|(_, (s, _))| s == "planning").map(|(id, _)| *id)))
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|id| !members.iter().any(|m| m.has_seen(*id)))
        .collect();
    candidates.sort_unstable();
    let mut watch: Vec<(f64, usize, usize, Option<i64>, i64, Value)> = candidates
        .into_iter()
        .filter_map(|id| {
            let t = titles.get(&id)?;
            let support = outside.get(&id).map(Vec::as_slice).unwrap_or_default();
            // The outside friends' average, pulled toward the group's own
            // average as if it were one more score; with no outside score,
            // AniList's community average (titles in your library only).
            let base = if support.is_empty() {
                t.community?
            } else {
                (support.iter().sum::<f64>() + prior * PRIOR_WEIGHT) / (support.len() as f64 + PRIOR_WEIGHT)
            };
            let lean_by_genre: Vec<f64> = t.genres.iter().filter_map(|g| group_lean(g)).collect();
            let lean = if lean_by_genre.is_empty() { 0.0 } else { mean(&lean_by_genre).clamp(-MAX_LEAN, MAX_LEAN) };
            let fit = (base + lean).clamp(1.0, 10.0);
            let planned_by: Vec<&str> = members.iter().filter(|m| m.plans(id)).map(|m| m.name.as_str()).collect();
            let mut row = title_row(id, media_type, t);
            row["fit"] = json!(round1(fit));
            row["base"] = json!(round1(base));
            row["lean"] = json!(round1(lean));
            row["supporters"] = json!(support.len());
            row["planned_by"] = json!(planned_by);
            Some((fit, planned_by.len(), support.len(), t.popularity, id, row))
        })
        .collect();
    // Best fit first, then on more Planning lists, then more outside scores,
    // then the more popular title (unknown least), then id.
    watch.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)).then(b.3.cmp(&a.3)).then(a.4.cmp(&b.4)));

    json!({
        "media_type": media_type,
        "members": members.iter().map(|m| json!({
            "anilist_user_id": m.friend_id, "name": m.name, "avatar_url": m.avatar_url,
            "is_you": m.friend_id.is_none(), "fetched_at": m.fetched_at, "rated": m.rated().count(),
        })).collect::<Vec<_>>(),
        "min_raters": need,
        "ranking": ranked.into_iter().map(|r| r.row).collect::<Vec<_>>(),
        "divisive": divisive,
        "harmony": {
            "score": harmony,
            "pairs": pairs.iter().map(|&(i, j, shared, m)| json!({"a": members[i].name, "b": members[j].name, "shared": shared, "match": m})).collect::<Vec<_>>(),
            "closest": closest.map(pair_json),
            // With one matched pair, closest and furthest would be the same.
            "furthest": furthest.filter(|_| matched.len() > 1).map(pair_json),
        },
        "watch_together": watch.into_iter().take(WATCH_N).map(|w| w.5).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_the_group_and_never_fewer_than_two() {
        assert_eq!([2, 3, 4, 5, 9].map(min_raters), [2, 2, 2, 3, 5]);
    }

    #[test]
    fn disagreement_costs_half_a_point_per_standard_deviation() {
        assert_eq!(consensus_score(&[8.0, 8.0, 8.0]), 8.0);
        // Mean 8, standard deviation 2.
        assert_eq!(consensus_score(&[6.0, 10.0]), 7.0);
    }
}
