//! On this day (PRD 4.66): what you started and finished on a date in past
//! years, rewatches and rereads included.
//!
//! It goes by the dates a title's page shows, yours or AniList's, and the
//! rewatch log. A date known only to the month or the year belongs to no day,
//! so it's left out. In a year without a February 29, what happened on one is
//! shown on the 28th.

use std::collections::BTreeSet;

use chrono::{Datelike, NaiveDate};
use serde_json::{json, Value};

use crate::db::{valid_list_date, Db, DbResult};

const LEAP_DAY: &str = "02-29";

/// The day ("MM-DD") this year on which what happened on `day` is shown.
fn shown_on(day: &str, this_year: i32) -> &str {
    if day == LEAP_DAY && NaiveDate::from_ymd_opt(this_year, 2, 29).is_none() {
        "02-28"
    } else {
        day
    }
}

/// Whether this is a day of some year, as "MM-DD".
pub fn valid_day(day: &str) -> bool {
    day.len() == 5 && valid_list_date(&format!("2024-{day}"))
}

/// A title on a day: started, finished, or both.
struct Moment {
    media_id: i64,
    date: String,
    started: bool,
    finished: bool,
    /// Which rewatch it was, 0 for the first time through.
    rewatch: i64,
    overall: Option<f64>,
}

impl Moment {
    fn day(&self) -> &str {
        &self.date[5..]
    }
}

impl Db {
    /// What happened on `day` ("MM-DD", else today's) in the years before
    /// this one: the latest year first, then what you finished, then by score.
    /// `prev` and `next` are the nearest other days with something on them,
    /// going round at the end of the year.
    pub fn on_this_day(&self, today: NaiveDate, day: Option<&str>) -> DbResult<Value> {
        let year = today.year();
        let todays = today.format("%m-%d").to_string();
        let day = shown_on(day.unwrap_or(&todays), year);
        let all = self.moments(year)?;

        let days: BTreeSet<&str> = all.iter().map(|m| shown_on(m.day(), year)).filter(|d| *d != day).collect();
        let prev = days.range(..day).next_back().or(days.last());
        let next = days.range(day..).next().or(days.first());

        let mut on: Vec<&Moment> = all.iter().filter(|m| shown_on(m.day(), year) == day).collect();
        on.sort_by(|a, b| {
            let score = |m: &Moment| m.overall.unwrap_or(-1.0);
            (b.date[..4].cmp(&a.date[..4])).then(b.finished.cmp(&a.finished)).then(score(b).total_cmp(&score(a))).then(a.media_id.cmp(&b.media_id))
        });
        let items: Vec<Value> = on
            .into_iter()
            .map(|m| json!({"media_id": m.media_id, "date": m.date, "started": m.started, "finished": m.finished, "rewatch": m.rewatch}))
            .collect();
        Ok(json!({"today": today.format("%Y-%m-%d").to_string(), "day": day, "prev": prev, "next": next, "items": items}))
    }

    /// Every whole date from before `year`.
    fn moments(&self, year: i32) -> DbResult<Vec<Moment>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT d.media_id, d.started, d.finished, d.number, r.overall FROM (
                 SELECT id AS media_id, started_at AS started, completed_at AS finished, 0 AS number FROM media
                 UNION ALL SELECT media_id, started_at, finished_at, number FROM rewatch
             ) d LEFT JOIN rating r ON r.media_id = d.media_id
             WHERE length(d.started) = 10 OR length(d.finished) = 10",
        )?;
        let mut rows = stmt.query([])?;
        let mut all = Vec::new();
        while let Some(r) = rows.next()? {
            let whole = |i: usize| -> DbResult<Option<String>> {
                let date: Option<String> = r.get(i)?;
                Ok(date.filter(|d| d.len() == 10 && valid_list_date(d) && d[..4].parse::<i32>().is_ok_and(|y| y < year)))
            };
            let (started, finished) = (whole(1)?, whole(2)?);
            let (media_id, rewatch, overall) = (r.get(0)?, r.get(3)?, r.get(4)?);
            let same_day = started == finished;
            let mut add = |date, started, finished| all.push(Moment { media_id, date, started, finished, rewatch, overall });
            if let Some(date) = finished {
                add(date, same_day, true);
            }
            if let Some(date) = started.filter(|_| !same_day) {
                add(date, true, false);
            }
        }
        Ok(all)
    }
}
