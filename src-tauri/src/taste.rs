//! The detailed taste profile and the taste map (PRD 4.52, backlog idea 78).
//! Like `insights`, everything here is a pure function over rows the library
//! already stores; nothing touches the database or AniList.
//!
//! The map groups your titles with the predicted score's own similarity
//! (`predict::similarity`), so "alike" means the same thing in both places,
//! and lays the groups out so that similar ones sit near each other. The same
//! library always gives the same map.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Value};

use crate::db::Media;
use crate::insights::pearson;
use crate::predict::{GENRE_WEIGHT, STUDIO_WEIGHT, TAG_WEIGHT};

fn mean(xs: &[f64]) -> Option<f64> {
    (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
}

/// A title's labels, each once, in AniList's order.
fn unique(labels: &[String]) -> Vec<&str> {
    let mut seen = HashSet::new();
    labels.iter().map(String::as_str).filter(|l| seen.insert(*l)).collect()
}

// -------------------------------------------------------- detailed profile ----

/// A genre or tag needs this many rated titles to be called a taste.
pub const MIN_LEANING_TITLES: usize = 4;
/// Averages over few titles swing widely, so each is pulled towards yours as
/// if it had this many more titles at your average.
const LEANING_PULL: f64 = 3.0;
/// A pulled-in difference under this is no leaning.
const MIN_LEANING: f64 = 0.2;
const MAX_LEANINGS: usize = 3;
/// Two genres need this many rated titles that have both.
pub const MIN_MIX_TITLES: usize = 3;
/// ...and to beat the better of the two on its own by this much.
const MIN_MIX_GAIN: f64 = 0.2;
/// Your usual range, and how you compare with the crowd, need this many titles.
pub const MIN_SPREAD_TITLES: usize = 10;
/// A format or a length needs this many rated titles, as a studio does.
pub const MIN_KIND_TITLES: usize = 2;

/// (label, most episodes or chapters it covers); the last is open-ended.
fn lengths(media_type: &str) -> &'static [(&'static str, i64)] {
    if media_type == "anime" {
        &[("1", 1), ("2 to 13", 13), ("14 to 26", 26), ("27 to 60", 60), ("61 or more", i64::MAX)]
    } else {
        &[("1 to 20", 20), ("21 to 60", 60), ("61 to 150", 150), ("151 or more", i64::MAX)]
    }
}

/// What the Taste tab says about you beyond averages (FR-270, FR-271), for one
/// media type. Every part is null or empty when there's too little to go on.
pub fn profile(rated: &[Media], media_type: &str) -> Value {
    let titles: Vec<(&Media, f64)> = rated
        .iter()
        .filter(|m| m.fields.media_type == media_type)
        .filter_map(|m| Some((m, m.rating.as_ref()?.overall)))
        .collect();
    let scores: Vec<f64> = titles.iter().map(|t| t.1).collect();
    let Some(baseline) = mean(&scores) else {
        return json!({"baseline": null, "count": 0, "likes": [], "dislikes": [], "mix": null, "range": null, "crowd": null, "formats": [], "lengths": []});
    };

    // Genres and tags together, each pulled towards your average.
    let mut by_label: BTreeMap<(&str, &str), Vec<f64>> = BTreeMap::new();
    for (m, s) in &titles {
        let genres = unique(&m.fields.genres);
        for t in unique(&m.fields.tags).into_iter().filter(|t| !genres.contains(t)) {
            by_label.entry((t, "tag")).or_default().push(*s);
        }
        for g in genres {
            by_label.entry((g, "genre")).or_default().push(*s);
        }
    }
    let mut leanings: Vec<(f64, Value)> = by_label
        .iter()
        // A label on everything you've rated says nothing about you.
        .filter(|(_, s)| s.len() >= MIN_LEANING_TITLES && s.len() < titles.len())
        .map(|((label, kind), s)| {
            let delta = s.iter().sum::<f64>() / s.len() as f64 - baseline;
            let pulled = delta * s.len() as f64 / (s.len() as f64 + LEANING_PULL);
            (pulled, json!({"label": label, "kind": kind, "count": s.len(), "avg_overall": baseline + delta, "delta": delta}))
        })
        .collect();
    leanings.sort_by(|a, b| b.0.total_cmp(&a.0));
    let likes: Vec<&Value> = leanings.iter().filter(|l| l.0 >= MIN_LEANING).take(MAX_LEANINGS).map(|l| &l.1).collect();
    let dislikes: Vec<&Value> = leanings.iter().rev().filter(|l| l.0 <= -MIN_LEANING).take(MAX_LEANINGS).map(|l| &l.1).collect();

    let spread = (scores.len() >= MIN_SPREAD_TITLES).then(|| {
        let mut sorted = scores.clone();
        sorted.sort_by(f64::total_cmp);
        let at = |share: f64| sorted[((sorted.len() - 1) as f64 * share).round() as usize];
        json!({"low": at(0.1), "high": at(0.9)})
    });
    let (yours, theirs): (Vec<f64>, Vec<f64>) =
        titles.iter().filter_map(|(m, s)| Some((*s, m.fields.avg_score.filter(|a| *a > 0.0)?))).unzip();
    let crowd = (yours.len() >= MIN_SPREAD_TITLES).then(|| pearson(&yours, &theirs)).flatten();

    let row = |label: &str, s: &[f64]| {
        let avg = s.iter().sum::<f64>() / s.len() as f64;
        json!({"label": label, "avg_overall": avg, "count": s.len(), "delta": avg - baseline})
    };
    let mut by_format: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let bands = lengths(media_type);
    let mut by_length = vec![Vec::new(); bands.len()];
    for (m, s) in &titles {
        if let Some(f) = m.fields.format.as_deref().filter(|f| !f.is_empty()) {
            by_format.entry(f).or_default().push(*s);
        }
        let total = if media_type == "anime" { m.fields.episodes } else { m.fields.chapters };
        if let Some(i) = total.filter(|t| *t > 0).and_then(|t| bands.iter().position(|(_, most)| t <= *most)) {
            by_length[i].push(*s);
        }
    }
    let mut formats: Vec<_> = by_format.into_iter().filter(|(_, s)| s.len() >= MIN_KIND_TITLES).collect();
    formats.sort_by_key(|(_, s)| std::cmp::Reverse(s.len()));

    json!({
        "baseline": baseline,
        "count": titles.len(),
        "likes": likes,
        "dislikes": dislikes,
        "mix": best_mix(&titles),
        "range": spread,
        "crowd": crowd,
        "formats": formats.iter().map(|(f, s)| row(f, s)).collect::<Vec<_>>(),
        "lengths": bands
            .iter()
            .zip(&by_length)
            .enumerate()
            .filter(|(_, (_, s))| s.len() >= MIN_KIND_TITLES)
            .map(|(i, ((label, most), s))| {
                let mut r = row(label, s);
                r["from"] = json!(if i == 0 { 1 } else { bands[i - 1].1 + 1 });
                r["to"] = json!((*most != i64::MAX).then_some(most));
                r
            })
            .collect::<Vec<_>>(),
    })
}

/// The two genres you score higher together than either one's other titles.
fn best_mix(titles: &[(&Media, f64)]) -> Option<Value> {
    let sets: Vec<(HashSet<&str>, f64)> = titles.iter().map(|(m, s)| (m.fields.genres.iter().map(String::as_str).collect(), *s)).collect();
    let mut genres: Vec<&str> = sets.iter().flat_map(|(g, _)| g.iter().copied()).collect();
    genres.sort_unstable();
    genres.dedup();
    let mut best: Option<(f64, Value)> = None;
    for (i, a) in genres.iter().enumerate() {
        for b in &genres[i + 1..] {
            let avg_where = |keep: &dyn Fn(bool, bool) -> bool| {
                let s: Vec<f64> = sets.iter().filter(|(g, _)| keep(g.contains(a), g.contains(b))).map(|x| x.1).collect();
                (mean(&s), s.len())
            };
            let (Some(both), n) = avg_where(&|x, y| x && y) else { continue };
            // Without titles that have only one of them, there's no "together".
            let (Some(only_a), Some(only_b)) = (avg_where(&|x, y| x && !y).0, avg_where(&|x, y| y && !x).0) else { continue };
            let gain = both - only_a.max(only_b);
            let pulled = gain * n as f64 / (n as f64 + LEANING_PULL);
            if n >= MIN_MIX_TITLES && gain >= MIN_MIX_GAIN && best.as_ref().is_none_or(|(g, _)| pulled > *g) {
                best = Some((pulled, json!({"genres": [a, b], "count": n, "avg_overall": both, "apart": [only_a, only_b]})));
            }
        }
    }
    best.map(|b| b.1)
}

// -------------------------------------------------------------- taste map ----

/// Under this many titles there's nothing to group.
pub const MIN_MAP_TITLES: usize = 8;
/// The width the map is laid out in. Its height follows from what's on it.
pub const MAP_WIDTH: f64 = 1000.0;
/// Room each group has for its name above it.
const LABEL_WIDTH: f64 = 190.0;
const LABEL_HEIGHT: f64 = 60.0;
const GAP: f64 = 18.0;

/// A title's genres, tags and studios as sorted numbers. Comparing every pair
/// of titles is far quicker this way than on their names.
struct Facets([Vec<u32>; 3]);

const WEIGHTS: [f64; 3] = [GENRE_WEIGHT, TAG_WEIGHT, STUDIO_WEIGHT];

fn jaccard(a: &[u32], b: &[u32]) -> f64 {
    let (mut i, mut j, mut both) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                both += 1;
                i += 1;
                j += 1;
            }
        }
    }
    let either = a.len() + b.len() - both;
    if both == 0 { 0.0 } else { both as f64 / either as f64 }
}

/// `predict::similarity` both ways round, averaged: a facet only one of the
/// two titles has counts from its side only.
fn alike(a: &Facets, b: &Facets) -> f64 {
    let (mut score, mut a_has, mut b_has) = (0.0, 0.0, 0.0);
    for (w, (x, y)) in WEIGHTS.iter().zip(a.0.iter().zip(&b.0)) {
        score += w * jaccard(x, y);
        a_has += if x.is_empty() { 0.0 } else { *w };
        b_has += if y.is_empty() { 0.0 } else { *w };
    }
    if score == 0.0 { 0.0 } else { (score / a_has + score / b_has) / 2.0 }
}

/// Distances between every two titles, 0 (the same) to 1 (nothing shared).
struct Distances {
    n: usize,
    d: Vec<f32>,
}

impl Distances {
    fn between(facets: &[Facets]) -> Self {
        let n = facets.len();
        let mut d = vec![0.0; n * n];
        for i in 0..n {
            for j in i + 1..n {
                let away = (1.0 - alike(&facets[i], &facets[j])) as f32;
                d[i * n + j] = away;
                d[j * n + i] = away;
            }
        }
        Distances { n, d }
    }

    fn at(&self, i: usize, j: usize) -> f64 {
        self.d[i * self.n + j] as f64
    }

    /// The average distance between the titles of two groups.
    fn groups(&self, a: &[usize], b: &[usize]) -> f64 {
        a.iter().map(|&i| b.iter().map(|&j| self.at(i, j)).sum::<f64>()).sum::<f64>() / (a.len() * b.len()) as f64
    }
}

/// How many groups a list of `n` titles is cut into: enough to tell tastes
/// apart, few enough to read at a glance.
fn group_count(n: usize) -> usize {
    ((n as f64).sqrt() / 1.6).round().clamp(2.0, 12.0) as usize
}

/// Ward's clustering, cut at `k` groups: at each step the two groups merge
/// whose merging spreads their titles the least, which keeps groups tight and
/// of a similar size. Found with nearest-neighbour chains, so it takes time
/// proportional to the number of pairs.
fn cluster(dist: &Distances, k: usize) -> Vec<Vec<usize>> {
    let n = dist.n;
    let mut d: Vec<f32> = dist.d.iter().map(|x| x * x).collect();
    let mut size = vec![1.0f32; n];
    let mut live = vec![true; n];
    let mut merges: Vec<(f32, usize, usize)> = Vec::with_capacity(n);
    let mut chain: Vec<usize> = Vec::new();
    while merges.len() + 1 < n {
        if chain.is_empty() {
            chain.push(live.iter().position(|l| *l).expect("two groups are left"));
        }
        let top = chain[chain.len() - 1];
        let before = (chain.len() > 1).then(|| chain[chain.len() - 2]);
        // A tie goes to the one before in the chain, or it would never end.
        let mut near = before;
        for j in (0..n).filter(|&j| live[j] && j != top) {
            if near.is_none_or(|b| d[top * n + j] < d[top * n + b]) {
                near = Some(j);
            }
        }
        let near = near.expect("two groups are left");
        if Some(near) != before {
            chain.push(near);
            continue;
        }
        chain.truncate(chain.len() - 2);
        let (keep, gone) = (top.min(near), top.max(near));
        let apart = d[keep * n + gone];
        merges.push((apart, keep, gone));
        for j in (0..n).filter(|&j| live[j] && j != keep && j != gone) {
            let (a, b, c) = (size[keep], size[gone], size[j]);
            let new = ((a + c) * d[keep * n + j] + (b + c) * d[gone * n + j] - c * apart) / (a + b + c);
            d[keep * n + j] = new;
            d[j * n + keep] = new;
        }
        size[keep] += size[gone];
        live[gone] = false;
    }
    // The chains find merges out of order; the closest ones come first.
    merges.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut parent: Vec<usize> = (0..n).collect();
    fn root(parent: &[usize], mut i: usize) -> usize {
        while parent[i] != i {
            i = parent[i];
        }
        i
    }
    for (_, a, b) in merges.iter().take(n.saturating_sub(k)) {
        let (a, b) = (root(&parent, *a), root(&parent, *b));
        parent[a.max(b)] = a.min(b);
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 0..n {
        groups.entry(root(&parent, i)).or_default().push(i);
    }
    groups.into_values().collect()
}

/// The genres and tags that set each group apart, best first: common in the
/// group and rarer outside it. (label, share of the group that has it)
fn shared_labels(titles: &[&Media], groups: &[Vec<usize>]) -> Vec<Vec<(String, f64)>> {
    let labels: Vec<Vec<&str>> = titles
        .iter()
        .map(|m| {
            let mut l = unique(&m.fields.genres);
            let tags: Vec<&str> = unique(&m.fields.tags).into_iter().filter(|t| !l.contains(t)).collect();
            l.extend(tags);
            l
        })
        .collect();
    let mut everywhere: HashMap<&str, usize> = HashMap::new();
    for l in labels.iter().flatten() {
        *everywhere.entry(l).or_default() += 1;
    }
    groups
        .iter()
        .map(|g| {
            let mut here: BTreeMap<&str, usize> = BTreeMap::new();
            for l in g.iter().flat_map(|&i| &labels[i]) {
                *here.entry(l).or_default() += 1;
            }
            let outside = (titles.len() - g.len()).max(1) as f64;
            let mut found: Vec<(f64, &str, f64)> = here
                .into_iter()
                .map(|(l, n)| {
                    let share = n as f64 / g.len() as f64;
                    (share - (everywhere[l] - n) as f64 / outside, l, share)
                })
                .filter(|(lead, _, share)| *share >= 0.4 && *lead > 0.0)
                .collect();
            found.sort_by(|a, b| b.0.total_cmp(&a.0));
            found.into_iter().map(|(_, l, share)| (l.to_string(), share)).collect()
        })
        .collect()
}

/// A name for each group from what its titles share, never the same one twice.
fn group_names(shared: &[Vec<(String, f64)>], centres: &[String]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    shared
        .iter()
        .zip(centres)
        .map(|(labels, centre)| {
            let l: Vec<&str> = labels.iter().map(|x| x.0.as_str()).collect();
            let mut options: Vec<String> = Vec::new();
            for second in 1..l.len() {
                options.push(format!("{} and {}", l[0], l[second]));
            }
            options.extend(l.first().map(|x| x.to_string()));
            options.push(format!("Like {centre}"));
            let name = options.iter().find(|o| !used.contains(*o)).or(options.last()).cloned().unwrap_or_default();
            used.insert(name.clone());
            name
        })
        .collect()
}

/// Points on a plane whose distances follow `d` as well as they can (stress
/// majorization, from a circle), scaled to fill 0 to 1 both ways.
fn flatten(d: &[Vec<f64>]) -> Vec<(f64, f64)> {
    let n = d.len();
    let mut p: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let turn = i as f64 / n as f64 * std::f64::consts::TAU;
            (turn.cos() / 2.0, turn.sin() / 2.0)
        })
        .collect();
    for _ in 0..300 {
        p = (0..n)
            .map(|i| {
                let (mut x, mut y) = (0.0, 0.0);
                for j in (0..n).filter(|&j| j != i) {
                    let (dx, dy) = (p[i].0 - p[j].0, p[i].1 - p[j].1);
                    let pull = d[i][j] / dx.hypot(dy).max(1e-9);
                    x += p[j].0 + dx * pull;
                    y += p[j].1 + dy * pull;
                }
                (x / (n - 1).max(1) as f64, y / (n - 1).max(1) as f64)
            })
            .collect();
    }
    let span = |v: Vec<f64>| {
        let low = v.iter().copied().fold(f64::INFINITY, f64::min);
        let high = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        v.into_iter().map(move |x| if high - low > 1e-9 { (x - low) / (high - low) } else { 0.5 }).collect::<Vec<_>>()
    };
    let xs = span(p.iter().map(|q| q.0).collect());
    let ys = span(p.iter().map(|q| q.1).collect());
    xs.into_iter().zip(ys).collect()
}

/// Where each box (width, height) goes: as near to its point as it can without
/// covering another. Returns the centres and the height used.
fn arrange(points: &[(f64, f64)], boxes: &[(f64, f64)]) -> (Vec<(f64, f64)>, f64) {
    let area: f64 = boxes.iter().map(|(w, h)| (w + GAP) * (h + GAP)).sum();
    let tallest = boxes.iter().map(|b| b.1).fold(0.0, f64::max);
    let stacked: f64 = boxes.iter().map(|b| b.1 + GAP).sum();
    let mut height = (area * 1.05 / MAP_WIDTH).max(tallest);
    while height < stacked {
        let mut c: Vec<(f64, f64)> = points.iter().map(|(x, y)| (x * MAP_WIDTH, y * height)).collect();
        for _ in 0..600 {
            let mut clear = true;
            for (p, b) in c.iter_mut().zip(boxes) {
                p.0 = p.0.clamp(b.0 / 2.0, MAP_WIDTH - b.0 / 2.0);
                p.1 = p.1.clamp(b.1 / 2.0, height - b.1 / 2.0);
            }
            for i in 0..c.len() {
                for j in i + 1..c.len() {
                    let (dx, dy) = (c[j].0 - c[i].0, c[j].1 - c[i].1);
                    let over_x = (boxes[i].0 + boxes[j].0) / 2.0 + GAP - dx.abs();
                    let over_y = (boxes[i].1 + boxes[j].1) / 2.0 + GAP - dy.abs();
                    // A hair of overlap is only rounding.
                    if over_x <= 0.5 || over_y <= 0.5 {
                        continue;
                    }
                    clear = false;
                    if over_x < over_y {
                        let push = if dx < 0.0 { -over_x } else { over_x } / 2.0;
                        c[i].0 -= push;
                        c[j].0 += push;
                    } else {
                        let push = if dy < 0.0 { -over_y } else { over_y } / 2.0;
                        c[i].1 -= push;
                        c[j].1 += push;
                    }
                }
            }
            if clear {
                let top = c.iter().zip(boxes).map(|(p, b)| p.1 - b.1 / 2.0).fold(f64::INFINITY, f64::min);
                let bottom = c.iter().zip(boxes).map(|(p, b)| p.1 + b.1 / 2.0).fold(0.0, f64::max);
                return (c.iter().map(|p| (p.0, p.1 - top)).collect(), bottom - top);
            }
        }
        height *= 1.04;
    }
    // One under another always fits.
    let mut y = 0.0;
    let c = boxes
        .iter()
        .map(|b| {
            y += b.1 + GAP;
            (MAP_WIDTH / 2.0, y - GAP - b.1 / 2.0)
        })
        .collect();
    (c, stacked - GAP)
}

/// The map of one media type (FR-273 to FR-275): every title of yours except
/// the planned ones, in groups. Within a group the title most like all the
/// others is in the middle and the least alike are at the edge.
pub fn map(library: &[Media], media_type: &str) -> Value {
    let mine: Vec<&Media> = library.iter().filter(|m| m.fields.media_type == media_type && m.status != "planning").collect();
    // With neither genres nor tags there's nothing to compare.
    let mut titles: Vec<&Media> = mine.iter().copied().filter(|m| !m.fields.genres.is_empty() || !m.fields.tags.is_empty()).collect();
    titles.sort_by_key(|m| m.id);
    let unplaced = mine.len() - titles.len();
    let baseline = mean(&titles.iter().filter_map(|m| m.rating.as_ref().map(|r| r.overall)).collect::<Vec<_>>());
    if titles.len() < MIN_MAP_TITLES {
        return json!({"count": titles.len(), "min_titles": MIN_MAP_TITLES, "unplaced": unplaced, "baseline": baseline, "width": MAP_WIDTH, "height": 0, "dot": 0, "groups": []});
    }

    let mut ids: HashMap<(usize, String), u32> = HashMap::new();
    let mut numbered = |facet: usize, labels: &[String]| {
        let mut v: Vec<u32> = labels
            .iter()
            .map(|l| {
                let next = ids.len() as u32;
                *ids.entry((facet, l.to_lowercase())).or_insert(next)
            })
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let facets: Vec<Facets> = titles
        .iter()
        .map(|m| Facets([numbered(0, &m.fields.genres), numbered(1, &m.fields.tags), numbered(2, &m.fields.producers)]))
        .collect();
    let dist = Distances::between(&facets);
    let mut groups = cluster(&dist, group_count(titles.len()));
    for g in &mut groups {
        let away: HashMap<usize, f64> = g.iter().map(|&i| (i, dist.groups(&[i], g))).collect();
        g.sort_by(|a, b| away[a].total_cmp(&away[b]));
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.len()));

    let shared = shared_labels(&titles, &groups);
    let centre_of = |g: &Vec<usize>| {
        let f = &titles[g[0]].fields;
        f.title_english.clone().or_else(|| f.title.clone()).unwrap_or_default()
    };
    let names = group_names(&shared, &groups.iter().map(centre_of).collect::<Vec<_>>());

    // Dots shrink as the list grows, and stay big enough to point at.
    let dot = match titles.len() {
        0..=80 => 20.0,
        81..=250 => 16.0,
        _ => 13.0,
    };
    // A sunflower's spiral: even spacing from the middle out.
    let step = dot * 0.74;
    let radius = |n: usize| step * (n as f64).sqrt() + dot * 0.8;
    let boxes: Vec<(f64, f64)> =
        groups.iter().map(|g| ((2.0 * radius(g.len())).max(LABEL_WIDTH), 2.0 * radius(g.len()) + LABEL_HEIGHT)).collect();
    let apart: Vec<Vec<f64>> = groups.iter().map(|a| groups.iter().map(|b| dist.groups(a, b)).collect()).collect();
    let (centres, height) = arrange(&flatten(&apart), &boxes);

    let tenth = |x: f64| (x * 10.0).round() / 10.0;
    let rows: Vec<Value> = groups
        .iter()
        .enumerate()
        .map(|(gi, g)| {
            let scores: Vec<f64> = g.iter().filter_map(|&i| titles[i].rating.as_ref().map(|r| r.overall)).collect();
            let avg = mean(&scores);
            let (x, y) = (centres[gi].0, centres[gi].1 + LABEL_HEIGHT / 2.0);
            let spots: Vec<Value> = g
                .iter()
                .enumerate()
                .map(|(i, &t)| {
                    let away = step * (i as f64 + 0.5).sqrt();
                    let turn = i as f64 * 2.399_963_229_728_653;
                    json!({"media_id": titles[t].id, "x": tenth(x + away * turn.cos()), "y": tenth(y + away * turn.sin())})
                })
                .collect();
            json!({
                "id": titles[g[0]].id,
                "name": names[gi],
                "count": g.len(),
                "rated": scores.len(),
                "avg_overall": avg,
                "delta": avg.zip(baseline).map(|(a, b)| a - b),
                "shared": shared[gi].iter().take(6).map(|(l, s)| json!({"label": l, "share": s})).collect::<Vec<_>>(),
                "x": tenth(x), "y": tenth(y), "radius": tenth(radius(g.len())),
                "titles": spots,
            })
        })
        .collect();
    json!({
        "count": titles.len(), "min_titles": MIN_MAP_TITLES, "unplaced": unplaced, "baseline": baseline,
        "width": MAP_WIDTH, "height": height.ceil(), "dot": dot, "groups": rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::MediaFields;
    use crate::predict::similarity;

    #[test]
    fn alike_is_the_predicted_scores_similarity_both_ways_round() {
        let title = |facets: [&[u32]; 3]| {
            let names = |ids: &[u32]| ids.iter().map(|i| format!("Label {i}")).collect::<Vec<_>>();
            let fields = MediaFields { genres: names(facets[0]), tags: names(facets[1]), producers: names(facets[2]), ..Default::default() };
            (Facets(facets.map(|f| f.to_vec())), fields)
        };
        let titles = [
            title([&[1, 2], &[5, 6, 7], &[9]]),
            title([&[2, 3], &[6, 7, 8], &[9]]),
            title([&[1, 2], &[], &[]]),
            title([&[], &[5, 8], &[10]]),
            title([&[4], &[], &[9]]),
        ];
        for (a, fa) in &titles {
            for (b, fb) in &titles {
                let want = (similarity(fa, fb) + similarity(fb, fa)) / 2.0;
                assert!((alike(a, b) - want).abs() < 1e-9, "{fa:?} {fb:?}");
            }
        }
    }
}
