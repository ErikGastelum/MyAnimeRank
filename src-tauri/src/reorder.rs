//! Drag to reorder (backlog idea 1, PRD 4.18, FR-121 to FR-124).
//!
//! You drag a title to a new spot in a ranked list. The order you dropped it
//! in becomes a set of "this one is above that one" facts, and this module
//! works out the smallest score changes that make the new spot hold. Like
//! This or That (duel.rs), nothing here writes a score: it only proposes
//! changes, which you review and apply through the normal rating upsert.
//!
//! The list is ranked by one key: "overall" or a single criterion. Sorted by
//! a criterion, only that criterion moves, in 0.5 steps. Sorted by overall,
//! the overall is the plain average of the criteria (FR-9), so the module
//! moves criteria one 0.5 step at a time, lowest criterion first on the way
//! up and highest first on the way down, until the overall lands where it
//! has to. That keeps a title's strengths where they were and moves the
//! fewest criteria.
//!
//! First choice is moving only the dragged title. When there's no room
//! between its new neighbours (8.2 and 8.1 leave nothing strictly between
//! them on a 0.1 overall), one neighbour side has to make room: either the
//! titles above shift up or the titles below shift down, each by the least
//! that keeps the list in order, and whichever plan touches fewer titles
//! (then fewer steps) wins.

use std::collections::HashMap;

use serde::Serialize;

use crate::db::{compute_overall, criteria_for, Media, Scores};

/// Most titles one reorder request may carry.
pub const MAX_LIST: usize = 5000;

/// A score in tenths, so 8.2 - 7.2 compares as exactly 1.0 (see duel.rs).
fn tenths(x: f64) -> i64 {
    (x * 10.0).round() as i64
}

/// The next 0.5-grid value strictly above / below `x`, inside 1.0-10.0.
fn grid_up(x: f64) -> Option<f64> {
    let t = tenths(x);
    let next = (t.div_euclid(5) + 1) * 5;
    (next <= 100).then(|| next as f64 / 10.0)
}

fn grid_down(x: f64) -> Option<f64> {
    let t = tenths(x);
    let next = if t.rem_euclid(5) == 0 { t - 5 } else { t.div_euclid(5) * 5 };
    (next >= 10).then(|| next as f64 / 10.0)
}

/// What the list is ranked by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Overall,
    Criterion(&'static str),
}

impl Key {
    /// "overall" or one of the media type's criteria.
    pub fn parse(media_type: &str, s: &str) -> Option<Key> {
        if s == "overall" {
            return Some(Key::Overall);
        }
        criteria_for(media_type).iter().find(|c| **c == s).map(|c| Key::Criterion(c))
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Key::Overall => "overall",
            Key::Criterion(c) => c,
        }
    }
}

/// One title as the planner sees it.
#[derive(Debug, Clone)]
struct Title {
    id: i64,
    media_type: String,
    /// Only titles rated in this app's stepper can move (FR-88's rule):
    /// an AniList-only rating copies one number into every criterion.
    movable: bool,
    scores: Scores,
    /// The stored overall, used until the title's criteria change (a seeded
    /// AniList overall can carry a decimal its criteria don't average to).
    stored_overall: f64,
}

impl Title {
    fn from_media(m: &Media) -> Option<Title> {
        let r = m.rating.as_ref()?;
        Some(Title {
            id: m.id,
            media_type: m.fields.media_type.clone(),
            movable: r.source == "app",
            scores: Scores { story: r.story, characters: r.characters, animation: r.animation.unwrap_or(0.0), audio: r.audio, enjoyment: r.enjoyment },
            stored_overall: r.overall,
        })
    }

    fn value(&self, key: Key, scores: &Scores) -> f64 {
        match key {
            Key::Overall if same_scores(&self.media_type, scores, &self.scores) => self.stored_overall,
            Key::Overall => compute_overall(&self.media_type, scores),
            Key::Criterion(c) => scores.get(c),
        }
    }

    /// One 0.5 step up (or down) on the criterion that should move next, or
    /// None when nothing can move that way.
    fn step(&self, key: Key, scores: &Scores, up: bool) -> Option<Scores> {
        let criterion = match key {
            Key::Criterion(c) => c,
            Key::Overall => {
                let movable = criteria_for(&self.media_type)
                    .iter()
                    .copied()
                    .filter(|c| if up { grid_up(scores.get(c)).is_some() } else { grid_down(scores.get(c)).is_some() });
                // Lowest first going up, highest first going down; criteria
                // order breaks ties, so the result is deterministic.
                if up {
                    movable.min_by_key(|c| tenths(scores.get(c)))?
                } else {
                    // max_by keeps the last of equals, so reverse the list
                    // to keep the first criterion on a tie.
                    movable.rev().max_by_key(|c| tenths(scores.get(c)))?
                }
            }
        };
        let next = if up { grid_up(scores.get(criterion)) } else { grid_down(scores.get(criterion)) }?;
        let mut s = *scores;
        s.set(criterion, next);
        Some(s)
    }

    /// Step up (or down) from `from` until `done` holds. None if it never
    /// does on the 1.0-10.0 scale.
    fn walk(&self, key: Key, from: &Scores, up: bool, done: impl Fn(f64) -> bool) -> Option<Scores> {
        let mut s = *from;
        // Every step moves one criterion 0.5, so 5 criteria x 18 steps bound it.
        for _ in 0..=100 {
            if done(self.value(key, &s)) {
                return Some(s);
            }
            s = self.step(key, &s, up)?;
        }
        None
    }

    /// The least change that puts the value strictly above `lo`, from below
    /// (a title already above stays).
    fn raise_above(&self, key: Key, from: &Scores, lo: f64) -> Option<Scores> {
        self.walk(key, from, true, |v| tenths(v) > tenths(lo))
    }

    fn lower_below(&self, key: Key, from: &Scores, hi: f64) -> Option<Scores> {
        self.walk(key, from, false, |v| tenths(v) < tenths(hi))
    }

    /// Strictly above `lo`, as low as the title can get there: from below it
    /// climbs to the first value past `lo`; from above it comes down as long
    /// as the next step would still be above `lo`.
    fn just_above(&self, key: Key, lo: f64) -> Option<Scores> {
        let mut s = self.raise_above(key, &self.scores, lo)?;
        while let Some(next) = self.step(key, &s, false).filter(|n| tenths(self.value(key, n)) > tenths(lo)) {
            s = next;
        }
        Some(s)
    }

    fn just_below(&self, key: Key, hi: f64) -> Option<Scores> {
        let mut s = self.lower_below(key, &self.scores, hi)?;
        while let Some(next) = self.step(key, &s, true).filter(|n| tenths(self.value(key, n)) < tenths(hi)) {
            s = next;
        }
        Some(s)
    }
}

fn same_scores(media_type: &str, a: &Scores, b: &Scores) -> bool {
    criteria_for(media_type).iter().all(|c| tenths(a.get(c)) == tenths(b.get(c)))
}

/// One criterion of one title moving from `from` to `to`; the same shape
/// POST /duel/apply takes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub criterion: String,
    pub from: f64,
    pub to: f64,
}

/// Why a title moves.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The title you dragged.
    Moved,
    /// A neighbour that shifts up to stay above the title below it.
    Raised,
    /// A neighbour that shifts down to stay below the title above it.
    Lowered,
}

/// Every change for one title.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    pub media_id: i64,
    pub role: Role,
    pub changes: Vec<Change>,
    /// The ranked value (overall or the criterion) before and after.
    pub value_from: f64,
    pub value_to: f64,
    /// For Moved: the titles it now sits between (the one above it, the one
    /// below it). For Raised: the title it has to stay above. For Lowered:
    /// the title it has to stay below. Each with its value after the plan.
    pub above_id: Option<i64>,
    pub above_value: Option<f64>,
    pub below_id: Option<i64>,
    pub below_value: Option<f64>,
}

impl Suggestion {
    /// `above_id` or `below_id` by name.
    pub fn media_id_of(&self, side: &str) -> Option<i64> {
        if side == "above" {
            self.above_id
        } else {
            self.below_id
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlanError {
    /// The moved title isn't in the list.
    NotInList,
    /// The moved title has an AniList-only rating.
    NotMovable,
    /// No combination of moves fits on 1.0-10.0 (or one would have to move
    /// an AniList-only rating).
    NoRoom,
}

/// The plan for one drop.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// Empty when the title already sits where it was dropped.
    pub suggestions: Vec<Suggestion>,
}

/// One candidate plan: new scores by title id, in the order they were set.
type Draft = Vec<(i64, Scores, Role)>;

/// FR-122/FR-123: the smallest score changes that make `order` hold around
/// `moved`. `order` is the list as you dropped it, top first: every rated
/// title in it, the moved one at its new index. The titles other than the
/// moved one are ranked again by their current value (ties keep the given
/// order), so a stale list on the page can't ask for a different order than
/// the drop itself.
pub fn plan(titles: &[&Media], order: &[i64], moved: i64, key: Key) -> Result<Plan, PlanError> {
    let by_id: HashMap<i64, Title> = titles.iter().filter_map(|m| Title::from_media(m)).map(|t| (t.id, t)).collect();
    let index = order.iter().position(|id| *id == moved).ok_or(PlanError::NotInList)?;
    let x = by_id.get(&moved).ok_or(PlanError::NotInList)?;
    if !x.movable {
        return Err(PlanError::NotMovable);
    }
    let mut rest: Vec<&Title> = order.iter().filter(|id| **id != moved).filter_map(|id| by_id.get(id)).collect();
    rest.sort_by_key(|t| std::cmp::Reverse(tenths(t.value(key, &t.scores))));
    let index = index.min(rest.len());
    // Nearest first on both sides.
    let upper: Vec<&Title> = rest[..index].iter().rev().copied().collect();
    let lower: Vec<&Title> = rest[index..].to_vec();
    let val = |t: &Title| t.value(key, &t.scores);
    let hi = upper.first().map(|t| val(t));
    let lo = lower.first().map(|t| val(t));

    // 1. Only the moved title.
    let xv = val(x);
    let fits = |v: f64| lo.is_none_or(|lo| tenths(v) > tenths(lo)) && hi.is_none_or(|hi| tenths(v) < tenths(hi));
    if fits(xv) {
        return Ok(Plan { suggestions: Vec::new() });
    }
    let alone = if hi.is_some_and(|hi| tenths(xv) >= tenths(hi)) {
        x.lower_below(key, &x.scores, hi.unwrap_or(0.0))
    } else {
        x.raise_above(key, &x.scores, lo.unwrap_or(0.0))
    };
    let mut candidates: Vec<Draft> = Vec::new();
    if let Some(s) = alone.filter(|s| fits(x.value(key, s))) {
        candidates.push(vec![(x.id, s, Role::Moved)]);
    } else {
        // 2. Make room: the moved title goes just past one neighbour, and
        // the other side shifts away from it as far as it has to.
        let cascade = |x_scores: Scores, side: &[&Title], up: bool| -> Option<Draft> {
            let mut prev = x.value(key, &x_scores);
            let mut draft = vec![(x.id, x_scores, Role::Moved)];
            for t in side {
                let v = val(t);
                let clear = if up { tenths(v) > tenths(prev) } else { tenths(v) < tenths(prev) };
                if clear {
                    break;
                }
                if !t.movable {
                    return None;
                }
                let s = if up { t.raise_above(key, &t.scores, prev)? } else { t.lower_below(key, &t.scores, prev)? };
                prev = t.value(key, &s);
                draft.push((t.id, s, if up { Role::Raised } else { Role::Lowered }));
            }
            Some(draft)
        };
        // The titles above make room: the moved title sits just over the one below.
        // At an end of the list there's no neighbour on that side, so the
        // moved title goes as far as the scale lets it (just inside 1-10).
        let up_plan = x.just_above(key, lo.unwrap_or(0.9)).and_then(|s| cascade(s, &upper, true));
        let down_plan = x.just_below(key, hi.unwrap_or(10.1)).and_then(|s| cascade(s, &lower, false));
        candidates.extend(up_plan);
        candidates.extend(down_plan);
    }

    // Fewest titles changed, then fewest 0.5 steps in all.
    let steps = |d: &Draft| -> i64 {
        d.iter()
            .map(|(id, s, _)| {
                let t = &by_id[id];
                criteria_for(&t.media_type).iter().map(|c| (tenths(s.get(c)) - tenths(t.scores.get(c))).abs()).sum::<i64>()
            })
            .sum()
    };
    let changed = |d: &Draft| d.iter().filter(|(id, s, _)| !same_scores(&by_id[id].media_type, s, &by_id[id].scores)).count();
    let best = candidates.into_iter().min_by_key(|d| (changed(d), steps(d))).ok_or(PlanError::NoRoom)?;

    // The value each title ends at, for the reasons.
    let after: HashMap<i64, f64> = best.iter().map(|(id, s, _)| (*id, by_id[id].value(key, s))).collect();
    let final_val = |t: &Title| after.get(&t.id).copied().unwrap_or_else(|| val(t));
    let mut out = Vec::new();
    for (i, (id, s, role)) in best.iter().enumerate() {
        let t = &by_id[id];
        let changes: Vec<Change> = criteria_for(&t.media_type)
            .iter()
            .filter(|c| tenths(s.get(c)) != tenths(t.scores.get(c)))
            .map(|c| Change { criterion: c.to_string(), from: t.scores.get(c), to: s.get(c) })
            .collect();
        if changes.is_empty() {
            continue;
        }
        // Each neighbour's reason is the title just before it in the chain.
        let prev = if i == 0 { None } else { by_id.get(&best[i - 1].0) };
        let (above, below) = match role {
            Role::Moved => (upper.first().copied(), lower.first().copied()),
            Role::Raised => (None, prev),
            Role::Lowered => (prev, None),
        };
        out.push(Suggestion {
            media_id: *id,
            role: role.clone(),
            changes,
            value_from: val(t),
            value_to: t.value(key, s),
            above_id: above.map(|a| a.id),
            above_value: above.map(final_val),
            below_id: below.map(|b| b.id),
            below_value: below.map(final_val),
        });
    }
    Ok(Plan { suggestions: out })
}
