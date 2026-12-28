//! Smart lists (backlog idea 63, PRD 4.55): a name and a set of rules, kept
//! for anime or for manga. Only the rules are stored. The page works out which
//! titles match from the library it already has, so a list is never out of
//! date and nothing about it goes to AniList.

use serde::{Deserialize, Serialize};

/// Characters in a list's name.
pub const NAME_MAX: usize = 60;
/// Entries in each of a rule's lists, such as its genres.
const VALUES_MAX: usize = 100;
const VALUE_MAX: usize = 100;
const SORTS: [&str; 5] = ["title", "score", "average", "length", "year"];

/// What a title has to be to match: all of the rules that are set. Bounds
/// include their own value, and a title whose value isn't known fails them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// Any of these.
    pub statuses: Vec<String>,
    /// Some(false) = only titles you haven't scored.
    pub rated: Option<bool>,
    pub score_min: Option<f64>,
    pub score_max: Option<f64>,
    /// Episodes, or a manga's chapters.
    pub length_min: Option<i64>,
    pub length_max: Option<i64>,
    /// Any of these, as AniList's enum names.
    pub formats: Vec<String>,
    /// All of these.
    pub genres: Vec<String>,
    /// None of these.
    pub not_genres: Vec<String>,
    pub tags: Vec<String>,
    pub not_tags: Vec<String>,
    pub year_min: Option<i64>,
    pub year_max: Option<i64>,
    /// AniList's average, 0 to 10.
    pub average_min: Option<f64>,
    pub average_max: Option<f64>,
    /// The order the list is shown in, not a rule. Empty = by title.
    pub sort: String,
}

impl Rules {
    fn is_empty(&self) -> bool {
        Rules { sort: String::new(), ..self.clone() } == Rules::default()
    }

    /// Why these rules can't be saved for `media_type`, if they can't.
    pub fn problem(&self, media_type: &str) -> Option<&'static str> {
        if self.is_empty() {
            return Some("Pick at least one rule.");
        }
        let active = if media_type == "anime" { ["watching", "rewatching"] } else { ["reading", "rereading"] };
        let known = |s: &String| active.contains(&s.as_str()) || ["completed", "paused", "dropped", "planning"].contains(&s.as_str());
        if !self.statuses.iter().all(known) {
            return Some("unknown status for this media type");
        }
        if !self.sort.is_empty() && !SORTS.contains(&self.sort.as_str()) {
            return Some("unknown sort");
        }
        let lists = [&self.statuses, &self.formats, &self.genres, &self.not_genres, &self.tags, &self.not_tags];
        if lists.iter().any(|l| l.len() > VALUES_MAX || l.iter().any(|v| v.is_empty() || v.chars().count() > VALUE_MAX)) {
            return Some("a rule has too many values, or one that is empty or too long");
        }
        if self.rated == Some(false) && (self.score_min.is_some() || self.score_max.is_some()) {
            return Some("unrated titles have no score to compare");
        }
        fn backwards<T: PartialOrd>(min: Option<T>, max: Option<T>) -> bool {
            matches!((min, max), (Some(a), Some(b)) if a > b)
        }
        if backwards(self.score_min, self.score_max)
            || backwards(self.length_min, self.length_max)
            || backwards(self.year_min, self.year_max)
            || backwards(self.average_min, self.average_max)
        {
            return Some("a range starts higher than it ends");
        }
        None
    }
}
