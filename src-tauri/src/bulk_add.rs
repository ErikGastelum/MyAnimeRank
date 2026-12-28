//! Add many titles at once (PRD 4.59): which AniList title a typed name means.
//! Pure functions over titles already fetched; api.rs does the fetching.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::MediaFields;

/// Most titles one call adds, and most names one call looks up.
pub const MAX_TITLES: usize = 500;
/// Titles on one page of AniList's most popular, the most it sends at once.
pub const PER_PAGE: usize = 50;
/// Names are looked for in this many of those pages before each one left costs
/// a search of its own: AniList takes 30 requests a minute.
pub const KNOWN_PAGES: usize = 10;
const MAX_OTHERS: usize = 5;
/// How near a name has to be to be offered for one AniList doesn't find
/// (`Catalog::nearest`), and to be taken without searching any further.
const NEAR: f64 = 0.6;
pub const VERY_NEAR: f64 = 0.85;

/// A title as the names are compared with it: everything it's also called.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CatalogTitle {
    #[serde(flatten)]
    pub fields: MediaFields,
    #[serde(default)]
    pub synonyms: Vec<String>,
    /// Manga have no season, so their `year` is empty. This is when it began.
    #[serde(default)]
    pub start_year: Option<i64>,
    /// `fields.popularity` is left out when a title is written as JSON, which
    /// is how the popular titles are kept.
    #[serde(default)]
    pub popularity: i64,
}

impl CatalogTitle {
    fn titles(&self) -> impl Iterator<Item = &str> {
        let f = &self.fields;
        [&f.title, &f.title_english, &f.title_native].into_iter().flatten().map(String::as_str)
    }

    /// What the page shows of it.
    pub fn brief(&self) -> Value {
        let f = &self.fields;
        json!({
            "anilist_id": f.anilist_id, "media_type": f.media_type, "title": f.title, "title_english": f.title_english,
            "cover_url": f.cover_url, "year": f.year.or(self.start_year), "format": f.format,
            "episodes": f.episodes, "chapters": f.chapters,
        })
    }
}

/// What a name was taken for. All are places in the list it was looked up in.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub best: usize,
    /// False when it's worth a look before adding it.
    pub sure: bool,
    pub others: Vec<usize>,
}

/// `s` in lower-case words, without accents and punctuation. A season is
/// always written "season 2", however it was typed.
fn words(s: &str) -> Vec<String> {
    let mut text = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        match c {
            '×' => text.push('x'),
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' => text.push('a'),
            'é' | 'è' | 'ê' | 'ë' | 'ē' => text.push('e'),
            'í' | 'ì' | 'î' | 'ï' | 'ī' => text.push('i'),
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ō' => text.push('o'),
            'ú' | 'ù' | 'û' | 'ü' | 'ū' => text.push('u'),
            'ñ' => text.push('n'),
            'ç' => text.push('c'),
            '\'' | '’' | '`' => {}
            c if c.is_alphanumeric() => text.push(c),
            _ => text.push(' '),
        }
    }
    let raw: Vec<&str> = text.split_whitespace().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let next = raw.get(i + 1).copied();
        if let Some(n) = raw[i].strip_prefix('s').filter(|n| i > 0 && is_season(n)) {
            out.extend(["season".into(), n.trim_start_matches('0').into()]);
        } else if let Some(n) = ordinal(raw[i]).filter(|_| next == Some("season")) {
            out.extend(["season".into(), n.into()]);
            i += 1;
        } else {
            out.push(raw[i].into());
        }
        i += 1;
    }
    out
}

fn is_season(n: &str) -> bool {
    n.len() <= 2 && n.parse::<u32>().is_ok_and(|n| n > 0)
}

fn ordinal(w: &str) -> Option<&str> {
    ["st", "nd", "rd", "th"].iter().find_map(|end| w.strip_suffix(end)).filter(|n| is_season(n))
}

/// The words run together: "One-Punch Man", "OnePunch Man" and "onepunchman"
/// are one name.
fn key(s: &str) -> String {
    words(s).concat()
}

/// Without the "(2011)" AniList tells two titles of one name apart by.
fn without_year(s: &str) -> &str {
    let s = s.trim();
    let Some((rest, year)) = s.strip_suffix(')').and_then(|r| r.rsplit_once('(')) else { return s };
    if year.len() == 4 && year.bytes().all(|b| b.is_ascii_digit()) && !rest.trim().is_empty() { rest.trim() } else { s }
}

/// One of a title's names, taken apart once: a long list is compared with
/// every name of every title.
struct Name {
    key: String,
    /// The same without the year behind it.
    undated: String,
    words: Vec<String>,
    /// Where in `key` each word starts, and where the last one ends.
    bounds: Vec<usize>,
    /// What's before a subtitle: "Demon Slayer" of "Demon Slayer: Kimetsu no
    /// Yaiba", "Re:ZERO" of "Re:ZERO -Starting Life in Another World-".
    heads: Vec<String>,
}

impl Name {
    fn new(name: &str) -> Name {
        let words = words(name);
        let mut bounds = vec![0];
        for w in &words {
            bounds.push(bounds[bounds.len() - 1] + w.len());
        }
        let heads = name
            .char_indices()
            .filter(|(i, c)| matches!(c, ':') || (matches!(c, '-' | '–' | '—' | '~') && name[..*i].ends_with(' ')))
            .map(|(i, _)| key(&name[..i]))
            .collect();
        Name { key: words.concat(), undated: key(without_year(name)), words, bounds, heads }
    }

    fn is(&self, wanted: &str) -> bool {
        self.key == wanted || self.undated == wanted
    }

    /// `wanted` is a run of whole words somewhere in the name.
    fn has_words(&self, wanted: &str) -> bool {
        self.key.contains(wanted)
            && self.bounds.iter().any(|&at| self.key[at..].starts_with(wanted) && self.bounds.binary_search(&(at + wanted.len())).is_ok())
    }
}

/// The titles names are looked up among.
#[derive(Default)]
pub struct Catalog {
    titles: Vec<CatalogTitle>,
    /// Of each title, its own names first and then its nicknames, and how
    /// many are its own.
    names: Vec<(Vec<Name>, usize)>,
    ids: HashSet<i64>,
}

impl Catalog {
    /// One that's there already isn't added again.
    pub fn add(&mut self, title: CatalogTitle) {
        if !self.ids.insert(title.fields.anilist_id) {
            return;
        }
        let own: Vec<Name> = title.titles().map(Name::new).collect();
        let count = own.len();
        self.names.push((own.into_iter().chain(title.synonyms.iter().map(|n| Name::new(n))).collect(), count));
        self.titles.push(title);
    }

    pub fn title(&self, at: usize) -> &CatalogTitle {
        &self.titles[at]
    }

    pub fn len(&self) -> usize {
        self.titles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.titles.is_empty()
    }

    /// Which title was meant by `typed`. The first `searched` of them are
    /// AniList's own answer to that name, best first. Without one (0), only a
    /// title that's really called that will do; with it there's always an
    /// offer.
    pub fn find(&self, typed: &str, searched: usize) -> Option<Found> {
        let wanted = key(typed);
        if wanted.is_empty() || self.is_empty() {
            return None;
        }
        let popularity = |i: usize| self.titles[i].popularity;
        let most_popular = |of: &[usize]| of.iter().copied().max_by_key(|&i| (popularity(i), std::cmp::Reverse(i)));
        let all = |fits: &dyn Fn(&Name) -> bool| -> Vec<usize> { (0..self.len()).filter(|&i| self.names[i].0.iter().any(fits)).collect() };
        let exact = all(&|n| n.is(&wanted));
        let headed = all(&|n| n.heads.contains(&wanted));
        let like = all(&|n| n.has_words(&wanted));
        // "Evangelion" heads the 2007 film's title and is one of its nicknames,
        // but the series is better known: then it's worth asking.
        let better_known = |than: usize| most_popular(&like).filter(|&l| popularity(l) > popularity(than));
        let by_title = |i: usize| self.names[i].0[..self.names[i].1].iter().any(|n| n.is(&wanted));
        let (best, sure) = match (most_popular(&exact), most_popular(&headed)) {
            // An obscure short can have a famous title's nickname: "Demon Slayer"
            // is also what a 2012 short is called.
            (Some(e), Some(h)) if popularity(h) > popularity(e) * 10 => better_known(h).map_or((h, true), |l| (l, false)),
            (Some(e), _) if !by_title(e) && better_known(e).is_some() => (better_known(e)?, false),
            // Two of one name, such as a remake: say so.
            (Some(e), _) => (e, !exact.iter().any(|&i| i != e && popularity(i) * 20 >= popularity(e))),
            (None, Some(h)) => better_known(h).map_or((h, true), |l| (l, false)),
            (None, None) if searched == 0 => return None,
            (None, None) => {
                let start = words(typed);
                let begins = all(&|n| n.words.starts_with(&start));
                (most_popular(&begins).or(most_popular(&like)).unwrap_or(0), false)
            }
        };
        let mut others: Vec<usize> = Vec::new();
        for i in exact.into_iter().chain(headed).chain(like).chain(0..searched) {
            if i != best && !others.contains(&i) && others.len() < MAX_OTHERS {
                others.push(i);
            }
        }
        Some(Found { best, sure, others })
    }
}

impl Catalog {
    /// The titles most like a name AniList's search finds nothing for: one
    /// with a wrong word or a typing mistake. Never sure. Also says how near
    /// the best one is, 1 at most.
    pub fn nearest(&self, typed: &str) -> Option<(Found, f64)> {
        let typed = words(typed);
        let score = |i: usize| self.names[i].0.iter().map(|n| likeness(&typed, &n.words)).fold(0.0, f64::max);
        let mut near: Vec<(usize, f64)> = (0..self.len()).map(|i| (i, score(i))).filter(|(_, s)| *s >= NEAR).collect();
        near.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top = near.first()?.1;
        // Of a few about as near, such as its seasons, the best known.
        let popularity = |i: usize| self.titles[i].popularity;
        let known = |within: f64| near.iter().filter(|(_, s)| *s >= top - within).map(|(i, _)| *i).max_by_key(|&i| popularity(i));
        // And as in `find`, a famous title rather than an obscure one that
        // has its nickname.
        let (first, famous) = (known(0.05)?, known(0.2)?);
        let best = if popularity(famous) > popularity(first) * 10 { famous } else { first };
        let others = near.iter().map(|(i, _)| *i).filter(|&i| i != best).take(MAX_OTHERS).collect();
        Some((Found { best, sure: false, others }, top))
    }
}

/// How much of `typed` is in `name`, and a little of how much of `name` is in
/// `typed`, from 0 to 1. Long words say more than short ones.
fn likeness(typed: &[String], name: &[String]) -> f64 {
    let covered = |these: &[String], by: &[String]| {
        let (mut found, mut total) = (0.0, 0.0);
        for w in these {
            let len = w.chars().count() as f64;
            total += len;
            found += len * by.iter().map(|b| same_word(w, b)).fold(0.0, f64::max);
        }
        if total == 0.0 { 0.0 } else { found / total }
    };
    // Or the same but for the spaces: "Kong Ming" for "Kongming".
    let whole = same_word(&typed.concat(), &name.concat());
    whole.max(0.8 * covered(typed, name) + 0.2 * covered(name, typed))
}

/// 1 for the same word, a little less for one mistyped, 0 for another.
fn same_word(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let longest = a.len().max(b.len());
    // One letter wrong in five or so. Numbers and short words are exact.
    let allowed = longest / 4;
    if allowed == 0 || a.len().abs_diff(b.len()) > allowed || a.iter().chain(&b).any(|c| c.is_numeric()) {
        return 0.0;
    }
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let change = corner + usize::from(x != y);
            corner = row[j + 1];
            row[j + 1] = change.min(row[j] + 1).min(corner + 1);
        }
    }
    let wrong = row[b.len()];
    if wrong > allowed { 0.0 } else { 1.0 - wrong as f64 / longest as f64 }
}

/// What to search for when AniList finds nothing for the whole name: it needs
/// every word to be right, so each half on its own. Words that have an
/// apostrophe, typed or not, are left out, as "whats" doesn't find "What's".
pub fn parts(typed: &str) -> Vec<String> {
    const SHORTENED: &str = " whats thats its lets hes shes theres heres whos cant dont wont didnt doesnt isnt arent wasnt couldnt \
        wouldnt shouldnt havent hasnt im ive ill id youre youve youll theyre ";
    let all: Vec<&str> = typed.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_alphanumeric())).filter(|w| !w.is_empty()).collect();
    let right = |w: &&str| !w.contains(['\'', '’', '`']) && !SHORTENED.contains(&format!(" {} ", w.to_lowercase()));
    let kept: Vec<&str> = all.iter().copied().filter(right).collect();
    let (first, last) = kept.split_at(kept.len() / 2);
    [last, first].into_iter().map(|half| half.join(" ")).filter(|half| half.chars().count() > 2 && half != typed.trim()).collect()
}

/// The names of a list as titles are compared with them.
pub struct Typed(HashSet<String>);

impl Typed {
    pub fn new(names: &[String]) -> Typed {
        Typed(names.iter().map(|n| key(n)).filter(|k| !k.is_empty()).collect())
    }

    /// Whether one of them is what `title` is called, and not just a nickname
    /// of it. A remake often has the very name of the first series.
    pub fn has(&self, title: &CatalogTitle) -> bool {
        title.titles().any(|n| self.0.contains(&key(n)) || self.0.contains(&key(without_year(n))))
    }
}

/// A name as it's sent to AniList's search, which finds nothing for "s2".
pub fn search_text(typed: &str) -> String {
    let short = typed.split_whitespace().skip(1).any(|w| w.to_lowercase().strip_prefix('s').is_some_and(is_season));
    if short { words(typed).join(" ") } else { typed.trim().to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(romaji: &str, english: &str, synonyms: &[&str], popularity: i64) -> CatalogTitle {
        CatalogTitle {
            fields: MediaFields {
                title: Some(romaji.into()),
                title_english: (!english.is_empty()).then(|| english.into()),
                ..Default::default()
            },
            synonyms: synonyms.iter().map(|s| s.to_string()).collect(),
            start_year: None,
            popularity,
        }
    }

    /// The titles as AniList's search had them on 2026-12-26.
    fn catalog() -> Vec<CatalogTitle> {
        vec![
            title("Onigiri", "Onigiri", &["Demon Slayer"], 9_174),
            title("Kimetsu no Yaiba: Mugen Ressha-hen", "Demon Slayer -Kimetsu no Yaiba- The Movie: Mugen Train", &[], 524_965),
            title("Kimetsu no Yaiba", "Demon Slayer: Kimetsu no Yaiba", &["KnY"], 1_027_805),
            title("HUNTER×HUNTER", "Hunter x Hunter", &["HxH"], 139_275),
            title("HUNTER×HUNTER (2011)", "Hunter x Hunter (2011)", &["HxH (2011)"], 868_900),
            title("One Punch Man", "One-Punch Man", &["OPM"], 789_076),
            title("One Punch Man 2", "One-Punch Man Season 2", &[], 480_810),
            title("Re:Zero kara Hajimeru Isekai Seikatsu", "Re:ZERO -Starting Life in Another World-", &[], 648_208),
            title("Shingeki no Kyojin", "Attack on Titan", &["AoT", "SnK"], 1_094_187),
            title("Shin Seiki Evangelion", "Neon Genesis Evangelion", &["NGE"], 600_000),
            title("Evangelion Shin Movie: Jo", "Evangelion: 1.0 You Are (Not) Alone", &["Evangelion"], 250_000),
            title("Mob Psycho 100", "Mob Psycho 100", &[], 647_775),
            title("Mob Psycho 100 II", "Mob Psycho 100 II", &[], 462_442),
        ]
    }

    fn among(titles: &[CatalogTitle]) -> Catalog {
        let mut catalog = Catalog::default();
        for (id, t) in titles.iter().enumerate() {
            let mut t = t.clone();
            t.fields.anilist_id = id as i64;
            catalog.add(t);
        }
        catalog
    }

    fn pick(typed: &str) -> Option<(String, bool)> {
        pick_from(typed, 0)
    }

    fn pick_from(typed: &str, searched: usize) -> Option<(String, bool)> {
        let all = catalog();
        among(&all).find(typed, searched).map(|f| (all[f.best].fields.title.clone().unwrap(), f.sure))
    }

    #[test]
    fn names_are_found_however_they_are_typed() {
        for (typed, want) in [
            ("one punch man", "One Punch Man"),
            ("OnePunchMan", "One Punch Man"),
            ("one punch man s2", "One Punch Man 2"),
            ("One Punch Man 2nd Season", "One Punch Man 2"),
            ("aot", "Shingeki no Kyojin"),
            ("demon slayer", "Kimetsu no Yaiba"),
            ("re zero", "Re:Zero kara Hajimeru Isekai Seikatsu"),
            ("Mob Psycho 100", "Mob Psycho 100"),
            ("Hunter x Hunter (2011)", "HUNTER×HUNTER (2011)"),
        ] {
            assert_eq!(pick(typed), Some((want.into(), true)), "{typed}");
        }
    }

    #[test]
    fn a_name_two_titles_share_or_only_begin_with_is_not_sure() {
        assert_eq!(pick("hunter x hunter"), Some(("HUNTER×HUNTER (2011)".into(), false)));
        assert_eq!(pick("mob psycho"), None);
        assert_eq!(pick_from("mob psycho", 1), Some(("Mob Psycho 100".into(), false)));
        // Not on the first page of a search, but among the popular ones.
        assert_eq!(pick_from("genesis", 1), Some(("Shin Seiki Evangelion".into(), false)));
        assert_eq!(pick("evangelion"), Some(("Shin Seiki Evangelion".into(), false)));
        // An obscure title with the same nickname doesn't make the film sure.
        let mut all = catalog();
        all.push(title("Petit Eva", "", &["Evangelion"], 9_000));
        all[10].synonyms.clear();
        let found = among(&all).find("evangelion", 0).unwrap();
        assert_eq!((found.best, found.sure), (9, false));
        assert_eq!(pick("bleach"), None);
        assert_eq!(pick("?!"), None);
    }

    #[test]
    fn a_name_typed_wrong_is_offered_but_never_sure() {
        let mut all = catalog();
        all.push(title("Goblin", "So What's Wrong with Getting Reborn as a Goblin?", &[], 10_000));
        all.push(title("Goblin Slayer", "GOBLIN SLAYER", &[], 400_000));
        let near = |typed: &str| among(&all).nearest(typed).map(|(f, _)| (all[f.best].fields.title_english.clone().unwrap(), f.sure));
        for (typed, want) in [
            ("so whats wrong with being reborn as a goblin", "So What's Wrong with Getting Reborn as a Goblin?"),
            ("atack on titan", "Attack on Titan"),
            ("neon genisis evangellion", "Neon Genesis Evangelion"),
            ("mob psyco 100", "Mob Psycho 100"),
            ("demon slyer", "Demon Slayer: Kimetsu no Yaiba"),
            ("gob lin slayr", "GOBLIN SLAYER"),
        ] {
            assert_eq!(near(typed), Some((want.into(), false)), "{typed}");
        }
        assert_eq!(near("no such show"), None);
        assert_eq!(near("?!"), None);
        assert_eq!(parts("so whats wrong with being reborn as a goblin"), ["reborn as a goblin", "so wrong with being"]);
        assert_eq!(parts("Komi can't communicate"), ["communicate", "Komi"]);
        assert_eq!(parts("Bleech"), Vec::<String>::new());
    }

    #[test]
    fn a_search_always_offers_an_answer_but_not_as_sure() {
        let all = catalog();
        let found = among(&all).find("oni giri slayer", all.len()).unwrap();
        assert_eq!((found.best, found.sure, found.others.len()), (0, false, MAX_OTHERS));
        assert_eq!(Catalog::default().find("anything", 0), None);
    }

    #[test]
    fn only_a_short_season_is_written_out_for_the_search() {
        assert_eq!(search_text(" attack on titan S2 "), "attack on titan season 2");
        assert_eq!(search_text("Steins;Gate"), "Steins;Gate");
    }
}
