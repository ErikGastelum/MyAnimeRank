//! Seasonal tracker (backlog idea 15): one anime season's shows ranked week
//! by week, from score history. Pure functions over the season's shows and
//! their snapshots, so `Db::get_season` only loads rows.
//!
//! A season is AniList's quarter (Winter is January to March), the same one
//! Discover's Current Season shelf uses, split into 13 weeks counted from its
//! first day; the last week takes the days left over. A show's place in a
//! week comes from the last score it had when that week ended. After the
//! season a "now" column holds today's scores.
//!
//! Only shows that air weekly take part (TV, TV Short, ONA), each in the
//! season it started in. Days are the computer's local calendar days.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate};
use serde_json::{json, Value};

use crate::anilist::SEASONS;
use crate::db::Media;
use crate::review::{display_title, overall};

pub const WEEKS: usize = 13;
const FORMATS: [&str; 3] = ["TV", "TV_SHORT", "ONA"];

/// One season of one year. Ordered oldest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Season {
    pub year: i32,
    /// Index into `SEASONS`.
    quarter: u32,
}

impl Season {
    pub fn new(name: &str, year: i32) -> Option<Season> {
        let quarter = SEASONS.iter().position(|s| s.eq_ignore_ascii_case(name))? as u32;
        (1900..=9998).contains(&year).then_some(Season { year, quarter })
    }

    /// The season `day` falls in.
    pub fn of(day: NaiveDate) -> Season {
        Season { year: day.year(), quarter: day.month0() / 3 }
    }

    fn of_show(m: &Media) -> Option<Season> {
        Season::new(m.fields.season.as_deref()?, i32::try_from(m.fields.year?).ok()?)
    }

    pub fn name(self) -> &'static str {
        SEASONS[self.quarter as usize]
    }

    pub fn start(self) -> NaiveDate {
        NaiveDate::from_ymd_opt(self.year, self.quarter * 3 + 1, 1).expect("a quarter's first day exists")
    }

    /// The season's last day.
    pub fn end(self) -> NaiveDate {
        let next = if self.quarter == 3 { Season { year: self.year + 1, quarter: 0 } } else { Season { quarter: self.quarter + 1, ..self } };
        next.start() - Duration::days(1)
    }

    /// The first and last day of `week` (1 to 13).
    fn week(self, week: usize) -> (NaiveDate, NaiveDate) {
        let first = self.start() + Duration::days(7 * (week as i64 - 1));
        (first, if week == WEEKS { self.end() } else { first + Duration::days(6) })
    }

    /// The week `day` is in; None once the season is over (or before it).
    pub fn week_of(self, day: NaiveDate) -> Option<usize> {
        (Season::of(day) == self).then(|| (((day - self.start()).num_days() / 7) as usize + 1).min(WEEKS))
    }
}

/// One score history snapshot: when, and the overall it left.
pub type Point = (String, f64);

fn local_day(ts: &str) -> Option<NaiveDate> {
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.with_timezone(&Local).date_naive())
}

fn weekly(m: &Media) -> bool {
    let format = m.fields.format.as_deref().unwrap_or("").to_uppercase().replace(' ', "_");
    m.fields.media_type == "anime" && FORMATS.contains(&format.as_str())
}

/// Rated, or at least started: an unrated Planning title isn't part of a season yet.
fn followed(m: &Media) -> bool {
    m.rating.is_some() || m.status != "planning"
}

/// The score a show had at the end of `day`.
fn score_at(history: &[(NaiveDate, f64)], day: NaiveDate) -> Option<f64> {
    history.iter().rev().find(|(d, _)| *d <= day).map(|(_, s)| *s)
}

/// The order of one column, best first: score, then the place it already had
/// (so a tie moves nobody), then title.
fn order(shows: &[&Media], scores: &[Option<f64>], before: &[Option<usize>]) -> Vec<Option<usize>> {
    let mut idx: Vec<usize> = (0..shows.len()).filter(|&i| scores[i].is_some()).collect();
    let place = |i: usize| before[i].unwrap_or(usize::MAX);
    idx.sort_by(|&a, &b| {
        scores[b]
            .partial_cmp(&scores[a])
            .unwrap_or(Ordering::Equal)
            .then_with(|| place(a).cmp(&place(b)))
            .then_with(|| display_title(shows[a]).cmp(&display_title(shows[b])))
            .then_with(|| shows[a].id.cmp(&shows[b].id))
    });
    let mut ranks = vec![None; shows.len()];
    for (rank, i) in idx.into_iter().enumerate() {
        ranks[i] = Some(rank + 1);
    }
    ranks
}

fn entry(m: &Media) -> Value {
    json!({
        "media_id": m.id, "anilist_id": m.fields.anilist_id,
        "title": m.fields.title, "title_english": m.fields.title_english, "cover_url": m.fields.cover_url,
        "format": m.fields.format, "status": m.status, "progress": m.progress, "episodes": m.fields.episodes,
    })
}

/// The tracker for `season`. `library` is every anime; `history` each title's
/// snapshots, oldest first.
pub fn build(library: &[Media], history: &HashMap<i64, Vec<Point>>, season: Season, today: NaiveDate) -> Value {
    let current = Season::of(today);
    let mut seasons: BTreeSet<Season> =
        library.iter().filter(|m| weekly(m) && followed(m)).filter_map(Season::of_show).filter(|s| *s <= current).collect();
    seasons.insert(current);

    let shows: Vec<&Media> =
        library.iter().filter(|m| weekly(m) && followed(m) && Season::of_show(m) == Some(season)).collect();
    let (rated, mut unrated): (Vec<&Media>, Vec<&Media>) = shows.into_iter().partition(|m| m.rating.is_some());
    unrated.sort_by_key(|m| display_title(m));

    let days: Vec<Vec<(NaiveDate, f64)>> = rated
        .iter()
        .map(|m| history.get(&m.id).into_iter().flatten().filter_map(|(ts, s)| Some((local_day(ts)?, *s))).collect())
        .collect();

    // The weeks so far, then "now" once the season is over. The newest column
    // is always the scores as they stand.
    let week_now = season.week_of(today);
    let mut columns: Vec<Value> = (1..=week_now.unwrap_or(WEEKS))
        .map(|w| {
            let (from, to) = season.week(w);
            json!({"week": w, "from": from.to_string(), "to": to.to_string()})
        })
        .collect();
    if week_now.is_none() {
        columns.push(json!({"week": null, "from": null, "to": null}));
    }
    let mut points: Vec<Vec<Value>> = vec![Vec::with_capacity(columns.len()); rated.len()];
    let mut ranks: Vec<Option<usize>> = vec![None; rated.len()];
    for c in 0..columns.len() {
        let scores: Vec<Option<f64>> = if c + 1 == columns.len() {
            rated.iter().map(|m| Some(overall(m))).collect()
        } else {
            days.iter().map(|h| score_at(h, season.week(c + 1).1)).collect()
        };
        ranks = order(&rated, &scores, &ranks);
        for i in 0..rated.len() {
            points[i].push(match (ranks[i], scores[i]) {
                (Some(rank), Some(score)) => json!({"rank": rank, "score": score}),
                _ => Value::Null,
            });
        }
    }

    let mut ranking: Vec<(usize, Value)> = rated
        .iter()
        .zip(points)
        .zip(&ranks)
        .map(|((m, p), rank)| {
            let mut e = entry(m);
            e["score"] = json!(overall(m));
            e["points"] = Value::Array(p);
            (rank.unwrap_or(usize::MAX), e)
        })
        .collect();
    ranking.sort_by_key(|(rank, _)| *rank);

    json!({
        "season": season.name(), "year": season.year,
        "current": season == current,
        "week": week_now, "weeks": WEEKS,
        "columns": columns,
        "ranking": ranking.into_iter().map(|(_, e)| e).collect::<Vec<_>>(),
        "unrated": unrated.into_iter().map(entry).collect::<Vec<_>>(),
        "seasons": seasons.iter().rev().map(|s| json!({"season": s.name(), "year": s.year})).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{MediaFields, Rating};

    fn day(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    /// Local noon, so the local day is the one written in any time zone.
    fn noon(s: &str) -> String {
        crate::db::list_date_timestamp(s).unwrap()
    }

    fn show(id: i64, season: &str, year: i64, score: Option<f64>) -> Media {
        Media {
            id,
            fields: MediaFields {
                anilist_id: id + 1000,
                media_type: "anime".into(),
                title: Some(format!("Show {id}")),
                season: Some(season.into()),
                year: Some(year),
                format: Some("TV".into()),
                ..Default::default()
            },
            status: "watching".into(),
            progress: 3,
            repeat_count: 0,
            anilist_list_entry_id: None,
            updated_at: None,
            last_synced_at: None,
            remote_synced_at: None,
            pending_conflict: false,
            dates: Default::default(),
            dates_synced: false,
            score_check: None,
            push_rejected: None,
            notes: String::new(),
            notes_synced: None,
            rating: score.map(|s| Rating {
                story: s,
                characters: s,
                animation: Some(s),
                audio: s,
                enjoyment: s,
                overall: s,
                updated_at: noon("2026-10-10"),
                source: "app".into(),
            }),
        }
    }

    fn history(rows: &[(i64, &[(&str, f64)])]) -> HashMap<i64, Vec<Point>> {
        rows.iter().map(|(id, h)| (*id, h.iter().map(|(d, s)| (noon(d), *s)).collect())).collect()
    }

    fn ranks(v: &Value, media_id: i64) -> Vec<Option<u64>> {
        let row = v["ranking"].as_array().unwrap().iter().find(|r| r["media_id"] == media_id).unwrap();
        row["points"].as_array().unwrap().iter().map(|p| p["rank"].as_u64()).collect()
    }

    fn ids(v: &Value) -> Vec<i64> {
        v.as_array().unwrap().iter().map(|e| e["media_id"].as_i64().unwrap()).collect()
    }

    const FALL: Season = Season { year: 2026, quarter: 3 };

    #[test]
    fn weeks_cover_every_day_of_every_season() {
        for year in [2024, 2026] {
            for name in SEASONS {
                let s = Season::new(name, year).unwrap();
                let mut next = s.start();
                for w in 1..=WEEKS {
                    let (from, to) = s.week(w);
                    assert_eq!(from, next);
                    assert_eq!((s.week_of(from), s.week_of(to)), (Some(w), Some(w)), "{name} {year} week {w}");
                    next = to + Duration::days(1);
                }
                assert_eq!(next, s.end() + Duration::days(1));
                assert_eq!((s.week_of(s.start() - Duration::days(1)), s.week_of(next)), (None, None));
            }
        }
        assert_eq!(FALL.end(), day("2026-12-31"));
        assert_eq!(Season::of(day("2026-03-31")).name(), "WINTER");
        assert_eq!(Season::new("fall", 2026), Some(FALL));
        assert_eq!(Season::new("AUTUMN", 2026), None);
    }

    #[test]
    fn each_week_ranks_by_the_score_it_ended_with() {
        let library = [show(1, "FALL", 2026, Some(7.0)), show(2, "FALL", 2026, Some(9.0)), show(3, "FALL", 2026, Some(8.0))];
        let h = history(&[
            // Moves twice in week 1 (October 1 to 7): only the last counts.
            (1, &[("2026-10-01", 6.0), ("2026-10-07", 8.5), ("2026-10-15", 7.0)]),
            (2, &[("2026-10-02", 8.0), ("2026-10-08", 9.0)]),
            (3, &[("2026-10-16", 8.0)]),
        ]);
        let v = build(&library, &h, FALL, day("2026-10-23"));
        assert_eq!((v["week"].as_u64(), v["current"].as_bool()), (Some(4), Some(true)));
        assert_eq!(v["columns"].as_array().unwrap().len(), 4);
        assert_eq!(v["columns"][3], json!({"week": 4, "from": "2026-10-22", "to": "2026-10-28"}));
        assert_eq!(ranks(&v, 1), [Some(1), Some(2), Some(3), Some(3)]);
        assert_eq!(ranks(&v, 2), [Some(2), Some(1), Some(1), Some(1)]);
        assert_eq!(ranks(&v, 3), [None, None, Some(2), Some(2)]);
        assert_eq!(ids(&v["ranking"]), [2, 3, 1]);
        assert_eq!(v["ranking"][2]["points"][0], json!({"rank": 1, "score": 8.5}));
    }

    #[test]
    fn a_score_from_before_the_premiere_counts_from_week_one() {
        let h = history(&[(1, &[("2026-09-28", 8.0)])]);
        let v = build(&[show(1, "FALL", 2026, Some(8.0))], &h, FALL, day("2026-10-09"));
        assert_eq!(ranks(&v, 1), [Some(1), Some(1)]);
    }

    #[test]
    fn a_tie_keeps_the_order_the_shows_already_had() {
        let library = [show(1, "FALL", 2026, Some(8.0)), show(2, "FALL", 2026, Some(8.0))];
        let h = history(&[(1, &[("2026-10-01", 7.0), ("2026-10-09", 8.0)]), (2, &[("2026-10-01", 8.0)])]);
        let v = build(&library, &h, FALL, day("2026-10-15"));
        assert_eq!(ranks(&v, 2), [Some(1), Some(1), Some(1)]);
        assert_eq!(ranks(&v, 1), [Some(2), Some(2), Some(2)]);
    }

    #[test]
    fn a_finished_season_ends_with_a_column_for_now() {
        let library = [show(1, "SUMMER", 2026, Some(5.0)), show(2, "SUMMER", 2026, Some(8.0)), show(3, "SUMMER", 2026, Some(9.0))];
        let h = history(&[
            (1, &[("2026-07-03", 9.0), ("2026-11-01", 5.0)]),
            (2, &[("2026-07-03", 8.0)]),
            (3, &[("2026-12-01", 9.0)]), // first scored after the season
        ]);
        let v = build(&library, &h, Season::new("SUMMER", 2026).unwrap(), day("2026-12-24"));
        assert_eq!((v["week"].clone(), v["current"].as_bool()), (Value::Null, Some(false)));
        assert_eq!(v["columns"].as_array().unwrap().len(), WEEKS + 1);
        assert_eq!(v["columns"][13]["week"], Value::Null);
        assert_eq!(ranks(&v, 1)[12..], [Some(1), Some(3)]);
        assert_eq!(ranks(&v, 3)[12..], [None, Some(1)]);
    }

    #[test]
    fn only_weekly_shows_of_that_season_take_part() {
        let mut movie = show(2, "FALL", 2026, Some(9.0));
        movie.fields.format = Some("MOVIE".into());
        let mut planned = show(3, "FALL", 2026, None);
        planned.status = "planning".into();
        let mut short = show(4, "FALL", 2026, Some(6.0));
        short.fields.format = Some("TV Short".into());
        let mut no_season = show(7, "FALL", 2026, Some(6.0));
        no_season.fields.season = None;
        let library = [
            show(1, "FALL", 2026, Some(7.0)), movie, planned, short,
            show(5, "FALL", 2026, None), show(6, "SPRING", 2025, Some(8.0)), no_season,
            show(8, "WINTER", 2027, Some(8.0)), // not started airing yet
        ];
        let v = build(&library, &HashMap::new(), FALL, day("2026-12-24"));
        assert_eq!(ids(&v["ranking"]), [1, 4]);
        assert_eq!(ids(&v["unrated"]), [5]);
        assert_eq!(v["seasons"], json!([{"season": "FALL", "year": 2026}, {"season": "SPRING", "year": 2025}]));
    }

    #[test]
    fn the_current_season_is_offered_even_when_empty() {
        let v = build(&[], &HashMap::new(), FALL, day("2026-12-31"));
        assert_eq!((v["week"].as_u64(), v["ranking"].clone()), (Some(13), json!([])));
        assert_eq!(v["seasons"], json!([{"season": "FALL", "year": 2026}]));
    }
}
