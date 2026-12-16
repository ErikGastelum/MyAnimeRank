//! Rank your backlog (backlog idea 25, PRD 4.22).
//!
//! This or That for the Planning list: two titles you haven't started, and
//! one question, "which would you rather watch (read) next?". Every answer
//! is stored in `backlog_comparison`; the order is an Elo rating replayed
//! from those answers, oldest first, so recent picks count a little more
//! than old ones and your mood can change. Nothing here touches a score, a
//! status or AniList: the order is this app's own, and only Pick an anime's
//! "Top of my backlog" reads it.
//!
//! Everything in this module is pure: `Db` loads the rows, and the API
//! decides what to show.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

/// FR-143: how many pairs a round asks for by default, and the most it may.
pub const DEFAULT_ROUND: usize = 10;
pub const MAX_ROUND: usize = 30;
/// FR-144: a pair answered (skips included) isn't asked again for this long.
pub const COOLDOWN_DAYS: i64 = 14;
/// A title shows up at most this often in one round.
const MAX_APPEARANCES: usize = 2;
/// FR-145: everyone starts here; each answer moves the two titles by up to K.
pub const START: f64 = 1500.0;
const K: f64 = 32.0;
/// FR-144: Elo gaps are compared in buckets this wide, so two pairs about as
/// close count as equally close and the less-compared one goes first.
const GAP_BUCKET: f64 = 25.0;
/// FR-147: Pick an anime's "Top of my backlog" draws from this many titles.
pub const PICK_TOP: usize = 10;

/// One stored answer: the titles as shown and what you picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub a: i64,
    pub b: i64,
    pub result: Outcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// You'd rather start `a`.
    A,
    /// You'd rather start `b`.
    B,
    /// Either is fine.
    Tie,
    /// Not sure: doesn't count, but rests the pair.
    Skip,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::A => "a",
            Outcome::B => "b",
            Outcome::Tie => "tie",
            Outcome::Skip => "skip",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "a" => Some(Outcome::A),
            "b" => Some(Outcome::B),
            "tie" => Some(Outcome::Tie),
            "skip" => Some(Outcome::Skip),
            _ => None,
        }
    }
}

/// Where one title stands after every answer so far.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Standing {
    pub media_id: i64,
    pub elo: f64,
    pub wins: u32,
    pub losses: u32,
    pub ties: u32,
}

impl Standing {
    fn new(media_id: i64) -> Self {
        Standing { media_id, elo: START, wins: 0, losses: 0, ties: 0 }
    }

    /// Answers that counted (skips never do).
    pub fn compared(&self) -> u32 {
        self.wins + self.losses + self.ties
    }
}

/// FR-145: every title's Elo after replaying `answers` in order. Titles that
/// have left Planning still take part in the replay (their answers moved
/// their opponents), they just aren't listed.
pub fn standings(answers: &[Answer]) -> HashMap<i64, Standing> {
    let mut out: HashMap<i64, Standing> = HashMap::new();
    for ans in answers {
        if ans.result == Outcome::Skip || ans.a == ans.b {
            continue;
        }
        let ra = out.get(&ans.a).map_or(START, |s| s.elo);
        let rb = out.get(&ans.b).map_or(START, |s| s.elo);
        let expected_a = 1.0 / (1.0 + 10f64.powf((rb - ra) / 400.0));
        let score_a = match ans.result {
            Outcome::A => 1.0,
            Outcome::B => 0.0,
            _ => 0.5,
        };
        let delta = K * (score_a - expected_a);
        {
            let a = out.entry(ans.a).or_insert_with(|| Standing::new(ans.a));
            a.elo += delta;
            match ans.result {
                Outcome::A => a.wins += 1,
                Outcome::B => a.losses += 1,
                _ => a.ties += 1,
            }
        }
        let b = out.entry(ans.b).or_insert_with(|| Standing::new(ans.b));
        b.elo -= delta;
        match ans.result {
            Outcome::A => b.losses += 1,
            Outcome::B => b.wins += 1,
            _ => b.ties += 1,
        }
    }
    out
}

/// FR-146: `planning` (media ids, in the order they were added) split into
/// the ranked order, best first, and the titles not compared yet. Ranked
/// means at least one answer that counted. Equal Elo goes to more wins, then
/// the title added first.
pub fn order(planning: &[i64], standings: &HashMap<i64, Standing>) -> (Vec<Standing>, Vec<i64>) {
    let mut ranked: Vec<(usize, Standing)> = Vec::new();
    let mut unranked = Vec::new();
    for (i, id) in planning.iter().enumerate() {
        match standings.get(id).filter(|s| s.compared() > 0) {
            Some(s) => ranked.push((i, s.clone())),
            None => unranked.push(*id),
        }
    }
    ranked.sort_by(|(ia, a), (ib, b)| b.elo.total_cmp(&a.elo).then(b.wins.cmp(&a.wins)).then(ia.cmp(ib)));
    (ranked.into_iter().map(|(_, s)| s).collect(), unranked)
}

/// The pair as one key, whichever side each title was shown on.
pub fn pair_key(a: i64, b: i64) -> (i64, i64) {
    (a.min(b), a.max(b))
}

/// FR-144: up to `count` pairs from `planning` (media ids of one media type,
/// in the order they were added). Titles compared least come first, then
/// the closest Elo, so new titles find their place quickly and close calls
/// get settled; the title added first breaks a tie. Pairs on cooldown are
/// left out, no two pairs in a round are the same two titles, and no title
/// appears more than twice.
pub fn pick_pairs(planning: &[i64], standings: &HashMap<i64, Standing>, cooldown: &HashSet<(i64, i64)>, count: usize) -> Vec<(i64, i64)> {
    let info = |id: i64| standings.get(&id).map_or((0, START), |s| (s.compared(), s.elo));
    // (times compared, Elo gap bucket, position of a, position of b, a, b)
    let mut candidates: Vec<(u32, i64, usize, usize, i64, i64)> = Vec::new();
    for (i, &a) in planning.iter().enumerate() {
        for (j, &b) in planning.iter().enumerate().skip(i + 1) {
            if a == b || cooldown.contains(&pair_key(a, b)) {
                continue;
            }
            let ((ca, ea), (cb, eb)) = (info(a), info(b));
            let bucket = ((ea - eb).abs() / GAP_BUCKET).floor() as i64;
            candidates.push((ca + cb, bucket, i, j, a, b));
        }
    }
    candidates.sort();

    let mut out = Vec::new();
    let mut seen: HashSet<(i64, i64)> = HashSet::new();
    let mut uses: HashMap<i64, usize> = HashMap::new();
    for (_, _, _, _, a, b) in candidates {
        if out.len() >= count {
            break;
        }
        if seen.contains(&pair_key(a, b)) || uses.get(&a).copied().unwrap_or(0) >= MAX_APPEARANCES || uses.get(&b).copied().unwrap_or(0) >= MAX_APPEARANCES {
            continue;
        }
        seen.insert(pair_key(a, b));
        *uses.entry(a).or_default() += 1;
        *uses.entry(b).or_default() += 1;
        out.push((a, b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ans(a: i64, b: i64, result: Outcome) -> Answer {
        Answer { a, b, result }
    }

    #[test]
    fn a_win_moves_both_titles_the_same_amount() {
        let s = standings(&[ans(1, 2, Outcome::A)]);
        assert_eq!(s[&1].elo, START + 16.0);
        assert_eq!(s[&2].elo, START - 16.0);
        assert_eq!((s[&1].wins, s[&2].losses), (1, 1));
    }

    #[test]
    fn skips_count_for_nothing_and_ties_pull_together() {
        let s = standings(&[ans(1, 2, Outcome::Skip)]);
        assert!(s.is_empty());
        let s = standings(&[ans(1, 2, Outcome::A), ans(1, 2, Outcome::Tie)]);
        assert!(s[&1].elo > START && s[&1].elo < START + 16.0, "{:?}", s[&1]);
        assert_eq!(s[&1].ties, 1);
        assert_eq!(s[&1].compared(), 2);
    }

    #[test]
    fn order_puts_ranked_first_and_keeps_added_order_for_the_rest() {
        let s = standings(&[ans(3, 1, Outcome::A), ans(1, 4, Outcome::A)]);
        let (ranked, unranked) = order(&[1, 2, 3, 4, 5], &s);
        let ids: Vec<i64> = ranked.iter().map(|x| x.media_id).collect();
        assert_eq!(ids, [3, 1, 4]);
        assert_eq!(unranked, [2, 5]);
        // A title no longer on Planning isn't listed, though its answer counted.
        let (ranked, _) = order(&[1, 4], &s);
        assert_eq!(ranked.iter().map(|x| x.media_id).collect::<Vec<_>>(), [1, 4]);
    }

    #[test]
    fn pairs_start_with_titles_compared_least_and_respect_limits() {
        let s = standings(&[ans(1, 2, Outcome::A), ans(1, 3, Outcome::A)]);
        let pairs = pick_pairs(&[1, 2, 3, 4, 5], &s, &HashSet::new(), 3);
        // 4 and 5 have never been compared: they go first, together.
        assert_eq!(pairs[0], (4, 5));
        assert_eq!(pairs.len(), 3);
        let mut uses: HashMap<i64, usize> = HashMap::new();
        for (a, b) in &pairs {
            *uses.entry(*a).or_default() += 1;
            *uses.entry(*b).or_default() += 1;
        }
        assert!(uses.values().all(|n| *n <= MAX_APPEARANCES));
        let cooldown: HashSet<_> = [pair_key(5, 4)].into_iter().collect();
        assert!(!pick_pairs(&[1, 2, 3, 4, 5], &s, &cooldown, 30).contains(&(4, 5)));
        assert!(pick_pairs(&[1], &s, &HashSet::new(), 10).is_empty());
    }
}
