//! Watch together (backlog idea 85, PRD 4.56): the titles on your Planning
//! list that are on a friend's Planning list too.
//!
//! A pure function over rows already stored: your library and the friends'
//! public lists (PRD 4.12). `Db::watch_together` loads them; nothing here
//! touches the database or AniList, and nothing it computes is ever written
//! anywhere. The Group ranking page's picks (FR-135) are something else:
//! titles nobody in a group has seen, whether anyone plans them or not.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::db::{Friend, Media};

/// PRD 4.56 for one media type. `planned` is your Planning list of that type,
/// `friends` every visible friend by name, and `shared` a (friend id, AniList
/// id) pair for each of your planned titles a friend plans too.
pub fn build(media_type: &str, planned: &[Media], friends: &[Friend], shared: &[(i64, i64)]) -> Value {
    let mut planners: HashMap<i64, HashSet<i64>> = HashMap::new();
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for &(friend, title) in shared {
        planners.entry(title).or_default().insert(friend);
        *counts.entry(friend).or_default() += 1;
    }
    let count = |f: &Friend| counts.get(&f.anilist_user_id).copied().unwrap_or(0);

    // Most titles in common first. The sort is stable, so ties stay by name.
    let mut with_shared: Vec<&Friend> = friends.iter().filter(|f| count(f) > 0).collect();
    with_shared.sort_by_key(|f| std::cmp::Reverse(count(f)));

    // More friends planning it, then AniList's average (unknown last), then
    // the more popular title, then id.
    let mut titles: Vec<(&Media, &HashSet<i64>)> =
        planned.iter().filter_map(|m| Some((m, planners.get(&m.fields.anilist_id)?))).collect();
    titles.sort_by(|(a, x), (b, y)| {
        let average = |m: &Media| m.fields.avg_score.unwrap_or(0.0);
        y.len()
            .cmp(&x.len())
            .then(average(b).total_cmp(&average(a)))
            .then(b.fields.popularity.cmp(&a.fields.popularity))
            .then(a.fields.anilist_id.cmp(&b.fields.anilist_id))
    });

    json!({
        "media_type": media_type,
        "planned": planned.len(),
        "not_fetched": friends.iter().filter(|f| f.fetched_at.is_none() && f.list_status != "private").count(),
        "friends": with_shared.iter().map(|f| json!({
            "anilist_user_id": f.anilist_user_id, "name": f.name, "avatar_url": f.avatar_url,
            "fetched_at": f.fetched_at, "shared": count(f),
        })).collect::<Vec<_>>(),
        "titles": titles.iter().map(|(m, who)| json!({
            "anilist_id": m.fields.anilist_id, "media_id": m.id, "media_type": media_type,
            "title": m.fields.title, "title_english": m.fields.title_english, "cover_url": m.fields.cover_url,
            "format": m.fields.format, "episodes": m.fields.episodes, "chapters": m.fields.chapters,
            "avg_score": m.fields.avg_score,
            // In the order of `friends`.
            "friends": with_shared.iter().map(|f| f.anilist_user_id).filter(|id| who.contains(id)).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}
