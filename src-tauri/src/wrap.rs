//! Anime Wrap (PRD 4.32): the full-screen, tap-through recap of one year,
//! built on Year in Review (4.9) and, for the optional friend card, on Group
//! Consensus (4.20). Pure functions over rows already stored; `Db::get_wrap`
//! loads them. Nothing here touches the database or AniList.
//!
//! Each card is computed only when it has enough to say (FR-187), and
//! `cards` lists the ones that show, in order, so the page's progress bar
//! counts exactly those. A year with nothing rated has no cards at all.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::db::{criteria_for, round1, Friend, FriendEntry, Media};
use crate::review::{display_title, entry, local_month, local_year, overall};

/// FR-187: Genres needs a genre with at least this many titles.
pub const MIN_GENRE_TITLES: usize = 3;
/// FR-187: Months needs ratings in at least this many months.
pub const MIN_MONTHS: usize = 3;
/// FR-187: the Manga card needs at least this many manga rated in the year.
pub const MIN_MANGA: usize = 5;
/// FR-187: Personality needs this many ratings with real criteria (FR-116).
pub const MIN_PERSONALITY: usize = crate::insights::MIN_TASTE_TITLES;
/// FR-187 / FR-112: a hottest take is at least this far from AniList's average.
pub const HOT_TAKE_MIN_GAP: f64 = 1.0;
/// How many titles the No.1 card and the share image list, No.1 included.
const TOP_N: usize = 5;
/// How many genres the Genres card lists by count.
const GENRE_ROWS: usize = 5;
/// Under this gap to the group you're neither the harsh critic nor the softie.
const ROLE_DEADBAND: f64 = 0.05;

const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// Ratings the wrap counts, with when each was made. Unlike Year in Review's,
/// an AniList-only rating (one overall copied into every criterion) counts
/// too: the cards built on the overall (Numbers, No.1, Genres, Hottest take,
/// Months) use it, while every criterion figure leaves it out (`real`).
/// `Db::get_wrap` dates a rating pulled from AniList by when you finished
/// the title, not by when it was pulled.
pub(crate) fn counted(m: &Media) -> Option<(&str, f64)> {
    m.rating.as_ref().map(|r| (r.updated_at.as_str(), r.overall))
}

/// Whether the rating has real criteria behind it (FR-82).
fn real(m: &Media) -> bool {
    m.rating.as_ref().is_some_and(|r| r.source == "app")
}

/// Year in Review's favorite criterion, from real criteria only: None when
/// none of these titles has any.
fn favorite_criterion(subset: &[&Media], media_type: &str) -> Value {
    let real: Vec<&Media> = subset.iter().copied().filter(|m| real(m)).collect();
    crate::review::favorite_criterion(&real, media_type)
}

fn mean(xs: &[f64]) -> Option<f64> {
    (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
}

fn avg_overall(subset: &[&Media]) -> Option<f64> {
    mean(&subset.iter().map(|m| overall(m)).collect::<Vec<_>>())
}

/// Best first; ties by title, as Year in Review's lists.
fn ranked<'a>(subset: &[&'a Media]) -> Vec<&'a Media> {
    let mut v = subset.to_vec();
    v.sort_by(|a, b| overall(b).total_cmp(&overall(a)).then_with(|| display_title(a).cmp(&display_title(b))));
    v
}

/// Each criterion's score on one title, in the media type's order.
/// Empty for an AniList-only rating, whose criteria are only copies.
fn criteria_scores(m: &Media) -> Vec<(&'static str, f64)> {
    let Some(r) = m.rating.as_ref().filter(|r| r.source == "app") else { return Vec::new() };
    criteria_for(&m.fields.media_type).iter().filter_map(|&c| r.criterion(c).map(|s| (c, s))).collect()
}

/// The title's highest (or lowest) criterion; ties go to the first in order.
fn extreme_criterion(m: &Media, highest: bool) -> Value {
    let pick = criteria_scores(m).into_iter().fold(None::<(&str, f64)>, |best, (c, s)| match best {
        Some((_, b)) if (highest && b >= s) || (!highest && b <= s) => best,
        _ => Some((c, s)),
    });
    pick.map_or(Value::Null, |(c, s)| json!({"criterion": c, "score": s}))
}

fn with_criteria(m: &Media) -> Value {
    let mut e = entry(m);
    e["criteria"] = json!(criteria_scores(m).iter().map(|(c, s)| json!({"criterion": c, "score": s})).collect::<Vec<_>>());
    e["best_criterion"] = extreme_criterion(m, true);
    e
}

/// Every genre on the subset's titles: (genre, titles, your average). Most
/// titles first, then the higher average, then the name.
fn genre_stats<'a>(subset: &[&'a Media]) -> Vec<(&'a str, usize, f64)> {
    let mut groups: HashMap<&str, Vec<f64>> = HashMap::new();
    for m in subset {
        for g in &m.fields.genres {
            groups.entry(g.as_str()).or_default().push(overall(m));
        }
    }
    let mut rows: Vec<(&str, usize, f64)> =
        groups.into_iter().map(|(g, s)| (g, s.len(), s.iter().sum::<f64>() / s.len() as f64)).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.total_cmp(&a.2)).then_with(|| a.0.cmp(b.0)));
    rows
}

fn genre_json((g, c, a): (&str, usize, f64)) -> Value {
    json!({"genre": g, "count": c, "avg_overall": a})
}

// ------------------------------------------------------------------ cards ----

/// Card 1, always shown when anything was rated.
fn numbers(in_year: &[&Media], anime: &[&Media], manga: &[&Media]) -> Value {
    let episodes: i64 = anime.iter().map(|m| m.progress.max(0)).sum();
    let minutes: i64 = anime.iter().map(|m| m.progress.max(0) * m.fields.runtime_minutes.unwrap_or(0).max(0)).sum();
    let hours = (minutes as f64 / 60.0).round() as i64;
    json!({
        "titles": in_year.len(),
        "anime": anime.len(),
        "episodes": episodes,
        "hours": hours,
        "days": (hours as f64 / 24.0).round() as i64,
        "manga": manga.len(),
        "chapters": manga.iter().map(|m| m.progress.max(0)).sum::<i64>(),
        "avg_overall": avg_overall(in_year),
    })
}

/// Card 2: the primary media type's best title with its criteria, the rest
/// of its top 5, and that media type's average for the year.
fn top(primary: &[&Media], media_type: &str) -> Value {
    let list = ranked(primary);
    json!({
        "media_type": media_type,
        "no1": list.first().map(|m| with_criteria(m)),
        "rest": list.iter().skip(1).take(TOP_N - 1).map(|m| entry(m)).collect::<Vec<_>>(),
        "year_avg": avg_overall(primary),
    })
}

/// Watched most vs loved most: the genre with the most titles against the
/// highest-rated genre with 3+ titles. None when no genre has 3 titles.
fn genres(primary: &[&Media]) -> Option<Value> {
    let rows = genre_stats(primary);
    let eligible: Vec<_> = rows.iter().copied().filter(|r| r.1 >= MIN_GENRE_TITLES).collect();
    let most = *eligible.first()?;
    // Highest average; ties to more titles, then the name.
    let loved = eligible
        .iter()
        .copied()
        .fold(None::<(&str, usize, f64)>, |best, r| match best {
            Some(b) if b.2 > r.2 || (b.2 == r.2 && (b.1 > r.1 || (b.1 == r.1 && b.0 <= r.0))) => Some(b),
            _ => Some(r),
        })?;
    let year_avg = avg_overall(primary).unwrap_or(0.0);
    let shown: Vec<_> = rows.iter().copied().take(GENRE_ROWS).collect();
    let mut loved_json = genre_json(loved);
    loved_json["above_avg"] = json!(loved.2 - year_avg);
    Some(json!({
        "most": genre_json(most),
        "loved": loved_json,
        "same": most.0 == loved.0,
        "rows": shown.iter().copied().map(genre_json).collect::<Vec<_>>(),
        // The loved genre gets its own row under the list when it isn't in it.
        "loved_listed": shown.iter().any(|r| r.0 == loved.0),
        "year_avg": year_avg,
    }))
}

/// Hottest take: the year's biggest gap with AniList (1.0 or more) as you vs
/// the crowd, your lowest criterion on it, and the biggest disagreement the
/// other way (also 1.0 or more), if any.
fn hottest_take(in_year: &[&Media]) -> Option<Value> {
    let tie = |a: &Media, b: &Media| display_title(a).cmp(&display_title(b));
    let mut gaps: Vec<(f64, &Media)> = in_year.iter().filter_map(|m| m.fields.avg_score.map(|a| (overall(m) - a, *m))).collect();
    gaps.retain(|(d, _)| d.abs() >= HOT_TAKE_MIN_GAP);
    gaps.sort_by(|a, b| b.0.abs().total_cmp(&a.0.abs()).then_with(|| tie(a.1, b.1)));
    let &(gap, m) = gaps.first()?;
    let mut take = entry(m);
    take["lowest_criterion"] = extreme_criterion(m, false);
    take["highest_criterion"] = extreme_criterion(m, true);
    let other = gaps.iter().find(|(d, _)| d.signum() != gap.signum()).map(|(_, o)| entry(o));
    Some(json!({"take": take, "other_way": other}))
}

/// AniList's seasons: Winter is January to March, and so on.
fn season_of(month: usize) -> &'static str {
    ["Winter", "Spring", "Summer", "Fall"][month / 3]
}

/// Your year month by month. None with ratings in fewer than 3 months.
/// `months_elapsed` is 12 for a past year, the current month for this one.
fn months(by_month: &[usize; 12], months_elapsed: usize, favorite: Value) -> Option<Value> {
    if by_month.iter().filter(|&&c| c > 0).count() < MIN_MONTHS {
        return None;
    }
    let total: usize = by_month.iter().sum();
    // Busiest month; ties go to the earlier one.
    let busiest = (0..12).fold(0, |best, i| if by_month[i] > by_month[best] { i } else { best });
    let mut seasons = [0usize; 4];
    for (i, c) in by_month.iter().enumerate() {
        seasons[i / 3] += c;
    }
    let top_season = (0..4).fold(0, |best, i| if seasons[i] > seasons[best] { i } else { best });
    let elapsed = months_elapsed.clamp(1, 12);
    let quiet_min = by_month[..elapsed].iter().copied().min().unwrap_or(0);
    let quietest: Vec<&str> = (0..elapsed).filter(|&i| by_month[i] == quiet_min).map(|i| MONTHS[i]).collect();
    Some(json!({
        "by_month": by_month,
        "busiest": {"month": busiest + 1, "name": MONTHS[busiest], "count": by_month[busiest],
                    "share": by_month[busiest] as f64 / total as f64},
        "season": {"name": season_of(top_season * 3), "count": seasons[top_season]},
        "monthly_avg": total as f64 / elapsed as f64,
        "favorite_criterion": favorite,
        // Only worth a line when it's a short list.
        "quietest": (quietest.len() <= 3).then(|| json!({"months": quietest, "count": quiet_min})),
    }))
}

/// Your manga year. None under 5 manga rated in the year.
fn manga_year(manga: &[&Media], anime: &[&Media]) -> Option<Value> {
    if manga.len() < MIN_MANGA {
        return None;
    }
    let list = ranked(manga);
    Some(json!({
        "count": manga.len(),
        "chapters": manga.iter().map(|m| m.progress.max(0)).sum::<i64>(),
        "no1": list.first().map(|m| with_criteria(m)),
        "next": list.iter().skip(1).take(2).map(|m| entry(m)).collect::<Vec<_>>(),
        "avg_overall": avg_overall(manga),
        "anime_avg": avg_overall(anime),
        "favorite_criterion": favorite_criterion(manga, "manga"),
        "anime_favorite_criterion": if anime.is_empty() { Value::Null } else { favorite_criterion(anime, "anime") },
        "top_genre": genre_stats(manga).into_iter().next().map(genre_json),
    }))
}

/// FR-116's strongest criterion, as a named type.
pub fn personality_name(criterion: &str) -> &'static str {
    match criterion {
        "story" => "The Story Seeker",
        "characters" => "The Character Devotee",
        "animation" => "The Visual Purist",
        "audio" => "The Sound Chaser",
        _ => "The Vibe Chaser",
    }
}

fn personality_blurb(criterion: &str, media_type: &str) -> &'static str {
    match (criterion, media_type) {
        ("story", _) => "You're here for where it's going. When your Story score moves, your overall follows it more than any other criterion.",
        ("characters", _) => "A great cast can carry a messy plot for you. When your Characters score moves, your overall follows it more than any other criterion.",
        ("animation", "manga") => "You read with your eyes first. When your Art score moves, your overall follows it more than any other criterion.",
        ("animation", _) => "You watch with your eyes first. When your Animation score moves, your overall follows it more than any other criterion.",
        ("audio", _) => "A soundtrack can make or break it for you. When your Audio score moves, your overall follows it more than any other criterion.",
        _ => "If you had a good time, it shows. When your Enjoyment score moves, your overall follows it more than any other criterion.",
    }
}

/// Your anime personality, from the year's ratings with real criteria. None
/// under 5 of them, or when no criterion correlates (all flat).
fn personality(primary: &[&Media], media_type: &str, risers: Option<&Vec<Value>>) -> Option<Value> {
    let owned: Vec<Media> = primary.iter().map(|m| (*m).clone()).collect();
    let profile = crate::insights::taste_profile(&owned, media_type);
    let top = profile["top"].as_str()?.to_string();
    if profile["count"].as_u64().unwrap_or(0) < MIN_PERSONALITY as u64 {
        return None;
    }
    Some(json!({
        "media_type": media_type,
        "criterion": top,
        "name": personality_name(&top),
        "blurb": personality_blurb(&top, media_type),
        "criteria": profile["criteria"],
        "riser": risers.and_then(|r| r.first().cloned()),
    }))
}

// ------------------------------------------------------------- friend group ----

/// The friend group card (anime only), from the Group Consensus group:
/// `yours` is your whole anime library, `friends` the group with their anime
/// lists, `consensus` `group::build`'s answer for the same group, and
/// `year_ids` the media ids of the anime you rated in the year. None with no
/// friends, or when the group shares nothing at all.
pub fn group_card(yours: &[Media], friends: &[(Friend, Vec<FriendEntry>)], consensus: &Value, year_ids: &HashSet<i64>) -> Option<Value> {
    if friends.is_empty() {
        return None;
    }
    let in_year = |row: &Value| row["media_id"].as_i64().is_some_and(|id| year_ids.contains(&id));
    let rows = |key: &str| consensus[key].as_array().cloned().unwrap_or_default();

    // Seen: on the list with any status but Planning (as FR-135).
    let seen_by_friend: Vec<HashSet<i64>> =
        friends.iter().map(|(_, l)| l.iter().filter(|e| e.status != "planning").map(|e| e.anilist_id).collect()).collect();
    let everyone_saw = |m: &Media| m.status != "planning" && seen_by_friend.iter().all(|s| s.contains(&m.fields.anilist_id));
    let shared_all_time = yours.iter().filter(|m| everyone_saw(m)).count();
    let shared_in_year = yours.iter().filter(|m| year_ids.contains(&m.id) && everyone_saw(m)).count();

    // Your role: each member's average gap to the rest of the group, over
    // titles they and at least one other member scored.
    let mut lists: Vec<HashMap<i64, f64>> = vec![yours
        .iter()
        .filter_map(|m| m.rating.as_ref().map(|r| (m.fields.anilist_id, r.overall.clamp(1.0, 10.0))))
        .collect()];
    lists.extend(friends.iter().map(|(_, l)| l.iter().filter_map(|e| e.score.map(|s| (e.anilist_id, s))).collect()));
    let names: Vec<String> = std::iter::once("You".to_string()).chain(friends.iter().map(|(f, _)| f.name.clone())).collect();
    let gaps: Vec<Option<f64>> = (0..lists.len())
        .map(|i| {
            let per_title: Vec<f64> = lists[i]
                .iter()
                .filter_map(|(id, s)| {
                    let others: Vec<f64> = lists.iter().enumerate().filter(|(j, _)| *j != i).filter_map(|(_, l)| l.get(id).copied()).collect();
                    mean(&others).map(|o| s - o)
                })
                .collect();
            mean(&per_title)
        })
        .collect();
    let role = gaps[0].map(|gap| {
        let known: Vec<f64> = gaps.iter().flatten().copied().collect();
        let lowest = known.iter().all(|g| gap <= *g);
        let highest = known.iter().all(|g| gap >= *g);
        let kind = if gap <= -ROLE_DEADBAND {
            "critic"
        } else if gap >= ROLE_DEADBAND {
            "softie"
        } else {
            "middle"
        };
        json!({"kind": kind, "gap": round1(gap), "lowest": lowest && known.len() > 1, "highest": highest && known.len() > 1})
    });

    // The group's No.1 among the anime you rated this year (FR-133's order).
    let no1 = rows("ranking").into_iter().find(in_year);
    // The title that split the group most: this year's first, else all time.
    let divisive = rows("divisive");
    let split = divisive.iter().find(|r| in_year(r)).or_else(|| divisive.first()).cloned();
    let watch = rows("watch_together").into_iter().next();

    if shared_all_time == 0 && no1.is_none() && split.is_none() {
        return None;
    }
    Some(json!({
        "members": consensus["members"],
        "names": names,
        "no1": no1,
        "split": split,
        "split_in_year": split.as_ref().is_some_and(in_year),
        "role": role,
        "harmony": consensus["harmony"],
        "shared_in_year": shared_in_year,
        "shared_all_time": shared_all_time,
        "watch_together": watch,
    }))
}

// ------------------------------------------------------------ share image ----

/// FR-190: the most a cover fetched for the share image may weigh.
pub const MAX_COVER_BYTES: usize = 5 * 1024 * 1024;

/// FR-190: covers come from AniList's own image hosts over HTTPS, nothing
/// else, so the route can't be pointed at anything on this computer or
/// its network.
pub fn cover_url_allowed(url: &str) -> bool {
    let Ok(u) = reqwest::Url::parse(url) else { return false };
    u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && u.host_str().is_some_and(|h| {
            let h = h.to_ascii_lowercase();
            h == "anilist.co" || h.ends_with(".anilist.co")
        })
}

/// The share image's file name: "MyAnimeRank-wrap-<year>.png" from what the
/// page asks for, kept to digits so nothing in it can steer the path.
pub fn share_file_name(year: &str) -> String {
    let digits: String = year.chars().filter(char::is_ascii_digit).take(4).collect();
    if digits.is_empty() {
        "MyAnimeRank-wrap.png".into()
    } else {
        format!("MyAnimeRank-wrap-{digits}.png")
    }
}

/// Standard base64 with padding (RFC 4648), for the cover's data URL.
pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// ------------------------------------------------------------------ build ----

/// The whole wrap for `year`. `rated` is every title with a rating, `risers`
/// Year in Review's biggest risers (None without score history), `group`
/// the friend group card when a group is set up (anime only, built by
/// `group_card`). `current_month` is this month when `year` is the current
/// year, else None.
pub fn build(rated: &[Media], year: i32, current_month: Option<u32>, risers: Option<Vec<Value>>, group: Option<Value>) -> Value {
    let in_year: Vec<&Media> =
        rated.iter().filter(|m| counted(m).and_then(|(ts, _)| local_year(ts)) == Some(year)).collect();
    let anime: Vec<&Media> = in_year.iter().copied().filter(|m| m.fields.media_type == "anime").collect();
    let manga: Vec<&Media> = in_year.iter().copied().filter(|m| m.fields.media_type == "manga").collect();
    if in_year.is_empty() {
        return json!({"year": year, "cards": [], "total": 0});
    }
    // The anime wrap leads with anime; a manga-only year falls back to manga.
    let (primary, primary_type) = if anime.is_empty() { (&manga, "manga") } else { (&anime, "anime") };

    let mut by_month = [0usize; 12];
    for m in &in_year {
        if let Some(month) = counted(m).and_then(|(ts, _)| local_month(ts)) {
            by_month[month as usize - 1] += 1;
        }
    }

    let numbers = numbers(&in_year, &anime, &manga);
    let top = top(primary, primary_type);
    let genres = genres(primary);
    let hottake = hottest_take(&in_year);
    let months = months(&by_month, current_month.map_or(12, |m| m as usize), favorite_criterion(primary, primary_type));
    // The Manga card only adds something when anime leads the wrap.
    let manga_card = if primary_type == "anime" { manga_year(&manga, &anime) } else { None };
    let personality = personality(primary, primary_type, risers.as_ref());
    let group = group.filter(|_| !anime.is_empty());

    let share = json!({
        "personality": personality.as_ref().map(|p| p["name"].clone()),
        "media_type": primary_type,
        "no1": top["no1"],
        "rest": top["rest"],
        "hottake": hottake.as_ref().map(|h| h["take"].clone()),
        "riser": risers.as_ref().and_then(|r| r.first().cloned()),
        // The genre you watched most, whether or not the Genres card shows.
        "top_genre": genre_stats(primary).into_iter().next().map(genre_json),
        "titles": in_year.len(),
        "hours": numbers["hours"],
        "avg_overall": numbers["avg_overall"],
    });

    let mut cards = vec!["numbers", "top"];
    let optional = [
        ("genres", genres.is_some()),
        ("hottake", hottake.is_some()),
        ("months", months.is_some()),
        ("manga", manga_card.is_some()),
        ("group", group.is_some()),
        ("personality", personality.is_some()),
    ];
    cards.extend(optional.iter().filter(|c| c.1).map(|c| c.0));
    cards.push("share");

    json!({
        "year": year,
        "total": in_year.len(),
        "cards": cards,
        "numbers": numbers,
        "top": top,
        "genres": genres,
        "hottake": hottake,
        "months": months,
        "manga": manga_card,
        "group": group,
        "personality": personality,
        "share": share,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{MediaFields, Rating};

    fn ts(year: i32, month: u32) -> String {
        format!("{year}-{month:02}-15T12:00:00.000000+00:00")
    }

    fn title(id: i64, media_type: &str, overall: f64, avg: Option<f64>, month: u32, genres: &[&str]) -> Media {
        Media {
            id,
            fields: MediaFields {
                anilist_id: id + 1000,
                media_type: media_type.into(),
                title: Some(format!("Title {id:02}")),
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
            push_rejected: None,
            rating: Some(Rating {
                story: overall,
                characters: overall,
                animation: Some(overall),
                audio: if media_type == "anime" { overall } else { 0.0 },
                enjoyment: overall,
                overall,
                updated_at: ts(2026, month),
                source: "app".into(),
            }),
        }
    }

    fn cards(w: &Value) -> Vec<&str> {
        w["cards"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect()
    }

    #[test]
    fn nothing_rated_means_no_wrap() {
        let mut last_year = title(1, "anime", 8.0, None, 3, &[]);
        last_year.rating.as_mut().unwrap().updated_at = ts(2025, 3);
        let w = build(&[last_year], 2026, None, None, None);
        assert_eq!(w["total"], 0);
        assert_eq!(cards(&w), Vec::<&str>::new());
    }

    #[test]
    fn a_thin_year_still_gets_numbers_no1_and_the_share_image() {
        let w = build(&[title(1, "anime", 8.0, Some(7.6), 3, &["Action"])], 2026, None, None, None);
        assert_eq!(cards(&w), vec!["numbers", "top", "share"]);
        assert_eq!(w["top"]["no1"]["media_id"], 1);
        assert_eq!(w["share"]["personality"], Value::Null);
        assert_eq!(w["share"]["hottake"], Value::Null);
        assert_eq!(w["share"]["top_genre"]["genre"], "Action");
    }

    #[test]
    fn numbers_count_both_media_types() {
        let rated = vec![
            title(1, "anime", 8.0, None, 1, &[]),
            title(2, "anime", 6.0, None, 2, &[]),
            title(3, "manga", 7.0, None, 2, &[]),
        ];
        let w = build(&rated, 2026, None, None, None);
        let n = &w["numbers"];
        assert_eq!(n["titles"], 3);
        assert_eq!(n["anime"], 2);
        assert_eq!(n["episodes"], 24);
        assert_eq!(n["hours"], 10); // 24 episodes x 24 min
        assert_eq!(n["days"], 0);
        assert_eq!(n["manga"], 1);
        assert_eq!(n["chapters"], 12);
        assert_eq!(n["avg_overall"], 7.0);
    }

    #[test]
    fn no1_is_the_best_anime_with_its_criteria_and_the_rest_of_the_top_5() {
        let mut rated: Vec<Media> = (1..=7).map(|i| title(i, "anime", i as f64, Some(5.0), 4, &[])).collect();
        rated.push(title(20, "manga", 10.0, None, 4, &[]));
        rated[6].rating.as_mut().unwrap().characters = 9.0;
        let w = build(&rated, 2026, None, None, None);
        let t = &w["top"];
        assert_eq!(t["media_type"], "anime");
        assert_eq!(t["no1"]["media_id"], 7);
        assert_eq!(t["no1"]["criteria"].as_array().unwrap().len(), 5);
        assert_eq!(t["no1"]["best_criterion"]["criterion"], "characters");
        let rest: Vec<i64> = t["rest"].as_array().unwrap().iter().map(|e| e["media_id"].as_i64().unwrap()).collect();
        assert_eq!(rest, vec![6, 5, 4, 3]);
        assert_eq!(t["year_avg"], 4.0);
    }

    #[test]
    fn a_manga_only_year_leads_with_manga_and_skips_the_manga_card() {
        let rated: Vec<Media> = (1..=6).map(|i| title(i, "manga", 5.0 + i as f64 / 2.0, None, 4, &[])).collect();
        let w = build(&rated, 2026, None, None, None);
        assert_eq!(w["top"]["media_type"], "manga");
        assert!(!cards(&w).contains(&"manga"));
    }

    #[test]
    fn genres_need_a_genre_with_three_titles() {
        let two = vec![title(1, "anime", 8.0, None, 1, &["Action"]), title(2, "anime", 7.0, None, 1, &["Action"])];
        assert!(!cards(&build(&two, 2026, None, None, None)).contains(&"genres"));

        let rated = vec![
            title(1, "anime", 6.0, None, 1, &["Action"]),
            title(2, "anime", 7.0, None, 1, &["Action"]),
            title(3, "anime", 6.5, None, 1, &["Action", "Drama"]),
            title(4, "anime", 7.5, None, 1, &["Action"]),
            title(5, "anime", 9.0, None, 1, &["Drama"]),
            title(6, "anime", 9.0, None, 1, &["Drama"]),
            title(7, "anime", 10.0, None, 1, &["Romance"]), // one title: never "loved"
        ];
        let w = build(&rated, 2026, None, None, None);
        let g = &w["genres"];
        assert!(cards(&w).contains(&"genres"));
        assert_eq!(g["most"]["genre"], "Action");
        assert_eq!(g["most"]["count"], 4);
        assert_eq!(g["loved"]["genre"], "Drama");
        assert_eq!(g["same"], false);
        assert_eq!(g["loved_listed"], true);
        let avg = (6.0 + 7.0 + 6.5 + 7.5 + 9.0 + 9.0 + 10.0) / 7.0;
        let loved = (6.5 + 9.0 + 9.0) / 3.0;
        assert!((g["loved"]["above_avg"].as_f64().unwrap() - (loved - avg)).abs() < 1e-9);
    }

    #[test]
    fn hottest_take_is_the_biggest_gap_either_way_with_the_other_way_too() {
        let mut rated = vec![
            title(1, "anime", 5.5, Some(8.2), 1, &[]),  // -2.7
            title(2, "anime", 9.1, Some(8.0), 1, &[]),  // +1.1
            title(3, "anime", 8.0, Some(7.5), 1, &[]),  // +0.5, too small
        ];
        rated[0].rating.as_mut().unwrap().story = 4.5;
        let w = build(&rated, 2026, None, None, None);
        let h = &w["hottake"];
        assert_eq!(h["take"]["media_id"], 1);
        assert_eq!(h["take"]["lowest_criterion"]["criterion"], "story");
        assert_eq!(h["take"]["lowest_criterion"]["score"], 4.5);
        assert_eq!(h["other_way"]["media_id"], 2);
        assert_eq!(w["share"]["hottake"]["media_id"], 1);

        let mild = vec![title(1, "anime", 8.0, Some(7.5), 1, &[]), title(2, "anime", 7.0, None, 1, &[])];
        let w = build(&mild, 2026, None, None, None);
        assert_eq!(w["hottake"], Value::Null);
        assert!(!cards(&w).contains(&"hottake"));

        let one_way = vec![title(1, "anime", 9.0, Some(7.0), 1, &[]), title(2, "anime", 9.0, Some(7.5), 1, &[])];
        let w = build(&one_way, 2026, None, None, None);
        assert_eq!(w["hottake"]["take"]["media_id"], 1);
        assert_eq!(w["hottake"]["other_way"], Value::Null);
    }

    #[test]
    fn months_need_three_months_and_find_the_busiest_and_its_season() {
        let two = vec![title(1, "anime", 8.0, None, 1, &[]), title(2, "anime", 8.0, None, 2, &[])];
        assert!(!cards(&build(&two, 2026, None, None, None)).contains(&"months"));

        let rated = vec![
            title(1, "anime", 8.0, None, 1, &[]),
            title(2, "anime", 8.0, None, 7, &[]),
            title(3, "anime", 8.0, None, 7, &[]),
            title(4, "anime", 8.0, None, 8, &[]),
            title(5, "manga", 8.0, None, 11, &[]),
        ];
        let w = build(&rated, 2026, None, None, None);
        let m = &w["months"];
        assert_eq!(m["busiest"]["name"], "July");
        assert_eq!(m["busiest"]["count"], 2);
        assert_eq!(m["busiest"]["share"], 0.4);
        assert_eq!(m["season"]["name"], "Summer");
        assert_eq!(m["season"]["count"], 3);
        assert_eq!(m["monthly_avg"], 5.0 / 12.0);
        // Eight months had nothing: too many to name.
        assert_eq!(m["quietest"], Value::Null);
        // This year so far: the average counts only the months gone by.
        let w = build(&rated, 2026, Some(11), None, None);
        assert_eq!(w["months"]["monthly_avg"], 5.0 / 11.0);
    }

    #[test]
    fn the_manga_card_needs_five_manga_and_compares_with_anime() {
        let mut rated: Vec<Media> = (1..=4).map(|i| title(i, "manga", 8.0, None, 2, &["Drama"])).collect();
        rated.push(title(10, "anime", 7.0, None, 2, &[]));
        assert!(!cards(&build(&rated, 2026, None, None, None)).contains(&"manga"));

        rated.push(title(5, "manga", 9.0, Some(8.5), 2, &["Drama", "Seinen"]));
        rated[5].rating.as_mut().unwrap().animation = Some(10.0);
        let w = build(&rated, 2026, None, None, None);
        assert!(cards(&w).contains(&"manga"));
        let m = &w["manga"];
        assert_eq!(m["count"], 5);
        assert_eq!(m["chapters"], 60);
        assert_eq!(m["no1"]["media_id"], 5);
        assert_eq!(m["no1"]["best_criterion"]["criterion"], "animation");
        assert_eq!(m["next"].as_array().unwrap().len(), 2);
        assert_eq!(m["anime_avg"], 7.0);
        assert_eq!(m["top_genre"]["genre"], "Drama");
        assert_eq!(m["top_genre"]["count"], 5);
    }

    #[test]
    fn personality_needs_five_real_ratings_and_names_the_strongest_criterion() {
        // Characters moves with the rest; the others barely do.
        let rated: Vec<Media> = (0..6)
            .map(|i| {
                let mut m = title(i + 1, "anime", 5.0 + i as f64, None, 3, &[]);
                let r = m.rating.as_mut().unwrap();
                r.story = 7.0 + (i % 2) as f64 * 0.5;
                r.audio = 7.0 - (i % 3) as f64 * 0.3;
                m
            })
            .collect();
        let riser = json!({"media_id": 9, "before": 6.5, "your_score": 8.0, "delta": 1.5});
        let w = build(&rated, 2026, None, Some(vec![riser.clone()]), None);
        assert!(cards(&w).contains(&"personality"));
        let p = &w["personality"];
        assert!(p["name"].as_str().unwrap().starts_with("The "));
        assert_eq!(p["name"], personality_name(p["criterion"].as_str().unwrap()));
        assert_eq!(p["riser"], riser);
        assert_eq!(w["share"]["personality"], p["name"]);
        assert_eq!(w["share"]["riser"], riser);

        let few: Vec<Media> = rated.into_iter().take(4).collect();
        assert!(!cards(&build(&few, 2026, None, None, None)).contains(&"personality"));
    }

    #[test]
    fn copied_anilist_scores_count_by_overall_but_never_for_criteria() {
        let mut seeded = title(1, "anime", 9.0, Some(5.0), 3, &[]);
        seeded.rating.as_mut().unwrap().source = "anilist".into();
        let w = build(&[seeded.clone(), title(2, "anime", 6.0, None, 3, &[])], 2026, None, None, None);
        assert_eq!(w["total"], 2);
        assert_eq!(w["top"]["no1"]["media_id"], 1);
        // Its copied criteria say nothing, so the No.1 shows none of them.
        assert_eq!(w["top"]["no1"]["criteria"], json!([]));
        assert_eq!(w["top"]["no1"]["best_criterion"], Value::Null);
        assert_eq!(w["hottake"]["take"]["media_id"], 1);
        assert_eq!(w["hottake"]["take"]["highest_criterion"], Value::Null);

        // Only AniList-only ratings: no favorite criterion, no personality.
        let only: Vec<Media> = (1..=6)
            .map(|i| {
                let mut m = title(i, "anime", 5.0 + i as f64 / 2.0, None, (i % 12) as u32 + 1, &[]);
                m.rating.as_mut().unwrap().source = "anilist".into();
                m
            })
            .collect();
        let w = build(&only, 2026, None, None, None);
        assert_eq!(w["total"], 6);
        assert!(!cards(&w).contains(&"personality"));
        if !w["months"].is_null() {
            assert_eq!(w["months"]["favorite_criterion"], Value::Null);
        }
    }

    #[test]
    fn cards_come_in_the_designed_order() {
        let mut rated: Vec<Media> = (0..8)
            .map(|i| {
                let mut m = title(i + 1, "anime", 4.0 + i as f64 * 0.7, Some(6.0), 1 + (i as u32 % 4), &["Action"]);
                m.rating.as_mut().unwrap().story = 6.0 + (i % 2) as f64;
                m
            })
            .collect();
        rated.extend((0..5).map(|i| title(50 + i, "manga", 8.0, None, 5, &[])));
        let w = build(&rated, 2026, None, None, Some(json!({"no1": null})));
        assert_eq!(cards(&w), vec!["numbers", "top", "genres", "hottake", "months", "manga", "group", "personality", "share"]);
    }

    #[test]
    fn base64_matches_rfc_4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn share_file_names_keep_only_the_year() {
        assert_eq!(share_file_name("2026"), "MyAnimeRank-wrap-2026.png");
        assert_eq!(share_file_name("../../2026"), "MyAnimeRank-wrap-2026.png");
        assert_eq!(share_file_name(""), "MyAnimeRank-wrap.png");
    }

    #[test]
    fn only_anilist_image_hosts_over_https() {
        assert!(cover_url_allowed("https://s4.anilist.co/file/anilistcdn/media/anime/cover/large/bx1.jpg"));
        assert!(cover_url_allowed("https://img.anilist.co/anime/1.jpg"));
        assert!(!cover_url_allowed("http://s4.anilist.co/x.jpg"));
        assert!(!cover_url_allowed("https://s4.anilist.co:8443/x.jpg"));
        assert!(!cover_url_allowed("https://evil.com/s4.anilist.co/x.jpg"));
        assert!(!cover_url_allowed("https://anilist.co.evil.com/x.jpg"));
        assert!(!cover_url_allowed("https://user@s4.anilist.co/x.jpg"));
        assert!(!cover_url_allowed("https://127.0.0.1/x.jpg"));
        assert!(!cover_url_allowed("file:///etc/passwd"));
        assert!(!cover_url_allowed("not a url"));
    }

    // ------------------------------------------------------------ group ----

    fn friend(id: i64, name: &str) -> Friend {
        Friend {
            anilist_user_id: id,
            name: name.into(),
            avatar_url: None,
            source: "manual".into(),
            list_status: "fetched".into(),
            fetched_at: Some("2026-12-01T00:00:00Z".into()),
            anime_count: 0,
            manga_count: 0,
        }
    }

    fn fe(anilist_id: i64, status: &str, score: Option<f64>) -> FriendEntry {
        FriendEntry {
            anilist_id,
            media_type: "anime".into(),
            status: status.into(),
            score,
            title: Some(format!("Friend title {anilist_id}")),
            title_english: None,
            cover_url: None,
            genres: vec![],
            popularity: None,
            progress: None,
            criteria: None,
        }
    }

    #[test]
    fn group_card_has_the_years_no1_the_split_your_role_and_shared_counts() {
        // Titles 1-3 rated this year; 4 last year.
        let mut yours = vec![
            title(1, "anime", 9.0, None, 3, &[]),
            title(2, "anime", 5.0, None, 4, &[]),
            title(3, "anime", 7.0, None, 5, &[]),
            title(4, "anime", 9.5, None, 6, &[]),
        ];
        yours[3].rating.as_mut().unwrap().updated_at = ts(2025, 6);
        let friends = vec![
            (friend(1, "kaito"), vec![fe(1001, "completed", Some(9.0)), fe(1002, "completed", Some(9.0)), fe(1003, "completed", Some(8.0)), fe(1004, "completed", Some(9.5)), fe(1999, "completed", Some(9.0))]),
            (friend(2, "mina"), vec![fe(1001, "completed", Some(8.5)), fe(1002, "completed", Some(8.0)), fe(1003, "planning", None), fe(1004, "completed", Some(9.5))]),
        ];
        let consensus = crate::group::build("anime", &yours, &friends, &[]);
        let year_ids: HashSet<i64> = [1, 2, 3].into_iter().collect();
        let g = group_card(&yours, &friends, &consensus, &year_ids).unwrap();
        // Title 4 ranks higher all time but was rated last year.
        assert_eq!(consensus["ranking"][0]["media_id"], 4);
        assert_eq!(g["no1"]["media_id"], 1);
        // Title 2: you 5.0 against 9.0 and 8.0.
        assert_eq!(g["split"]["media_id"], 2);
        assert_eq!(g["split_in_year"], true);
        assert_eq!(g["role"]["kind"], "critic");
        assert_eq!(g["role"]["lowest"], true);
        // mina only plans title 3, so 1 and 2 this year; 1, 2 and 4 all time.
        assert_eq!(g["shared_in_year"], 2);
        assert_eq!(g["shared_all_time"], 3);
        assert_eq!(g["names"], json!(["You", "kaito", "mina"]));
    }

    #[test]
    fn no_group_or_nothing_shared_means_no_card() {
        let yours = vec![title(1, "anime", 8.0, None, 3, &[])];
        let consensus = crate::group::build("anime", &yours, &[], &[]);
        assert_eq!(group_card(&yours, &[], &consensus, &HashSet::new()), None);

        let friends = vec![(friend(1, "sol"), vec![fe(5000, "completed", Some(7.0))])];
        let consensus = crate::group::build("anime", &yours, &friends, &[]);
        assert_eq!(group_card(&yours, &friends, &consensus, &[1].into_iter().collect()), None);
    }

    #[test]
    fn the_group_card_is_anime_only() {
        let rated: Vec<Media> = (1..=3).map(|i| title(i, "manga", 8.0, None, 2, &[])).collect();
        let w = build(&rated, 2026, None, None, Some(json!({"no1": null})));
        assert_eq!(w["group"], Value::Null);
        assert!(!cards(&w).contains(&"group"));
    }

    #[test]
    fn a_softie_scores_above_the_group() {
        let yours = vec![title(1, "anime", 9.0, None, 3, &[]), title(2, "anime", 9.0, None, 3, &[])];
        let friends = vec![(friend(1, "sol"), vec![fe(1001, "completed", Some(7.0)), fe(1002, "completed", Some(8.0))])];
        let consensus = crate::group::build("anime", &yours, &friends, &[]);
        let g = group_card(&yours, &friends, &consensus, &[1, 2].into_iter().collect()).unwrap();
        assert_eq!(g["role"]["kind"], "softie");
        assert_eq!(g["role"]["gap"], 1.5);
        assert_eq!(g["role"]["highest"], true);
    }
}
