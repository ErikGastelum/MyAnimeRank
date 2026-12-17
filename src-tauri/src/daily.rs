//! Daily duel and achievements (backlog ideas 42 and 45, PRD 4.28).
//!
//! The daily duel is one This or That? pick a day per media type, picked by
//! the same rules as a round of size 1 (FR-87, FR-88) and answered through
//! the same suggestion math (FR-91). A day counts toward the streak when at
//! least one media type's daily duel was answered. Days are the computer's
//! local calendar days, as `YYYY-MM-DD`.
//!
//! Achievements are badges computed from counts the library already keeps.
//! Everything here is pure: `Db` reads the counts and keeps when each badge
//! was first earned.

use std::collections::BTreeSet;

use chrono::{Duration, Local, NaiveDate};
use serde::Serialize;
use serde_json::{json, Value};

/// Today's local date, as the daily duel stores it.
pub fn today() -> String {
    Local::now().date_naive().format("%Y-%m-%d").to_string()
}

fn parse(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}

/// FR-172: the streak, from every day with an answered daily duel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Streak {
    /// Days in a row up to today, or up to yesterday while today isn't
    /// answered yet (the streak is still alive until today ends).
    pub current: i64,
    /// The longest run ever.
    pub best: i64,
    /// Whether today already counts.
    pub today_done: bool,
}

pub fn streak(days: &[String], today: &str) -> Streak {
    let set: BTreeSet<NaiveDate> = days.iter().filter_map(|d| parse(d)).collect();
    let Some(today) = parse(today) else { return Streak { current: 0, best: 0, today_done: false } };
    let today_done = set.contains(&today);
    let mut cursor = if today_done { today } else { today - Duration::days(1) };
    let mut current = 0;
    while set.contains(&cursor) {
        current += 1;
        cursor -= Duration::days(1);
    }
    let (mut best, mut run, mut prev): (i64, i64, Option<NaiveDate>) = (0, 0, None);
    for d in &set {
        run = if prev.is_some_and(|p| *d - p == Duration::days(1)) { run + 1 } else { 1 };
        best = best.max(run);
        prev = Some(*d);
    }
    Streak { current, best, today_done }
}

/// An earned badge: its id and when it was first earned.
pub type Earned = (String, String);

/// What the achievements are measured on (FR-173).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Counts {
    /// Titles rated in this app's stepper (source 'app'), per media type.
    pub rated_anime: i64,
    pub rated_manga: i64,
    /// This or That? picks answered (not skipped), daily duels included.
    pub duel_picks: i64,
    /// Rank your backlog answers (not skipped).
    pub backlog_picks: i64,
    /// The best calibration health of the two media types, if either has one.
    pub calibration: Option<i64>,
    /// The longest daily duel streak.
    pub best_streak: i64,
}

/// One badge's rule.
pub struct Badge {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub target: i64,
    progress: fn(&Counts) -> i64,
}

/// FR-173: every badge, in the order the page shows them.
pub const BADGES: &[Badge] = &[
    Badge { id: "rated_10", name: "Getting started", description: "Rate 10 titles in the app", target: 10, progress: |c| c.rated_anime + c.rated_manga },
    Badge { id: "rated_50", name: "Half century", description: "Rate 50 titles in the app", target: 50, progress: |c| c.rated_anime + c.rated_manga },
    Badge { id: "rated_100", name: "Centurion", description: "Rate 100 titles in the app", target: 100, progress: |c| c.rated_anime + c.rated_manga },
    Badge { id: "rated_250", name: "Archivist", description: "Rate 250 titles in the app", target: 250, progress: |c| c.rated_anime + c.rated_manga },
    Badge { id: "both_shelves", name: "Both shelves", description: "Rate 10 anime and 10 manga", target: 10, progress: |c| c.rated_anime.min(c.rated_manga) },
    Badge { id: "duel_50", name: "Second opinion", description: "Answer 50 This or That? picks", target: 50, progress: |c| c.duel_picks },
    Badge { id: "duel_250", name: "Cross-examiner", description: "Answer 250 This or That? picks", target: 250, progress: |c| c.duel_picks },
    Badge { id: "calibration_90", name: "Dialed in", description: "Reach 90 calibration health in anime or manga", target: 90, progress: |c| c.calibration.unwrap_or(0) },
    Badge { id: "backlog_25", name: "Queue master", description: "Answer 25 Rank your backlog picks", target: 25, progress: |c| c.backlog_picks },
    Badge { id: "streak_3", name: "Habit forming", description: "Answer the daily duel 3 days in a row", target: 3, progress: |c| c.best_streak },
    Badge { id: "streak_10", name: "Ten days running", description: "Answer the daily duel 10 days in a row", target: 10, progress: |c| c.best_streak },
    Badge { id: "streak_30", name: "Month of duels", description: "Answer the daily duel 30 days in a row", target: 30, progress: |c| c.best_streak },
];

/// The ids of the badges `counts` meets right now.
pub fn met(counts: &Counts) -> Vec<&'static str> {
    BADGES.iter().filter(|b| (b.progress)(counts) >= b.target).map(|b| b.id).collect()
}

/// FR-173/FR-174: every badge with its progress. `earned` is each earned
/// badge's id and when it was first earned; an earned badge stays earned
/// even if its count later drops. `new` lists ids earned by this call.
pub fn list(counts: &Counts, earned: &[Earned], new: &[&str]) -> Value {
    let badges: Vec<Value> = BADGES
        .iter()
        .map(|b| {
            let at = earned.iter().find(|(id, _)| id == b.id).map(|(_, at)| at.clone());
            let progress = (b.progress)(counts);
            json!({
                "id": b.id, "name": b.name, "description": b.description,
                "target": b.target, "progress": progress.min(b.target),
                "unlocked": at.is_some(), "unlocked_at": at,
            })
        })
        .collect();
    let unlocked = badges.iter().filter(|b| b["unlocked"] == true).count();
    json!({"badges": badges, "unlocked": unlocked, "total": BADGES.len(), "new": new})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn days(d: &[&str]) -> Vec<String> {
        d.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn streak_counts_back_from_today_or_yesterday() {
        let d = days(&["2026-12-10", "2026-12-11", "2026-12-12", "2026-12-15", "2026-12-16"]);
        assert_eq!(streak(&d, "2026-12-16"), Streak { current: 2, best: 3, today_done: true });
        // Today not answered yet: yesterday's run is still alive.
        assert_eq!(streak(&d, "2026-12-17"), Streak { current: 2, best: 3, today_done: false });
        // A whole day missed breaks it.
        assert_eq!(streak(&d, "2026-12-18").current, 0);
        assert_eq!(streak(&[], "2026-12-18"), Streak { current: 0, best: 0, today_done: false });
        // Across a month end, duplicates ignored.
        let d = days(&["2026-11-30", "2026-12-01", "2026-12-01", "2026-12-02"]);
        assert_eq!(streak(&d, "2026-12-02"), Streak { current: 3, best: 3, today_done: true });
    }

    #[test]
    fn badges_follow_their_counts() {
        let c = Counts { rated_anime: 95, rated_manga: 10, duel_picks: 49, calibration: Some(90), best_streak: 3, ..Default::default() };
        let m = met(&c);
        for id in ["rated_10", "rated_50", "rated_100", "both_shelves", "calibration_90", "streak_3"] {
            assert!(m.contains(&id), "{id}");
        }
        for id in ["rated_250", "duel_50", "streak_10", "backlog_25"] {
            assert!(!m.contains(&id), "{id}");
        }
        let v = list(&c, &[("rated_10".into(), "2026-12-01T00:00:00Z".into())], &[]);
        assert_eq!(v["badges"][0]["unlocked"], true);
        assert_eq!(v["badges"][1]["unlocked"], false);
        // Progress is capped at the target.
        assert_eq!(v["badges"][0]["progress"], 10);
        assert_eq!(v["total"], BADGES.len());
    }
}
