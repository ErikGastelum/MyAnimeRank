//! Stalled shows (PRD 4.63): anime you're watching with an episode to watch,
//! that you haven't got any further in for a while.
//!
//! What counts is the last time your progress or status changed
//! (`media.active_at`), not the last edit: scoring a show or writing a note
//! isn't watching it. A show that only waits for its next episode is never
//! stalled, and one whose next episode came out late has had that episode for
//! as long as it's been out. AniList says when the next episode airs and when
//! a show ended (the `airing` table, upcoming.rs); the ones between are taken
//! to be a week apart, except across a break before the next one.

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::db::{now_iso, Db, DbResult};
use crate::upcoming::WATCHING;

const DAY: i64 = 24 * 3600;
/// This long without an episode, though there was one to watch.
const STALLED_AFTER: i64 = 21 * DAY;
const WEEK: i64 = 7 * DAY;
/// How long after your last one the next episode is taken to have come out at
/// the latest, when a longer break hides when it did.
const OUT_BY: i64 = 21 * DAY;

/// What AniList last said about a show, and how far you are in it.
#[derive(Debug, Clone, Default)]
struct Show {
    status: Option<String>,
    /// (episode, when it airs)
    next: Option<(i64, i64)>,
    ended_on: Option<String>,
    episodes: Option<i64>,
    progress: i64,
}

impl Show {
    /// When the first episode you haven't watched came out, or will. None when
    /// there's none, or AniList doesn't say: on a break without a date, how
    /// many episodes are out isn't known.
    fn out_since(&self, active: i64, now: i64) -> Option<i64> {
        let unseen = self.progress + 1;
        let (last, at) = match self.next {
            Some(next) => next,
            None if self.status.as_deref() == Some("FINISHED") => (self.episodes?, self.ended()),
            None => return None,
        };
        if unseen > last {
            return None;
        }
        let weekly = at.saturating_sub(WEEK * (last - unseen));
        if unseen == last || at <= now + WEEK {
            return Some(weekly);
        }
        // A break before the next one: those before it are out already, the
        // last of them by now, but not when.
        Some((now - WEEK * (last - 1 - unseen)).min(active + OUT_BY).min(now))
    }

    /// Long ago when the day isn't known.
    fn ended(&self) -> i64 {
        let day = self.ended_on.as_deref().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
        day.and_then(|d| d.and_hms_opt(0, 0, 0)).map_or(0, |t| t.and_utc().timestamp())
    }

    /// Episodes out that you haven't watched.
    fn left(&self, now: i64) -> i64 {
        let out = match self.next {
            Some((episode, at)) => episode - (at > now) as i64,
            None => self.episodes.unwrap_or(0),
        };
        (out - self.progress).max(0)
    }

    /// `active` is when you last got further in it, `kept` when you last said
    /// you're still watching it.
    fn stalled(&self, active: i64, kept: Option<i64>, now: i64) -> bool {
        self.out_since(active, now).is_some_and(|out| now - out.max(active).max(kept.unwrap_or(0)) >= STALLED_AFTER)
    }
}

fn seconds(ts: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.timestamp())
}

/// Marks that a title got further, or changed status, at `ts`.
pub(crate) fn set_active(conn: &Connection, media_id: i64, ts: &str) -> DbResult<()> {
    conn.execute("UPDATE media SET active_at = ? WHERE id = ?", params![ts, media_id])?;
    Ok(())
}

impl Db {
    /// The same, for what changed on AniList.
    pub fn set_active(&self, media_id: i64, ts: &str) -> DbResult<()> {
        set_active(&self.conn(), media_id, ts)
    }

    /// The stalled shows, the ones you dropped off last first.
    pub(crate) fn stalled_list(&self, now: DateTime<Utc>) -> DbResult<Vec<Value>> {
        let now = now.timestamp();
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT m.id, m.anilist_id, m.title, m.title_english, m.cover_url, m.status, m.progress, m.episodes, m.active_at, m.kept_at,
                    a.status, a.episode, a.airing_at, a.ended_on
             FROM media m JOIN airing a ON a.anilist_id = m.anilist_id
             WHERE {WATCHING} AND m.active_at IS NOT NULL ORDER BY m.id"
        ))?;
        let mut rows = stmt.query([])?;
        let mut list = Vec::new();
        while let Some(r) = rows.next()? {
            let show = Show {
                status: r.get(10)?,
                next: r.get::<_, Option<i64>>(11)?.zip(r.get(12)?),
                ended_on: r.get(13)?,
                episodes: r.get(7)?,
                progress: r.get(6)?,
            };
            let Some(active) = seconds(&r.get::<_, String>(8)?) else { continue };
            let kept = r.get::<_, Option<String>>(9)?.and_then(|k| seconds(&k));
            if !show.stalled(active, kept, now) {
                continue;
            }
            list.push((
                active,
                json!({
                    "media_id": r.get::<_, i64>(0)?, "anilist_id": r.get::<_, i64>(1)?,
                    "title": r.get::<_, Option<String>>(2)?, "title_english": r.get::<_, Option<String>>(3)?,
                    "cover_url": r.get::<_, Option<String>>(4)?, "status": r.get::<_, String>(5)?,
                    "progress": show.progress, "episodes": show.episodes, "left": show.left(now),
                    "finished": show.next.is_none(), "active_at": active,
                }),
            ));
        }
        list.sort_by_key(|(active, _)| std::cmp::Reverse(*active));
        Ok(list.into_iter().map(|(_, show)| show).collect())
    }

    /// You're still watching it: off the list until it has been as long again.
    /// `kept` false takes that back. Only kept here, AniList isn't told. False
    /// when you aren't watching such a show.
    pub fn keep_stalled(&self, media_id: i64, kept: bool) -> DbResult<bool> {
        let changed = self
            .conn()
            .execute(&format!("UPDATE media AS m SET kept_at = ?1 WHERE m.id = ?2 AND {WATCHING}"), params![kept.then(now_iso), media_id])?;
        Ok(changed > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const LONG_AGO: i64 = NOW - 100 * DAY;

    fn airing(progress: i64, next: Option<(i64, i64)>) -> Show {
        Show { status: Some("RELEASING".into()), next, episodes: Some(12), progress, ..Default::default() }
    }

    fn finished(progress: i64, ended_days_ago: i64) -> Show {
        let day = DateTime::from_timestamp(NOW - ended_days_ago * DAY, 0).unwrap().date_naive().to_string();
        Show { status: Some("FINISHED".into()), ended_on: Some(day), episodes: Some(12), progress, ..Default::default() }
    }

    #[test]
    fn a_finished_show_stalls_after_three_weeks_without_an_episode() {
        let show = finished(4, 1000);
        assert!(show.stalled(NOW - 21 * DAY, None, NOW));
        assert!(!show.stalled(NOW - 21 * DAY + 1, None, NOW));
        assert_eq!(show.left(NOW), 8);
        assert!(!finished(12, 1000).stalled(LONG_AGO, None, NOW), "nothing left to watch");
        let unknown = Show { episodes: None, ..finished(4, 1000) };
        assert!(!unknown.stalled(LONG_AGO, None, NOW), "nobody knows if there is more");
        for ended_on in [None, Some("2020".to_string())] {
            assert!(Show { ended_on, ..finished(4, 0) }.stalled(LONG_AGO, None, NOW));
        }
    }

    #[test]
    fn waiting_for_the_next_episode_isnt_stalled() {
        let soon = NOW + DAY;
        assert!(!airing(5, Some((6, soon))).stalled(LONG_AGO, None, NOW), "up to date");
        assert!(!airing(5, Some((6, NOW + 60 * DAY))).stalled(LONG_AGO, None, NOW), "up to date, before a long break");
        assert!(!airing(5, None).stalled(LONG_AGO, None, NOW), "on a break, no date");
        assert!(!airing(0, Some((1, soon))).stalled(LONG_AGO, None, NOW), "not out yet");
        // Three behind: the first of them has been out for 20 days.
        assert!(!airing(2, Some((6, soon))).stalled(LONG_AGO, None, NOW));
        assert!(airing(1, Some((6, soon))).stalled(LONG_AGO, None, NOW));
        assert!(!airing(1, Some((6, soon))).stalled(NOW - 5 * DAY, None, NOW), "behind, but watching");
        assert_eq!((airing(1, Some((6, soon))).left(NOW), airing(1, Some((6, NOW))).left(NOW)), (4, 5));
    }

    #[test]
    fn a_long_break_before_the_next_episode_doesnt_hide_a_show() {
        for days in [3, 8, 20, 80, 400] {
            let next = Some((13, NOW + days * DAY));
            assert!(airing(5, next).stalled(NOW - 365 * DAY, None, NOW), "7 behind, {days} days to go");
            // Within a week of the next one, the last came out just now.
            assert_eq!(airing(11, next).stalled(NOW - 365 * DAY, None, NOW), days > 7, "1 behind, {days} days to go");
            assert!(!airing(12, next).stalled(NOW - 365 * DAY, None, NOW), "up to date, {days} days to go");
            assert!(!airing(5, next).stalled(NOW - 20 * DAY, None, NOW), "behind, but watching");
            assert!(!airing(5, next).stalled(LONG_AGO, Some(NOW - 20 * DAY), NOW), "kept");
        }
        // One episode a month: this one may have come out yesterday.
        let monthly = airing(5, Some((7, NOW + 29 * DAY)));
        assert!(!monthly.stalled(NOW - 31 * DAY, None, NOW));
        assert!(monthly.stalled(NOW - 42 * DAY, None, NOW));
    }

    #[test]
    fn an_episode_that_came_late_starts_the_wait_over() {
        assert!(!finished(11, 2).stalled(LONG_AGO, None, NOW), "the last one came out two days ago");
        assert!(finished(11, 22).stalled(LONG_AGO, None, NOW));
        assert!(finished(4, 2).stalled(LONG_AGO, None, NOW), "it had others to watch long before");
    }

    #[test]
    fn still_watching_gives_it_three_more_weeks() {
        let show = finished(4, 1000);
        assert!(!show.stalled(LONG_AGO, Some(NOW - 20 * DAY), NOW));
        assert!(show.stalled(LONG_AGO, Some(NOW - 21 * DAY), NOW));
    }
}
