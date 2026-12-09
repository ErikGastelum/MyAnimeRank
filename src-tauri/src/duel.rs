//! "This or That?" re-ranking (PRD 4.13, FR-87 to FR-94).
//!
//! Anchors calibrate a title only when it is first rated, so older scores
//! drift. A round shows two titles you've already rated, on one criterion,
//! and asks which is better. Answers that contradict the stored scores turn
//! into suggested 0.5-step moves, which you accept or reject at the end of
//! the round. Nothing in here writes a score: it only picks pairs and
//! proposes changes. Applying them goes through the normal rating upsert.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::db::{criteria_for, Media};

/// FR-87: how many pairs a round asks for by default, and the most it may.
pub const DEFAULT_ROUND: usize = 10;
pub const MAX_ROUND: usize = 30;
/// FR-88: a pair (on one criterion) isn't asked again for this long.
pub const COOLDOWN_DAYS: i64 = 30;
/// FR-87: first pass takes pairs within this gap, the fallback pass this one.
const CLOSE_GAP: f64 = 1.0;
const WIDE_GAP: f64 = 2.0;
/// A title shows up at most this often in one round.
const MAX_APPEARANCES: usize = 2;
/// FR-91: "about equal" on a gap this wide or wider is a contradiction, and
/// the fix closes it to TIE_TARGET.
const TIE_CONTRADICTION: f64 = 1.5;
const TIE_TARGET: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// `a` is better.
    A,
    /// `b` is better.
    B,
    /// About equal.
    Tie,
    /// Don't remember one of them well enough.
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

/// FR-95: how much better the picked title is. Each margin is the least
/// gap the scores should show for that pick to agree with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Margin {
    #[default]
    Slightly,
    Clearly,
    Way,
}

impl Margin {
    pub fn gap(self) -> f64 {
        match self {
            Margin::Slightly => 0.5,
            Margin::Clearly => 1.0,
            Margin::Way => 2.0,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Margin::Slightly => "slightly",
            Margin::Clearly => "clearly",
            Margin::Way => "way",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "slightly" => Some(Margin::Slightly),
            "clearly" => Some(Margin::Clearly),
            "way" => Some(Margin::Way),
            _ => None,
        }
    }
}

/// One answer: the titles as shown, the criterion, the pick, and for a
/// pick of one title (A or B) how much better it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub a: i64,
    pub b: i64,
    pub criterion: String,
    pub outcome: Outcome,
    pub margin: Margin,
}

/// A pair to ask about.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pair {
    pub criterion: String,
    pub a: i64,
    pub b: i64,
}

/// Why a move is suggested: the answer it fixes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reason {
    pub other_id: i64,
    pub other_score: f64,
    /// "this" (you picked the moved title), "other", or "equal".
    pub your_pick: &'static str,
    /// How much better, for "this" and "other" (FR-95).
    pub margin: Option<&'static str>,
}

/// FR-91: move one criterion of one title from `from` to `to`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    pub media_id: i64,
    pub criterion: String,
    pub from: f64,
    pub to: f64,
    pub reasons: Vec<Reason>,
}

/// The pair as one key, whichever side each title was shown on.
pub fn pair_key(a: i64, b: i64, criterion: &str) -> (i64, i64, String) {
    (a.min(b), a.max(b), criterion.to_string())
}

/// Rated in this app's stepper (source 'app') with this criterion scored.
/// AniList-only ratings copy one number into every criterion, so a duel on
/// them would mean nothing (FR-88).
pub fn eligible(m: &Media) -> bool {
    m.rating.as_ref().is_some_and(|r| r.source == "app")
}

/// A score in tenths. AniList's advanced scores carry one decimal (7.2), and
/// plain f64 subtraction gets those wrong at the edges (8.2 - 7.2 is
/// 0.9999999999999996), so every comparison here is made on tenths.
fn tenths(x: f64) -> i64 {
    (x * 10.0).round() as i64
}

/// Onto the 0.5 grid, up or down, so a target from a decimal score (7.8 - 0.5)
/// is still a value the rating stepper and duel_apply accept (FR-91).
fn snap_up(x: f64) -> f64 {
    (tenths(x) as f64 / 5.0).ceil() * 0.5
}

fn snap_down(x: f64) -> f64 {
    (tenths(x) as f64 / 5.0).floor() * 0.5
}

fn score(m: &Media, criterion: &str) -> Option<f64> {
    m.rating.as_ref().and_then(|r| r.criterion(criterion)).filter(|s| *s >= 1.0)
}

fn rated_at(m: &Media) -> &str {
    m.rating.as_ref().map(|r| r.updated_at.as_str()).unwrap_or("")
}

fn shares_genre(a: &Media, b: &Media) -> bool {
    let set: HashSet<&String> = a.fields.genres.iter().collect();
    b.fields.genres.iter().any(|g| set.contains(g))
}

/// FR-87/FR-88: up to `count` pairs from `titles` (all one media type).
/// Close calls first (exact ties, then 0.5, then 1.0 apart), stalest rating
/// first within a gap; pairs on cooldown are left out, no two pairs in a
/// round are the same two titles, and no title appears more than twice. If
/// that leaves the round short, pairs up to 2.0 apart fill it.
pub fn pick_pairs(titles: &[Media], scope: &str, cooldown: &HashSet<(i64, i64, String)>, count: usize) -> Vec<Pair> {
    let titles: Vec<&Media> = titles.iter().filter(|m| eligible(m)).collect();
    let Some(first) = titles.first() else { return Vec::new() };
    let criteria = criteria_for(&first.fields.media_type);

    // (gap in half steps, stalest rated_at, a, b, criterion index)
    let mut candidates: Vec<(i64, &str, i64, i64, usize)> = Vec::new();
    for (i, a) in titles.iter().enumerate() {
        for b in &titles[i + 1..] {
            if scope == "genre" && !shares_genre(a, b) {
                continue;
            }
            for (ci, c) in criteria.iter().enumerate() {
                let (Some(sa), Some(sb)) = (score(a, c), score(b, c)) else { continue };
                let gap = (tenths(sa) - tenths(sb)).abs();
                if gap > tenths(WIDE_GAP) || cooldown.contains(&pair_key(a.id, b.id, c)) {
                    continue;
                }
                // The staler of the two goes on the left.
                let (x, y) = if rated_at(a) <= rated_at(b) { (a, b) } else { (b, a) };
                // In half steps, rounded: a decimal 0.3 apart sorts with 0.5.
                candidates.push(((gap as f64 / 5.0).round() as i64, rated_at(x), x.id, y.id, ci));
            }
        }
    }
    candidates.sort();

    let mut out = Vec::new();
    let mut seen_pairs: HashSet<(i64, i64)> = HashSet::new();
    let mut uses: HashMap<i64, usize> = HashMap::new();
    for max_gap in [CLOSE_GAP, WIDE_GAP] {
        let max_steps = (max_gap * 2.0).round() as i64;
        for (steps, _, a, b, ci) in &candidates {
            if out.len() >= count {
                return out;
            }
            if *steps > max_steps || seen_pairs.contains(&(*a.min(b), *a.max(b))) {
                continue;
            }
            if uses.get(a).copied().unwrap_or(0) >= MAX_APPEARANCES || uses.get(b).copied().unwrap_or(0) >= MAX_APPEARANCES {
                continue;
            }
            seen_pairs.insert((*a.min(b), *a.max(b)));
            *uses.entry(*a).or_default() += 1;
            *uses.entry(*b).or_default() += 1;
            out.push(Pair { criterion: criteria[*ci].to_string(), a: *a, b: *b });
        }
    }
    out
}

/// Whether an answer agreed with the scores it was given against (FR-94):
/// the pick was ahead by at least its margin's gap (FR-95; 0.5 for
/// "slightly", the same as just being higher), or "about equal" on a gap
/// under 1.5. None for a skip, which counts for nothing.
pub fn agrees(outcome: Outcome, margin: Margin, a_score: f64, b_score: f64) -> Option<bool> {
    match outcome {
        Outcome::A => Some(tenths(a_score) - tenths(b_score) >= tenths(margin.gap())),
        Outcome::B => Some(tenths(b_score) - tenths(a_score) >= tenths(margin.gap())),
        Outcome::Tie => Some((tenths(a_score) - tenths(b_score)).abs() < tenths(TIE_CONTRADICTION)),
        Outcome::Skip => None,
    }
}

/// "winner beat loser on criterion", from an earlier answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Win {
    pub winner: i64,
    pub loser: i64,
    pub criterion: String,
}

impl Win {
    pub fn from_answer(a: &Answer) -> Option<Win> {
        let (winner, loser) = match a.outcome {
            Outcome::A => (a.a, a.b),
            Outcome::B => (a.b, a.a),
            _ => return None,
        };
        Some(Win { winner, loser, criterion: a.criterion.clone() })
    }
}

/// FR-91: the suggested moves for one round's answers, in order.
///
/// Each contradiction gets the smallest 0.5-step move that resolves it. The
/// title rated longer ago moves first; the other only if that move is
/// impossible (off the 1-10 scale) or would break an earlier pick that the
/// scores currently agree with. When neither can move, nothing is suggested
/// for that answer. Later answers see earlier suggestions, so a title moved
/// twice in a round shows one suggestion with both reasons.
pub fn suggest(titles: &HashMap<i64, &Media>, history: &[Win], answers: &[Answer]) -> Vec<Suggestion> {
    let mut work: HashMap<(i64, String), f64> = HashMap::new();
    let mut wins: Vec<Win> = history.to_vec();
    let mut out: Vec<Suggestion> = Vec::new();

    let current = |work: &HashMap<(i64, String), f64>, id: i64, c: &str| -> Option<f64> {
        work.get(&(id, c.to_string())).copied().or_else(|| titles.get(&id).and_then(|m| score(m, c)))
    };

    for ans in answers {
        let c = ans.criterion.as_str();
        let (Some(sa), Some(sb)) = (current(&work, ans.a, c), current(&work, ans.b, c)) else { continue };
        let older_first = |x: i64, y: i64| -> [i64; 2] {
            let rx = titles.get(&x).map(|m| rated_at(m)).unwrap_or("");
            let ry = titles.get(&y).map(|m| rated_at(m)).unwrap_or("");
            if rx <= ry { [x, y] } else { [y, x] }
        };

        // (mover, target, moving up) for each side that could move, older
        // first. Targets are snapped onto the 0.5 grid in the direction that
        // satisfies the pick.
        let moves: Vec<(i64, f64, bool)> = match ans.outcome {
            Outcome::Skip => continue,
            Outcome::A | Outcome::B => {
                let (w, l, sw, sl) = if ans.outcome == Outcome::A { (ans.a, ans.b, sa, sb) } else { (ans.b, ans.a, sb, sa) };
                // FR-95: the pick should lead by at least its margin's gap.
                let gap = ans.margin.gap();
                if tenths(sw) - tenths(sl) >= tenths(gap) {
                    wins.push(Win { winner: w, loser: l, criterion: c.to_string() });
                    continue;
                }
                older_first(w, l)
                    .iter()
                    .map(|&m| if m == w { (w, snap_up(sl + gap), true) } else { (l, snap_down(sw - gap), false) })
                    .collect()
            }
            Outcome::Tie => {
                if (tenths(sa) - tenths(sb)).abs() < tenths(TIE_CONTRADICTION) {
                    continue;
                }
                older_first(ans.a, ans.b)
                    .iter()
                    .map(|&m| {
                        let (mine, other) = if m == ans.a { (sa, sb) } else { (sb, sa) };
                        if mine > other {
                            (m, snap_down(other + TIE_TARGET), false)
                        } else {
                            (m, snap_up(other - TIE_TARGET), true)
                        }
                    })
                    .collect()
            }
        };

        let breaks_nothing = |work: &HashMap<(i64, String), f64>, mover: i64, target: f64| {
            wins.iter().filter(|w| w.criterion == c && (w.winner == mover || w.loser == mover)).all(|w| {
                let (Some(ws), Some(ls)) = (current(work, w.winner, c), current(work, w.loser, c)) else { return true };
                let holds_now = tenths(ws) > tenths(ls);
                let (ws2, ls2) = if w.winner == mover { (target, ls) } else { (ws, target) };
                !holds_now || tenths(ws2) > tenths(ls2)
            })
        };
        // A full fix on the 1-10 scale, older title first. Failing that (a
        // "way" pick of 2.0 over 9.0 has no room either way), the move is
        // clamped to the end of the scale so it still goes as far as it can,
        // as long as it still moves the right way.
        let full = moves.iter().copied().find(|&(m, t, _)| (1.0..=10.0).contains(&t) && breaks_nothing(&work, m, t));
        let chosen = full
            .or_else(|| {
                moves.iter().copied().map(|(m, t, up)| (m, t.clamp(1.0, 10.0), up)).find(|&(m, t, up)| {
                    let Some(cur) = current(&work, m, c) else { return false };
                    let moves_right_way = if up { tenths(t) > tenths(cur) } else { tenths(t) < tenths(cur) };
                    moves_right_way && breaks_nothing(&work, m, t)
                })
            })
            .map(|(m, t, _)| (m, t));

        if let Some((mover, target)) = chosen {
            let other = if mover == ans.a { ans.b } else { ans.a };
            let your_pick = match ans.outcome {
                Outcome::Tie => "equal",
                Outcome::A if mover == ans.a => "this",
                Outcome::B if mover == ans.b => "this",
                _ => "other",
            };
            let margin = (your_pick != "equal").then(|| ans.margin.as_str());
            let reason = Reason { other_id: other, other_score: current(&work, other, c).unwrap_or(0.0), your_pick, margin };
            let original = titles.get(&mover).and_then(|m| score(m, c)).unwrap_or(target);
            work.insert((mover, c.to_string()), target);
            match out.iter_mut().find(|s| s.media_id == mover && s.criterion == c) {
                Some(s) => {
                    s.to = target;
                    s.reasons.push(reason);
                }
                None => out.push(Suggestion { media_id: mover, criterion: c.to_string(), from: original, to: target, reasons: vec![reason] }),
            }
        }
        if let Some(w) = Win::from_answer(ans) {
            wins.push(w);
        }
    }
    // A title moved away and back again needs no change.
    out.retain(|s| tenths(s.from) != tenths(s.to));
    out
}
