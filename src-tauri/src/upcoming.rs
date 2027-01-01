//! Sequel radar and airing calendar (backlog ideas 28 and 29, PRD 4.43).
//!
//! What AniList said last is stored, so both pages open at once and offline;
//! the page asks for a check while the app is open and `*_due` decides whether
//! anything is old enough to ask AniList again. Nothing runs when the app is
//! closed. Titles are keyed by AniList id, so deleting one and adding it back
//! doesn't make an old sequel news again.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Value};

use crate::anilist::{AiringShow, Sequel, SequelsOf};
use crate::db::{Db, DbResult};

/// How many titles one AniList request asks about (its largest page).
pub const BATCH: usize = 50;
/// A rated title's sequels are looked up once a day.
const SEQUELS_EVERY: i64 = 24 * 3600;
/// Air dates move now and then, so they're read again after this long...
const AIRING_EVERY: i64 = 6 * 3600;
/// ...and once an episode has aired, to learn when the next one does. If
/// AniList hasn't moved on yet, this long goes by before asking again.
const AIRED_RETRY: i64 = 10 * 60;

/// Statuses that put a sequel on the radar.
const COMING: [&str; 3] = ["NOT_YET_RELEASED", "RELEASING", "HIATUS"];

pub(crate) const WATCHING: &str = "m.media_type = 'anime' AND m.status IN ('watching','rewatching')";

/// What a check found out about a sequel that you haven't seen yet.
/// `known` is the status stored before (None: never stored); `since` is when
/// the rated title was last checked (None: its first check, where everything
/// found is old news).
fn news(known: Option<&str>, now: &Sequel, since: Option<i64>) -> Option<&'static str> {
    let released = now.status != "NOT_YET_RELEASED";
    match (known, since) {
        (Some("NOT_YET_RELEASED"), _) if released && now.status != "CANCELLED" => Some("released"),
        (Some(_), _) | (None, None) => None,
        (None, Some(t)) if released => started_since(now, t).then_some("released"),
        (None, Some(_)) => Some("announced"),
    }
}

/// Whether a sequel came out since a check. If not (or its full date isn't
/// known), it's a link AniList added late, not a new sequel.
fn started_since(s: &Sequel, check: i64) -> bool {
    let started = s.start_date.as_deref().and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
    let check = DateTime::from_timestamp(check, 0).map(|t| t.date_naive());
    matches!((started, check), (Some(s), Some(c)) if s >= c)
}

/// A sequel is stored once it's coming, and kept up to date from then on. One
/// that has finished is only stored when it came out since the last check.
fn worth_storing(known: bool, s: &Sequel, since: Option<i64>) -> bool {
    known || COMING.contains(&s.status.as_str()) || (s.status == "FINISHED" && since.is_some_and(|t| started_since(s, t)))
}

impl Db {
    /// The rated titles (AniList ids) whose sequels are due a check, never
    /// checked and longest ago first; at most one request's worth.
    pub fn sequels_due(&self, now: DateTime<Utc>) -> DbResult<Vec<i64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.anilist_id FROM media m JOIN rating r ON r.media_id = m.id
             LEFT JOIN sequel_check c ON c.source_id = m.anilist_id
             WHERE c.checked_at IS NULL OR c.checked_at <= ?1
             ORDER BY c.checked_at, m.id LIMIT ?2",
        )?;
        let ids = stmt.query_map(params![now.timestamp() - SEQUELS_EVERY, BATCH as i64], |r| r.get(0))?.collect();
        ids
    }

    /// Stores one answer about `asked`. A title AniList left out (deleted
    /// there) counts as checked and keeps the links it had.
    pub fn save_sequels(&self, asked: &[i64], found: &[SequelsOf], now: DateTime<Utc>) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for source in found {
            let since: Option<i64> = tx
                .query_row("SELECT checked_at FROM sequel_check WHERE source_id = ?", [source.anilist_id], |r| r.get(0))
                .optional()?;
            tx.execute("DELETE FROM sequel_link WHERE source_id = ?", [source.anilist_id])?;
            for s in &source.sequels {
                let known: Option<String> =
                    tx.query_row("SELECT status FROM sequel WHERE anilist_id = ?", [s.anilist_id], |r| r.get(0)).optional()?;
                if !worth_storing(known.is_some(), s, since) {
                    continue;
                }
                tx.execute(
                    "INSERT INTO sequel (anilist_id, media_type, title, title_english, cover_url, format, status, start_date, episode, airing_at, news)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
                     ON CONFLICT(anilist_id) DO UPDATE SET title = excluded.title, title_english = excluded.title_english,
                       cover_url = excluded.cover_url, format = excluded.format, status = excluded.status, start_date = excluded.start_date,
                       episode = excluded.episode, airing_at = excluded.airing_at, news = COALESCE(excluded.news, news)",
                    params![
                        s.anilist_id, s.media_type, s.title, s.title_english, s.cover_url, s.format, s.status, s.start_date,
                        s.next.map(|n| n.0), s.next.map(|n| n.1), news(known.as_deref(), s, since),
                    ],
                )?;
                tx.execute("INSERT OR IGNORE INTO sequel_link (source_id, sequel_id) VALUES (?, ?)", [source.anilist_id, s.anilist_id])?;
            }
        }
        for id in asked {
            tx.execute("INSERT OR REPLACE INTO sequel_check (source_id, checked_at) VALUES (?, ?)", [*id, now.timestamp()])?;
        }
        tx.commit()
    }

    /// Everything you're watching, when any of it is due a check: one request
    /// covers 50 shows, so there's nothing to save by asking for fewer.
    pub fn airing_due(&self, now: DateTime<Utc>) -> DbResult<Vec<i64>> {
        let now = now.timestamp();
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT m.anilist_id, a.checked_at, a.airing_at FROM media m LEFT JOIN airing a ON a.anilist_id = m.anilist_id
             WHERE {WATCHING} ORDER BY m.id"
        ))?;
        let shows: Vec<(i64, Option<i64>, Option<i64>)> =
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<DbResult<_>>()?;
        let due = shows.iter().any(|(_, checked, airs)| match checked {
            None => true,
            Some(c) => *c <= now - AIRING_EVERY || (airs.is_some_and(|t| t <= now) && *c <= now - AIRED_RETRY),
        });
        Ok(if due { shows.into_iter().map(|s| s.0).collect() } else { Vec::new() })
    }

    /// Stores one answer about `asked`; a show AniList left out has no date.
    pub fn save_airing(&self, asked: &[i64], found: &[AiringShow], now: DateTime<Utc>) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for id in asked {
            let show = found.iter().find(|s| s.anilist_id == *id);
            let next = show.and_then(|s| s.next);
            tx.execute(
                "INSERT OR REPLACE INTO airing (anilist_id, status, episode, airing_at, ended_on, checked_at) VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    id, show.and_then(|s| s.status.as_deref()), next.map(|n| n.0), next.map(|n| n.1),
                    show.and_then(|s| s.ended_on.as_deref()), now.timestamp(),
                ],
            )?;
        }
        tx.commit()
    }

    /// Both lists as last checked, for the library as it is now, whether
    /// either is due a check, and the stalled shows (stalled.rs), which go by
    /// the same air dates.
    pub fn upcoming(&self, now: DateTime<Utc>) -> DbResult<Value> {
        Ok(json!({
            "airing": self.airing_list()?,
            "airing_unchecked": self.airing_unchecked()?,
            "sequels": self.sequel_list()?,
            "stalled": self.stalled_list(now)?,
            "airing_due": !self.airing_due(now)?.is_empty(),
            "sequels_due": !self.sequels_due(now)?.is_empty(),
        }))
    }

    /// The shows you're watching that still have episodes to air: the next to
    /// air first, the ones without a date last.
    fn airing_list(&self) -> DbResult<Vec<Value>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT m.id, m.anilist_id, m.title, m.title_english, m.cover_url, m.status, m.progress, m.episodes, a.episode, a.airing_at
             FROM media m JOIN airing a ON a.anilist_id = m.anilist_id
             WHERE {WATCHING} AND (a.airing_at IS NOT NULL OR a.status IN ('RELEASING','HIATUS','NOT_YET_RELEASED'))
             ORDER BY a.airing_at IS NULL, a.airing_at, COALESCE(m.title_english, m.title)"
        ))?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({
                "media_id": r.get::<_, i64>(0)?, "anilist_id": r.get::<_, i64>(1)?,
                "title": r.get::<_, Option<String>>(2)?, "title_english": r.get::<_, Option<String>>(3)?,
                "cover_url": r.get::<_, Option<String>>(4)?, "status": r.get::<_, String>(5)?,
                "progress": r.get::<_, i64>(6)?, "episodes": r.get::<_, Option<i64>>(7)?,
                "next_episode": r.get::<_, Option<i64>>(8)?, "airing_at": r.get::<_, Option<i64>>(9)?,
            }))
        })?;
        rows.collect()
    }

    /// The shows you're watching (AniList ids) AniList hasn't been asked about
    /// yet, so nobody knows whether they still air.
    fn airing_unchecked(&self) -> DbResult<Vec<i64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT m.anilist_id FROM media m LEFT JOIN airing a ON a.anilist_id = m.anilist_id
             WHERE {WATCHING} AND a.anilist_id IS NULL ORDER BY m.id"
        ))?;
        let ids = stmt.query_map([], |r| r.get(0))?.collect();
        ids
    }

    /// The radar: sequels of titles that are rated now, that you haven't
    /// started. One in Planning stays, without its "announced" news: you
    /// knew. `source` is the rated title it follows, your favorite of them
    /// when there are several.
    fn sequel_list(&self) -> DbResult<Vec<Value>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT s.anilist_id, s.media_type, s.title, s.title_english, s.cover_url, s.format, s.status, s.start_date, s.episode, s.airing_at,
                    s.news, s.dismissed, own.status, src.title, src.title_english, r.overall
             FROM sequel s
             JOIN sequel_link l ON l.sequel_id = s.anilist_id
             JOIN media src ON src.anilist_id = l.source_id
             JOIN rating r ON r.media_id = src.id
             LEFT JOIN media own ON own.anilist_id = s.anilist_id
             WHERE s.status != 'CANCELLED' AND (own.status IS NULL OR own.status = 'planning')
             ORDER BY r.overall, src.id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, sequel_json(r)?)))?;
        // Best source last, so it's the one left standing.
        let by_id: BTreeMap<i64, Value> = rows.collect::<DbResult<_>>()?;
        let mut list: Vec<Value> = by_id.into_values().collect();
        list.sort_by_key(|s| s["title_english"].as_str().or(s["title"].as_str()).unwrap_or_default().to_lowercase());
        Ok(list)
    }

    /// You've been shown the news about these.
    pub fn sequels_seen(&self, ids: &[i64]) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for id in ids {
            tx.execute("UPDATE sequel SET news = NULL WHERE anilist_id = ?", [id])?;
        }
        tx.commit()
    }

    /// Hides a sequel from the radar for good, or brings it back. False when
    /// it isn't on it.
    pub fn hide_sequel(&self, anilist_id: i64, hidden: bool) -> DbResult<bool> {
        let changed = self.conn().execute("UPDATE sequel SET dismissed = ?, news = NULL WHERE anilist_id = ?", params![hidden, anilist_id])?;
        Ok(changed > 0)
    }
}

fn sequel_json(r: &Row<'_>) -> DbResult<Value> {
    let (news, hidden, own): (Option<String>, bool, Option<String>) = (r.get(10)?, r.get(11)?, r.get(12)?);
    let news = news.filter(|n| !hidden && (own.is_none() || n == "released"));
    Ok(json!({
        "anilist_id": r.get::<_, i64>(0)?, "media_type": r.get::<_, String>(1)?,
        "title": r.get::<_, Option<String>>(2)?, "title_english": r.get::<_, Option<String>>(3)?,
        "cover_url": r.get::<_, Option<String>>(4)?, "format": r.get::<_, Option<String>>(5)?,
        "airing_status": r.get::<_, String>(6)?, "start_date": r.get::<_, Option<String>>(7)?,
        "next_episode": r.get::<_, Option<i64>>(8)?, "airing_at": r.get::<_, Option<i64>>(9)?,
        "news": news, "hidden": hidden, "in_planning": own.is_some(),
        "source": { "title": r.get::<_, Option<String>>(13)?, "title_english": r.get::<_, Option<String>>(14)?, "score": r.get::<_, f64>(15)? },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequel(status: &str, start: Option<&str>) -> Sequel {
        Sequel { anilist_id: 1, media_type: "anime".into(), status: status.into(), start_date: start.map(Into::into), ..Default::default() }
    }

    #[test]
    fn only_what_changed_since_a_check_is_news() {
        let since = Some(1_000);
        assert_eq!(news(None, &sequel("NOT_YET_RELEASED", None), None), None, "a first check is a baseline");
        assert_eq!(news(None, &sequel("NOT_YET_RELEASED", None), since), Some("announced"));
        for status in ["RELEASING", "HIATUS", "FINISHED"] {
            assert_eq!(news(None, &sequel(status, Some("1970-01-01")), since), Some("released"), "{status}, since the check");
            for old in [Some("1969-12-31"), Some("1969"), None] {
                assert_eq!(news(None, &sequel(status, old), since), None, "{status} since {old:?}: a link AniList added late");
            }
        }
        assert_eq!(news(Some("NOT_YET_RELEASED"), &sequel("RELEASING", None), since), Some("released"));
        assert_eq!(news(Some("NOT_YET_RELEASED"), &sequel("FINISHED", None), since), Some("released"));
        for (known, now) in [("NOT_YET_RELEASED", "NOT_YET_RELEASED"), ("NOT_YET_RELEASED", "CANCELLED"), ("RELEASING", "FINISHED"), ("HIATUS", "RELEASING")] {
            assert_eq!(news(Some(known), &sequel(now, None), since), None, "{known} to {now}");
        }
    }

    #[test]
    fn a_finished_sequel_counts_only_when_it_came_out_since_the_last_check() {
        let since = DateTime::parse_from_rfc3339("2026-12-01T12:00:00Z").unwrap().timestamp();
        let finished = |start| sequel("FINISHED", start);
        assert!(worth_storing(false, &finished(Some("2026-12-10")), Some(since)));
        assert!(!worth_storing(false, &finished(Some("2026-12-10")), None), "a baseline doesn't list what's out");
        assert!(!worth_storing(false, &finished(Some("1998-04-03")), Some(since)), "a link AniList added late");
        assert!(!worth_storing(false, &finished(Some("2026")), Some(since)));
        assert!(!worth_storing(false, &finished(None), Some(since)));
        assert!(!worth_storing(false, &sequel("CANCELLED", None), Some(since)));
        assert!(worth_storing(true, &finished(None), None), "one on the radar is kept up to date");
    }
}
