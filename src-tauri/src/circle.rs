//! Taste leaderboard and friend recommendations (backlog ideas 30 and 26,
//! PRD 4.26): every friend ranked by how close their taste is to yours, and
//! a short, varied list of your friends' real favorites that you haven't seen
//! and that suit you, with the closer tastes counting for more.
//!
//! Everything here is a pure function over rows already stored: your library
//! and the friends' public lists (PRD 4.12). `Db::friend_circle` loads them;
//! nothing here touches the database or AniList (which titles belong to one
//! series is looked up by the caller and passed in), and nothing it computes
//! is ever written anywhere. Unlike Group consensus (4.20), which is about a
//! group you pick for one watch, this always covers every visible friend and
//! is about you alone.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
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
/// FR-162: a pick scores at least this far above the friend's usual score (a
/// 10 from someone generous: at least half of it).
pub const ABOVE_USUAL: f64 = 1.0;
const ABOVE_USUAL_FOR_A_TEN: f64 = 0.5;
/// FR-162: a friend's usual score starts from this many scores of 7, so a
/// list with only a few scores can still have favorites.
const USUAL_PRIOR_VOTES: f64 = 5.0;
/// FR-162: your average in a genre starts from this many scores at your
/// overall average, so one title doesn't decide a genre.
const GENRE_PRIOR_VOTES: f64 = 3.0;
/// FR-162: the most titles on the page that any one friend stands behind.
pub const MAX_PER_FRIEND: usize = 5;

/// What AniList says links a title to the rest of its series.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SeriesLink {
    /// AniList ids one relation away.
    pub related: Vec<i64>,
    /// "2013-04-05", or as much of it as AniList has.
    pub start: Option<String>,
}
pub type SeriesLinks = HashMap<i64, SeriesLink>;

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

/// The average score a friend gives, held toward 7 while they've scored only
/// a few titles.
fn usual_score(list: &[FriendEntry]) -> f64 {
    let scores: Vec<f64> = list.iter().filter_map(|e| e.score).collect();
    (scores.iter().sum::<f64>() + USUAL_PRIOR_VOTES * DEFAULT_PRIOR) / (scores.len() as f64 + USUAL_PRIOR_VOTES)
}

/// FR-162: 8 or higher, and well above what that friend usually gives.
fn is_favorite(score: f64, usual: f64) -> bool {
    let above = score - usual;
    score >= HIGHLY_RATED && (above >= ABOVE_USUAL || (score >= 10.0 && above >= ABOVE_USUAL_FOR_A_TEN))
}

/// How far above your average each genre you've rated sits.
fn genre_leanings(yours: &[Media], average: f64) -> HashMap<&str, f64> {
    let mut sums: HashMap<&str, (f64, f64)> = HashMap::new();
    for m in yours {
        let Some(r) = &m.rating else { continue };
        for g in &m.fields.genres {
            let e = sums.entry(g.as_str()).or_default();
            e.0 += r.overall.clamp(1.0, 10.0) - average;
            e.1 += 1.0;
        }
    }
    sums.into_iter().map(|(g, (sum, n))| (g, sum / (n + GENRE_PRIOR_VOTES))).collect()
}

/// The mean leaning over a title's genres; one you've never rated is neutral.
fn genre_fit(genres: &[String], leanings: &HashMap<&str, f64>) -> f64 {
    if genres.is_empty() {
        return 0.0;
    }
    genres.iter().map(|g| leanings.get(g.as_str()).copied().unwrap_or(0.0)).sum::<f64>() / genres.len() as f64
}

/// A title without its season, part and subtitle, to spot a series by when
/// AniList couldn't be asked: "Mushoku Tensei II: Isekai..." and "Mushoku
/// Tensei: ..." both give "mushoku tensei".
fn series_root(title: &str) -> String {
    let full = title.trim().to_lowercase();
    let mut cut = full.len();
    for mark in [": ", " -", " \u{2013} "] {
        cut = cut.min(full.find(mark).unwrap_or(cut));
    }
    let mut words: Vec<&str> = full[..cut].split_whitespace().collect();
    if let Some(at) = words.iter().skip(1).position(|w| ["season", "part", "movie", "cour"].contains(w)) {
        words.truncate(at + 1);
        let ordinal = |w: &str| w.starts_with(|c: char| c.is_ascii_digit()) && ["st", "nd", "rd", "th"].iter().any(|e| w.ends_with(e));
        while words.len() > 1 && words.last().is_some_and(|w| ordinal(w) || ["second", "third", "final", "the"].contains(w)) {
            words.pop();
        }
    }
    while words.len() > 1 && words.last().is_some_and(|w| ["ii", "iii", "iv", "v"].contains(w)) {
        words.pop();
    }
    let root = words.join(" ");
    if root.chars().count() < 4 { full } else { root }
}

/// One title a friend put forward, scored for you.
struct Pick<'a> {
    c: Candidate<'a>,
    fit: f64,
}

impl Pick<'_> {
    fn id(&self) -> i64 {
        self.c.entry.anilist_id
    }
}

/// How one friend compares with you, and what they usually give.
struct Reader {
    overlap: usize,
    taste_match: Option<i64>,
    skew: Option<f64>,
    usual: f64,
}

/// Every title that passes FR-162's cutoff, in FR-163's order, before a
/// series is cut to one entry and a friend to `MAX_PER_FRIEND`.
fn picks<'a>(yours: &[Media], fetched: &[&'a (Friend, Vec<FriendEntry>)], readers: &[Reader]) -> Vec<Pick<'a>> {
    let your_status: HashMap<i64, (&str, i64)> = yours.iter().map(|m| (m.fields.anilist_id, (m.status.as_str(), m.id))).collect();
    let average = your_average(yours).unwrap_or(DEFAULT_PRIOR);
    let leanings = genre_leanings(yours, average);

    let mut candidates: HashMap<i64, Candidate<'a>> = HashMap::new();
    for (i, (_, list)) in fetched.iter().enumerate() {
        let r = &readers[i];
        for e in list {
            let Some(score) = e.score.filter(|s| is_favorite(*s, r.usual)) else { continue };
            let mine = your_status.get(&e.anilist_id);
            if !FINISHED.contains(&e.status.as_str()) || mine.is_some_and(|(s, _)| *s != "planning") {
                continue;
            }
            // FR-163: a friend with a known match is read on your scale (a
            // harsh friend's 8 is your 9); otherwise their score as given.
            let adjusted = match (r.taste_match, r.skew) {
                (Some(_), Some(skew)) => (score + skew).clamp(1.0, 10.0),
                _ => score,
            };
            candidates
                .entry(e.anilist_id)
                .or_insert_with(|| Candidate { entry: e, media_id: mine.map(|m| m.1), planned: mine.is_some(), recs: Vec::new() })
                .recs
                .push(Rec { friend: i, score, adjusted, weight: friend_weight(r.taste_match) });
        }
    }
    let mut picks: Vec<Pick> = candidates
        .into_values()
        .filter_map(|mut c| {
            let suits = genre_fit(&c.entry.genres, &leanings);
            // Under your average, to one decimal: not your kind of title.
            if round1(suits) < 0.0 {
                return None;
            }
            let w: f64 = c.recs.iter().map(|r| r.weight).sum();
            let said = (c.recs.iter().map(|r| r.weight * r.adjusted).sum::<f64>() + PRIOR_WEIGHT * average) / (w + PRIOR_WEIGHT);
            // Who vouches for it: the closest taste first, then the higher score.
            c.recs.sort_by(|a, b| {
                b.weight.total_cmp(&a.weight).then(b.score.total_cmp(&a.score)).then(fetched[a.friend].0.name.cmp(&fetched[b.friend].0.name))
            });
            Some(Pick { c, fit: (said + suits).clamp(1.0, 10.0) })
        })
        .collect();
    // More friends behind it, then the best fit, then the more popular title
    // (unknown least), then id.
    picks.sort_by(|a, b| {
        b.c.recs.len()
            .cmp(&a.c.recs.len())
            .then(b.fit.total_cmp(&a.fit))
            .then(b.c.entry.popularity.cmp(&a.c.entry.popularity))
            .then(a.id().cmp(&b.id()))
    });
    picks
}

/// Which series each pick belongs to, as the index of one of its picks. Two
/// picks are one series when AniList relates them, directly or through a title
/// they're both related to; a pick AniList wasn't asked about goes by its name.
fn series_of(picks: &[Pick], links: &SeriesLinks) -> Vec<usize> {
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let mut parent: Vec<usize> = (0..picks.len()).collect();
    let mut by_id: HashMap<i64, usize> = HashMap::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let unasked = picks.iter().any(|p| !links.contains_key(&p.id()));
    for (i, p) in picks.iter().enumerate() {
        let mut join = |other: usize| {
            let (a, b) = (root(&mut parent, i), root(&mut parent, other));
            parent[a.max(b)] = a.min(b);
        };
        let related = links.get(&p.id()).map(|l| l.related.as_slice()).unwrap_or_default();
        for id in std::iter::once(&p.id()).chain(related) {
            join(*by_id.entry(*id).or_insert(i));
        }
        if let Some(title) = p.c.entry.title.as_deref().or(p.c.entry.title_english.as_deref()).filter(|_| unasked) {
            join(*by_name.entry(series_root(title)).or_insert(i));
        }
    }
    (0..picks.len()).map(|i| root(&mut parent, i)).collect()
}

/// FR-162: one entry per series, the first released of those that made the
/// cut, then down the list while every friend behind a title still has room.
fn shortlist<'a>(picks: Vec<Pick<'a>>, links: &SeriesLinks) -> Vec<Pick<'a>> {
    let series = series_of(&picks, links);
    let released = |p: &Pick| {
        let start = links.get(&p.id()).and_then(|l| l.start.clone());
        (start.is_none(), start, p.id())
    };
    let mut first: HashMap<usize, usize> = HashMap::new();
    for (i, s) in series.iter().enumerate() {
        let at = first.entry(*s).or_insert(i);
        if released(&picks[i]) < released(&picks[*at]) {
            *at = i;
        }
    }
    let mut used: HashMap<usize, usize> = HashMap::new();
    picks
        .into_iter()
        .enumerate()
        .filter(|(i, p)| {
            let room = first[&series[*i]] == *i && p.c.recs.iter().all(|r| used.get(&r.friend).copied().unwrap_or(0) < MAX_PER_FRIEND);
            if room {
                p.c.recs.iter().for_each(|r| *used.entry(r.friend).or_default() += 1);
            }
            room
        })
        .map(|(_, p)| p)
        .collect()
}

/// Your mean overall, None when you've rated nothing.
fn your_average(yours: &[Media]) -> Option<f64> {
    let rated: Vec<f64> = yours.iter().filter_map(|m| Some(m.rating.as_ref()?.overall.clamp(1.0, 10.0))).collect();
    (!rated.is_empty()).then(|| rated.iter().sum::<f64>() / rated.len() as f64)
}

/// FR-161: every friend whose list has been fetched at least once.
fn fetched_friends(friends: &[(Friend, Vec<FriendEntry>)]) -> Vec<&(Friend, Vec<FriendEntry>)> {
    friends.iter().filter(|(f, _)| f.fetched_at.is_some()).collect()
}

fn read_friends(yours: &[Media], fetched: &[&(Friend, Vec<FriendEntry>)]) -> Vec<Reader> {
    let your_scores: HashMap<i64, f64> =
        yours.iter().filter_map(|m| Some((m.fields.anilist_id, m.rating.as_ref()?.overall.clamp(1.0, 10.0)))).collect();
    fetched
        .iter()
        .map(|(_, list)| {
            let (overlap, taste_match, skew) = taste_match(&your_scores, list);
            Reader { overlap, taste_match, skew, usual: usual_score(list) }
        })
        .collect()
}

/// The AniList ids that pass the cutoff, best first: the titles whose series
/// `build` wants to know.
pub fn pick_ids(yours: &[Media], friends: &[(Friend, Vec<FriendEntry>)]) -> Vec<i64> {
    let fetched = fetched_friends(friends);
    picks(yours, &fetched, &read_friends(yours, &fetched)).iter().map(Pick::id).collect()
}

/// PRD 4.26 for one media type. `yours` is your library of that type,
/// `friends` every visible friend with their stored list of that type, and
/// `links` what's known of the picks' series; None leaves the picks out.
pub fn build(media_type: &str, yours: &[Media], friends: &[(Friend, Vec<FriendEntry>)], links: Option<&SeriesLinks>) -> Value {
    let fetched = fetched_friends(friends);
    let readers = read_friends(yours, &fetched);

    let mut board: Vec<(i64, usize, &Friend, Value)> = Vec::new();
    let mut below = Vec::new();
    for ((f, list), r) in fetched.iter().zip(&readers) {
        let row = json!({
            "anilist_user_id": f.anilist_user_id, "name": f.name, "avatar_url": f.avatar_url,
            "fetched_at": f.fetched_at, "overlap": r.overlap, "taste_match": r.taste_match,
            "skew": r.skew.map(|k| round1(k) + 0.0), "rated": list.iter().filter(|e| e.score.is_some()).count(),
        });
        match r.taste_match {
            Some(m) => board.push((m, r.overlap, f, row)),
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

    let recs = links.map(|links| {
        shortlist(picks(yours, &fetched, &readers), links)
            .into_iter()
            .map(|p| {
                let e = p.c.entry;
                json!({
                    "anilist_id": e.anilist_id, "media_id": p.c.media_id, "media_type": media_type,
                    "title": e.title, "title_english": e.title_english, "cover_url": e.cover_url,
                    "fit": round1(p.fit), "planned": p.c.planned,
                    "recommenders": p.c.recs.iter().map(|r| {
                        let f = &fetched[r.friend].0;
                        json!({"anilist_user_id": f.anilist_user_id, "name": f.name, "avatar_url": f.avatar_url, "score": r.score,
                               "usual": round1(readers[r.friend].usual), "taste_match": readers[r.friend].taste_match})
                    }).collect::<Vec<_>>(),
                })
            })
            .collect::<Vec<_>>()
    });

    json!({
        "media_type": media_type,
        "min_overlap": MIN_OVERLAP_FOR_MATCH,
        "your_rated": yours.iter().filter(|m| m.rating.is_some()).count(),
        "your_average": your_average(yours).map(round1),
        "leaderboard": leaderboard,
        "below_threshold": below,
        // A private list that was never fetched isn't waiting on a fetch.
        "private": friends.iter().filter(|(f, _)| f.fetched_at.is_none() && f.list_status == "private").count(),
        "not_fetched": friends.iter().filter(|(f, _)| f.fetched_at.is_none() && f.list_status != "private").count(),
        "recs": recs,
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

    fn titled(id: i64, title: &str, genres: &[&str], score: f64) -> FriendEntry {
        FriendEntry { title: Some(title.into()), genres: genres.iter().map(|g| g.to_string()).collect(), ..entry(id, Some(score)) }
    }

    fn friend(id: i64, mut list: Vec<FriendEntry>) -> (Friend, Vec<FriendEntry>) {
        // Twenty 6s nobody would call a favorite: their usual score is 6-ish.
        list.extend((0..20).map(|i| entry(9000 + i, Some(6.0))));
        let f = Friend {
            anilist_user_id: id,
            name: format!("F{id}"),
            avatar_url: None,
            source: "manual".into(),
           
            fetched_at: Some("2026-01-01".into()),
            list_status: "fetched".into(),
            anime_count: 0,
            manga_count: 0,
        };
        (f, list)
    }

    fn rec_ids(friends: &[(Friend, Vec<FriendEntry>)], links: &SeriesLinks) -> Vec<i64> {
        build("anime", &[], friends, Some(links))["recs"].as_array().unwrap().iter().map(|r| r["anilist_id"].as_i64().unwrap()).collect()
    }

    /// Titles AniList was asked about and has no relations for.
    fn unrelated(ids: impl IntoIterator<Item = i64>) -> SeriesLinks {
        ids.into_iter().map(|i| (i, SeriesLink::default())).collect()
    }

    #[test]
    fn a_favorite_is_well_above_the_friends_usual_score() {
        assert!(is_favorite(8.0, 7.0) && !is_favorite(8.0, 7.1)); // an 8 from someone who gives 7.1 is ordinary
        assert!(!is_favorite(7.9, 5.0)); // never under 8
        assert!(is_favorite(10.0, 9.4) && !is_favorite(10.0, 9.6)); // everything gets a 10: says nothing
        // One lone 9 still counts: (9 + 5 × 7) / 6 = 7.3.
        assert!((usual_score(&[entry(1, Some(9.0)), entry(2, None)]) - 44.0 / 6.0).abs() < 1e-9);
    }

    #[test]
    fn no_friend_fills_the_page() {
        let mika = friend(1, (1..=9).map(|i| entry(i, Some(10.0))).collect());
        let jonas = friend(2, vec![entry(9, Some(8.0)), entry(20, Some(8.0))]);
        // 9 has two friends behind it, so it leads and takes one of Mika's five.
        assert_eq!(rec_ids(&[mika, jonas], &unrelated((1..=9).chain([20]))), [9, 1, 2, 3, 4, 20]);
    }

    #[test]
    fn one_entry_per_series() {
        let link = |related: &[i64], start: &str| SeriesLink { related: related.to_vec(), start: Some(start.into()) };
        // 3 and 1 are joined only through 2, which nobody here recommends. 1
        // came out first, though 3 scored higher.
        let links: SeriesLinks = [(3, link(&[2], "2020-07")), (1, link(&[2], "2013-04")), (4, link(&[], "2001"))].into();
        let list = vec![titled(3, "Oregairu Kan", &[], 10.0), titled(1, "Yahari Ore no Seishun", &[], 9.0), titled(4, "Other", &[], 9.0)];
        assert_eq!(rec_ids(&[friend(1, list)], &links), [1, 4]);
        // AniList couldn't be asked: go by the names.
        let list = vec![titled(5, "Kizuna 2nd Season", &[], 10.0), titled(4, "Kizuna", &[], 9.0), titled(6, "Kizuna: The Movie", &[], 9.0), titled(7, "Title 7", &[], 8.0)];
        assert_eq!(rec_ids(&[friend(1, list)], &SeriesLinks::new()), [4, 7]);
    }

    #[test]
    fn series_names_drop_seasons_and_subtitles() {
        for (title, root) in [
            ("Re:Zero kara Hajimeru Isekai Seikatsu 2nd Season Part 2", "re:zero kara hajimeru isekai seikatsu"),
            ("BLEACH: Sennen Kessen-hen", "bleach"),
            ("Mushoku Tensei II: Isekai Ittara", "mushoku tensei"),
            ("Eighty Six Part 2", "eighty six"),
            ("Title 14", "title 14"),
            ("K: Missing Kings", "k: missing kings"), // too short to go by
            ("Movie", "movie"),
        ] {
            assert_eq!(series_root(title), root);
        }
    }
}
