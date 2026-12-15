//! The Insights batch (backlog ideas 19-23): taste profile, studio affinity,
//! tag-level averages, drop analysis and bias trends. Every card here is a
//! pure function over rows the library already stores; `Db::get_insights`
//! fetches them and nothing here touches the database or AniList.

use std::collections::HashMap;

use chrono::{DateTime, Datelike, NaiveDate};
use serde_json::{json, Value};

use crate::db::{criteria_for, Media};

/// Idea 19: under this many really-rated titles a correlation is noise.
pub const MIN_TASTE_TITLES: usize = 5;
/// Idea 20: a studio needs this many rated titles to get an average.
pub const MIN_STUDIO_TITLES: usize = 2;
/// Idea 21: a tag needs this many rated titles to get an average.
pub const MIN_TAG_TITLES: usize = 3;
/// Idea 22: a genre needs this many dropped-or-finished titles for a rate.
pub const MIN_GENRE_DROP_TITLES: usize = 3;
/// Idea 23: under this many titles a trend line is noise.
pub const MIN_TREND_TITLES: usize = 5;

/// Statuses that mean you finished a title at least once (as FR-77).
const FINISHED: [&str; 3] = ["completed", "rewatching", "rereading"];

fn overall(m: &Media) -> Option<f64> {
    m.rating.as_ref().map(|r| r.overall)
}

fn mean(xs: &[f64]) -> f64 {
    xs.iter().sum::<f64>() / xs.len() as f64
}

/// Pearson's r, or None when either side has no spread (a flat criterion
/// predicts nothing) or there are fewer than two points.
pub fn pearson(xs: &[f64], ys: &[f64]) -> Option<f64> {
    if xs.len() != ys.len() || xs.len() < 2 {
        return None;
    }
    let (mx, my) = (mean(xs), mean(ys));
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (x, y) in xs.iter().zip(ys) {
        sxy += (x - mx) * (y - my);
        sxx += (x - mx) * (x - mx);
        syy += (y - my) * (y - my);
    }
    if sxx <= 1e-12 || syy <= 1e-12 {
        return None;
    }
    Some(sxy / (sxx * syy).sqrt())
}

/// Least-squares slope of y on x, or None without spread in x.
pub fn slope(xs: &[f64], ys: &[f64]) -> Option<f64> {
    if xs.len() != ys.len() || xs.len() < 2 {
        return None;
    }
    let (mx, my) = (mean(xs), mean(ys));
    let sxx: f64 = xs.iter().map(|x| (x - mx) * (x - mx)).sum();
    if sxx <= 1e-12 {
        return None;
    }
    Some(xs.iter().zip(ys).map(|(x, y)| (x - mx) * (y - my)).sum::<f64>() / sxx)
}

fn median(mut xs: Vec<f64>) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    xs.sort_by(f64::total_cmp);
    let n = xs.len();
    Some(if n % 2 == 1 { xs[n / 2] } else { (xs[n / 2 - 1] + xs[n / 2]) / 2.0 })
}

// ------------------------------------------------------- 19: taste profile ----

/// Idea 19: which criterion tracks your overall score most closely. Only
/// ratings with real criteria (source 'app') count: a score copied from
/// AniList has every criterion equal, which would say nothing. Each
/// criterion is correlated with the average of the *other* criteria, so the
/// criterion's own share of the overall can't make it look predictive.
pub fn taste_profile(rated: &[Media], media_type: &str) -> Value {
    let subset: Vec<_> = rated
        .iter()
        .filter(|m| m.fields.media_type == media_type)
        .filter_map(|m| m.rating.as_ref().filter(|r| r.source == "app"))
        .collect();
    if subset.len() < MIN_TASTE_TITLES {
        return json!({"count": subset.len(), "criteria": [], "top": null});
    }
    let keys = criteria_for(media_type);
    let value = |r: &crate::db::Rating, k: &str| r.criterion(k).unwrap_or(0.0);
    let mut rows: Vec<(String, Option<f64>, f64)> = keys
        .iter()
        .map(|&k| {
            let xs: Vec<f64> = subset.iter().map(|r| value(r, k)).collect();
            let rest: Vec<f64> = subset
                .iter()
                .map(|r| keys.iter().filter(|&&o| o != k).map(|o| value(r, o)).sum::<f64>() / (keys.len() - 1) as f64)
                .collect();
            (k.to_string(), pearson(&xs, &rest), mean(&xs))
        })
        .collect();
    // Strongest first; a flat criterion (None) sorts last, ties keep the
    // criteria order.
    rows.sort_by(|a, b| b.1.unwrap_or(f64::NEG_INFINITY).total_cmp(&a.1.unwrap_or(f64::NEG_INFINITY)));
    let top = rows.first().filter(|r| r.1.is_some()).map(|r| r.0.clone());
    json!({
        "count": subset.len(),
        "top": top,
        "criteria": rows.iter().map(|(c, r, avg)| json!({"criterion": c, "correlation": r, "avg_score": avg})).collect::<Vec<_>>(),
    })
}

// ------------------------------------------- 20 and 21: studios and tags ----

/// Average overall per label (a studio or a tag) for one media type, with
/// how far each sits from your average for that media type. Labels with
/// fewer than `min` rated titles are left out. Highest delta first, ties by
/// more titles, then by name.
fn affinity(rated: &[Media], media_type: &str, min: usize, labels: impl Fn(&Media) -> &[String], key: &str) -> Value {
    let subset: Vec<&Media> = rated.iter().filter(|m| m.fields.media_type == media_type && m.rating.is_some()).collect();
    if subset.is_empty() {
        return json!({"baseline": null, "count": 0, "rows": []});
    }
    let baseline = mean(&subset.iter().filter_map(|m| overall(m)).collect::<Vec<_>>());
    let mut groups: HashMap<&str, Vec<f64>> = HashMap::new();
    for m in &subset {
        let mut seen: Vec<&str> = Vec::new();
        for l in labels(m) {
            // A title lists each label once, even if AniList repeats one.
            if !seen.contains(&l.as_str()) {
                seen.push(l);
                groups.entry(l).or_default().push(overall(m).unwrap_or(0.0));
            }
        }
    }
    let mut rows: Vec<(&str, f64, usize)> =
        groups.into_iter().filter(|(_, s)| s.len() >= min).map(|(l, s)| (l, mean(&s), s.len())).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.2.cmp(&a.2)).then(a.0.cmp(b.0)));
    json!({
        "baseline": baseline,
        "count": subset.len(),
        "rows": rows.iter().map(|(l, avg, n)| json!({key: l, "avg_overall": avg, "count": n, "delta": avg - baseline})).collect::<Vec<_>>(),
    })
}

/// Idea 20: your average by studio (AniList's main studios, stored as
/// `producers`). Anime only: manga have no studios.
pub fn studio_affinity(rated: &[Media]) -> Value {
    affinity(rated, "anime", MIN_STUDIO_TITLES, |m| &m.fields.producers, "studio")
}

/// Idea 21: your average by AniList tag, per media type.
pub fn tag_insights(rated: &[Media], media_type: &str) -> Value {
    affinity(rated, media_type, MIN_TAG_TITLES, |m| &m.fields.tags, "tag")
}

// ------------------------------------------------------ 22: drop analysis ----

/// Progress buckets: (label, inclusive upper bound). Episodes for anime,
/// chapters for manga. The last bucket is open-ended.
fn drop_buckets(media_type: &str) -> &'static [(&'static str, i64)] {
    if media_type == "anime" {
        &[("0", 0), ("1", 1), ("2-3", 3), ("4-6", 6), ("7-12", 12), ("13-24", 24), ("25+", i64::MAX)]
    } else {
        &[("0", 0), ("1-5", 5), ("6-20", 20), ("21-50", 50), ("51-100", 100), ("101+", i64::MAX)]
    }
}

/// Idea 22: where you usually drop titles, and which genres you drop most.
/// Reads every title in the library (rated or not). The drop rate is
/// dropped / (dropped + finished); titles still in progress, paused or
/// planned don't count either way.
pub fn drop_analysis(all: &[Media], media_type: &str) -> Value {
    let subset: Vec<&Media> = all.iter().filter(|m| m.fields.media_type == media_type).collect();
    let dropped: Vec<&&Media> = subset.iter().filter(|m| m.status == "dropped").collect();
    let finished = subset.iter().filter(|m| FINISHED.contains(&m.status.as_str())).count();
    let total = |m: &Media| if media_type == "anime" { m.fields.episodes } else { m.fields.chapters };

    let buckets = drop_buckets(media_type);
    let mut counts = vec![0usize; buckets.len()];
    for m in &dropped {
        let i = buckets.iter().position(|(_, hi)| m.progress <= *hi).unwrap_or(buckets.len() - 1);
        counts[i] += 1;
    }
    let percents: Vec<f64> = dropped
        .iter()
        .filter_map(|m| total(m).filter(|t| *t > 0).map(|t| (m.progress as f64 / t as f64).min(1.0)))
        .collect();

    let mut genres: HashMap<&str, (usize, usize)> = HashMap::new();
    for m in &subset {
        let is_dropped = m.status == "dropped";
        if !is_dropped && !FINISHED.contains(&m.status.as_str()) {
            continue;
        }
        for g in &m.fields.genres {
            let e = genres.entry(g).or_default();
            if is_dropped {
                e.0 += 1;
            } else {
                e.1 += 1;
            }
        }
    }
    let mut genre_rows: Vec<(&str, usize, usize, f64)> = genres
        .into_iter()
        .filter(|(_, (d, f))| *d > 0 && d + f >= MIN_GENRE_DROP_TITLES)
        .map(|(g, (d, f))| (g, d, f, d as f64 / (d + f) as f64))
        .collect();
    genre_rows.sort_by(|a, b| b.3.total_cmp(&a.3).then(b.1.cmp(&a.1)).then(a.0.cmp(b.0)));

    let ended = dropped.len() + finished;
    json!({
        "dropped": dropped.len(),
        "finished": finished,
        "drop_rate": (ended > 0).then(|| dropped.len() as f64 / ended as f64),
        "median_progress": median(dropped.iter().map(|m| m.progress as f64).collect()),
        "median_percent": median(percents),
        "buckets": buckets.iter().zip(&counts).map(|((label, _), n)| json!({"label": label, "count": n})).collect::<Vec<_>>(),
        "genres": genre_rows.iter().map(|(g, d, f, r)| json!({"genre": g, "dropped": d, "finished": f, "drop_rate": r})).collect::<Vec<_>>(),
    })
}

// -------------------------------------------------------- 23: bias trends ----

/// A stored timestamp as a fractional year (2026.5 is about July 1st), or
/// None if it doesn't parse.
fn fractional_year(ts: &str) -> Option<(f64, NaiveDate)> {
    let d = DateTime::parse_from_rfc3339(ts).ok()?.date_naive();
    let days_in_year = if NaiveDate::from_ymd_opt(d.year(), 2, 29).is_some() { 366.0 } else { 365.0 };
    Some((d.year() as f64 + (d.ordinal0() as f64) / days_in_year, d))
}

/// Idea 23: do you rate older titles higher, and are you getting harsher?
///
/// By release: your average per release decade, and the trend line's change
/// per decade of release year (positive: you rate newer titles higher).
///
/// Over time: your average per quarter in which you first rated a title, and
/// the trend line's change per year (negative: you're getting harsher). Only
/// ratings with real criteria count, since copied AniList scores are all
/// dated by the Pull that copied them. `first_rated` maps a media id to the
/// first time it was rated, from the score history; a title missing from it
/// falls back to its rating's `updated_at`. Re-rating a title later doesn't
/// move it to a later quarter.
pub fn bias_trends(rated: &[Media], media_type: &str, first_rated: &HashMap<i64, String>) -> Value {
    let subset: Vec<&Media> = rated.iter().filter(|m| m.fields.media_type == media_type && m.rating.is_some()).collect();

    // By release year.
    let with_year: Vec<(f64, f64)> =
        subset.iter().filter_map(|m| Some((m.fields.year? as f64, overall(m)?))).collect();
    let mut decades: HashMap<i64, Vec<f64>> = HashMap::new();
    for (y, s) in &with_year {
        decades.entry((*y as i64).div_euclid(10) * 10).or_default().push(*s);
    }
    let mut decade_rows: Vec<(i64, Vec<f64>)> = decades.into_iter().collect();
    decade_rows.sort_by_key(|d| d.0);
    let release_slope = (with_year.len() >= MIN_TREND_TITLES)
        .then(|| {
            let (xs, ys): (Vec<f64>, Vec<f64>) = with_year.iter().copied().unzip();
            slope(&xs, &ys).map(|s| s * 10.0)
        })
        .flatten();

    // Over time, by when each title was first rated.
    let dated: Vec<(f64, NaiveDate, f64)> = subset
        .iter()
        .filter(|m| m.rating.as_ref().is_some_and(|r| r.source == "app"))
        .filter_map(|m| {
            let r = m.rating.as_ref()?;
            let ts = first_rated.get(&m.id).map(String::as_str).unwrap_or(&r.updated_at);
            let (fy, d) = fractional_year(ts)?;
            Some((fy, d, r.overall))
        })
        .collect();
    let mut quarters: HashMap<(i32, u32), Vec<f64>> = HashMap::new();
    for (_, d, s) in &dated {
        quarters.entry((d.year(), d.month0() / 3 + 1)).or_default().push(*s);
    }
    let mut quarter_rows: Vec<((i32, u32), Vec<f64>)> = quarters.into_iter().collect();
    quarter_rows.sort_by_key(|q| q.0);
    // A trend needs the ratings spread over a real stretch of time, not one
    // evening of rating a backlog: at least 60 days between first and last.
    let span_days = dated.iter().map(|d| d.1).max().zip(dated.iter().map(|d| d.1).min()).map(|(a, b)| (a - b).num_days());
    let time_slope = (dated.len() >= MIN_TREND_TITLES && span_days.is_some_and(|d| d >= 60))
        .then(|| {
            let xs: Vec<f64> = dated.iter().map(|d| d.0).collect();
            let ys: Vec<f64> = dated.iter().map(|d| d.2).collect();
            slope(&xs, &ys)
        })
        .flatten();

    json!({
        "by_decade": decade_rows.iter().map(|(d, s)| json!({"decade": d, "avg_overall": mean(s), "count": s.len()})).collect::<Vec<_>>(),
        "release_slope_per_decade": release_slope,
        "release_count": with_year.len(),
        "by_quarter": quarter_rows.iter().map(|((y, q), s)| json!({"period": format!("{y} Q{q}"), "avg_overall": mean(s), "count": s.len()})).collect::<Vec<_>>(),
        "time_slope_per_year": time_slope,
        "time_count": dated.len(),
    })
}
