//! Year in Review (backlog idea 13): a recap of one calendar year, built from
//! the ratings already stored. Pure functions over rated `Media`, so the
//! route only loads rows and picks the year.
//!
//! A title belongs to the year its rating was last saved in (`rating.updated_at`,
//! read in the computer's local time zone). `Db::date_pulled_ratings` first
//! dates a rating that came from a Pull by when you finished the title, so a
//! Pull doesn't put your whole AniList history in the month it ran. Ratings
//! that only copy AniList's overall score (source 'anilist', FR-82) count for
//! everything built on the overall; criterion figures use real ones only.
//! The Anime Wrap counts and dates exactly the same way, so the page, its
//! year chips and its wrap agree.
//!
//! "Biggest risers" comes from score history (backlog idea 4), through
//! `Db::year_review_risers`, and is passed in as the `risers` argument. A
//! `null` there means no history to read; the page then hides the section.

use std::collections::{BTreeSet, HashMap};

use chrono::{DateTime, Datelike, Local, SecondsFormat, TimeZone, Utc};
use serde_json::{json, Value};

use crate::db::{criteria_for, Media};

/// How many titles each list shows.
const TOP_N: usize = 5;
const TAKES_N: usize = 3;
/// How many risers the review shows.
pub const RISERS_N: usize = 5;
/// A "hot take" is at least this far from the community average (0-10 scale).
const HOT_TAKE_MIN_DELTA: f64 = 1.0;

/// The local calendar year an RFC 3339 timestamp falls in. A finish date can be
/// a year alone ("2019", see `Db::date_pulled_ratings`): that year, with no
/// month for `local_month` to count it in.
pub fn local_year(ts: &str) -> Option<i32> {
    if ts.len() == 4 {
        return ts.parse().ok();
    }
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.with_timezone(&Local).year())
}

/// Local midnight on January 1 of `year`, as UTC text in `now_iso`'s format,
/// so it compares as text against stored timestamps.
pub fn local_year_start_utc(year: i32) -> Option<String> {
    Local
        .with_ymd_and_hms(year, 1, 1, 0, 0, 0)
        .earliest()
        .map(|t| t.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Micros, false))
}

pub(crate) fn local_month(ts: &str) -> Option<u32> {
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.with_timezone(&Local).month())
}

/// Every rating counts for a review (and the wrap), with when it was made.
pub(crate) fn counted(m: &Media) -> Option<(&str, f64)> {
    m.rating.as_ref().map(|r| (r.updated_at.as_str(), r.overall))
}

/// Whether the rating has real criteria behind it (FR-82), not one overall
/// copied into every criterion.
pub(crate) fn real(m: &Media) -> bool {
    m.rating.as_ref().is_some_and(|r| r.source == "app")
}

/// Every year with at least one counted rating, newest first. The current
/// year is always offered, so the page has something to open on.
pub fn years(rated: &[Media], current: i32) -> Vec<i32> {
    let mut set: BTreeSet<i32> = rated.iter().filter_map(|m| counted(m).and_then(|(ts, _)| local_year(ts))).collect();
    set.insert(current);
    set.into_iter().rev().collect()
}

pub(crate) fn entry(m: &Media) -> Value {
    let overall = m.rating.as_ref().map(|r| r.overall).unwrap_or(0.0);
    json!({
        "media_id": m.id, "anilist_id": m.fields.anilist_id, "media_type": m.fields.media_type,
        "title": m.fields.title, "title_english": m.fields.title_english, "cover_url": m.fields.cover_url,
        "your_score": overall, "avg_score": m.fields.avg_score,
        "delta": m.fields.avg_score.map(|a| overall - a),
    })
}

pub(crate) fn overall(m: &Media) -> f64 {
    m.rating.as_ref().map(|r| r.overall).unwrap_or(0.0)
}

pub(crate) fn display_title(m: &Media) -> String {
    m.fields.title_english.clone().or_else(|| m.fields.title.clone()).unwrap_or_default().to_lowercase()
}

fn top_titles(subset: &[&Media]) -> Vec<Value> {
    let mut v: Vec<&Media> = subset.to_vec();
    v.sort_by(|a, b| overall(b).total_cmp(&overall(a)).then_with(|| display_title(a).cmp(&display_title(b))));
    v.into_iter().take(TOP_N).map(entry).collect()
}

/// Your biggest disagreements with AniList's average, each way.
fn hot_takes(subset: &[&Media]) -> Value {
    let mut with_avg: Vec<(f64, &Media)> =
        subset.iter().filter_map(|m| m.fields.avg_score.map(|a| (overall(m) - a, *m))).collect();
    let tie = |a: &Media, b: &Media| display_title(a).cmp(&display_title(b));
    with_avg.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| tie(a.1, b.1)));
    let above: Vec<Value> =
        with_avg.iter().filter(|(d, _)| *d >= HOT_TAKE_MIN_DELTA).take(TAKES_N).map(|(_, m)| entry(m)).collect();
    with_avg.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| tie(a.1, b.1)));
    let below: Vec<Value> =
        with_avg.iter().filter(|(d, _)| *d <= -HOT_TAKE_MIN_DELTA).take(TAKES_N).map(|(_, m)| entry(m)).collect();
    json!({"above": above, "below": below})
}

/// Most-watched genres: how many of the year's titles carry each genre, with
/// your average for them. Count first, then average, then name.
pub(crate) fn genres(subset: &[&Media]) -> Vec<Value> {
    let mut groups: HashMap<&str, Vec<f64>> = HashMap::new();
    for m in subset {
        for g in &m.fields.genres {
            groups.entry(g.as_str()).or_default().push(overall(m));
        }
    }
    let mut rows: Vec<(&str, usize, f64)> =
        groups.into_iter().map(|(g, s)| (g, s.len(), s.iter().sum::<f64>() / s.len() as f64)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.total_cmp(&a.2)).then_with(|| a.0.cmp(b.0)));
    rows.into_iter().take(TOP_N).map(|(g, c, a)| json!({"genre": g, "count": c, "avg_overall": a})).collect()
}

/// The criterion you scored highest on average this year, from real
/// criteria only: None when none of these titles has any.
pub(crate) fn favorite_criterion(subset: &[&Media], media_type: &str) -> Value {
    let subset: Vec<&Media> = subset.iter().copied().filter(|m| real(m)).collect();
    if subset.is_empty() {
        return Value::Null;
    }
    let mut best: Option<(&str, f64)> = None;
    for c in criteria_for(media_type) {
        let avg = subset.iter().map(|m| m.rating.as_ref().and_then(|r| r.criterion(c)).unwrap_or(0.0)).sum::<f64>()
            / subset.len() as f64;
        if best.is_none_or(|(_, b)| avg > b) {
            best = Some((c, avg));
        }
    }
    best.map_or(Value::Null, |(c, a)| json!({"criterion": c, "avg_score": a}))
}

fn media_type_section(subset: &[&Media], media_type: &str) -> Value {
    let n = subset.len();
    let avg = if n == 0 { Value::Null } else { json!(subset.iter().map(|m| overall(m)).sum::<f64>() / n as f64) };
    // Progress on these titles, so "episodes" counts what you logged on them,
    // rewatches not included. Hours only where AniList gave a runtime.
    let progress: i64 = subset.iter().map(|m| m.progress.max(0)).sum();
    let minutes: i64 = subset.iter().map(|m| m.progress.max(0) * m.fields.runtime_minutes.unwrap_or(0).max(0)).sum();
    json!({
        "count": n,
        "avg_overall": avg,
        "progress": progress,
        "hours": if media_type == "anime" { json!((minutes as f64 / 60.0).round() as i64) } else { Value::Null },
        "top": top_titles(subset),
        "genres": genres(subset),
        "favorite_criterion": favorite_criterion(subset, media_type),
    })
}

/// The whole recap for `year`. `rated` is every title with a rating;
/// `risers` is score history's contribution, `None` until it exists.
pub fn build(rated: &[Media], year: i32, current_year: i32, risers: Option<Vec<Value>>) -> Value {
    let in_year: Vec<&Media> =
        rated.iter().filter(|m| counted(m).and_then(|(ts, _)| local_year(ts)) == Some(year)).collect();
    let anime: Vec<&Media> = in_year.iter().copied().filter(|m| m.fields.media_type == "anime").collect();
    let manga: Vec<&Media> = in_year.iter().copied().filter(|m| m.fields.media_type == "manga").collect();
    let mut by_month = [0usize; 12];
    for m in &in_year {
        if let Some(month) = counted(m).and_then(|(ts, _)| local_month(ts)) {
            by_month[month as usize - 1] += 1;
        }
    }
    json!({
        "year": year,
        "years": years(rated, current_year),
        "total": in_year.len(),
        "by_month": by_month,
        "anime": media_type_section(&anime, "anime"),
        "manga": media_type_section(&manga, "manga"),
        "hot_takes": hot_takes(&in_year),
        "risers": risers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{MediaFields, Rating};

    /// Mid-month noon UTC, so the local year and month match in any time zone.
    fn ts(year: i32, month: u32) -> String {
        format!("{year}-{month:02}-15T12:00:00.000000+00:00")
    }

    fn title(id: i64, media_type: &str, overall: f64, avg: Option<f64>, rated_at: &str, genres: &[&str]) -> Media {
        Media {
            id,
            fields: MediaFields {
                anilist_id: id + 1000,
                media_type: media_type.into(),
                title: Some(format!("Title {id}")),
                genres: genres.iter().map(|g| g.to_string()).collect(),
                avg_score: avg,
                runtime_minutes: (media_type == "anime").then_some(24),
                ..Default::default()
            },
            status: "completed".into(),
            progress: 12,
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
            rating: Some(Rating {
                story: overall,
                characters: overall + 1.0,
                animation: Some(overall),
                audio: if media_type == "anime" { overall } else { 0.0 },
                enjoyment: overall,
                overall,
                updated_at: rated_at.into(),
                source: "app".into(),
            }),
        }
    }

    fn ids(v: &Value) -> Vec<i64> {
        v.as_array().unwrap().iter().map(|e| e["media_id"].as_i64().unwrap()).collect()
    }

    #[test]
    fn only_titles_rated_in_the_year_count() {
        let rated = vec![
            title(1, "anime", 8.0, None, &ts(2026, 3), &["Action"]),
            title(2, "anime", 9.0, None, &ts(2025, 6), &["Action"]),
            title(3, "manga", 7.0, None, &ts(2026, 11), &["Drama"]),
        ];
        let r = build(&rated, 2026, 2026, None);
        assert_eq!(r["total"], 2);
        assert_eq!(r["anime"]["count"], 1);
        assert_eq!(r["manga"]["count"], 1);
        assert_eq!(ids(&r["anime"]["top"]), vec![1]);
        assert_eq!(r["by_month"][2], 1);
        assert_eq!(r["by_month"][10], 1);
        assert_eq!(r["by_month"].as_array().unwrap().iter().filter_map(Value::as_u64).sum::<u64>(), 2);
        assert_eq!(r["years"], json!([2026, 2025]));
        let old = build(&rated, 2025, 2026, None);
        assert_eq!(ids(&old["anime"]["top"]), vec![2]);
    }

    #[test]
    fn scores_copied_from_anilist_count_by_overall_but_never_for_criteria() {
        let mut seeded = title(1, "anime", 8.0, None, &ts(2026, 3), &["Action"]);
        seeded.rating.as_mut().unwrap().source = "anilist".into();
        let rated = vec![seeded.clone(), title(2, "anime", 6.0, None, &ts(2026, 3), &["Action"])];
        let r = build(&rated, 2026, 2026, None);
        assert_eq!(r["total"], 2);
        assert_eq!(ids(&r["anime"]["top"]), vec![1, 2]);
        // Title 2's characters (7.0) top its criteria; the copy adds nothing.
        assert_eq!(r["anime"]["favorite_criterion"], json!({"criterion": "characters", "avg_score": 7.0}));
        let only = build(&[seeded], 2026, 2026, None);
        assert_eq!(only["anime"]["favorite_criterion"], Value::Null);
    }

    #[test]
    fn the_current_year_is_always_offered_even_when_empty() {
        let r = build(&[], 2026, 2026, None);
        assert_eq!(r["years"], json!([2026]));
        assert_eq!(r["total"], 0);
        assert_eq!(r["anime"]["avg_overall"], Value::Null);
        assert_eq!(r["anime"]["favorite_criterion"], Value::Null);
        assert_eq!(r["hot_takes"], json!({"above": [], "below": []}));
    }

    #[test]
    fn top_titles_are_the_five_highest_with_ties_by_title() {
        let rated: Vec<Media> = (1..=7)
            .map(|i| title(i, "anime", if i <= 2 { 9.0 } else { i as f64 }, None, &ts(2026, 5), &["Action"]))
            .collect();
        let r = build(&rated, 2026, 2026, None);
        assert_eq!(ids(&r["anime"]["top"]), vec![1, 2, 7, 6, 5]);
    }

    #[test]
    fn hot_takes_need_a_full_point_of_disagreement() {
        let rated = vec![
            title(1, "anime", 9.0, Some(6.0), &ts(2026, 1), &[]),  // +3.0
            title(2, "anime", 8.0, Some(7.5), &ts(2026, 1), &[]),  // +0.5, too small
            title(3, "manga", 4.0, Some(8.0), &ts(2026, 1), &[]),  // -4.0
            title(4, "anime", 7.0, None, &ts(2026, 1), &[]),       // no community score
            title(5, "anime", 8.0, Some(6.5), &ts(2026, 1), &[]),  // +1.5
        ];
        let r = build(&rated, 2026, 2026, None);
        assert_eq!(ids(&r["hot_takes"]["above"]), vec![1, 5]);
        assert_eq!(ids(&r["hot_takes"]["below"]), vec![3]);
        assert_eq!(r["hot_takes"]["above"][0]["delta"], 3.0);
    }

    #[test]
    fn genres_rank_by_how_many_titles_then_average() {
        let rated = vec![
            title(1, "anime", 6.0, None, &ts(2026, 2), &["Action", "Comedy"]),
            title(2, "anime", 8.0, None, &ts(2026, 2), &["Action", "Drama"]),
            title(3, "anime", 9.0, None, &ts(2026, 2), &["Drama"]),
            title(4, "anime", 5.0, None, &ts(2026, 2), &["Comedy"]),
        ];
        let r = build(&rated, 2026, 2026, None);
        let g = r["anime"]["genres"].as_array().unwrap();
        let names: Vec<&str> = g.iter().map(|x| x["genre"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["Drama", "Action", "Comedy"]);
        assert_eq!(g[0]["count"], 2);
        assert_eq!(g[0]["avg_overall"], 8.5);
    }

    #[test]
    fn totals_hours_and_favorite_criterion() {
        let rated = vec![
            title(1, "anime", 8.0, None, &ts(2026, 4), &[]),
            title(2, "anime", 6.0, None, &ts(2026, 4), &[]),
            title(3, "manga", 7.0, None, &ts(2026, 4), &[]),
        ];
        let r = build(&rated, 2026, 2026, None);
        assert_eq!(r["anime"]["avg_overall"], 7.0);
        assert_eq!(r["anime"]["progress"], 24);
        assert_eq!(r["anime"]["hours"], 10); // 24 episodes x 24 min = 9.6 h
        assert_eq!(r["manga"]["hours"], Value::Null);
        // Characters is rated one point above the rest in every fixture.
        assert_eq!(r["anime"]["favorite_criterion"]["criterion"], "characters");
        assert_eq!(r["manga"]["favorite_criterion"]["avg_score"], 8.0);
    }

    #[test]
    fn risers_pass_through_from_score_history() {
        let r = build(&[], 2026, 2026, None);
        assert_eq!(r["risers"], Value::Null);
        let r = build(&[], 2026, 2026, Some(vec![json!({"media_id": 1})]));
        assert_eq!(r["risers"], json!([{"media_id": 1}]));
    }

    #[test]
    fn a_year_starts_at_local_midnight_written_as_utc() {
        let start = local_year_start_utc(2026).unwrap();
        assert!(start.ends_with("+00:00"), "{start}");
        let back = DateTime::parse_from_rfc3339(&start).unwrap().with_timezone(&Local);
        assert_eq!((back.year(), back.month(), back.day()), (2026, 1, 1));
        assert_eq!(back.format("%H:%M:%S").to_string(), "00:00:00");
    }
}
