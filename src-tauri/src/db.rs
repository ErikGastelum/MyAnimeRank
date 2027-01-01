//! SQLite schema and data access (PRD Section 5). Port of database.py.
//!
//! One `media` table for both anime and manga, distinguished by `media_type`,
//! which is set once at import time and never inferred or defaulted. `rating`
//! is a separate table so a media row can exist with no rating yet.
//! `anilist_auth` is a single row (id=1) holding the OAuth session.
//! `friend` / `friend_entry` hold friends' public lists (PRD 4.12), read by
//! nothing but the comparison and the detail page's friend scores.
//!
//! media/rating/anilist_auth are byte-for-byte the tables the Python app
//! created, so an existing `library.db` opens here unchanged; the friend
//! tables are simply created on open if they're missing.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Duration, Local, SecondsFormat, TimeZone, Utc};
use rusqlite::{named_params, params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::anilist::ListEntry;
use crate::edits;
use crate::friend_codes::{Pick, Question, Title};
use crate::predict::{FriendSignal, NoPrediction, Prediction};
use crate::smart_list::Rules;

pub type DbResult<T> = rusqlite::Result<T>;

/// `PRAGMA user_version` once every migration below has run. Bump it with
/// every new migration: an existing library opened with a lower version gets
/// a `migration` backup before anything is changed (`Db::open`). Libraries
/// from before versioning read 0, so the first launch of this build backs
/// them up once.
pub const SCHEMA_VERSION: i64 = 19;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS media (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    anilist_id INTEGER UNIQUE NOT NULL,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    title TEXT,
    title_native TEXT,
    title_english TEXT,
    cover_url TEXT,
    genres TEXT,
    tags TEXT,
    producers TEXT,
    runtime_minutes INTEGER,
    year INTEGER,
    season TEXT,
    format TEXT,
    episodes INTEGER,
    chapters INTEGER,
    volumes INTEGER,
    synopsis TEXT,
    avg_score REAL,
    status TEXT NOT NULL DEFAULT 'planning',
    progress INTEGER NOT NULL DEFAULT 0,
    repeat_count INTEGER NOT NULL DEFAULT 0,
    anilist_list_entry_id INTEGER,
    updated_at TEXT,
    last_synced_at TEXT,
    remote_synced_at TEXT,
    pending_conflict INTEGER NOT NULL DEFAULT 0,
    popularity INTEGER,
    started_at TEXT,
    completed_at TEXT,
    dates_synced INTEGER NOT NULL DEFAULT 0,
    push_rejected TEXT,
    notes TEXT NOT NULL DEFAULT '',
    notes_synced TEXT,
    notes_conflict TEXT,
    active_at TEXT,
    kept_at TEXT
);

CREATE TABLE IF NOT EXISTS rating (
    media_id INTEGER PRIMARY KEY REFERENCES media(id),
    story REAL NOT NULL,
    characters REAL NOT NULL,
    animation REAL,
    audio REAL NOT NULL DEFAULT 0.0,
    enjoyment REAL NOT NULL,
    overall REAL NOT NULL,
    updated_at TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'app' CHECK (source IN ('app','anilist'))
);

CREATE TABLE IF NOT EXISTS anilist_auth (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    access_token TEXT,
    token_expires_at TEXT,
    anilist_user_id INTEGER,
    anilist_username TEXT,
    score_format TEXT
);

-- The AniList user the library's sync state (sync times, agreed notes and
-- criteria, list entry ids, queued pushes) belongs to. Kept when logging out,
-- so signing in to another account is noticed (switch_account).
CREATE TABLE IF NOT EXISTS sync_account (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    anilist_user_id INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS friend (
    anilist_user_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    avatar_url TEXT,
    added_at TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('anilist','manual')),
    fetched_at TEXT,
    private_at TEXT,
    hidden INTEGER NOT NULL DEFAULT 0,
    retry_at TEXT
);

CREATE TABLE IF NOT EXISTS friend_sync (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    mutual_only INTEGER NOT NULL DEFAULT 0,
    synced_at TEXT
);

CREATE TABLE IF NOT EXISTS friend_entry (
    friend_id INTEGER NOT NULL REFERENCES friend(anilist_user_id) ON DELETE CASCADE,
    anilist_id INTEGER NOT NULL,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    status TEXT NOT NULL,
    score REAL,
    title TEXT,
    title_english TEXT,
    cover_url TEXT,
    genres TEXT,
    popularity INTEGER,
    progress INTEGER,
    criteria TEXT,
    PRIMARY KEY (friend_id, anilist_id)
);

-- Criteria AniList has (advanced scores, on this app's scale) for a title
-- whose own real criteria differ and can't be settled from criteria_synced.
-- Neither side is changed until the user picks one. `overall` is AniList's
-- own score, which needn't be the mean of its criteria; NULL for none.
CREATE TABLE IF NOT EXISTS criteria_conflict (
    media_id INTEGER PRIMARY KEY REFERENCES media(id),
    story REAL NOT NULL,
    characters REAL NOT NULL,
    animation REAL NOT NULL,
    audio REAL NOT NULL DEFAULT 0.0,
    enjoyment REAL NOT NULL,
    found_at TEXT NOT NULL,
    overall REAL
);

-- The criteria this app and AniList last agreed on for a title: taken from
-- AniList, pushed to it, or found equal on both sides. Pull compares both
-- sides against it to tell who changed the criteria; the entry's updatedAt
-- can't, since it moves for any change (progress, a push) and with clock
-- skew. A title without a row has never been compared, so a real local
-- rating that differs from AniList's is asked about, never overwritten:
-- that covers every rating saved before advanced scores were read.
CREATE TABLE IF NOT EXISTS criteria_synced (
    media_id INTEGER PRIMARY KEY REFERENCES media(id),
    story REAL NOT NULL,
    characters REAL NOT NULL,
    animation REAL NOT NULL,
    audio REAL NOT NULL DEFAULT 0.0,
    enjoyment REAL NOT NULL
);

-- Score history (backlog idea 4): one snapshot of the whole rating after
-- every change that actually moved it, oldest first by id. `cause` says what
-- wrote it (see HistoryCause); `repeat_count` is the title's rewatch count at
-- that moment, so a timeline can say after rewatch. `restored_from` is the
-- snapshot an undo or restore went back to. Ratings that existed before this
-- table get one 'baseline' snapshot, dated by their own updated_at.
CREATE TABLE IF NOT EXISTS rating_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    story REAL NOT NULL,
    characters REAL NOT NULL,
    animation REAL,
    audio REAL NOT NULL DEFAULT 0.0,
    enjoyment REAL NOT NULL,
    overall REAL NOT NULL,
    source TEXT NOT NULL,
    cause TEXT NOT NULL,
    repeat_count INTEGER NOT NULL DEFAULT 0,
    restored_from INTEGER,
    changed_at TEXT NOT NULL,
    account INTEGER
);
CREATE INDEX IF NOT EXISTS rating_history_media ON rating_history (media_id, id);
CREATE INDEX IF NOT EXISTS rating_history_changed ON rating_history (changed_at);

-- Rewatch log (backlog idea 36): the dates of each rewatch (or reread),
-- numbered like repeat_count (rewatch #1 is the first time through again).
-- AniList keeps only the count, so these stay on this computer. A rewatch
-- with no row here simply has no dates yet.
CREATE TABLE IF NOT EXISTS rewatch (
    media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    number INTEGER NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    PRIMARY KEY (media_id, number)
);

-- Predicted score (backlog idea 24): the guess shown for a title, kept
-- the moment you start it (or first rate it, if that comes first) so it can
-- later be held against the score you actually gave. `basis` is the
-- prediction's signals as JSON. One row per title, never rewritten.
CREATE TABLE IF NOT EXISTS prediction (
    media_id INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
    predicted REAL NOT NULL,
    confidence TEXT NOT NULL,
    basis TEXT NOT NULL DEFAULT '[]',
    made_at TEXT NOT NULL
);

-- Rewatch re-rate (backlog idea 5): Keep my scores for a title, at the
-- rewatch count it was chosen for. Saving the same scores writes no score
-- history, so this is how the library remembers the choice (and a backup
-- carries it). A deleted title takes it along.
CREATE TABLE IF NOT EXISTS rerate_kept (
    media_id INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
    repeat_count INTEGER NOT NULL,
    kept_at TEXT NOT NULL
);

-- FR-26 push queue (backlog idea 46): titles with a change AniList doesn't
-- have yet, from the moment of the edit until AniList takes it. Kept here,
-- not in memory, so an edit still reaches AniList when the app is closed (or
-- was offline) before its push went through. A deleted title takes its
-- queued push with it.
CREATE TABLE IF NOT EXISTS push_queue (
    media_id INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
    queued_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS comparison (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    criterion TEXT NOT NULL,
    a_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    b_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    result TEXT NOT NULL CHECK (result IN ('a','b','tie','skip')),
    margin TEXT CHECK (margin IN ('slightly','clearly','way')),
    a_score REAL NOT NULL,
    b_score REAL NOT NULL,
    created_at TEXT NOT NULL
);

-- Rank your backlog (backlog idea 25): one row per answer to which would
-- you rather start next? between two Planning titles. The order is
-- replayed from these rows (backlog.rs); nothing else is stored.
CREATE TABLE IF NOT EXISTS backlog_comparison (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    a_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    b_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    result TEXT NOT NULL CHECK (result IN ('a','b','tie','skip')),
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS backlog_comparison_type ON backlog_comparison (media_type, id);

-- Daily duel (backlog idea 42): one This or That? pair a day per media type,
-- kept from the moment it is first shown so it stays the same all day.
-- `day` is the local calendar day (YYYY-MM-DD). The answer itself is also a
-- row in `comparison`; `result` here only marks the day as answered, which
-- is what the streak counts. No foreign keys: a deleted title must not take
-- an answered day (and the streak) with it.
CREATE TABLE IF NOT EXISTS daily_duel (
    day TEXT NOT NULL,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    criterion TEXT NOT NULL,
    a_id INTEGER NOT NULL,
    b_id INTEGER NOT NULL,
    result TEXT CHECK (result IN ('a','b','tie','skip')),
    answered_at TEXT,
    PRIMARY KEY (day, media_type)
);

-- Achievements (backlog idea 45): when each badge was first earned. Badges
-- are computed from counts; a row here keeps one earned for good.
CREATE TABLE IF NOT EXISTS achievement (
    id TEXT PRIMARY KEY,
    unlocked_at TEXT NOT NULL
);

-- Airing calendar (backlog idea 29): what AniList last said about each show
-- being watched. Times are Unix seconds; `airing_at` is when `episode`, the
-- next one, airs. `ended_on` is the day a finished show did, or less when
-- only part of it is known.
CREATE TABLE IF NOT EXISTS airing (
    anilist_id INTEGER PRIMARY KEY,
    status TEXT,
    episode INTEGER,
    airing_at INTEGER,
    checked_at INTEGER NOT NULL,
    ended_on TEXT
);

-- Sequel radar (backlog idea 28). `sequel` is every sequel seen coming, as
-- AniList last had it; `sequel_link` which titles it follows; `sequel_check`
-- when each rated title was last looked up. All by AniList id. `news` is what
-- you haven't been shown yet: 'announced', 'released' or NULL.
CREATE TABLE IF NOT EXISTS sequel (
    anilist_id INTEGER PRIMARY KEY,
    media_type TEXT NOT NULL,
    title TEXT,
    title_english TEXT,
    cover_url TEXT,
    format TEXT,
    status TEXT NOT NULL,
    start_date TEXT,
    episode INTEGER,
    airing_at INTEGER,
    news TEXT,
    dismissed INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS sequel_link (
    source_id INTEGER NOT NULL,
    sequel_id INTEGER NOT NULL,
    PRIMARY KEY (source_id, sequel_id)
);
CREATE TABLE IF NOT EXISTS sequel_check (
    source_id INTEGER PRIMARY KEY,
    checked_at INTEGER NOT NULL
);

-- Friend duels (backlog idea 86): This or That? pairs you and a friend both
-- answer, passed between the two apps as codes. `duel_id` is the same in
-- both; `mine` says whether you started it. `questions` holds the pairs with
-- their titles as JSON, since a friend's can be titles you don't have, and
-- the picks are JSON in the same order (NULL: not answered yet). Kept apart
-- from `comparison`: these answers never move a score.
CREATE TABLE IF NOT EXISTS friend_duel (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    duel_id TEXT NOT NULL,
    mine INTEGER NOT NULL,
    friend_name TEXT NOT NULL COLLATE NOCASE,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    questions TEXT NOT NULL,
    my_picks TEXT,
    their_picks TEXT,
    created_at TEXT NOT NULL,
    answered_at TEXT,
    UNIQUE (duel_id, mine, friend_name)
);

-- Titles friends recommended to you (backlog idea 87), from their codes.
CREATE TABLE IF NOT EXISTS recommendation (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    friend_name TEXT NOT NULL COLLATE NOCASE,
    anilist_id INTEGER NOT NULL,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    title TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    received_at TEXT NOT NULL,
    UNIQUE (friend_name, anilist_id)
);

-- Undo history (backlog idea 68, edits.rs): one `edit` for each change you
-- made, and in `edit_title` what it changed for each title: the values before
-- and after as JSON, only of what differs. `undone` titles can be put back.
-- `active_before` is the title's `active_at` from before it.
CREATE TABLE IF NOT EXISTS edit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    action TEXT NOT NULL,
    created_at TEXT NOT NULL,
    account INTEGER
);
CREATE INDEX IF NOT EXISTS edit_created ON edit (created_at);
CREATE TABLE IF NOT EXISTS edit_title (
    edit_id INTEGER NOT NULL REFERENCES edit(id) ON DELETE CASCADE,
    media_id INTEGER NOT NULL REFERENCES media(id) ON DELETE CASCADE,
    before TEXT NOT NULL,
    after TEXT NOT NULL,
    undone INTEGER NOT NULL DEFAULT 0,
    active_before TEXT,
    PRIMARY KEY (edit_id, media_id)
);
CREATE INDEX IF NOT EXISTS edit_title_media ON edit_title (media_id, edit_id);

-- Titles whose own scores were taken back here while AniList may still have
-- them. The next push clears them there; until then a Pull doesn't bring them
-- back.
-- PRD 4.54: titles whose overall came in as the mean of AniList's criteria,
-- from before a Pull kept AniList's own overall. `here` is that mean, `anilist`
-- what AniList has. A question for the user, gone with any new rating.
CREATE TABLE IF NOT EXISTS score_check (
    media_id INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
    here REAL NOT NULL,
    anilist REAL NOT NULL
);

CREATE TABLE IF NOT EXISTS rating_cleared (
    media_id INTEGER PRIMARY KEY REFERENCES media(id) ON DELETE CASCADE,
    cleared_at TEXT NOT NULL
);

-- Smart lists (backlog idea 63): a name and rules (JSON, smart_list::Rules).
-- Which titles match is worked out when a list is shown, never stored. An
-- empty name shows the rules in words instead.
CREATE TABLE IF NOT EXISTS smart_list (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    media_type TEXT NOT NULL CHECK (media_type IN ('anime','manga')),
    name TEXT NOT NULL,
    rules TEXT NOT NULL
);
";

pub const ANIME_CRITERIA: [&str; 5] = ["story", "characters", "animation", "audio", "enjoyment"];
/// Audio excluded; Art lives in the `animation` column.
pub const MANGA_CRITERIA: [&str; 4] = ["story", "characters", "animation", "enjoyment"];

pub fn criteria_for(media_type: &str) -> &'static [&'static str] {
    if media_type == "anime" {
        &ANIME_CRITERIA
    } else {
        &MANGA_CRITERIA
    }
}

/// Same string format Python's `datetime.now(UTC).isoformat()` wrote, so
/// timestamps already in library.db keep comparing correctly.
pub fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
}

/// The AniList/SearchResult shape: everything about a title that comes from
/// AniList, before it has any local list state.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MediaFields {
    pub anilist_id: i64,
    pub media_type: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub title_native: Option<String>,
    #[serde(default)]
    pub title_english: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub producers: Vec<String>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub season: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub episodes: Option<i64>,
    #[serde(default)]
    pub chapters: Option<i64>,
    #[serde(default)]
    pub volumes: Option<i64>,
    #[serde(default)]
    pub runtime_minutes: Option<i64>,
    #[serde(default)]
    pub synopsis: Option<String>,
    #[serde(default)]
    pub avg_score: Option<f64>,
    /// FR-77's tie-break only; kept out of API responses.
    #[serde(default, skip_serializing)]
    pub popularity: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Rating {
    pub story: f64,
    pub characters: f64,
    pub animation: Option<f64>,
    pub audio: f64,
    pub enjoyment: f64,
    pub overall: f64,
    pub updated_at: String,
    /// "app": real criteria, rated in the stepper or taken from AniList's
    /// advanced scores. "anilist": every criterion only copied from AniList's
    /// overall (FR-82); the stepper shows those as unrated, and they're
    /// never pushed as advanced scores.
    pub source: String,
}

impl Rating {
    /// The criteria as Scores (a missing animation reads as 0.0).
    pub fn scores(&self) -> Scores {
        Scores {
            story: self.story,
            characters: self.characters,
            animation: self.animation.unwrap_or(0.0),
            audio: self.audio,
            enjoyment: self.enjoyment,
        }
    }

    pub fn criterion(&self, name: &str) -> Option<f64> {
        match name {
            "story" => Some(self.story),
            "characters" => Some(self.characters),
            "animation" => self.animation,
            "audio" => Some(self.audio),
            "enjoyment" => Some(self.enjoyment),
            "overall" => Some(self.overall),
            _ => None,
        }
    }
}

/// A library row (MediaOut in the PRD §7 contract).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Media {
    pub id: i64,
    #[serde(flatten)]
    pub fields: MediaFields,
    pub status: String,
    pub progress: i64,
    pub repeat_count: i64,
    pub anilist_list_entry_id: Option<i64>,
    pub updated_at: Option<String>,
    pub last_synced_at: Option<String>,
    /// FR-58: AniList's updatedAt for this entry as of that sync, on
    /// AniList's clock. NULL until the next push or Pull records it.
    pub remote_synced_at: Option<String>,
    pub pending_conflict: bool,
    /// Backlog idea 36: when you started and finished the title.
    #[serde(flatten)]
    pub dates: ListDates,
    /// Whether these dates have been compared with AniList's yet. Until
    /// they have, a missing date means "not known here", not "none".
    #[serde(skip)]
    pub dates_synced: bool,
    /// FR-26: why AniList refused this title's last push outright (a hard
    /// rejection, e.g. HTTP 400). Such a push is not retried; the app shows
    /// this until a push of the title goes through.
    pub push_rejected: Option<String>,
    /// Backlog idea 35: your note on the title, AniList's list-entry notes.
    /// Empty = no note.
    pub notes: String,
    /// The note this app and AniList last agreed on. None = never compared,
    /// so a note AniList has may not be known here yet.
    #[serde(skip)]
    pub notes_synced: Option<String>,
    pub rating: Option<Rating>,
    /// While it's an open question whether its overall or AniList's is right.
    pub score_check: Option<ScoreCheck>,
}

/// Two overalls for the same criteria, of which one is right.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ScoreCheck {
    /// The one in this app: the criteria's mean.
    pub here: f64,
    pub anilist: f64,
}

/// Backlog idea 36: a list entry's start and finish dates, as AniList's
/// FuzzyDate keeps them: "YYYY-MM-DD", or "YYYY-MM" / "YYYY" when only part
/// of the date is known.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ListDates {
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

/// A list date ("YYYY-MM-DD", or "YYYY-MM" read as the 15th) as a
/// timestamp at local noon, so it falls in that day wherever you are. None
/// for a year alone, which can't place a month.
pub fn list_date_timestamp(s: &str) -> Option<String> {
    let parts: Vec<u32> = s.split('-').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let (y, m, d) = match parts[..] {
        [y, m, d] => (y, m, d),
        [y, m] => (y, m, 15),
        _ => return None,
    };
    let t = Local.with_ymd_and_hms(y as i32, m, d, 12, 0, 0).earliest()?;
    Some(t.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Micros, false))
}

/// A date this app stores: "YYYY", "YYYY-MM" or "YYYY-MM-DD", a real
/// calendar date, year 1900 to 9999.
pub fn valid_list_date(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    let num = |p: &str, len: usize| (p.len() == len && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse::<u32>().ok()).flatten();
    match parts.as_slice() {
        [y] => num(y, 4).is_some_and(|y| (1900..=9999).contains(&y)),
        [y, m] => num(y, 4).is_some_and(|y| (1900..=9999).contains(&y)) && num(m, 2).is_some_and(|m| (1..=12).contains(&m)),
        [y, m, d] => match (num(y, 4), num(m, 2), num(d, 2)) {
            (Some(y), Some(m), Some(d)) if (1900..=9999).contains(&y) => chrono::NaiveDate::from_ymd_opt(y as i32, m, d).is_some(),
            _ => false,
        },
        _ => false,
    }
}

/// Today's date on this computer, "YYYY-MM-DD": the day you started or
/// finished something is your own calendar day, not UTC's.
pub fn today() -> String {
    chrono::Local::now().date_naive().format("%Y-%m-%d").to_string()
}

/// One rewatch (or reread) in a title's rewatch log (Db::rewatch_log).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RewatchEntry {
    /// 1 for the first rewatch, like repeat_count.
    pub number: i64,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// The rewatch happening now (status Rewatching/Rereading).
    pub in_progress: bool,
    /// Overall from the newest score-history snapshot before this rewatch.
    pub overall_before: Option<f64>,
    /// Overall from the newest rating change made at this rewatch's count
    /// (a re-rate after it), if any.
    pub overall_after: Option<f64>,
    /// "Keep my scores" was chosen for this rewatch (backlog idea 5) and
    /// the rating hasn't changed at its count since.
    pub kept: bool,
}

/// What saving a note did (Db::set_notes).
#[derive(Debug, PartialEq)]
pub enum NotesEdit {
    NoMedia,
    Unchanged,
    /// Not saved: the note is no longer the one the user was editing. Holds
    /// the note as it is now.
    Changed(String),
    Saved,
}

/// What setting a rewatch's dates did (Db::set_rewatch_dates).
#[derive(Debug, PartialEq)]
pub enum RewatchEdit {
    NoMedia,
    /// No such rewatch: numbers run from 1 to the rewatch count (one more
    /// while a rewatch is under way).
    NoSuchRewatch,
    Saved(RewatchEntry),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Auth {
    pub access_token: String,
    pub token_expires_at: Option<String>,
    pub anilist_user_id: i64,
    pub anilist_username: Option<String>,
    pub score_format: Option<String>,
}

/// One title on a friend's public list (FR-71).
#[derive(Debug, Clone, PartialEq)]
pub struct FriendEntry {
    pub anilist_id: i64,
    pub media_type: String,
    /// In this app's FR-17 vocabulary.
    pub status: String,
    /// 1.0-10.0 after normalize_score; None when they haven't scored it.
    pub score: Option<f64>,
    pub title: Option<String>,
    pub title_english: Option<String>,
    pub cover_url: Option<String>,
    pub genres: Vec<String>,
    /// AniList popularity, FR-77's tie-break.
    pub popularity: Option<i64>,
    /// Their episode/chapter progress, FR-82.
    pub progress: Option<i64>,
    /// Criteria vs. friends: their AniList advanced scores under this app's
    /// criterion keys, 1.0-10.0 (scoring::friend_criteria); None when they
    /// gave none or don't use advanced scoring.
    pub criteria: Option<BTreeMap<String, f64>>,
}

/// A friend's anime and manga lists, as fetched from AniList.
#[derive(Debug, Clone, PartialEq)]
pub struct FriendList {
    pub anilist_user_id: i64,
    pub name: String,
    pub avatar_url: Option<String>,
    pub entries: Vec<FriendEntry>,
}

/// A friends-list row (Friend in the PRD §7 contract).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Friend {
    pub anilist_user_id: i64,
    pub name: String,
    pub avatar_url: Option<String>,
    /// "anilist" (friend sync, FR-79) or "manual".
    pub source: String,
    /// "pending", "fetched" or "private" here; the API adds "fetching".
    pub list_status: String,
    pub fetched_at: Option<String>,
    pub anime_count: i64,
    pub manga_count: i64,
}

/// A friend duel (PRD 4.57), whichever of you started it. `my_picks` and
/// `their_picks` are in the order of `questions`, None until they're known.
#[derive(Debug, Clone, PartialEq)]
pub struct FriendDuel {
    pub id: i64,
    pub duel_id: String,
    pub mine: bool,
    pub friend_name: String,
    pub media_type: String,
    pub questions: Vec<Question<Title>>,
    pub my_picks: Option<Vec<Pick>>,
    pub their_picks: Option<Vec<Pick>>,
    pub created_at: String,
    pub answered_at: Option<String>,
}

const FRIEND_DUEL_SELECT: &str = "SELECT id, duel_id, mine, friend_name, media_type, questions, my_picks, their_picks, created_at, answered_at FROM friend_duel";

fn row_to_friend_duel(r: &Row) -> DbResult<FriendDuel> {
    Ok(FriendDuel {
        id: r.get(0)?,
        duel_id: r.get(1)?,
        mine: r.get(2)?,
        friend_name: r.get(3)?,
        media_type: r.get(4)?,
        questions: from_text(r, 5)?.unwrap_or_default(),
        my_picks: from_text(r, 6)?,
        their_picks: from_text(r, 7)?,
        created_at: r.get(8)?,
        answered_at: r.get(9)?,
    })
}

/// A title a friend recommended (PRD 4.58).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommendation {
    pub id: i64,
    pub friend_name: String,
    pub media_type: String,
    #[serde(flatten)]
    pub title: Title,
    pub note: String,
    pub received_at: String,
}

fn row_to_recommendation(r: &Row) -> DbResult<Recommendation> {
    Ok(Recommendation {
        id: r.get(0)?,
        friend_name: r.get(1)?,
        media_type: r.get(2)?,
        title: from_text(r, 3)?.ok_or(rusqlite::Error::InvalidQuery)?,
        note: r.get(4)?,
        received_at: r.get(5)?,
    })
}

/// A saved smart list (PRD 4.55).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SmartList {
    pub id: i64,
    pub media_type: String,
    pub name: String,
    pub rules: Rules,
}

fn row_to_smart_list(r: &Row) -> DbResult<SmartList> {
    Ok(SmartList { id: r.get(0)?, media_type: r.get(1)?, name: r.get(2)?, rules: from_text(r, 3)?.unwrap_or_default() })
}

fn to_text<T: Serialize + ?Sized>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// A column of JSON; None for NULL.
fn from_text<T: serde::de::DeserializeOwned>(r: &Row, column: usize) -> DbResult<Option<T>> {
    let Some(text) = r.get::<_, Option<String>>(column)? else { return Ok(None) };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, Box::new(e)))
}

/// Someone on your AniList following list (FR-79); also a hidden friend in
/// GET /friends.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FollowedUser {
    pub anilist_user_id: i64,
    pub name: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
pub struct Scores {
    pub story: f64,
    pub characters: f64,
    pub animation: f64,
    pub audio: f64,
    pub enjoyment: f64,
}

impl Scores {
    /// One criterion by name; unknown names change nothing.
    pub fn set(&mut self, name: &str, value: f64) {
        match name {
            "story" => self.story = value,
            "characters" => self.characters = value,
            "animation" => self.animation = value,
            "audio" => self.audio = value,
            "enjoyment" => self.enjoyment = value,
            _ => {}
        }
    }

    pub fn get(&self, name: &str) -> f64 {
        match name {
            "story" => self.story,
            "characters" => self.characters,
            "animation" => self.animation,
            "audio" => self.audio,
            "enjoyment" => self.enjoyment,
            _ => 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOutcome {
    None,
    Local,
    Remote,
    Conflict,
}

/// Python's `round(x, 1)`: round half to even. Matters for manga, whose
/// 4-criterion average can land exactly on a tie (e.g. 7.25 -> 7.2).
pub fn round1(x: f64) -> f64 {
    (x * 10.0).round_ties_even() / 10.0
}

/// Flat, deliberately UNWEIGHTED average of the active criteria for this
/// media type. Do not reintroduce per-criterion weights here.
pub fn compute_overall(media_type: &str, scores: &Scores) -> f64 {
    let keys = criteria_for(media_type);
    round1(keys.iter().map(|k| scores.get(k)).sum::<f64>() / keys.len() as f64)
}

/// Nearest valid criterion value: 1.0-10.0 in 0.5 steps, halves round up
/// (7.25 -> 7.5). AniList's POINT_10_DECIMAL allows e.g. 7.3, criteria don't.
pub fn snap_to_half_step(score: f64) -> f64 {
    ((score * 2.0 + 0.5).floor() / 2.0).clamp(1.0, 10.0)
}

/// FR-72: a friend's score as AniList sent it, in `format`. POINT_5 and
/// POINT_3 come in the friend's own format, because AniList's conversion tops
/// them out below 10 (5 stars is 9.0, :) is 8.5), and are mapped here; every
/// other format arrives already converted to POINT_10_DECIMAL. 0 means "not
/// scored"; the result is clamped onto this app's 1.0-10.0 scale (POINT_100's
/// 4 arrives as 0.4).
pub fn normalize_score(score: Option<f64>, format: &str) -> Option<f64> {
    let s = score.filter(|s| *s > 0.0)?;
    let s = match format {
        "POINT_5" => s.round() * 2.0,
        "POINT_3" => match s.round() as i64 {
            1 => 4.0,
            2 => 7.0,
            _ => 10.0,
        },
        _ => s,
    };
    Some(s.clamp(1.0, 10.0))
}

pub fn ts_after(a: &str, b: &str) -> bool {
    match (DateTime::parse_from_rfc3339(a), DateTime::parse_from_rfc3339(b)) {
        (Ok(a), Ok(b)) => a > b,
        _ => a > b,
    }
}

/// FR-23's core comparison, pure logic. A never-synced local entry that has a
/// remote counterpart IS a conflict: with no synced baseline we can't tell
/// which side changed, so we ask instead of silently picking a winner.
pub fn detect_conflict(
    local_updated_at: Option<&str>,
    remote_updated_at: Option<&str>,
    last_synced_at: Option<&str>,
) -> SyncOutcome {
    detect_conflict_on_both_clocks(local_updated_at, remote_updated_at, last_synced_at, None)
}

/// FR-58: `detect_conflict` with each side compared on its own clock. The
/// local edit time (this machine's clock) is compared with last_synced_at
/// (also ours), and AniList's updatedAt (AniList's clock) with
/// `remote_synced_at`, AniList's updatedAt as of that sync. Mixing the two
/// clocks would misread changes whenever they disagree by a few seconds.
/// Without a remote_synced_at (rows synced before it existed) the remote
/// side compares with last_synced_at as before.
pub fn detect_conflict_on_both_clocks(
    local_updated_at: Option<&str>,
    remote_updated_at: Option<&str>,
    last_synced_at: Option<&str>,
    remote_synced_at: Option<&str>,
) -> SyncOutcome {
    let (local_changed, remote_changed) = match last_synced_at {
        None => (true, true),
        Some(synced) => (
            local_updated_at.is_some_and(|l| ts_after(l, synced)),
            remote_updated_at.is_some_and(|r| ts_after(r, remote_synced_at.unwrap_or(synced))),
        ),
    };
    match (local_changed, remote_changed) {
        (true, true) => SyncOutcome::Conflict,
        (false, true) => SyncOutcome::Remote,
        (true, false) => SyncOutcome::Local,
        (false, false) => SyncOutcome::None,
    }
}

fn json_list(raw: Option<String>) -> Vec<String> {
    raw.filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn row_to_media(row: &Row) -> DbResult<Media> {
    Ok(Media {
        id: row.get("id")?,
        fields: MediaFields {
            anilist_id: row.get("anilist_id")?,
            media_type: row.get("media_type")?,
            title: row.get("title")?,
            title_native: row.get("title_native")?,
            title_english: row.get("title_english")?,
            cover_url: row.get("cover_url")?,
            genres: json_list(row.get("genres")?),
            tags: json_list(row.get("tags")?),
            producers: json_list(row.get("producers")?),
            year: row.get("year")?,
            season: row.get("season")?,
            format: row.get("format")?,
            episodes: row.get("episodes")?,
            chapters: row.get("chapters")?,
            volumes: row.get("volumes")?,
            runtime_minutes: row.get("runtime_minutes")?,
            synopsis: row.get("synopsis")?,
            avg_score: row.get("avg_score")?,
            popularity: row.get("popularity")?,
        },
        status: row.get("status")?,
        progress: row.get("progress")?,
        repeat_count: row.get("repeat_count")?,
        anilist_list_entry_id: row.get("anilist_list_entry_id")?,
        updated_at: row.get("updated_at")?,
        last_synced_at: row.get("last_synced_at")?,
        remote_synced_at: row.get("remote_synced_at")?,
        pending_conflict: row.get::<_, i64>("pending_conflict")? != 0,
        dates: ListDates { started_at: row.get("started_at")?, completed_at: row.get("completed_at")? },
        dates_synced: row.get::<_, i64>("dates_synced")? != 0,
        push_rejected: row.get("push_rejected")?,
        notes: row.get("notes")?,
        notes_synced: row.get("notes_synced")?,
        rating: None,
        score_check: None,
    })
}

fn row_to_rating(row: &Row) -> DbResult<Rating> {
    Ok(Rating {
        story: row.get("story")?,
        characters: row.get("characters")?,
        animation: row.get("animation")?,
        audio: row.get("audio")?,
        enjoyment: row.get("enjoyment")?,
        overall: row.get("overall")?,
        updated_at: row.get("updated_at")?,
        source: row.get("source")?,
    })
}

pub struct Db {
    conn: Mutex<Connection>,
    /// The file this library lives in; None in memory (tests).
    path: Option<PathBuf>,
}

impl Db {
    /// Creates the file's folder first if it's missing (say, %TEMP% was
    /// cleaned out). The error type is wider than DbResult so a folder that
    /// can't be created reports the OS's reason.
    ///
    /// An existing library whose schema is older than this build's is
    /// snapshotted before any migration touches it. If that snapshot can't be
    /// written, the library is left as it is and opening fails: migrations
    /// run unattended after an auto-update, so they never run without one.
    pub fn open(path: &Path) -> Result<Db, Box<dyn std::error::Error>> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let existing = std::fs::metadata(path).map(|m| m.len() > 0).unwrap_or(false);
        let conn = Connection::open(path)?;
        if existing {
            let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version < SCHEMA_VERSION {
                log::info!("library schema {version} is older than {SCHEMA_VERSION}: backing up before migrating");
                crate::backup::snapshot(&conn, &crate::backup::folder_for(path), crate::backup::Kind::Migration)
                    .map_err(|e| format!("Could not back up the library before updating it, so it was left unchanged.\n\n{e}"))?;
            } else if version > SCHEMA_VERSION {
                log::warn!("library schema {version} is newer than this build's {SCHEMA_VERSION}");
            }
        }
        Ok(Self::init(conn, Some(path.to_path_buf()))?)
    }

    pub fn open_in_memory() -> DbResult<Db> {
        Self::init(Connection::open_in_memory()?, None)
    }

    fn init(conn: Connection, path: Option<PathBuf>) -> DbResult<Db> {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        migrate(&conn)?;
        Ok(Db { conn: Mutex::new(conn), path })
    }

    // ---------------------------------------------------------- backups ----

    /// The folder this library's backups go in; None in memory.
    pub fn backups_folder(&self) -> Option<PathBuf> {
        self.path.as_deref().map(crate::backup::folder_for)
    }

    fn require_folder(&self) -> crate::backup::BackupResult<PathBuf> {
        self.backups_folder().ok_or(crate::backup::BackupError::NoFolder)
    }

    /// Snapshots the library now. In memory there's nothing to snapshot.
    pub fn backup(&self, kind: crate::backup::Kind) -> crate::backup::BackupResult<PathBuf> {
        let folder = self.require_folder()?;
        crate::backup::snapshot(&self.conn(), &folder, kind)
    }

    /// `backup`, for the automatic kinds: a failure is logged, never fatal,
    /// so a full disk can't block a Pull or an update.
    pub fn backup_quietly(&self, kind: crate::backup::Kind) {
        match self.backup(kind) {
            Ok(_) | Err(crate::backup::BackupError::NoFolder) => {}
            Err(e) => log::warn!("{} backup failed: {e}", kind.as_str()),
        }
    }

    /// A `daily` snapshot if the newest is older than `every` (or there is none).
    pub fn backup_if_due(&self, kind: crate::backup::Kind, every: Duration) {
        let Some(folder) = self.backups_folder() else { return };
        if crate::backup::newest(&folder, kind).is_some_and(|at| Utc::now() - at < every) {
            return;
        }
        self.backup_quietly(kind);
    }

    pub fn list_backups(&self) -> crate::backup::BackupResult<Vec<crate::backup::Backup>> {
        crate::backup::list(&self.require_folder()?)
    }

    /// Replaces the whole library with the snapshot called `name`.
    ///
    /// The snapshot is read into memory and checked first (it must be a
    /// readable MyAnimeRank library), then the current library is itself
    /// snapshotted (`restore`), so this can be undone from the same list.
    /// The copy goes through SQLite's backup API into the open connection,
    /// so nothing else has to reopen the file, and an older snapshot is
    /// migrated up to this build's schema straight after.
    pub fn restore_backup(&self, name: &str) -> crate::backup::BackupResult<()> {
        use crate::backup::{BackupError, Kind};
        let folder = self.require_folder()?;
        let src = crate::backup::resolve(&folder, name)?;
        let mut staged = Connection::open_in_memory()?;
        staged.restore(rusqlite::MAIN_DB, &src, None::<fn(rusqlite::backup::Progress)>)?;
        let ok: String = staged.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        let tables: i64 = staged.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('media', 'rating')",
            [],
            |r| r.get(0),
        )?;
        if ok != "ok" || tables != 2 {
            return Err(BackupError::Io(std::io::Error::other("that backup isn't a readable MyAnimeRank library")));
        }

        let mut conn = self.conn();
        crate::backup::snapshot(&conn, &folder, Kind::Restore)?;
        rusqlite::backup::Backup::new(&staged, &mut conn)?.run_to_completion(256, std::time::Duration::ZERO, None)?;
        migrate(&conn)?;
        // Pushes queued in the snapshot (or in the library it replaced)
        // belong to another moment of the library, so none survive a
        // restore: nothing is sent to AniList on its behalf.
        conn.execute("DELETE FROM push_queue", [])?;
        conn.execute("DELETE FROM rating_cleared", [])?;
        log::info!("library restored from {}", src.display());
        Ok(())
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock can't leave SQLite half-written
        // (statements are atomic), so a poisoned lock is safe to reuse.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ media ----

    /// FR-4: same anilist_id updates the existing row instead of duplicating.
    /// media_type is written on insert only, never changed afterwards.
    /// `status` is None for Pull imports (status lands via apply_remote_entry).
    /// Added as Completed, a title was most likely finished some other day, so
    /// it gets no finish date.
    pub fn insert_or_update_media(&self, f: &MediaFields, status: Option<&str>) -> DbResult<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let had: Option<i64> = tx.query_row("SELECT id FROM media WHERE anilist_id = ?", [f.anilist_id], |r| r.get(0)).optional()?;
        let new = had.is_none();
        let before = had.map(|id| edits::state(&tx, id)).transpose()?.flatten();
        let id = Self::upsert_media(&tx, f, status)?;
        if let Some(status) = status.filter(|s| !(new && *s == "completed")) {
            stamp_status_dates(&tx, id, status)?;
        }
        edits::record(&tx, "status", id, before, &mut None)?;
        tx.commit()?;
        Ok(id)
    }

    /// Add many titles (PRD 4.59), in one transaction: all of them or none.
    /// One that's in the library already is left as it is. Completed ones get
    /// every episode or chapter counted. No dates are stamped: these are
    /// mostly titles from years ago, not from today. Every added title is on
    /// the push queue when this returns. Returns the new ids.
    /// None, with nothing added, when the library is no longer `account`'s:
    /// the queue would send them to whoever signed in since.
    pub fn add_titles(&self, titles: &[MediaFields], status: &str, account: Option<i64>) -> DbResult<Option<Vec<i64>>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if sync_account(&tx)? != account {
            return Ok(None);
        }
        let now = now_iso();
        let mut added = Vec::new();
        for f in titles {
            if tx.query_row("SELECT 1 FROM media WHERE anilist_id = ?", [f.anilist_id], |_| Ok(())).optional()?.is_some() {
                continue;
            }
            let id = Self::upsert_media(&tx, f, Some(status))?;
            let total = if f.media_type == "manga" { f.chapters } else { f.episodes };
            let progress = if status == "completed" { total.unwrap_or(0) } else { 0 };
            tx.execute("UPDATE media SET progress = ?, updated_at = ? WHERE id = ?", params![progress, now, id])?;
            tx.execute("INSERT OR REPLACE INTO push_queue (media_id, queued_at) VALUES (?, ?)", params![id, now])?;
            added.push(id);
        }
        tx.commit()?;
        Ok(Some(added))
    }

    fn upsert_media(conn: &Connection, f: &MediaFields, status: Option<&str>) -> DbResult<i64> {
        let existing: Option<i64> = conn
            .query_row("SELECT id FROM media WHERE anilist_id = ?", [f.anilist_id], |r| r.get(0))
            .optional()?;
        let genres = serde_json::to_string(&f.genres).unwrap_or_else(|_| "[]".into());
        let tags = serde_json::to_string(&f.tags).unwrap_or_else(|_| "[]".into());
        let producers = serde_json::to_string(&f.producers).unwrap_or_else(|_| "[]".into());

        if let Some(id) = existing {
            conn.execute(
                "UPDATE media SET title=:title, title_native=:title_native, title_english=:title_english,
                    cover_url=:cover_url, genres=:genres, tags=:tags, producers=:producers,
                    year=:year, season=:season, format=:format, episodes=:episodes, chapters=:chapters,
                    volumes=:volumes, runtime_minutes=:runtime_minutes, synopsis=:synopsis,
                    avg_score=:avg_score, popularity=COALESCE(:popularity, popularity), status=COALESCE(:status, status)
                 WHERE anilist_id = :anilist_id",
                named_params! {
                    ":title": f.title, ":title_native": f.title_native, ":title_english": f.title_english,
                    ":cover_url": f.cover_url, ":genres": genres, ":tags": tags, ":producers": producers,
                    ":year": f.year, ":season": f.season, ":format": f.format, ":episodes": f.episodes,
                    ":chapters": f.chapters, ":volumes": f.volumes, ":runtime_minutes": f.runtime_minutes,
                    ":synopsis": f.synopsis, ":avg_score": f.avg_score, ":popularity": f.popularity, ":status": status,
                    ":anilist_id": f.anilist_id,
                },
            )?;
            return Ok(id);
        }

        conn.execute(
            "INSERT INTO media (anilist_id, media_type, title, title_native, title_english, cover_url,
                genres, tags, producers, year, season, format, episodes, chapters, volumes,
                runtime_minutes, synopsis, avg_score, popularity, status, active_at)
             VALUES (:anilist_id, :media_type, :title, :title_native, :title_english, :cover_url,
                :genres, :tags, :producers, :year, :season, :format, :episodes, :chapters, :volumes,
                :runtime_minutes, :synopsis, :avg_score, :popularity, COALESCE(:status, 'planning'), :now)",
            named_params! {
                ":anilist_id": f.anilist_id, ":media_type": f.media_type, ":title": f.title,
                ":title_native": f.title_native, ":title_english": f.title_english,
                ":cover_url": f.cover_url, ":genres": genres, ":tags": tags, ":producers": producers,
                ":year": f.year, ":season": f.season, ":format": f.format, ":episodes": f.episodes,
                ":chapters": f.chapters, ":volumes": f.volumes, ":runtime_minutes": f.runtime_minutes,
                ":synopsis": f.synopsis, ":avg_score": f.avg_score, ":popularity": f.popularity, ":status": status,
                ":now": now_iso(),
            },
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub(crate) fn rating_for(conn: &Connection, media_id: i64) -> DbResult<Option<Rating>> {
        conn.query_row("SELECT * FROM rating WHERE media_id = ?", [media_id], row_to_rating)
            .optional()
    }

    fn media_where(&self, clause: &str, id: i64) -> DbResult<Option<Media>> {
        let conn = self.conn();
        let sql = format!("SELECT * FROM media WHERE {clause} = ?");
        let Some(mut media) = conn.query_row(&sql, [id], row_to_media).optional()? else {
            return Ok(None);
        };
        media.rating = Self::rating_for(&conn, media.id)?;
        media.score_check = score_check(&conn, media.id)?;
        Ok(Some(media))
    }

    pub fn get_media_by_id(&self, media_id: i64) -> DbResult<Option<Media>> {
        self.media_where("id", media_id)
    }

    pub fn get_media_by_anilist_id(&self, anilist_id: i64) -> DbResult<Option<Media>> {
        self.media_where("anilist_id", anilist_id)
    }

    /// FR-77: Pull refreshes a title's popularity; nothing else about it changes.
    pub fn set_media_popularity(&self, media_id: i64, popularity: i64) -> DbResult<()> {
        self.conn().execute("UPDATE media SET popularity = ? WHERE id = ?", params![popularity, media_id])?;
        Ok(())
    }

    /// FR-62: Pull refreshes a title's community score; nothing else about
    /// it changes, `updated_at` included, so it never reads as a local edit.
    pub fn set_media_avg_score(&self, media_id: i64, avg_score: f64) -> DbResult<()> {
        self.conn().execute("UPDATE media SET avg_score = ? WHERE id = ?", params![avg_score, media_id])?;
        Ok(())
    }

    /// FR-21: creates the rating row if one doesn't exist yet. Overall is
    /// always computed here from media_type; audio is forced to 0.0 for manga.
    pub fn upsert_rating(&self, media_id: i64, scores: &Scores) -> DbResult<Option<(f64, String)>> {
        self.upsert_rating_as(media_id, scores, HistoryCause::Rating)
    }

    /// `upsert_rating`, recorded in the score history under `cause`.
    pub fn upsert_rating_as(&self, media_id: i64, scores: &Scores, cause: HistoryCause) -> DbResult<Option<(f64, String)>> {
        self.upsert_rating_in(media_id, scores, cause, &mut None)
    }

    /// `upsert_rating_as` for one title of several: `edit` is their entry in
    /// the undo history, which the first one makes.
    pub fn upsert_rating_in(&self, media_id: i64, scores: &Scores, cause: HistoryCause, edit: &mut Option<i64>) -> DbResult<Option<(f64, String)>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let media_type: Option<String> = tx
            .query_row("SELECT media_type FROM media WHERE id = ?", [media_id], |r| r.get(0))
            .optional()?;
        let Some(media_type) = media_type else { return Ok(None) };
        let before = edits::state(&tx, media_id)?;
        let overall = compute_overall(&media_type, scores);
        let audio = if media_type == "anime" { scores.audio } else { 0.0 };
        let now = now_iso();
        tx.execute(
            "INSERT INTO rating (media_id, story, characters, animation, audio, enjoyment, overall, updated_at, source)
             VALUES (:media_id, :story, :characters, :animation, :audio, :enjoyment, :overall, :updated_at, 'app')
             ON CONFLICT(media_id) DO UPDATE SET
                story=:story, characters=:characters, animation=:animation,
                audio=:audio, enjoyment=:enjoyment, overall=:overall, updated_at=:updated_at, source='app'",
            named_params! {
                ":media_id": media_id, ":story": scores.story, ":characters": scores.characters,
                ":animation": scores.animation, ":audio": audio, ":enjoyment": scores.enjoyment,
                ":overall": overall, ":updated_at": now,
            },
        )?;
        // FR-23/FR-24: score changes bump the same media.updated_at that
        // status/progress changes bump, so they're pushable too.
        tx.execute("UPDATE media SET updated_at = ? WHERE id = ?", params![now, media_id])?;
        record_history(&tx, media_id, cause, None, None, &now)?;
        edits::unmark_cleared(&tx, media_id)?;
        // Saving the same scores again says they're right.
        set_score_check(&tx, media_id, None)?;
        edits::record(&tx, cause.as_str(), media_id, before, edit)?;
        tx.commit()?;
        Ok(Some((overall, media_type)))
    }

    pub fn update_status(&self, media_id: i64, status: &str) -> DbResult<Option<String>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let before = edits::state(&tx, media_id)?;
        let n = tx.execute(
            "UPDATE media SET status = ?, updated_at = ? WHERE id = ?",
            params![status, now_iso(), media_id],
        )?;
        if n == 0 {
            return Ok(None);
        }
        stamp_status_dates(&tx, media_id, status)?;
        prune_rewatches(&tx, media_id)?;
        edits::record(&tx, "status", media_id, before, &mut None)?;
        tx.commit()?;
        Ok(Some(status.to_string()))
    }

    /// Bulk edit (PRD 4.48): sets one status on many titles, each with what
    /// a change on its own page does, in one transaction: all of them change
    /// or none does. Starting a rewatch sets the progress back to 0 (FR-56).
    /// Every changed title is on the push queue when this returns, so closing
    /// the app before they've all gone out loses none. A title that's gone,
    /// or has the status already, is left out. Returns the changed
    /// ones, and their entry in the undo history.
    pub fn update_statuses(&self, ids: &[i64], status: &str) -> DbResult<(Vec<i64>, Option<i64>)> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let now = now_iso();
        let rewatch = matches!(status, "rewatching" | "rereading");
        let (mut changed, mut edit) = (Vec::new(), None);
        for &id in ids {
            let before = edits::state(&tx, id)?;
            let n = tx.execute(
                "UPDATE media SET status = ?1, progress = CASE WHEN ?2 THEN 0 ELSE progress END, updated_at = ?3
                 WHERE id = ?4 AND status <> ?1",
                params![status, rewatch, now, id],
            )?;
            if n == 0 {
                continue;
            }
            stamp_status_dates(&tx, id, status)?;
            prune_rewatches(&tx, id)?;
            edits::record(&tx, "status", id, before, &mut edit)?;
            tx.execute("INSERT OR REPLACE INTO push_queue (media_id, queued_at) VALUES (?, ?)", params![id, now])?;
            changed.push(id);
        }
        tx.commit()?;
        Ok((changed, edit))
    }

    /// FR-53 auto-complete + FR-57 null-total exception: clamp only when a
    /// total exists; auto-complete only when there IS a total, it's actually
    /// reached, and it wasn't already there.
    pub fn update_progress(&self, media_id: i64, new_progress: i64) -> DbResult<Option<i64>> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT media_type, episodes, chapters, status, progress, repeat_count FROM media WHERE id = ?",
                [media_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((media_type, episodes, chapters, mut status, old, mut repeat_count)) = row else {
            return Ok(None);
        };
        let total = if media_type == "anime" { episodes } else { chapters };
        let mut p = new_progress.max(0);
        if let Some(t) = total {
            p = p.min(t);
        }
        // Backlog idea 36: what this change finished, for the dates.
        let (mut finished, mut finished_rewatch) = (false, false);
        if let Some(t) = total {
            if t != 0 && p == t && old != t {
                match status.as_str() {
                    "watching" | "reading" => {
                        status = "completed".into();
                        finished = true;
                    }
                    "rewatching" | "rereading" => {
                        repeat_count += 1;
                        status = "completed".into();
                        finished_rewatch = true;
                    }
                    _ => {}
                }
            }
        }
        let mut conn = conn;
        let tx = conn.transaction()?;
        let before = edits::state(&tx, media_id)?;
        tx.execute(
            "UPDATE media SET progress = ?, status = ?, repeat_count = ?, updated_at = ? WHERE id = ?",
            params![p, status, repeat_count, now_iso(), media_id],
        )?;
        let today = today();
        // Watching with progress means it has started, even if the status
        // was set before dates were kept.
        if p > 0 && matches!(status.as_str(), "watching" | "reading") {
            tx.execute("UPDATE media SET started_at = COALESCE(started_at, ?) WHERE id = ?", params![today, media_id])?;
        }
        if finished {
            tx.execute("UPDATE media SET completed_at = COALESCE(completed_at, ?) WHERE id = ?", params![today, media_id])?;
        }
        if finished_rewatch {
            tx.execute(
                "INSERT INTO rewatch (media_id, number, finished_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(media_id, number) DO UPDATE SET finished_at = COALESCE(finished_at, excluded.finished_at)",
                params![media_id, repeat_count, today],
            )?;
        }
        prune_rewatches(&tx, media_id)?;
        edits::record(&tx, "progress", media_id, before, &mut None)?;
        tx.commit()?;
        Ok(Some(p))
    }

    pub fn update_repeat_count(&self, media_id: i64, repeat_count: i64) -> DbResult<Option<i64>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let before = edits::state(&tx, media_id)?;
        let n = tx.execute(
            "UPDATE media SET repeat_count = ?, updated_at = ? WHERE id = ?",
            params![repeat_count, now_iso(), media_id],
        )?;
        prune_rewatches(&tx, media_id)?;
        edits::record(&tx, "repeat", media_id, before, &mut None)?;
        tx.commit()?;
        Ok((n > 0).then_some(repeat_count))
    }

    // ------------------------------------------- dates and rewatch log ----

    /// Backlog idea 36: sets the title's start and finish dates (None clears
    /// one). A change is a local edit, so it bumps updated_at and pushes
    /// like status does. Ok(None) = no such media; Ok(Some(false)) = nothing
    /// changed.
    pub fn set_dates(&self, media_id: i64, dates: &ListDates) -> DbResult<Option<bool>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let before = edits::state(&tx, media_id)?;
        let n = tx.execute(
            "UPDATE media SET started_at = ?1, completed_at = ?2, updated_at = ?3
             WHERE id = ?4 AND (started_at IS NOT ?1 OR completed_at IS NOT ?2)",
            params![dates.started_at, dates.completed_at, now_iso(), media_id],
        )?;
        if n > 0 {
            edits::record(&tx, "dates", media_id, before, &mut None)?;
            tx.commit()?;
            return Ok(Some(true));
        }
        let exists = tx.query_row("SELECT 1 FROM media WHERE id = ?", [media_id], |_| Ok(())).optional()?.is_some();
        Ok(exists.then_some(false))
    }

    /// Backlog idea 36: the first time a title's dates are compared with
    /// AniList's, AniList's dates win: a date AniList has replaces the one
    /// here (which, before that first comparison, can only be one this app
    /// stamped or set without knowing AniList's), and a date AniList lacks
    /// keeps the one here. So dates this app never had are never pushed as
    /// cleared or overwritten. Not a local edit: updated_at stays. Does
    /// nothing once the dates have been compared.
    pub fn backfill_dates(&self, media_id: i64, remote: Option<&ListDates>) -> DbResult<()> {
        let none = ListDates::default();
        let remote = remote.unwrap_or(&none);
        self.conn().execute(
            "UPDATE media SET started_at = COALESCE(?, started_at), completed_at = COALESCE(?, completed_at), dates_synced = 1
             WHERE id = ? AND dates_synced = 0",
            params![remote.started_at, remote.completed_at, media_id],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------- notes ----

    /// Backlog idea 35: saves the user's note. `expected` is the note the
    /// user was looking at while writing: when a sync has changed it since,
    /// nothing is saved, so a note brought in from AniList is never
    /// overwritten unseen. A change is a local edit: it bumps updated_at and
    /// pushes like status does.
    pub fn set_notes(&self, media_id: i64, notes: &str, expected: &str) -> DbResult<NotesEdit> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let current: Option<String> = tx.query_row("SELECT notes FROM media WHERE id = ?", [media_id], |r| r.get(0)).optional()?;
        let Some(current) = current else { return Ok(NotesEdit::NoMedia) };
        if current == notes {
            return Ok(NotesEdit::Unchanged);
        }
        if current != expected {
            return Ok(NotesEdit::Changed(current));
        }
        let before = edits::state(&tx, media_id)?;
        tx.execute("UPDATE media SET notes = ?, updated_at = ? WHERE id = ?", params![notes, now_iso(), media_id])?;
        edits::record(&tx, "notes", media_id, before, &mut None)?;
        tx.commit()?;
        Ok(NotesEdit::Saved)
    }

    /// AniList's note becomes the title's note, agreed on by both sides.
    /// Not a local edit: updated_at stays. With `over`, only while the note
    /// here is still that one: false when the user edited it meanwhile.
    pub fn take_notes(&self, media_id: i64, remote: &str, over: Option<&str>) -> DbResult<bool> {
        let n = self.conn().execute(
            "UPDATE media SET notes = ?1, notes_synced = ?1, notes_conflict = NULL
             WHERE id = ?2 AND (?3 IS NULL OR notes = ?3)",
            params![remote, media_id, over],
        )?;
        Ok(n > 0)
    }

    /// Remembers the note AniList has as the agreed one; the note here stays.
    pub fn set_notes_synced(&self, media_id: i64, remote: &str) -> DbResult<()> {
        self.conn().execute(
            "UPDATE media SET notes_synced = ?, notes_conflict = NULL WHERE id = ?",
            params![remote, media_id],
        )?;
        Ok(())
    }

    /// Both sides changed the note: AniList's is kept beside this app's until
    /// the user picks one.
    pub fn save_notes_conflict(&self, media_id: i64, remote: &str) -> DbResult<()> {
        self.conn().execute("UPDATE media SET notes_conflict = ? WHERE id = ?", params![remote, media_id])?;
        Ok(())
    }

    /// The user kept this app's note over the AniList one they were shown.
    /// That one counts as agreed, so the next push replaces it, and only it:
    /// a note AniList got since is a new conflict.
    pub fn keep_local_notes(&self, media_id: i64) -> DbResult<()> {
        self.conn().execute(
            "UPDATE media SET notes_synced = notes_conflict, notes_conflict = NULL
             WHERE id = ? AND notes_conflict IS NOT NULL",
            [media_id],
        )?;
        Ok(())
    }

    /// Backlog idea 36: every rewatch of the title, newest first: rewatch
    /// #1 up to the rewatch count, plus the one under way while the title is
    /// Rewatching/Rereading. Dates come from the rewatch table (none when
    /// the rewatch happened before dates were kept, or on AniList), and each
    /// says what the overall was before it and after a re-rate at its count.
    pub fn rewatch_log(&self, media_id: i64) -> DbResult<Option<Vec<RewatchEntry>>> {
        let conn = self.conn();
        Self::rewatch_log_in(&conn, media_id)
    }

    fn rewatch_log_in(conn: &Connection, media_id: i64) -> DbResult<Option<Vec<RewatchEntry>>> {
        let row: Option<(i64, String)> = conn
            .query_row("SELECT repeat_count, status FROM media WHERE id = ?", [media_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((repeat_count, status)) = row else { return Ok(None) };
        let rewatching = matches!(status.as_str(), "rewatching" | "rereading");
        let last = repeat_count + i64::from(rewatching);
        let mut dates: HashMap<i64, (Option<String>, Option<String>)> = HashMap::new();
        let mut stmt = conn.prepare("SELECT number, started_at, finished_at FROM rewatch WHERE media_id = ?")?;
        for r in stmt.query_map([media_id], |r| Ok((r.get::<_, i64>(0)?, r.get(1)?, r.get(2)?)))? {
            let (n, s, f) = r?;
            dates.insert(n, (s, f));
        }
        let overall_at = |sql: &str, n: i64| -> DbResult<Option<f64>> {
            conn.query_row(sql, params![media_id, n], |r| r.get(0)).optional()
        };
        let kept_at: Option<i64> =
            conn.query_row("SELECT repeat_count FROM rerate_kept WHERE media_id = ?", [media_id], |r| r.get(0)).optional()?;
        let mut out = Vec::new();
        for n in (1..=last).rev() {
            let (started_at, finished_at) = dates.remove(&n).unwrap_or_default();
            let overall_after = overall_at(
                "SELECT overall FROM rating_history WHERE media_id = ? AND repeat_count = ? AND cause <> 'baseline' ORDER BY id DESC LIMIT 1",
                n,
            )?;
            let in_progress = rewatching && n == last;
            out.push(RewatchEntry {
                number: n,
                started_at,
                finished_at,
                in_progress,
                overall_before: overall_at(
                    "SELECT overall FROM rating_history WHERE media_id = ? AND repeat_count < ? ORDER BY id DESC LIMIT 1",
                    n,
                )?,
                kept: !in_progress && overall_after.is_none() && kept_at == Some(n),
                overall_after,
            });
        }
        Ok(Some(out))
    }

    /// Backlog idea 36: sets one rewatch's dates (None clears one). Local
    /// only: AniList has no rewatch dates, so nothing is pushed.
    pub fn set_rewatch_dates(&self, media_id: i64, number: i64, started_at: Option<&str>, finished_at: Option<&str>) -> DbResult<RewatchEdit> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let Some(log) = Self::rewatch_log_in(&tx, media_id)? else { return Ok(RewatchEdit::NoMedia) };
        if !log.iter().any(|e| e.number == number) {
            return Ok(RewatchEdit::NoSuchRewatch);
        }
        let before = edits::state(&tx, media_id)?;
        tx.execute(
            "INSERT INTO rewatch (media_id, number, started_at, finished_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(media_id, number) DO UPDATE SET started_at = excluded.started_at, finished_at = excluded.finished_at",
            params![media_id, number, started_at, finished_at],
        )?;
        edits::record(&tx, "rewatch", media_id, before, &mut None)?;
        let log = Self::rewatch_log_in(&tx, media_id)?.unwrap_or_default();
        tx.commit()?;
        Ok(log.into_iter().find(|e| e.number == number).map_or(RewatchEdit::NoSuchRewatch, RewatchEdit::Saved))
    }

    /// FR-8. `criterion` selects a SQL column, so it is whitelisted before
    /// use. Err(Some(msg)) = invalid criterion; Ok(None) = no such media.
    pub fn get_anchors(&self, media_id: i64, criterion: &str, scope: &str) -> Result<Option<Vec<Value>>, AnchorError> {
        if !ANIME_CRITERIA.contains(&criterion) {
            return Err(AnchorError::InvalidCriterion(criterion.to_string()));
        }
        let conn = self.conn();
        let target = conn
            .query_row("SELECT media_type, genres FROM media WHERE id = ?", [media_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .optional()?;
        let Some((media_type, genres)) = target else { return Ok(None) };
        let target_genres: HashSet<String> = json_list(genres).into_iter().collect();

        let sql = format!(
            "SELECT m.id, m.title, m.title_english, m.cover_url, m.genres, r.{criterion} AS score
             FROM media m JOIN rating r ON r.media_id = m.id
             WHERE m.media_type = ? AND m.id != ? AND r.{criterion} IS NOT NULL"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![media_type, media_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, f64>(5)?,
            ))
        })?;
        let mut results: Vec<(f64, Value)> = Vec::new();
        for row in rows {
            let (id, title, title_english, cover_url, genres, score) = row?;
            if scope == "genre" && !json_list(genres).iter().any(|g| target_genres.contains(g)) {
                continue;
            }
            results.push((
                score,
                json!({"id": id, "title": title, "title_english": title_english,
                       "cover_url": cover_url, "score": score}),
            ));
        }
        results.sort_by(|a, b| b.0.total_cmp(&a.0));
        Ok(Some(results.into_iter().map(|(_, v)| v).collect()))
    }

    // ------------------------------------------------------------- auth ----

    pub fn get_auth(&self) -> DbResult<Option<Auth>> {
        let conn = self.conn();
        let row = conn
            .query_row("SELECT * FROM anilist_auth WHERE id = 1", [], |r| {
                Ok((
                    r.get::<_, Option<String>>("access_token")?,
                    r.get::<_, Option<String>>("token_expires_at")?,
                    r.get::<_, Option<i64>>("anilist_user_id")?,
                    r.get::<_, Option<String>>("anilist_username")?,
                    r.get::<_, Option<String>>("score_format")?,
                ))
            })
            .optional()?;
        Ok(row.and_then(|(token, expires, user_id, username, score_format)| {
            let token = token.filter(|t| !t.is_empty())?;
            crate::applog::register_secret(&token);
            Some(Auth {
                access_token: token,
                token_expires_at: expires,
                anilist_user_id: user_id.unwrap_or_default(),
                anilist_username: username,
                score_format,
            })
        }))
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.get_auth(), Ok(Some(_)))
    }

    /// Signs in. Signing back in to the account this library last synced with
    /// changes nothing else; any other account starts from a clean slate
    /// (see `switch_account`).
    pub fn save_auth(
        &self,
        access_token: &str,
        token_expires_at: Option<&str>,
        anilist_user_id: i64,
        anilist_username: &str,
        score_format: Option<&str>,
    ) -> DbResult<()> {
        crate::applog::register_secret(access_token);
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if sync_account(&tx)? != Some(anilist_user_id) {
            switch_account(&tx, anilist_user_id)?;
        }
        tx.execute(
            "INSERT INTO anilist_auth (id, access_token, token_expires_at, anilist_user_id, anilist_username, score_format)
             VALUES (1, :access_token, :token_expires_at, :anilist_user_id, :anilist_username, :score_format)
             ON CONFLICT(id) DO UPDATE SET
                access_token=:access_token, token_expires_at=:token_expires_at,
                anilist_user_id=:anilist_user_id, anilist_username=:anilist_username,
                score_format=:score_format",
            named_params! {
                ":access_token": access_token, ":token_expires_at": token_expires_at,
                ":anilist_user_id": anilist_user_id, ":anilist_username": anilist_username,
                ":score_format": score_format,
            },
        )?;
        tx.commit()
    }

    pub fn update_score_format(&self, score_format: Option<&str>) -> DbResult<()> {
        self.conn()
            .execute("UPDATE anilist_auth SET score_format = ? WHERE id = 1", [score_format])?;
        Ok(())
    }

    /// The AniList user this library's sync state belongs to; it stays after
    /// logging out. None when it has never been known.
    pub fn sync_account(&self) -> DbResult<Option<i64>> {
        sync_account(&self.conn())
    }

    /// FR-27: clears the stored token only. No library data is touched.
    pub fn clear_auth(&self) -> DbResult<()> {
        self.conn().execute(
            "UPDATE anilist_auth SET access_token=NULL, token_expires_at=NULL,
             anilist_user_id=NULL, anilist_username=NULL, score_format=NULL WHERE id = 1",
            [],
        )?;
        Ok(())
    }

    // ------------------------------------------------------- push queue ----

    /// FR-26: queues a title's push. Queuing it again moves `queued_at`, so
    /// a push already on its way can tell there's a newer change to send.
    pub fn queue_push(&self, media_id: i64) -> DbResult<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO push_queue (media_id, queued_at)
             SELECT id, ? FROM media WHERE id = ?",
            params![now_iso(), media_id],
        )?;
        Ok(())
    }

    pub fn unqueue_push(&self, media_id: i64) -> DbResult<()> {
        self.conn().execute("DELETE FROM push_queue WHERE media_id = ?", [media_id])?;
        Ok(())
    }

    /// When a title was last queued; None when it isn't queued.
    pub fn push_queued_at(&self, media_id: i64) -> DbResult<Option<String>> {
        self.conn().query_row("SELECT queued_at FROM push_queue WHERE media_id = ?", [media_id], |r| r.get(0)).optional()
    }

    /// Takes a title off the queue unless it was queued again after
    /// `queued_at` (from `push_queued_at`).
    pub fn unqueue_push_from(&self, media_id: i64, queued_at: &str) -> DbResult<()> {
        self.conn().execute("DELETE FROM push_queue WHERE media_id = ? AND queued_at = ?", params![media_id, queued_at])?;
        Ok(())
    }

    /// Every queued title, in media id order.
    pub fn queued_pushes(&self) -> DbResult<Vec<i64>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT media_id FROM push_queue ORDER BY media_id")?;
        let ids = stmt.query_map([], |r| r.get(0))?.collect();
        ids
    }

    /// Where every title AniList doesn't have yet stands: waiting for its
    /// push, refused by AniList (with its reason), or changed there too and
    /// waiting for the user. A title is in the first of those that fits, and
    /// all three are read at once, so none is missed on its way between them.
    pub fn unsent(&self) -> DbResult<Value> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, q.media_id IS NOT NULL, m.push_rejected FROM media m LEFT JOIN push_queue q ON q.media_id = m.id
             WHERE q.media_id IS NOT NULL OR m.push_rejected IS NOT NULL OR m.pending_conflict = 1 ORDER BY m.id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<String>>(2)?)))?;
        let (mut waiting, mut refused, mut conflicts) = (Vec::new(), Vec::new(), Vec::new());
        for row in rows {
            match row? {
                (id, true, _) => waiting.push(id),
                (id, false, Some(reason)) => refused.push(json!({"id": id, "reason": reason})),
                (id, false, None) => conflicts.push(id),
            }
        }
        Ok(json!({"waiting": waiting, "refused": refused, "conflicts": conflicts}))
    }

    /// FR-26: records (Some) or clears (None) AniList's hard rejection of
    /// this title's last push.
    pub fn set_push_rejected(&self, media_id: i64, reason: Option<&str>) -> DbResult<()> {
        self.conn().execute("UPDATE media SET push_rejected = ? WHERE id = ?", params![reason, media_id])?;
        Ok(())
    }

    pub fn clear_push_queue(&self) -> DbResult<()> {
        self.conn().execute("DELETE FROM push_queue", [])?;
        Ok(())
    }

    // ------------------------------------------------------------- sync ----

    pub fn set_last_synced(&self, media_id: i64, ts: &str) -> DbResult<()> {
        self.conn()
            .execute("UPDATE media SET last_synced_at = ? WHERE id = ?", params![ts, media_id])?;
        Ok(())
    }

    /// FR-58: records a sync on both clocks at once: `ts` on ours, and
    /// `remote_ts`, AniList's updatedAt for the entry at that moment, on
    /// AniList's (None when AniList sent none: the remote side then falls
    /// back to comparing against `ts`).
    pub fn set_synced(&self, media_id: i64, ts: &str, remote_ts: Option<&str>) -> DbResult<()> {
        self.conn().execute(
            "UPDATE media SET last_synced_at = ?, remote_synced_at = ? WHERE id = ?",
            params![ts, remote_ts, media_id],
        )?;
        Ok(())
    }

    pub fn set_anilist_list_entry_id(&self, media_id: i64, entry_id: i64) -> DbResult<()> {
        Self::set_list_entry_id(&self.conn(), media_id, entry_id)
    }

    fn set_list_entry_id(conn: &Connection, media_id: i64, entry_id: i64) -> DbResult<()> {
        conn.execute(
            "UPDATE media SET anilist_list_entry_id = ? WHERE id = ?",
            params![entry_id, media_id],
        )?;
        Ok(())
    }

    /// FR-23: a new AniList entry with no local row, imported in ONE
    /// transaction. A failure partway leaves no half-imported row, which the
    /// next pull would otherwise mistake for a never-synced conflict.
    #[allow(clippy::too_many_arguments)]
    pub fn import_remote_entry(
        &self,
        f: &MediaFields,
        list_entry_id: i64,
        status: &str,
        progress: i64,
        repeat_count: i64,
        dates: &ListDates,
        score: Option<f64>,
        criteria: Option<&Scores>,
        ts: &str,
    ) -> DbResult<i64> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let media_id = Self::upsert_media(&tx, f, None)?;
        Self::apply_remote(&tx, media_id, status, progress, repeat_count, dates, score, criteria, ts, HistoryCause::Pull)?;
        Self::set_list_entry_id(&tx, media_id, list_entry_id)?;
        tx.commit()?;
        Ok(media_id)
    }

    /// FR-23: AniList's value wins for this entry. Applied in one transaction
    /// with the timestamp stamp, so last_synced_at can never land ahead of the
    /// score. `criteria` (AniList's advanced scores, already on this app's
    /// scale) become the rating's real criteria, overall computed from them.
    /// Without them, a nonzero remote score overwrites `overall` only; with
    /// no local rating yet, every criterion is copied from that one value
    /// snapped to a 0.5 step (marked 'anilist'), while overall keeps
    /// AniList's exact score so the next push doesn't rewrite it.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_remote_entry(
        &self,
        media_id: i64,
        status: &str,
        progress: i64,
        repeat_count: i64,
        dates: &ListDates,
        score: Option<f64>,
        criteria: Option<&Scores>,
        ts: &str,
    ) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Self::apply_remote(&tx, media_id, status, progress, repeat_count, dates, score, criteria, ts, HistoryCause::Pull)?;
        tx.commit()
    }

    /// The user picked AniList's side of a sync conflict (FR-23): the title
    /// becomes what it is there, and what AniList has empty is empty here too,
    /// the score included, or the next edit would send this app's old one.
    /// `score` is the entry's, as this app keeps it (`sync::remote_score`).
    /// What it replaces is in the undo history (PRD 4.53), and the score
    /// history stays.
    pub fn take_anilist_side(&self, media_id: i64, entry: &ListEntry, score: Option<f64>, ts: &str) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let before = edits::state(&tx, media_id)?;
        let moved = before.as_ref().is_some_and(|b| b["status"] != entry.status.as_str() || b["progress"] != entry.progress);
        let score = score.filter(|s| *s != 0.0); // AniList's 0 is "no score"
        // A score removed on AniList can leave its criteria there. Ones this
        // app had anyway say nothing new: they're let go, not taken, and stay
        // the agreed ones, so a Pull leaves them too (`sync::criteria_step`).
        // Any others are a rating this app doesn't have, and are taken.
        let media_type: String = tx.query_row("SELECT media_type FROM media WHERE id = ?", [media_id], |r| r.get(0))?;
        let real = Self::rating_for(&tx, media_id)?.filter(|r| r.source == "app").map(|r| r.scores());
        let synced = Self::criteria_synced(&tx, media_id)?;
        let same = |to: &Option<Scores>| to.as_ref().zip(entry.criteria.as_ref()).is_some_and(|(a, b)| crate::scoring::same_criteria(&media_type, a, b));
        let let_go = if score.is_none() { same(&real) || same(&synced) } else { real.is_none() && same(&synced) };
        let criteria = entry.criteria.as_ref().filter(|_| !let_go);
        if criteria.is_none() {
            // Without a score there, there's none here. And criteria behind
            // another score than AniList's aren't AniList's: where it could
            // have some and doesn't, they're copied from its score again.
            let dropped = tx.execute(
                "DELETE FROM rating WHERE media_id = ?1 AND (?2 IS NULL OR (?3 AND overall <> ?2))",
                params![media_id, score, entry.keeps_criteria],
            )?;
            if dropped > 0 || score.is_none() {
                tx.execute("DELETE FROM criteria_synced WHERE media_id = ?", [media_id])?;
                tx.execute("DELETE FROM criteria_conflict WHERE media_id = ?", [media_id])?;
            }
        }
        Self::apply_remote(
            &tx, media_id, &entry.status, entry.progress, entry.repeat_count, &entry.dates, score, criteria, ts, HistoryCause::Conflict,
        )?;
        if let Some(left) = entry.criteria.as_ref().filter(|_| let_go) {
            Self::write_criteria_synced(&tx, media_id, left)?;
        }
        tx.execute(
            "UPDATE media SET notes = ?1, notes_synced = ?1, notes_conflict = NULL, remote_synced_at = ?2, pending_conflict = 0 WHERE id = ?3",
            params![entry.notes, entry.updated_at, media_id],
        )?;
        edits::record(&tx, HistoryCause::Conflict.as_str(), media_id, before, &mut None)?;
        // It was watched when AniList heard of it, not when you picked.
        if let Some(at) = entry.updated_at.as_deref().filter(|_| moved) {
            crate::stalled::set_active(&tx, media_id, at)?;
        }
        tx.commit()
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_remote(
        tx: &Connection,
        media_id: i64,
        status: &str,
        progress: i64,
        repeat_count: i64,
        dates: &ListDates,
        score: Option<f64>,
        criteria: Option<&Scores>,
        ts: &str,
        cause: HistoryCause,
    ) -> DbResult<()> {
        tx.execute(
            "UPDATE media SET status = ?, progress = ?, repeat_count = ?, started_at = ?, completed_at = ?, dates_synced = 1,
                updated_at = ?, last_synced_at = ? WHERE id = ?",
            params![status, progress, repeat_count, dates.started_at, dates.completed_at, ts, ts, media_id],
        )?;
        prune_rewatches(tx, media_id)?;
        edits::unmark_cleared(tx, media_id)?;
        if let Some(c) = criteria {
            return Self::write_anilist_criteria(tx, media_id, c, score, ts, cause);
        }
        // AniList's 0 means "no score entered", not a real rating.
        if let Some(score) = score.filter(|s| *s != 0.0) {
            let exists: bool = tx
                .query_row("SELECT 1 FROM rating WHERE media_id = ?", [media_id], |_| Ok(()))
                .optional()?
                .is_some();
            if exists {
                tx.execute(
                    "UPDATE rating SET overall = ?, updated_at = ? WHERE media_id = ?",
                    params![score, ts, media_id],
                )?;
            } else {
                let media_type: String =
                    tx.query_row("SELECT media_type FROM media WHERE id = ?", [media_id], |r| r.get(0))?;
                let seed = snap_to_half_step(score);
                let audio = if media_type == "anime" { seed } else { 0.0 };
                // FR-82: no real criteria behind these, so marked as AniList's.
                tx.execute(
                    "INSERT INTO rating (media_id, story, characters, animation, audio, enjoyment, overall, updated_at, source)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'anilist')",
                    params![media_id, seed, seed, seed, audio, seed, score, ts],
                )?;
            }
            record_history(tx, media_id, cause, None, None, ts)?;
        }
        Ok(())
    }

    /// AniList's real criteria (advanced scores) as this title's rating,
    /// marked real ('app'), with AniList's overall beside them. Leaves
    /// media.updated_at alone: taking AniList's values is not a local edit,
    /// so it never triggers a push.
    pub fn set_criteria_from_anilist(&self, media_id: i64, criteria: &Scores, overall: Option<f64>) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Self::write_anilist_criteria(&tx, media_id, criteria, overall, &now_iso(), HistoryCause::Pull)?;
        tx.commit()
    }

    /// The user picked AniList's rating in a criteria conflict. False when
    /// there's none for this title.
    pub fn take_criteria_conflict(&self, media_id: i64) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let asked = tx
            .query_row("SELECT story, characters, animation, audio, enjoyment, overall FROM criteria_conflict WHERE media_id = ?", [media_id], |r| {
                Ok((Scores { story: r.get(0)?, characters: r.get(1)?, animation: r.get(2)?, audio: r.get(3)?, enjoyment: r.get(4)? }, r.get(5)?))
            })
            .optional()?;
        let Some((criteria, overall)) = asked else { return Ok(false) };
        Self::write_anilist_criteria(&tx, media_id, &criteria, overall, &now_iso(), HistoryCause::Conflict)?;
        tx.commit()?;
        Ok(true)
    }

    /// `overall` is AniList's own, which can be set there apart from its
    /// criteria: kept as it is, or the next push would replace it with their
    /// mean. Without one (None or 0) it's worked out from them.
    fn write_anilist_criteria(tx: &Connection, media_id: i64, c: &Scores, overall: Option<f64>, ts: &str, cause: HistoryCause) -> DbResult<()> {
        let media_type: String = tx.query_row("SELECT media_type FROM media WHERE id = ?", [media_id], |r| r.get(0))?;
        let overall = overall.filter(|o| *o != 0.0).unwrap_or_else(|| compute_overall(&media_type, c));
        let audio = if media_type == "anime" { c.audio } else { 0.0 };
        tx.execute(
            "INSERT INTO rating (media_id, story, characters, animation, audio, enjoyment, overall, updated_at, source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'app')
             ON CONFLICT(media_id) DO UPDATE SET story = ?2, characters = ?3, animation = ?4, audio = ?5,
                enjoyment = ?6, overall = ?7, updated_at = ?8, source = 'app'",
            params![media_id, c.story, c.characters, c.animation, audio, c.enjoyment, overall, ts],
        )?;
        record_history(tx, media_id, cause, None, None, ts)?;
        // Both sides agree now: whatever was asked about this title is settled.
        tx.execute("DELETE FROM criteria_conflict WHERE media_id = ?", [media_id])?;
        edits::unmark_cleared(tx, media_id)?;
        Self::write_criteria_synced(tx, media_id, c)
    }

    /// What AniList has as the overall (`anilist`, None for none), with these
    /// criteria, was just read and isn't part of this title's rating. Keeps
    /// `score_check` true, and with `settled` (nothing changed on either side
    /// since they last agreed) finds the titles that belong there: taken from
    /// AniList, with the same criteria, and an overall that is only their mean.
    /// One you rated, or that is off by rounding, doesn't. Returns whether
    /// the question changed.
    pub fn check_score(&self, media_id: i64, anilist: Option<f64>, criteria: Option<&Scores>, settled: bool) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let Some(rating) = Self::rating_for(&tx, media_id)?.filter(|r| r.source == "app") else { return Ok(false) };
        let open = score_check(&tx, media_id)?;
        let off = |a: f64, b: f64| (a - b).abs() > 0.15;
        let now = match (open, anilist, criteria) {
            (Some(_), None, _) => None,
            // A score format without criteria rounds the overall too.
            (Some(was), _, None) => Some(was),
            (Some(was), Some(anilist), _) => off(was.here, anilist).then_some(ScoreCheck { anilist, ..was }),
            (None, Some(there), Some(criteria)) if settled && off(rating.overall, there) => {
                let media_type: String = tx.query_row("SELECT media_type FROM media WHERE id = ?", [media_id], |r| r.get(0))?;
                let mine = rating.scores();
                let same = criteria_for(&media_type).iter().all(|k| same_value(mine.get(k), criteria.get(k)));
                let taken = tx
                    .query_row(
                        &format!(
                            "SELECT cause IN ('pull', 'conflict', 'baseline') FROM rating_history
                             WHERE media_id = ? AND account IS {OWN} ORDER BY id DESC LIMIT 1"
                        ),
                        [media_id],
                        |r| r.get::<_, bool>(0),
                    )
                    .optional()?
                    .unwrap_or(false);
                (same && taken && same_value(rating.overall, compute_overall(&media_type, &mine))).then_some(ScoreCheck { here: rating.overall, anilist: there })
            }
            _ => None,
        };
        if now == open {
            return Ok(false);
        }
        set_score_check(&tx, media_id, now)?;
        tx.commit()?;
        Ok(true)
    }

    /// The user's answers to `score_check`, as one change in the undo history:
    /// AniList's overall goes here next to the criteria, or the one here stays
    /// and goes to AniList. `titles` are ids with AniList's overall as it was
    /// shown; one that's another by now is left alone. Returns the titles that
    /// were settled and the change's id.
    pub fn settle_scores(&self, titles: &[(i64, f64)], anilists: bool) -> DbResult<(Vec<i64>, Option<i64>)> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let (now, mut done, mut edit) = (now_iso(), Vec::new(), None);
        for &(media_id, shown) in titles {
            let Some(asked) = score_check(&tx, media_id)?.filter(|q| same_value(q.anilist, shown)) else { continue };
            let before = edits::state(&tx, media_id)?;
            if anilists {
                // What the Pull should have brought in, so it's as old as that:
                // neither a new rating nor one that rose, in Year in Review.
                tx.execute("UPDATE rating SET overall = ? WHERE media_id = ?", params![asked.anilist, media_id])?;
                let (at, repeat): (String, i64) = tx.query_row(
                    "SELECT r.updated_at, h.repeat_count FROM rating r JOIN rating_history h ON h.media_id = r.media_id
                     WHERE r.media_id = ? ORDER BY h.id DESC LIMIT 1",
                    [media_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                record_history(&tx, media_id, HistoryCause::Pull, None, Some(repeat), &at)?;
            } else {
                tx.execute("UPDATE media SET updated_at = ? WHERE id = ?", params![now, media_id])?;
            }
            set_score_check(&tx, media_id, None)?;
            edits::record(&tx, "score_check", media_id, before, &mut edit)?;
            done.push(media_id);
        }
        tx.commit()?;
        Ok((done, edit))
    }

    /// Pull found AniList criteria that differ from this title's real local
    /// ones and couldn't tell which side changed. Replaces an earlier finding.
    pub fn save_criteria_conflict(&self, media_id: i64, anilist: &Scores, overall: Option<f64>) -> DbResult<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO criteria_conflict (media_id, story, characters, animation, audio, enjoyment, found_at, overall)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            params![media_id, anilist.story, anilist.characters, anilist.animation, anilist.audio, anilist.enjoyment, now_iso(), overall.filter(|s| *s != 0.0)],
        )?;
        Ok(())
    }

    /// Every open criteria conflict: the title and, per criterion that
    /// differs, local vs AniList. And both overalls, when they differ and
    /// AniList's isn't the mean of its criteria.
    pub fn get_criteria_conflicts(&self) -> DbResult<Vec<Value>> {
        let rows: Vec<(i64, Scores, Option<f64>)> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT media_id, story, characters, animation, audio, enjoyment, overall FROM criteria_conflict ORDER BY media_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get(0)?, Scores { story: r.get(1)?, characters: r.get(2)?, animation: r.get(3)?, audio: r.get(4)?, enjoyment: r.get(5)? }, r.get(6)?))
            })?;
            rows.collect::<DbResult<_>>()?
        };
        let mut out = Vec::new();
        for (media_id, anilist, overall) in rows {
            let Some(m) = self.get_media_by_id(media_id)? else { continue };
            let Some(r) = m.rating.as_ref() else { continue };
            let criteria: Vec<Value> = criteria_for(&m.fields.media_type)
                .iter()
                .filter_map(|k| {
                    let local = r.criterion(k).unwrap_or(0.0);
                    let theirs = anilist.get(k);
                    ((local - theirs).abs() > 1e-9).then(|| json!({"criterion": k, "local": local, "anilist": theirs}))
                })
                .collect();
            let mut row = json!({
                "media_id": media_id,
                "title": m.fields.title,
                "title_english": m.fields.title_english,
                "media_type": m.fields.media_type,
                "criteria": criteria,
            });
            let differs = |o: &f64, from: f64| (o - from).abs() > 1e-9;
            if let Some(o) = overall.filter(|o| differs(o, r.overall) && differs(o, compute_overall(&m.fields.media_type, &anilist))) {
                row["overall"] = json!({"local": r.overall, "anilist": o});
            }
            out.push(row);
        }
        Ok(out)
    }

    /// AniList's side of an open criteria conflict, if there is one.
    pub fn get_criteria_conflict(&self, media_id: i64) -> DbResult<Option<Scores>> {
        self.conn()
            .query_row(
                "SELECT story, characters, animation, audio, enjoyment FROM criteria_conflict WHERE media_id = ?",
                [media_id],
                |r| Ok(Scores { story: r.get(0)?, characters: r.get(1)?, animation: r.get(2)?, audio: r.get(3)?, enjoyment: r.get(4)? }),
            )
            .optional()
    }

    /// The user kept the local criteria: the conflict closes, and the row
    /// counts as edited so the push that follows writes them to AniList.
    pub fn keep_local_criteria(&self, media_id: i64) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM criteria_conflict WHERE media_id = ?", [media_id])?;
        tx.execute("UPDATE media SET updated_at = ? WHERE id = ?", params![now_iso(), media_id])?;
        tx.commit()
    }

    /// The local criteria were kept and AniList has them now: the question is
    /// closed, and `sent` (when AniList took criteria too) is what both sides
    /// agree on. Not a local edit: the title's sync state stays as it was.
    pub fn settle_local_criteria(&self, media_id: i64, sent: Option<&Scores>) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM criteria_conflict WHERE media_id = ?", [media_id])?;
        if let Some(sent) = sent {
            Self::write_criteria_synced(&tx, media_id, sent)?;
        }
        tx.commit()
    }

    /// The criteria this app and AniList last agreed on (see criteria_synced).
    pub fn get_criteria_synced(&self, media_id: i64) -> DbResult<Option<Scores>> {
        Self::criteria_synced(&self.conn(), media_id)
    }

    fn criteria_synced(conn: &Connection, media_id: i64) -> DbResult<Option<Scores>> {
        conn.query_row(
                "SELECT story, characters, animation, audio, enjoyment FROM criteria_synced WHERE media_id = ?",
                [media_id],
                |r| Ok(Scores { story: r.get(0)?, characters: r.get(1)?, animation: r.get(2)?, audio: r.get(3)?, enjoyment: r.get(4)? }),
            )
            .optional()
    }

    pub fn set_criteria_synced(&self, media_id: i64, c: &Scores) -> DbResult<()> {
        Self::write_criteria_synced(&self.conn(), media_id, c)
    }

    fn write_criteria_synced(conn: &Connection, media_id: i64, c: &Scores) -> DbResult<()> {
        conn.execute(
            "INSERT OR REPLACE INTO criteria_synced (media_id, story, characters, animation, audio, enjoyment) VALUES (?, ?, ?, ?, ?, ?)",
            params![media_id, c.story, c.characters, c.animation, c.audio, c.enjoyment],
        )?;
        Ok(())
    }

    pub fn set_pending_conflict(&self, media_id: i64, value: bool) -> DbResult<()> {
        self.conn().execute(
            "UPDATE media SET pending_conflict = ? WHERE id = ?",
            params![value as i64, media_id],
        )?;
        Ok(())
    }

    pub fn get_pending_conflict_rows(&self) -> DbResult<Vec<Media>> {
        self.select_media("SELECT * FROM media WHERE pending_conflict = 1", &[])
    }

    // ------------------------------------------------ library / rankings ----

    fn select_media(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> DbResult<Vec<Media>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt
            .query_map(args, row_to_media)?
            .collect::<DbResult<Vec<Media>>>()?;
        for m in rows.iter_mut() {
            m.rating = Self::rating_for(&conn, m.id)?;
            m.score_check = score_check(&conn, m.id)?;
        }
        Ok(rows)
    }

    pub fn get_library(&self, media_type: Option<&str>, status: Option<&str>, sort: &str) -> DbResult<Vec<Media>> {
        let mut sql = String::from("SELECT * FROM media WHERE 1=1");
        let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
        if let Some(mt) = media_type.as_ref() {
            sql.push_str(" AND media_type = ?");
            args.push(mt);
        }
        if let Some(st) = status.as_ref().filter(|s| !s.is_empty() && **s != "all") {
            sql.push_str(" AND status = ?");
            args.push(st);
        }
        let mut results = self.select_media(&sql, &args)?;
        sort_by_rating(&mut results, sort);
        Ok(results)
    }

    /// Only rated titles participate: rankings are anchored-score sort.
    pub fn get_rankings(
        &self,
        media_type: Option<&str>,
        genre: Option<&str>,
        year: Option<i64>,
        sort: &str,
        q: Option<&str>,
    ) -> DbResult<Vec<Media>> {
        let mut sql = String::from("SELECT m.* FROM media m JOIN rating r ON r.media_id = m.id WHERE 1=1");
        let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
        if let Some(mt) = media_type.as_ref() {
            sql.push_str(" AND m.media_type = ?");
            args.push(mt);
        }
        let year = year.filter(|y| *y != 0);
        if let Some(y) = year.as_ref() {
            sql.push_str(" AND m.year = ?");
            args.push(y);
        }
        let like = q.filter(|q| !q.is_empty()).map(|q| format!("%{q}%"));
        if let Some(l) = like.as_ref() {
            sql.push_str(" AND m.title LIKE ?");
            args.push(l);
        }
        let mut results = self.select_media(&sql, &args)?;
        if let Some(g) = genre.filter(|g| !g.is_empty()) {
            results.retain(|r| r.fields.genres.iter().any(|x| x == g));
        }
        sort_by_rating(&mut results, sort);
        Ok(results)
    }

    pub fn delete_media(&self, media_id: i64) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM rating WHERE media_id = ?", [media_id])?;
        tx.execute("DELETE FROM rating_history WHERE media_id = ?", [media_id])?;
        tx.execute("DELETE FROM criteria_conflict WHERE media_id = ?", [media_id])?;
        tx.execute("DELETE FROM criteria_synced WHERE media_id = ?", [media_id])?;
        tx.execute("DELETE FROM prediction WHERE media_id = ?", [media_id])?;
        tx.execute("DELETE FROM rewatch WHERE media_id = ?", [media_id])?;
        tx.execute("DELETE FROM backlog_comparison WHERE a_id = ?1 OR b_id = ?1", [media_id])?;
        let n = tx.execute("DELETE FROM media WHERE id = ?", [media_id])?;
        tx.commit()?;
        Ok(n > 0)
    }

    // ------------------------------------------------ rewatch re-rate ----

    /// Backlog idea 5: titles rewatched (or reread) since their rating last
    /// changed, so the app can offer to re-rate them with the old scores in
    /// view. A title is due when its rewatch count is above the count stored
    /// with its newest score-history snapshot. Titles being rewatched right
    /// now wait until that rewatch finishes, and unrated titles never count.
    /// Most recently updated first.
    pub fn rerate_due(&self) -> DbResult<Vec<RerateDue>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.repeat_count, h.repeat_count
             FROM media m
             JOIN rating r ON r.media_id = m.id
             JOIN rating_history h ON h.id = (SELECT MAX(id) FROM rating_history WHERE media_id = m.id)
             WHERE m.repeat_count > h.repeat_count
               AND m.status NOT IN ('rewatching', 'rereading')
               AND NOT EXISTS (SELECT 1 FROM rerate_kept k WHERE k.media_id = m.id AND k.repeat_count >= m.repeat_count)
             ORDER BY m.updated_at DESC, m.id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(RerateDue { id: r.get(0)?, repeat_count: r.get(1)?, rated_repeat_count: r.get(2)? })
        })?;
        rows.collect()
    }

    /// Backlog idea 5: "Keep my scores" settles the re-rate for this rewatch
    /// count (the title's current one when None), so it stops being due until
    /// the next rewatch. Saved with the library, not per device. Returns the
    /// count stored, or None when there is no such title.
    pub fn keep_rerate(&self, media_id: i64, repeat_count: Option<i64>) -> DbResult<Option<i64>> {
        let conn = self.conn();
        let current: Option<i64> =
            conn.query_row("SELECT repeat_count FROM media WHERE id = ?", [media_id], |r| r.get(0)).optional()?;
        let Some(current) = current else { return Ok(None) };
        let count = repeat_count.unwrap_or(current);
        conn.execute(
            "INSERT INTO rerate_kept (media_id, repeat_count, kept_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(media_id) DO UPDATE SET repeat_count = MAX(repeat_count, ?2), kept_at = ?3",
            params![media_id, count, now_iso()],
        )?;
        Ok(Some(count))
    }

    // ----------------------------------------------------- score history ----

    /// Backlog idea 4: every snapshot of this title's rating, newest first,
    /// each with what moved since the one before it. Only those made under
    /// this AniList account: another person's scores aren't for going back to.
    /// None when the title isn't in the library; an empty list when it was
    /// never rated.
    pub fn rating_history(&self, media_id: i64) -> DbResult<Option<Vec<HistoryEntry>>> {
        let conn = self.conn();
        let media_type: Option<String> = conn
            .query_row("SELECT media_type FROM media WHERE id = ?", [media_id], |r| r.get(0))
            .optional()?;
        let Some(media_type) = media_type else { return Ok(None) };
        let mut stmt = conn.prepare(&format!("SELECT * FROM rating_history WHERE media_id = ? AND account IS {OWN} ORDER BY id"))?;
        let snaps = stmt.query_map([media_id], row_to_snapshot)?.collect::<DbResult<Vec<_>>>()?;
        let mut out: Vec<HistoryEntry> = Vec::with_capacity(snaps.len());
        let mut prev: Option<&Snapshot> = None;
        for snap in &snaps {
            out.push(snap.entry(&media_type, prev));
            prev = Some(snap);
        }
        out.reverse();
        Ok(Some(out))
    }

    /// Puts this title's rating back to snapshot `history_id` (one of its
    /// own), as a local edit: media.updated_at moves so it pushes, and the
    /// restore is itself recorded (cause 'undo', restored_from = the
    /// snapshot), so it can be undone in turn.
    pub fn restore_rating(&self, media_id: i64, history_id: i64) -> DbResult<RestoreOutcome> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let exists = tx.query_row("SELECT 1 FROM media WHERE id = ?", [media_id], |_| Ok(())).optional()?.is_some();
        if !exists {
            return Ok(RestoreOutcome::NoMedia);
        }
        let snap = tx
            .query_row(
                &format!("SELECT * FROM rating_history WHERE id = ? AND media_id = ? AND account IS {OWN}"),
                params![history_id, media_id],
                row_to_snapshot,
            )
            .optional()?;
        let Some(snap) = snap else { return Ok(RestoreOutcome::NoSnapshot) };
        let before = edits::state(&tx, media_id)?;
        let outcome = Self::write_snapshot(&tx, media_id, &snap)?;
        edits::record(&tx, "restore", media_id, before, &mut None)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Undoes this title's latest rating change: the rating goes back to the
    /// snapshot before the newest one. Undoing twice in a row redoes.
    pub fn undo_rating(&self, media_id: i64) -> DbResult<RestoreOutcome> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let exists = tx.query_row("SELECT 1 FROM media WHERE id = ?", [media_id], |_| Ok(())).optional()?.is_some();
        if !exists {
            return Ok(RestoreOutcome::NoMedia);
        }
        let own = tx
            .prepare(&format!("SELECT * FROM rating_history WHERE media_id = ? AND account IS {OWN} ORDER BY id DESC LIMIT 2"))?
            .query_map([media_id], row_to_snapshot)?
            .collect::<DbResult<Vec<_>>>()?;
        // The newest one is the rating as it is, unless another account's
        // came after it: then that is what's undone.
        let current = Self::rating_for(&tx, media_id)?;
        let snap = own.into_iter().find(|s| !current.as_ref().is_some_and(|r| s.same_as(r)));
        let Some(snap) = snap else { return Ok(RestoreOutcome::NoSnapshot) };
        let before = edits::state(&tx, media_id)?;
        let outcome = Self::write_snapshot(&tx, media_id, &snap)?;
        edits::record(&tx, "restore", media_id, before, &mut None)?;
        tx.commit()?;
        Ok(outcome)
    }

    fn write_snapshot(tx: &Connection, media_id: i64, snap: &Snapshot) -> DbResult<RestoreOutcome> {
        let current = Self::rating_for(tx, media_id)?;
        let was_app = current.as_ref().is_some_and(|r| r.source == "app");
        if let Some(current) = current.filter(|r| snap.same_as(r)) {
            return Ok(RestoreOutcome::Unchanged(current));
        }
        let now = now_iso();
        // When these scores were given, not when they were put back: an undo's
        // own snapshot leads to the one it went back to.
        let rated_at: String = tx.query_row(
            "WITH RECURSIVE origin (id) AS (
                 SELECT ?1 UNION SELECT h.restored_from FROM origin o JOIN rating_history h ON h.id = o.id WHERE h.restored_from IS NOT NULL)
             SELECT h.changed_at FROM origin o JOIN rating_history h ON h.id = o.id ORDER BY h.id LIMIT 1",
            [snap.id],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO rating (media_id, story, characters, animation, audio, enjoyment, overall, updated_at, source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(media_id) DO UPDATE SET story = ?2, characters = ?3, animation = ?4, audio = ?5,
                enjoyment = ?6, overall = ?7, updated_at = ?8, source = ?9",
            params![media_id, snap.story, snap.characters, snap.animation, snap.audio, snap.enjoyment, snap.overall, rated_at, snap.source],
        )?;
        tx.execute("UPDATE media SET updated_at = ? WHERE id = ?", params![now, media_id])?;
        edits::follow_source(tx, media_id, was_app, &snap.source, &now)?;
        record_history(tx, media_id, HistoryCause::Undo, Some(snap.id), Some(snap.repeat_count), &now)?;
        let rating = Self::rating_for(tx, media_id)?.expect("rating was just written");
        Ok(RestoreOutcome::Restored(rating))
    }

    /// How each title's overall moved over [from, to): titles whose rating
    /// changed at least once in the window (baseline snapshots don't count),
    /// with the overall just before the window (None: first rated inside
    /// it) and the latest one inside it. Titles with no score now aren't
    /// listed. Sorted by the biggest rise first;
    /// titles first rated in the window come last. `from`/`to` compare as
    /// the stored UTC ISO-8601 text, so a bare date like "2026-01-01" works.
    /// Year in Review's "biggest risers" is this with delta > 0.
    pub fn score_changes(&self, from: &str, to: &str, media_type: Option<&str>) -> DbResult<Vec<ScoreChange>> {
        let rows: Vec<(i64, f64, String, String)> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT h.media_id, h.overall, h.cause, h.changed_at FROM rating_history h JOIN media m ON m.id = h.media_id
                 JOIN rating r ON r.media_id = m.id
                 WHERE h.changed_at < ?1 AND (?2 IS NULL OR m.media_type = ?2) ORDER BY h.media_id, h.id",
            )?;
            let rows = stmt.query_map(params![to, media_type], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<DbResult<_>>()?
        };
        let mut out = Vec::new();
        let mut i = 0;
        while i < rows.len() {
            let media_id = rows[i].0;
            let mut before: Option<f64> = None;
            let mut after: Option<f64> = None;
            let (mut changes, mut first_at, mut last_at) = (0i64, None::<String>, None::<String>);
            while i < rows.len() && rows[i].0 == media_id {
                let (_, overall, cause, at) = &rows[i];
                if at.as_str() < from {
                    before = Some(*overall);
                } else if cause != HistoryCause::Baseline.as_str() {
                    after = Some(*overall);
                    changes += 1;
                    first_at.get_or_insert_with(|| at.clone());
                    last_at = Some(at.clone());
                }
                i += 1;
            }
            let (Some(after), Some(first_at), Some(last_at)) = (after, first_at, last_at) else { continue };
            let Some(m) = self.get_media_by_id(media_id)? else { continue };
            out.push(ScoreChange {
                media_id,
                title: m.fields.title,
                title_english: m.fields.title_english,
                media_type: m.fields.media_type,
                cover_url: m.fields.cover_url,
                before,
                after,
                delta: before.map(|b| ((after - b) * 10.0).round() / 10.0),
                changes,
                first_changed_at: first_at,
                last_changed_at: last_at,
            });
        }
        out.sort_by(|a, b| match (a.delta, b.delta) {
            (Some(x), Some(y)) => y.total_cmp(&x).then(b.changes.cmp(&a.changes)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.changes.cmp(&a.changes),
        });
        Ok(out)
    }

    // ----------------------------------------------------------- friends ----

    /// FR-70/FR-71: a friend added by username, and their whole list, in one
    /// transaction, so a list is never half old and half new. Whatever they
    /// were before (from AniList, hidden), they're now a visible manual friend.
    pub fn replace_friend_list(&self, list: &FriendList, fetched_at: &str) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO friend (anilist_user_id, name, avatar_url, added_at, source, fetched_at) VALUES (?1, ?2, ?3, ?4, 'manual', ?4)
             ON CONFLICT(anilist_user_id) DO UPDATE SET
                name = excluded.name, avatar_url = excluded.avatar_url, fetched_at = excluded.fetched_at,
                source = 'manual', private_at = NULL, hidden = 0, retry_at = NULL",
            params![list.anilist_user_id, list.name, list.avatar_url, fetched_at],
        )?;
        write_friend_entries(&tx, list)?;
        tx.commit()
    }

    /// FR-71: a freshly fetched list for someone who's already a friend
    /// (Refresh, the queue, a comparison), keeping where they came from.
    /// False, and nothing stored, if they stopped being a friend meanwhile:
    /// a sync removed them, or they were hidden.
    pub fn store_friend_list(&self, list: &FriendList, fetched_at: &str) -> DbResult<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let updated = tx.execute(
            "UPDATE friend SET name = ?, avatar_url = ?, fetched_at = ?, private_at = NULL, retry_at = NULL
             WHERE anilist_user_id = ? AND hidden = 0",
            params![list.name, list.avatar_url, fetched_at, list.anilist_user_id],
        )?;
        if updated == 0 {
            return Ok(false);
        }
        write_friend_entries(&tx, list)?;
        tx.commit()?;
        Ok(true)
    }

    /// FR-73: AniList says this friend's list is private. Their stored list
    /// (if any) and its fetch time stay.
    pub fn mark_friend_private(&self, anilist_user_id: i64, at: &str) -> DbResult<()> {
        self.conn().execute("UPDATE friend SET private_at = ? WHERE anilist_user_id = ?", params![at, anilist_user_id])?;
        Ok(())
    }

    /// FR-80: the queue leaves this friend alone for an hour after a fetch
    /// failed for a reason other than reaching AniList. Stored, so a restart
    /// doesn't retry them at once.
    pub fn skip_friend(&self, anilist_user_id: i64) -> DbResult<()> {
        let until = (Utc::now() + Duration::hours(FAILED_FETCH_SKIP_HOURS)).to_rfc3339_opts(SecondsFormat::Micros, false);
        self.conn().execute("UPDATE friend SET retry_at = ? WHERE anilist_user_id = ?", params![until, anilist_user_id])?;
        Ok(())
    }

    /// FR-70: the Hidden list, by name.
    pub fn get_hidden_friends(&self) -> DbResult<Vec<FollowedUser>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT anilist_user_id, name, avatar_url FROM friend WHERE hidden = 1 ORDER BY name COLLATE NOCASE")?;
        let hidden = stmt
            .query_map([], |r| Ok(FollowedUser { anilist_user_id: r.get(0)?, name: r.get(1)?, avatar_url: r.get(2)? }))?
            .collect::<DbResult<Vec<_>>>()?;
        Ok(hidden)
    }

    /// FR-70: back in the list, their list to be fetched; a sync right after
    /// decides whether you still follow them. False if they weren't hidden.
    pub fn unhide_friend(&self, anilist_user_id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("UPDATE friend SET hidden = 0 WHERE anilist_user_id = ? AND hidden = 1", [anilist_user_id])? > 0)
    }

    /// Hidden friends aren't listed (FR-70).
    pub fn get_friends(&self) -> DbResult<Vec<Friend>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("{FRIEND_SELECT} ORDER BY f.name COLLATE NOCASE"))?;
        let friends = stmt.query_map([], row_to_friend)?.collect::<DbResult<Vec<_>>>()?;
        Ok(friends)
    }

    /// None for a hidden friend too: everything but a sync treats them as gone.
    pub fn get_friend(&self, anilist_user_id: i64) -> DbResult<Option<Friend>> {
        self.conn()
            .query_row(&format!("{FRIEND_SELECT} AND f.anilist_user_id = ?"), [anilist_user_id], row_to_friend)
            .optional()
    }

    /// FR-70, local only: nothing changes on AniList. A manual friend is
    /// deleted (ON DELETE CASCADE takes their entries); one from AniList is
    /// hidden instead, so a sync doesn't bring them back, and their entries
    /// are deleted. None if they aren't a (visible) friend, else Some(hidden).
    pub fn delete_friend(&self, anilist_user_id: i64) -> DbResult<Option<bool>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let source: Option<String> = tx
            .query_row("SELECT source FROM friend WHERE anilist_user_id = ? AND hidden = 0", [anilist_user_id], |r| r.get(0))
            .optional()?;
        let Some(source) = source else { return Ok(None) };
        let hide = source == "anilist";
        if hide {
            tx.execute("UPDATE friend SET hidden = 1, fetched_at = NULL, private_at = NULL, retry_at = NULL WHERE anilist_user_id = ?", [anilist_user_id])?;
            tx.execute("DELETE FROM friend_entry WHERE friend_id = ?", [anilist_user_id])?;
        } else {
            tx.execute("DELETE FROM friend WHERE anilist_user_id = ?", [anilist_user_id])?;
        }
        tx.commit()?;
        Ok(Some(hide))
    }

    /// FR-79: (mutual_only, synced_at).
    pub fn friend_sync_state(&self) -> DbResult<(bool, Option<String>)> {
        let state = self
            .conn()
            .query_row("SELECT mutual_only, synced_at FROM friend_sync WHERE id = 1", [], |r| Ok((r.get::<_, i64>(0)? != 0, r.get(1)?)))
            .optional()?;
        Ok(state.unwrap_or((false, None)))
    }

    pub fn set_mutual_only(&self, mutual_only: bool) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO friend_sync (id, mutual_only) VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET mutual_only = excluded.mutual_only",
            [mutual_only as i64],
        )?;
        Ok(())
    }

    /// FR-79: one complete following list (already filtered to mutuals when
    /// that's the setting), in one transaction. New follows become `anilist`
    /// friends; everyone on it gets their current name and avatar; `anilist`
    /// friends missing from it are removed with their lists. Manual friends
    /// stay whatever the list says, and hidden ones stay hidden.
    pub fn sync_followed(&self, followed: &[FollowedUser], now: &str) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO friend (anilist_user_id, name, avatar_url, added_at, source) VALUES (?, ?, ?, ?, 'anilist')
                 ON CONFLICT(anilist_user_id) DO UPDATE SET name = excluded.name, avatar_url = excluded.avatar_url",
            )?;
            for u in followed {
                upsert.execute(params![u.anilist_user_id, u.name, u.avatar_url, now])?;
            }
        }
        let still: HashSet<i64> = followed.iter().map(|u| u.anilist_user_id).collect();
        let from_anilist: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT anilist_user_id FROM friend WHERE source = 'anilist'")?;
            let ids = stmt.query_map([], |r| r.get(0))?.collect::<DbResult<_>>()?;
            ids
        };
        for id in from_anilist.into_iter().filter(|id| !still.contains(id)) {
            tx.execute("DELETE FROM friend WHERE anilist_user_id = ?", [id])?;
        }
        tx.execute(
            "INSERT INTO friend_sync (id, synced_at) VALUES (1, ?) ON CONFLICT(id) DO UPDATE SET synced_at = excluded.synced_at",
            [now],
        )?;
        tx.commit()
    }

    /// FR-80: whose list the background queue fetches next: never fetched
    /// first, then the oldest fetch, among lists older than 24 hours; a
    /// private friend only 7 days after AniList last said so; never a hidden
    /// one, nor one set aside after a failed fetch. None when every list is fresh.
    pub fn next_friend_to_fetch(&self) -> DbResult<Option<(i64, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT anilist_user_id, name, fetched_at, private_at, retry_at FROM friend WHERE hidden = 0")?;
        type Candidate = (i64, String, Option<String>, Option<String>, Option<String>);
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<DbResult<Vec<Candidate>>>()?;
        let parse = |t: &Option<String>| t.as_deref().and_then(|t| DateTime::parse_from_rfc3339(t).ok());
        let now = Utc::now();
        let private_retry = now - Duration::days(PRIVATE_RETRY_DAYS);
        let next = rows
            .iter()
            .filter(|(.., retry_at)| parse(retry_at).is_none_or(|at| at <= now))
            .filter(|(_, _, fetched, ..)| friend_list_is_stale(fetched.as_deref()))
            .filter(|(_, _, _, private, _)| parse(private).is_none_or(|at| at < private_retry))
            .min_by_key(|(id, _, fetched, ..)| (parse(fetched), *id));
        Ok(next.map(|(id, name, ..)| (*id, name.clone())))
    }

    /// One media type of a friend's stored list, in AniList's order.
    pub fn friend_entries(&self, anilist_user_id: i64, media_type: &str) -> DbResult<Vec<FriendEntry>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT anilist_id, media_type, status, score, title, title_english, cover_url, genres, popularity, progress, criteria
             FROM friend_entry WHERE friend_id = ? AND media_type = ? ORDER BY rowid",
        )?;
        let entries = stmt
            .query_map(params![anilist_user_id, media_type], |r| {
                Ok(FriendEntry {
                    anilist_id: r.get(0)?,
                    media_type: r.get(1)?,
                    status: r.get(2)?,
                    score: r.get(3)?,
                    title: r.get(4)?,
                    title_english: r.get(5)?,
                    cover_url: r.get(6)?,
                    genres: json_list(r.get(7)?),
                    popularity: r.get(8)?,
                    progress: r.get(9)?,
                    criteria: r.get::<_, Option<String>>(10)?.and_then(|c| serde_json::from_str(&c).ok()),
                })
            })?
            .collect::<DbResult<Vec<_>>>()?;
        Ok(entries)
    }

    /// FR-78: friends who have scored this title, highest score first.
    pub fn friend_scores(&self, anilist_id: i64) -> DbResult<Vec<Value>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT f.anilist_user_id, f.name, f.avatar_url, e.status, e.score
             FROM friend_entry e JOIN friend f ON f.anilist_user_id = e.friend_id
             WHERE e.anilist_id = ? AND e.score IS NOT NULL AND f.hidden = 0
             ORDER BY e.score DESC, f.name COLLATE NOCASE",
        )?;
        let scores = stmt
            .query_map([anilist_id], |r| {
                Ok(json!({
                    "anilist_user_id": r.get::<_, i64>(0)?, "name": r.get::<_, String>(1)?,
                    "avatar_url": r.get::<_, Option<String>>(2)?, "status": r.get::<_, String>(3)?,
                    "score": r.get::<_, f64>(4)?,
                }))
            })?
            .collect::<DbResult<Vec<_>>>()?;
        Ok(scores)
    }

    /// FR-74 through FR-78 for one media type, from stored data only.
    /// None when there's no such friend.
    pub fn compare_with_friend(&self, anilist_user_id: i64, media_type: &str) -> DbResult<Option<Value>> {
        let Some(friend) = self.get_friend(anilist_user_id)? else { return Ok(None) };
        let yours = self.get_library(Some(media_type), None, "overall")?;
        let theirs = self.friend_entries(anilist_user_id, media_type)?;
        let mut out = compare_lists(&yours, &theirs);
        out["criteria"] = compare_criteria(media_type, &yours, &theirs);
        out["friend"] = json!(friend);
        out["media_type"] = json!(media_type);
        Ok(Some(out))
    }

    /// Group consensus (PRD 4.20) for one media type, from stored data only:
    /// your library, the chosen friends' lists, and every other visible
    /// friend's list. None when one of them isn't a (visible) friend.
    pub fn group_consensus(&self, friend_ids: &[i64], media_type: &str) -> DbResult<Option<Value>> {
        let mut friends = Vec::new();
        for &id in friend_ids {
            let Some(f) = self.get_friend(id)? else { return Ok(None) };
            friends.push((f, self.friend_entries(id, media_type)?));
        }
        let yours = self.get_library(Some(media_type), None, "overall")?;
        let outsiders = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT e.friend_id, e.anilist_id, e.media_type, e.status, e.score, e.title, e.title_english, e.cover_url, e.genres, e.popularity, e.progress
                 FROM friend_entry e JOIN friend f ON f.anilist_user_id = e.friend_id
                 WHERE f.hidden = 0 AND e.media_type = ? ORDER BY e.friend_id, e.rowid",
            )?;
            let rows = stmt.query_map([media_type], |r| {
                Ok((r.get::<_, i64>(0)?, FriendEntry {
                    anilist_id: r.get(1)?,
                    media_type: r.get(2)?,
                    status: r.get(3)?,
                    score: r.get(4)?,
                    title: r.get(5)?,
                    title_english: r.get(6)?,
                    cover_url: r.get(7)?,
                    genres: json_list(r.get(8)?),
                    popularity: r.get(9)?,
                    progress: r.get(10)?,
                    // Group consensus reads overall scores only.
                    criteria: None,
                }))
            })?;
            rows.filter(|r| r.as_ref().map_or(true, |(fid, _)| !friend_ids.contains(fid)))
                .map(|r| r.map(|(_, e)| e))
                .collect::<DbResult<Vec<_>>>()?
        };
        Ok(Some(crate::group::build(media_type, &yours, &friends, &outsiders)))
    }

    /// Taste leaderboard and friend recommendations (PRD 4.26) for one media
    /// type, from stored data only: your library and every visible friend's
    /// stored list. `links` is what AniList says about the picks' series;
    /// without it the picks are left out.
    pub fn friend_circle(&self, media_type: &str, links: Option<&crate::circle::SeriesLinks>) -> DbResult<Value> {
        let (yours, friends) = self.circle_rows(media_type)?;
        Ok(crate::circle::build(media_type, &yours, &friends, links))
    }

    /// The titles FR-162's cutoff lets through, best first.
    pub fn friend_pick_ids(&self, media_type: &str) -> DbResult<Vec<i64>> {
        let (yours, friends) = self.circle_rows(media_type)?;
        Ok(crate::circle::pick_ids(&yours, &friends))
    }

    #[allow(clippy::type_complexity)]
    fn circle_rows(&self, media_type: &str) -> DbResult<(Vec<Media>, Vec<(Friend, Vec<FriendEntry>)>)> {
        let yours = self.get_library(Some(media_type), None, "overall")?;
        let mut friends = Vec::new();
        for f in self.get_friends()? {
            let list = self.friend_entries(f.anilist_user_id, media_type)?;
            friends.push((f, list));
        }
        Ok((yours, friends))
    }

    /// Watch together (PRD 4.56) for one media type, from stored data only:
    /// your Planning list and what of it each visible friend plans too.
    pub fn watch_together(&self, media_type: &str) -> DbResult<Value> {
        let planned = self.get_library(Some(media_type), Some("planning"), "overall")?;
        let friends = self.get_friends()?;
        let shared = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT e.friend_id, e.anilist_id
                 FROM friend_entry e JOIN friend f ON f.anilist_user_id = e.friend_id JOIN media m ON m.anilist_id = e.anilist_id
                 WHERE f.hidden = 0 AND e.status = 'planning' AND m.status = 'planning' AND m.media_type = ?",
            )?;
            let rows = stmt.query_map([media_type], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<DbResult<Vec<(i64, i64)>>>()?
        };
        Ok(crate::together::build(media_type, &planned, &friends, &shared))
    }

    // ------------------------------------------------- predicted score ----

    /// Backlog idea 24: the live guess for `target` (in the library or not),
    /// from your rated titles and the friends who scored it.
    pub fn predict(&self, target: &MediaFields) -> DbResult<Result<Prediction, NoPrediction>> {
        let library = self.select_media(
            "SELECT m.* FROM media m JOIN rating r ON r.media_id = m.id WHERE m.media_type = ?",
            &[&target.media_type],
        )?;
        let yours: HashMap<i64, f64> = library
            .iter()
            .filter(|m| m.fields.anilist_id != target.anilist_id)
            .filter_map(|m| Some((m.fields.anilist_id, m.rating.as_ref()?.overall.clamp(1.0, 10.0))))
            .collect();
        let friends = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT f.anilist_user_id, f.name, f.avatar_url, e.score
                 FROM friend_entry e JOIN friend f ON f.anilist_user_id = e.friend_id
                 WHERE e.anilist_id = ? AND e.media_type = ? AND e.score IS NOT NULL AND f.hidden = 0
                 ORDER BY f.anilist_user_id",
            )?;
            let who = stmt
                .query_map(params![target.anilist_id, target.media_type], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, f64>(3)?))
                })?
                .collect::<DbResult<Vec<_>>>()?;
            let mut scored = conn.prepare(
                "SELECT anilist_id, score FROM friend_entry
                 WHERE friend_id = ? AND media_type = ? AND score IS NOT NULL AND anilist_id != ?",
            )?;
            let mut out = Vec::with_capacity(who.len());
            for (id, name, avatar_url, score) in who {
                let theirs = scored
                    .query_map(params![id, target.media_type, target.anilist_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))?
                    .collect::<DbResult<Vec<_>>>()?;
                out.push(FriendSignal {
                    anilist_user_id: id,
                    name,
                    avatar_url,
                    score,
                    shared: crate::predict::shared_pairs(&yours, &theirs),
                });
            }
            out
        };
        Ok(crate::predict::predict(target, &library, &friends))
    }

    /// Keeps this title's prediction for the before/after comparison, once:
    /// only while it has no score yet and nothing was kept before. True if
    /// one was kept now. Nothing is kept when no prediction can be made.
    pub fn keep_prediction(&self, media_id: i64) -> DbResult<bool> {
        let Some(media) = self.get_media_by_id(media_id)? else { return Ok(false) };
        if media.rating.is_some() || self.kept_prediction_row(media_id)?.is_some() {
            return Ok(false);
        }
        let Ok(p) = self.predict(&media.fields)? else { return Ok(false) };
        let basis = serde_json::to_string(&p.signals).unwrap_or_else(|_| "[]".into());
        let n = self.conn().execute(
            "INSERT OR IGNORE INTO prediction (media_id, predicted, confidence, basis, made_at) VALUES (?, ?, ?, ?, ?)",
            params![media_id, p.predicted, p.confidence, basis, now_iso()],
        )?;
        Ok(n > 0)
    }

    /// (predicted, confidence, basis, made_at) as kept, if one was.
    fn kept_prediction_row(&self, media_id: i64) -> DbResult<Option<(f64, String, Value, String)>> {
        self.conn()
            .query_row("SELECT predicted, confidence, basis, made_at FROM prediction WHERE media_id = ?", [media_id], |r| {
                let basis: String = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, serde_json::from_str(&basis).unwrap_or(Value::Array(vec![])), r.get(3)?))
            })
            .optional()
    }

    /// The first overall recorded at or after `since` (score history): the
    /// score the prediction is judged against, so later rescores don't move it.
    fn first_score_since(&self, media_id: i64, since: &str) -> DbResult<Option<f64>> {
        self.conn()
            .query_row(
                "SELECT overall FROM rating_history WHERE media_id = ? AND changed_at >= ? ORDER BY id LIMIT 1",
                params![media_id, since],
                |r| r.get(0),
            )
            .optional()
    }

    /// The kept prediction and, once the title is scored, how close it got.
    /// None when nothing was kept.
    pub fn kept_prediction(&self, media_id: i64) -> DbResult<Option<Value>> {
        let Some((predicted, confidence, basis, made_at)) = self.kept_prediction_row(media_id)? else { return Ok(None) };
        let first = self.first_score_since(media_id, &made_at)?;
        let current = self.get_media_by_id(media_id)?.and_then(|m| m.rating.map(|r| r.overall));
        let outcome = first.map(|f| {
            json!({"first_score": f, "current_score": current, "diff": round1(f - predicted)})
        });
        Ok(Some(json!({
            "predicted": predicted, "confidence": confidence, "signals": basis,
            "made_at": made_at, "outcome": outcome,
        })))
    }

    /// Insights: how close every kept prediction got, over the titles scored since.
    pub fn prediction_accuracy(&self) -> DbResult<Value> {
        let kept: Vec<(i64, f64, String)> = {
            let conn = self.conn();
            let mut stmt = conn.prepare("SELECT media_id, predicted, made_at FROM prediction ORDER BY media_id")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<DbResult<Vec<_>>>()?
        };
        let mut rows = Vec::new();
        for (media_id, predicted, made_at) in kept {
            let Some(actual) = self.first_score_since(media_id, &made_at)? else { continue };
            let Some(media) = self.get_media_by_id(media_id)? else { continue };
            rows.push((media, predicted, actual));
        }
        let mut out = crate::predict::accuracy(&rows);
        for mt in ["anime", "manga"] {
            let of_type: Vec<_> = rows.iter().filter(|r| r.0.fields.media_type == mt).cloned().collect();
            out["by_type"][mt] = crate::predict::accuracy(&of_type);
        }
        Ok(out)
    }

    // ---------------------------------------------------------- insights ----

    // ------------------------------------------------------ friend codes ----

    pub fn new_duel_id(&self) -> DbResult<String> {
        self.conn().query_row("SELECT lower(hex(randomblob(6)))", [], |r| r.get(0))
    }

    /// FR-318/FR-319: keeps a duel. One that's already here (the same code
    /// opened twice) stays as it is. Returns its row either way.
    pub fn add_friend_duel(&self, d: &FriendDuel) -> DbResult<FriendDuel> {
        self.conn().execute(
            "INSERT INTO friend_duel (duel_id, mine, friend_name, media_type, questions, my_picks, their_picks, created_at, answered_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            params![
                d.duel_id,
                d.mine,
                d.friend_name,
                d.media_type,
                to_text(&d.questions),
                d.my_picks.as_ref().map(to_text),
                d.their_picks.as_ref().map(to_text),
                d.created_at,
                d.answered_at
            ],
        )?;
        self.conn().query_row(
            &format!("{FRIEND_DUEL_SELECT} WHERE duel_id = ? AND mine = ? AND friend_name = ?"),
            params![d.duel_id, d.mine, d.friend_name],
            row_to_friend_duel,
        )
    }

    /// Newest first.
    pub fn friend_duels(&self) -> DbResult<Vec<FriendDuel>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("{FRIEND_DUEL_SELECT} ORDER BY id DESC"))?;
        let duels = stmt.query_map([], row_to_friend_duel)?.collect();
        duels
    }

    pub fn friend_duel(&self, id: i64) -> DbResult<Option<FriendDuel>> {
        self.conn().query_row(&format!("{FRIEND_DUEL_SELECT} WHERE id = ?"), [id], row_to_friend_duel).optional()
    }

    /// The missing side's picks, once: the first answers stand. False if
    /// they were already in.
    pub fn answer_friend_duel(&self, id: i64, picks: &[Pick]) -> DbResult<bool> {
        let changed = self.conn().execute(
            "UPDATE friend_duel SET answered_at = ?2,
                my_picks = CASE mine WHEN 1 THEN my_picks ELSE ?3 END,
                their_picks = CASE mine WHEN 1 THEN ?3 ELSE their_picks END
             WHERE id = ?1 AND answered_at IS NULL",
            params![id, now_iso(), to_text(&picks)],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_friend_duel(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM friend_duel WHERE id = ?", [id])? > 0)
    }

    /// FR-324: the same title from the same friend again takes the new note.
    pub fn add_recommendation(&self, friend_name: &str, media_type: &str, title: &Title, note: &str) -> DbResult<Recommendation> {
        self.conn().query_row(
            "INSERT INTO recommendation (friend_name, anilist_id, media_type, title, note, received_at) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT (friend_name, anilist_id) DO UPDATE SET title = excluded.title, note = excluded.note, received_at = excluded.received_at
             RETURNING id, friend_name, media_type, title, note, received_at",
            params![friend_name, title.anilist_id, media_type, to_text(title), note, now_iso()],
            row_to_recommendation,
        )
    }

    /// Newest first.
    pub fn recommendations(&self) -> DbResult<Vec<Recommendation>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT id, friend_name, media_type, title, note, received_at FROM recommendation ORDER BY received_at DESC, id DESC")?;
        let recs = stmt.query_map([], row_to_recommendation)?.collect();
        recs
    }

    pub fn delete_recommendation(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM recommendation WHERE id = ?", [id])? > 0)
    }

    // -------------------------------------------------------- smart lists ----

    /// In the order they were made.
    pub fn smart_lists(&self) -> DbResult<Vec<SmartList>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT id, media_type, name, rules FROM smart_list ORDER BY id")?;
        let lists = stmt.query_map([], row_to_smart_list)?.collect();
        lists
    }

    pub fn add_smart_list(&self, media_type: &str, name: &str, rules: &Rules) -> DbResult<SmartList> {
        self.conn().query_row(
            "INSERT INTO smart_list (media_type, name, rules) VALUES (?, ?, ?) RETURNING id, media_type, name, rules",
            params![media_type, name, to_text(rules)],
            row_to_smart_list,
        )
    }

    /// None when there's no such list of that media type.
    pub fn update_smart_list(&self, id: i64, media_type: &str, name: &str, rules: &Rules) -> DbResult<Option<SmartList>> {
        self.conn()
            .query_row(
                "UPDATE smart_list SET name = ?, rules = ? WHERE id = ? AND media_type = ? RETURNING id, media_type, name, rules",
                params![name, to_text(rules), id, media_type],
                row_to_smart_list,
            )
            .optional()
    }

    pub fn delete_smart_list(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM smart_list WHERE id = ?", [id])? > 0)
    }

    // ------------------------------------------------------- this or that ----

    /// FR-87: every title of this media type rated in the app's stepper.
    pub fn duel_titles(&self, media_type: &str) -> DbResult<Vec<Media>> {
        self.select_media(
            "SELECT m.* FROM media m JOIN rating r ON r.media_id = m.id WHERE m.media_type = ? AND r.source = 'app' ORDER BY m.id",
            &[&media_type],
        )
    }

    /// FR-88: pairs (either way round, per criterion) answered since `since`.
    pub fn duel_recent_pairs(&self, media_type: &str, since: &str) -> DbResult<HashSet<(i64, i64, String)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT a_id, b_id, criterion FROM comparison WHERE media_type = ? AND created_at >= ?")?;
        let rows = stmt.query_map(params![media_type, since], |r| {
            Ok(crate::duel::pair_key(r.get(0)?, r.get(1)?, &r.get::<_, String>(2)?))
        })?;
        rows.collect()
    }

    /// FR-91: every earlier pick of one title over another, oldest first.
    pub fn duel_wins(&self, media_type: &str) -> DbResult<Vec<crate::duel::Win>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT a_id, b_id, criterion, result FROM comparison WHERE media_type = ? AND result IN ('a','b') ORDER BY id",
        )?;
        let rows = stmt.query_map([media_type], |r| {
            let (a, b): (i64, i64) = (r.get(0)?, r.get(1)?);
            let a_won = r.get::<_, String>(3)? == "a";
            Ok(crate::duel::Win { winner: if a_won { a } else { b }, loser: if a_won { b } else { a }, criterion: r.get(2)? })
        })?;
        rows.collect()
    }

    /// FR-90: one round's answers, each with both scores as they were when
    /// it was asked, in one transaction.
    pub fn record_comparisons(&self, media_type: &str, rows: &[(crate::duel::Answer, f64, f64)]) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let now = now_iso();
        for (a, a_score, b_score) in rows {
            tx.execute(
                "INSERT INTO comparison (media_type, criterion, a_id, b_id, result, margin, a_score, b_score, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    media_type,
                    a.criterion,
                    a.a,
                    a.b,
                    a.outcome.as_str(),
                    matches!(a.outcome, crate::duel::Outcome::A | crate::duel::Outcome::B).then(|| a.margin.as_str()),
                    a_score,
                    b_score,
                    now
                ],
            )?;
        }
        tx.commit()
    }

    // ---------------------------------------------------------- daily duel ----

    /// FR-177: the daily duel of one media type on `day`, if one was picked:
    /// (pair, result if answered).
    pub fn daily_get(&self, day: &str, media_type: &str) -> DbResult<Option<(crate::duel::Pair, Option<String>)>> {
        self.conn()
            .query_row(
                "SELECT criterion, a_id, b_id, result FROM daily_duel WHERE day = ? AND media_type = ?",
                params![day, media_type],
                |r| Ok((crate::duel::Pair { criterion: r.get(0)?, a: r.get(1)?, b: r.get(2)? }, r.get(3)?)),
            )
            .optional()
    }

    /// FR-177: keeps `pair` as the daily duel of `day`, replacing an
    /// unanswered one (whose titles went away). An answered day is kept.
    pub fn daily_set_pair(&self, day: &str, media_type: &str, pair: &crate::duel::Pair) -> DbResult<()> {
        self.conn().execute(
            "INSERT INTO daily_duel (day, media_type, criterion, a_id, b_id) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (day, media_type) DO UPDATE SET criterion = excluded.criterion, a_id = excluded.a_id, b_id = excluded.b_id
             WHERE daily_duel.result IS NULL",
            params![day, media_type, pair.criterion, pair.a, pair.b],
        )?;
        Ok(())
    }

    /// FR-177: marks the day answered. False if there was no unanswered
    /// daily duel to mark.
    pub fn daily_mark_answered(&self, day: &str, media_type: &str, result: &str) -> DbResult<bool> {
        let n = self.conn().execute(
            "UPDATE daily_duel SET result = ?, answered_at = ? WHERE day = ? AND media_type = ? AND result IS NULL",
            params![result, now_iso(), day, media_type],
        )?;
        Ok(n == 1)
    }

    /// FR-178: every day with at least one answered daily duel, oldest first.
    pub fn daily_answered_days(&self) -> DbResult<Vec<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT DISTINCT day FROM daily_duel WHERE result IS NOT NULL ORDER BY day")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect()
    }

    // -------------------------------------------------------- achievements ----

    /// FR-179: the counts the badges are measured on.
    pub fn achievement_counts(&self, today: &str) -> DbResult<crate::daily::Counts> {
        let (rated_anime, rated_manga, duel_picks, backlog_picks) = {
            let conn = self.conn();
            let rated = |mt: &str| -> DbResult<i64> {
                conn.query_row(
                    "SELECT COUNT(*) FROM rating r JOIN media m ON m.id = r.media_id WHERE r.source = 'app' AND m.media_type = ?",
                    [mt],
                    |r| r.get(0),
                )
            };
            (
                rated("anime")?,
                rated("manga")?,
                conn.query_row("SELECT COUNT(*) FROM comparison WHERE result != 'skip'", [], |r| r.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM backlog_comparison WHERE result != 'skip'", [], |r| r.get(0))?,
            )
        };
        let mut calibration: Option<i64> = None;
        for mt in ["anime", "manga"] {
            if let Some(s) = self.calibration_health(mt)?["score"].as_i64() {
                calibration = Some(calibration.map_or(s, |c| c.max(s)));
            }
        }
        let best_streak = crate::daily::streak(&self.daily_answered_days()?, today).best;
        Ok(crate::daily::Counts { rated_anime, rated_manga, duel_picks, backlog_picks, calibration, best_streak })
    }

    /// FR-180: records every badge `counts` meets that wasn't earned yet,
    /// and returns (every earned badge with when, the ids earned just now).
    pub fn achievements_update(&self, counts: &crate::daily::Counts) -> DbResult<(Vec<crate::daily::Earned>, Vec<&'static str>)> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let now = now_iso();
        let mut new = Vec::new();
        for id in crate::daily::met(counts) {
            if tx.execute("INSERT OR IGNORE INTO achievement (id, unlocked_at) VALUES (?, ?)", params![id, now])? == 1 {
                new.push(id);
            }
        }
        let earned = {
            let mut stmt = tx.prepare("SELECT id, unlocked_at FROM achievement ORDER BY unlocked_at, id")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<DbResult<Vec<(String, String)>>>()?
        };
        tx.commit()?;
        Ok((earned, new))
    }

    // ------------------------------------------------- rank your backlog ----

    /// FR-143: this media type's Planning titles, in the order they were added.
    pub fn backlog_titles(&self, media_type: &str) -> DbResult<Vec<Media>> {
        self.select_media("SELECT * FROM media WHERE media_type = ? AND status = 'planning' ORDER BY id", &[&media_type])
    }

    /// FR-145: every backlog answer of this media type, oldest first.
    pub fn backlog_answers(&self, media_type: &str) -> DbResult<Vec<crate::backlog::Answer>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT a_id, b_id, result FROM backlog_comparison WHERE media_type = ? ORDER BY id")?;
        let rows = stmt.query_map([media_type], |r| {
            let result: String = r.get(2)?;
            Ok(crate::backlog::Answer { a: r.get(0)?, b: r.get(1)?, result: crate::backlog::Outcome::parse(&result).unwrap_or(crate::backlog::Outcome::Skip) })
        })?;
        rows.collect()
    }

    /// FR-144: pairs (either way round) answered since `since`, skips included.
    pub fn backlog_recent_pairs(&self, media_type: &str, since: &str) -> DbResult<HashSet<(i64, i64)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT a_id, b_id FROM backlog_comparison WHERE media_type = ? AND created_at >= ?")?;
        let rows = stmt.query_map(params![media_type, since], |r| Ok(crate::backlog::pair_key(r.get(0)?, r.get(1)?)))?;
        rows.collect()
    }

    /// FR-145: one round's answers, in one transaction.
    pub fn record_backlog_answers(&self, media_type: &str, answers: &[crate::backlog::Answer]) -> DbResult<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let now = now_iso();
        for a in answers {
            tx.execute(
                "INSERT INTO backlog_comparison (media_type, a_id, b_id, result, created_at) VALUES (?, ?, ?, ?, ?)",
                params![media_type, a.a, a.b, a.result.as_str(), now],
            )?;
        }
        tx.commit()
    }

    /// FR-148: forgets this media type's backlog answers (Start over).
    pub fn clear_backlog(&self, media_type: &str) -> DbResult<usize> {
        self.conn().execute("DELETE FROM backlog_comparison WHERE media_type = ?", [media_type])
    }

    /// FR-137: every rated title of this media type, with its overall when
    /// first scored (oldest score history snapshot, FR-96) and now.
    pub fn calibration_drift(&self, media_type: &str) -> DbResult<Vec<crate::calibration::Drift>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT m.id, m.title, m.title_english, m.cover_url, r.overall,
                    (SELECT h.overall FROM rating_history h WHERE h.media_id = m.id ORDER BY h.id LIMIT 1),
                    (SELECT COUNT(*) FROM rating_history h WHERE h.media_id = m.id)
             FROM media m JOIN rating r ON r.media_id = m.id
             WHERE m.media_type = ? ORDER BY m.id",
        )?;
        let rows = stmt.query_map([media_type], |r| {
            let current: f64 = r.get(4)?;
            Ok(crate::calibration::Drift {
                media_id: r.get(0)?,
                title: r.get(1)?,
                title_english: r.get(2)?,
                cover_url: r.get(3)?,
                first: r.get::<_, Option<f64>>(5)?.unwrap_or(current),
                current,
                snapshots: r.get(6)?,
            })
        })?;
        rows.collect()
    }

    /// FR-137: calibration health for one media type.
    pub fn calibration_health(&self, media_type: &str) -> DbResult<Value> {
        let c = self.duel_consistency(media_type)?;
        let (agreed, total) = (c["agreed"].as_i64().unwrap_or(0), c["total"].as_i64().unwrap_or(0));
        Ok(crate::calibration::health(agreed, total, &self.calibration_drift(media_type)?))
    }

    /// FR-94: how many answered (not skipped) duels agreed with the scores
    /// at the time, per media type.
    pub fn duel_consistency(&self, media_type: &str) -> DbResult<Value> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT result, a_score, b_score, margin FROM comparison WHERE media_type = ? AND result != 'skip'")?;
        let rows = stmt.query_map([media_type], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, f64>(2)?, r.get::<_, Option<String>>(3)?))
        })?;
        let (mut agreed, mut total) = (0, 0);
        for row in rows {
            let (result, a, b, margin) = row?;
            let margin = margin.as_deref().and_then(crate::duel::Margin::parse).unwrap_or_default();
            if let Some(ok) = crate::duel::Outcome::parse(&result).and_then(|o| crate::duel::agrees(o, margin, a, b)) {
                total += 1;
                agreed += ok as i64;
            }
        }
        Ok(json!({"agreed": agreed, "total": total}))
    }

    /// Year in Review (backlog idea 13) for one calendar year.
    pub fn get_year_review(&self, year: i32, current_year: i32) -> DbResult<Value> {
        let mut rated = self.select_media("SELECT m.* FROM media m JOIN rating r ON r.media_id = m.id", &[])?;
        self.date_pulled_ratings(&mut rated)?;
        Ok(crate::review::build(&rated, year, current_year, self.year_review_risers(year)?))
    }

    /// Seasonal tracker (backlog idea 15): one season's shows, week by week.
    pub fn get_season(&self, season: crate::season::Season, today: chrono::NaiveDate) -> DbResult<Value> {
        let library = self.select_media("SELECT * FROM media WHERE media_type = 'anime'", &[])?;
        let mut history: HashMap<i64, Vec<crate::season::Point>> = HashMap::new();
        {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "SELECT h.media_id, h.changed_at, h.overall FROM rating_history h JOIN media m ON m.id = h.media_id
                 JOIN rating r ON r.media_id = m.id
                 WHERE m.media_type = 'anime' AND m.year = ?1 ORDER BY h.id",
            )?;
            let rows = stmt.query_map([season.year], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
            for row in rows {
                let (id, point) = row?;
                history.entry(id).or_default().push(point);
            }
        }
        Ok(crate::season::build(&library, &history, season, today))
    }

    /// Year in Review and the Anime Wrap: a rating whose latest change came from AniList (a Pull,
    /// or the import that first brought the title in) is dated by when you
    /// finished the title on AniList, since when it was pulled says nothing
    /// about when you rated it. A finish date that is only a year stays one: the
    /// rating counts in that year, in no month. Without a finish date, by
    /// AniList's last update of the entry. Only these in-memory copies change.
    fn date_pulled_ratings(&self, rated: &mut [Media]) -> DbResult<()> {
        let pulled: HashSet<i64> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(
                "WITH RECURSIVE latest (id) AS (
                     SELECT MAX(id) FROM rating_history GROUP BY media_id
                     UNION SELECT h.restored_from FROM latest l JOIN rating_history h ON h.id = l.id WHERE h.restored_from IS NOT NULL)
                 SELECT h.media_id FROM latest l JOIN rating_history h ON h.id = l.id WHERE h.cause = 'pull'",
            )?;
            let ids = stmt.query_map([], |r| r.get(0))?.collect::<DbResult<HashSet<i64>>>()?;
            ids
        };
        for m in rated.iter_mut().filter(|m| pulled.contains(&m.id)) {
            let when = m.dates.completed_at.as_deref().and_then(|d| if d.len() == 4 { Some(d.to_string()) } else { list_date_timestamp(d) }).or_else(|| m.remote_synced_at.clone());
            if let (Some(when), Some(r)) = (when, m.rating.as_mut()) {
                r.updated_at = when;
            }
        }
        Ok(())
    }

    /// Anime Wrap (PRD 4.32) for one calendar year. `group_ids` is the Group
    /// Consensus group as the page keeps it (FR-189); ids that are no longer
    /// visible friends are left out, and with none left there's no friend
    /// card. Stored data only: nothing is fetched from AniList.
    pub fn get_wrap(&self, year: i32, current_month: Option<u32>, group_ids: &[i64]) -> DbResult<Value> {
        let mut rated = self.select_media("SELECT m.* FROM media m JOIN rating r ON r.media_id = m.id", &[])?;
        self.date_pulled_ratings(&mut rated)?;
        let mut ids = Vec::new();
        for &id in group_ids {
            if !ids.contains(&id) && self.get_friend(id)?.is_some() {
                ids.push(id);
            }
        }
        let group = if ids.is_empty() {
            None
        } else {
            let mut friends = Vec::new();
            for &id in &ids {
                if let Some(f) = self.get_friend(id)? {
                    friends.push((f, self.friend_entries(id, "anime")?));
                }
            }
            let yours = self.get_library(Some("anime"), None, "overall")?;
            let year_ids: std::collections::HashSet<i64> = rated
                .iter()
                .filter(|m| m.fields.media_type == "anime")
                .filter(|m| crate::review::counted(m).and_then(|(ts, _)| crate::review::local_year(ts)) == Some(year))
                .map(|m| m.id)
                .collect();
            match self.group_consensus(&ids, "anime")? {
                Some(consensus) => crate::wrap::group_card(&yours, &friends, &consensus, &year_ids),
                None => None,
            }
        };
        Ok(crate::wrap::build(&rated, year, current_month, self.year_review_risers(year)?, group))
    }

    /// The review's "biggest risers": titles whose overall climbed most during
    /// the year, from score history. The year runs from local midnight on
    /// January 1 to the next one, as UTC text like `changed_at`. Titles first
    /// rated during the year have no "before" and so never count as risers.
    fn year_review_risers(&self, year: i32) -> DbResult<Option<Vec<Value>>> {
        let (Some(from), Some(to)) = (crate::review::local_year_start_utc(year), crate::review::local_year_start_utc(year + 1))
        else {
            return Ok(Some(Vec::new()));
        };
        let risers = self
            .score_changes(&from, &to, None)?
            .into_iter()
            .filter(|c| c.delta.is_some_and(|d| d > 0.0))
            .take(crate::review::RISERS_N)
            .map(|c| {
                json!({
                    "media_id": c.media_id, "media_type": c.media_type, "title": c.title,
                    "title_english": c.title_english, "cover_url": c.cover_url,
                    "before": c.before, "your_score": c.after, "delta": c.delta,
                })
            })
            .collect();
        Ok(Some(risers))
    }

    /// FR-60 through FR-63, computed from local rated titles only, plus
    /// FR-94's duel consistency and the Insights batch (ideas 19-23; drop
    /// analysis also reads unrated titles).
    pub fn get_insights(&self) -> DbResult<Value> {
        let rated = self.select_media("SELECT m.* FROM media m JOIN rating r ON r.media_id = m.id", &[])?;
        let all = self.select_media("SELECT * FROM media", &[])?;
        let first_rated = self.first_rated_dates()?;
        Ok(json!({
            "by_genre": insights_by_genre(&rated),
            "top_criterion": {
                "anime": insights_top_criterion(&rated, "anime"),
                "manga": insights_top_criterion(&rated, "manga"),
            },
            "community_divergence": insights_divergence(&rated),
            "distribution": {
                "anime": insights_distribution(&rated, "anime"),
                "manga": insights_distribution(&rated, "manga"),
            },
            "duel_consistency": {
                "anime": self.duel_consistency("anime")?,
                "manga": self.duel_consistency("manga")?,
            },
            "calibration_health": {
                "anime": self.calibration_health("anime")?,
                "manga": self.calibration_health("manga")?,
            },
            // The Insights batch (backlog ideas 19-23), in crate::insights.
            "taste_profile": {
                "anime": crate::insights::taste_profile(&rated, "anime"),
                "manga": crate::insights::taste_profile(&rated, "manga"),
            },
            // What the taste profile says beyond those averages (PRD 4.52).
            "taste_detail": {
                "anime": crate::taste::profile(&rated, "anime"),
                "manga": crate::taste::profile(&rated, "manga"),
            },
            "studio_affinity": crate::insights::studio_affinity(&rated),
            "tag_insights": {
                "anime": crate::insights::tag_insights(&rated, "anime"),
                "manga": crate::insights::tag_insights(&rated, "manga"),
            },
            "drop_analysis": {
                "anime": crate::insights::drop_analysis(&all, "anime"),
                "manga": crate::insights::drop_analysis(&all, "manga"),
            },
            "bias_trends": {
                "anime": crate::insights::bias_trends(&rated, "anime", &first_rated),
                "manga": crate::insights::bias_trends(&rated, "manga", &first_rated),
            },
            // Predicted score (backlog idea 24), in crate::predict.
            "prediction_accuracy": self.prediction_accuracy()?,
        }))
    }

    /// The taste map (PRD 4.52).
    pub fn taste_map(&self, media_type: &str) -> DbResult<Value> {
        Ok(crate::taste::map(&self.select_media("SELECT * FROM media", &[])?, media_type))
    }

    /// Idea 23: when each title was first rated, from its oldest score
    /// history snapshot (backlog idea 4). Ratings older than the history
    /// table have a 'baseline' snapshot dated by their own updated_at.
    fn first_rated_dates(&self) -> DbResult<HashMap<i64, String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT media_id, MIN(changed_at) FROM rating_history GROUP BY media_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        rows.collect()
    }
}

#[derive(Debug)]
pub enum AnchorError {
    InvalidCriterion(String),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for AnchorError {
    fn from(e: rusqlite::Error) -> Self {
        AnchorError::Db(e)
    }
}

/// Backlog idea 36: starting a title (Watching/Reading) stamps today as its
/// start date and finishing it (Completed) as its finish date, each only
/// when it has none yet, as AniList's own site does. Starting a rewatch
/// (Rewatching/Rereading) opens the next rewatch in the log, dated today.
fn stamp_status_dates(conn: &Connection, media_id: i64, status: &str) -> DbResult<()> {
    let today = today();
    match status {
        "watching" | "reading" => {
            conn.execute("UPDATE media SET started_at = COALESCE(started_at, ?) WHERE id = ?", params![today, media_id])?;
        }
        "completed" => {
            conn.execute("UPDATE media SET completed_at = COALESCE(completed_at, ?) WHERE id = ?", params![today, media_id])?;
        }
        "rewatching" | "rereading" => {
            conn.execute(
                "INSERT INTO rewatch (media_id, number, started_at) SELECT id, repeat_count + 1, ?1 FROM media WHERE id = ?2
                 ON CONFLICT(media_id, number) DO UPDATE SET started_at = COALESCE(started_at, excluded.started_at)",
                params![today, media_id],
            )?;
        }
        _ => {}
    }
    Ok(())
}

/// Backlog idea 36: the rewatch log only holds rewatches that happened (up
/// to the rewatch count) and the one under way. Lowering the count, or
/// leaving Rewatching before it's done, drops the dates past that.
pub(crate) fn prune_rewatches(conn: &Connection, media_id: i64) -> DbResult<()> {
    conn.execute(
        "DELETE FROM rewatch WHERE media_id = ?1 AND number > (
             SELECT repeat_count + CASE WHEN status IN ('rewatching', 'rereading') THEN 1 ELSE 0 END FROM media WHERE id = ?1)",
        [media_id],
    )?;
    Ok(())
}

/// Brings any library (new, old, or just restored from an older backup) up
/// to `SCHEMA_VERSION`. Every step is idempotent.
fn migrate(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(SCHEMA)?;
    migrate_existing_media_columns(conn)?;
    migrate_rating_source(conn)?;
    migrate_friend_table(conn)?;
    migrate_comparison_margin(conn)?;
    migrate_criteria_conflict(conn)?;
    let account = sync_account(conn)?;
    let unclaimed = add_account_columns(conn)?;
    seed_rating_history(conn)?;
    adopt_account(conn)?;
    if unclaimed {
        // Scores from before this was kept: the account the library synced
        // with until now is as close as can be known.
        conn.execute(&format!("UPDATE rating_history SET account = COALESCE(?, {OWN}) WHERE account IS NULL"), [account])?;
    }
    edits::prune(conn)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version < SCHEMA_VERSION {
        conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
    }
    Ok(())
}

/// SQL for the AniList user the library syncs with, NULL when it has never been
/// known. A score snapshot or a change made (`edits`) keeps it as `account`,
/// and only goes back for the same one: compare with IS. It stays after logging
/// out, so what's changed until the next sign-in belongs to the last account.
pub(crate) const OWN: &str = "(SELECT anilist_user_id FROM sync_account WHERE id = 1)";

fn sync_account(conn: &Connection) -> DbResult<Option<i64>> {
    conn.query_row("SELECT anilist_user_id FROM sync_account WHERE id = 1", [], |r| r.get(0)).optional()
}

/// The library now syncs with another AniList account. Everything known
/// about the last one's list is forgotten, so each title is compared with the
/// new list as if for the first time: whatever differs is a conflict for the
/// user, and neither side is overwritten unseen. Pushes queued for the last
/// account are dropped, never sent to this one; the edits stay in the library.
fn switch_account(conn: &Connection, anilist_user_id: i64) -> DbResult<()> {
    conn.execute(
        "UPDATE media SET last_synced_at = NULL, remote_synced_at = NULL, anilist_list_entry_id = NULL,
            pending_conflict = 0, push_rejected = NULL, notes_synced = NULL, notes_conflict = NULL",
        [],
    )?;
    conn.execute("DELETE FROM criteria_synced", [])?;
    conn.execute("DELETE FROM criteria_conflict", [])?;
    conn.execute("DELETE FROM rating_cleared", [])?;
    conn.execute("DELETE FROM score_check", [])?;
    let dropped = conn.execute("DELETE FROM push_queue", [])?;
    conn.execute(
        "INSERT INTO sync_account (id, anilist_user_id) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE SET anilist_user_id = ?1",
        [anilist_user_id],
    )?;
    log::info!("signed in to a different AniList account: sync state reset, {dropped} queued push(es) dropped");
    Ok(())
}

/// A library from before `sync_account` that's signed in has synced with that
/// account. One that remembers another (switched in an older version of the
/// app, which didn't keep track) is reset now.
fn adopt_account(conn: &Connection) -> DbResult<()> {
    let signed_in: Option<i64> =
        conn.query_row("SELECT anilist_user_id FROM anilist_auth WHERE id = 1", [], |r| r.get(0)).optional()?.flatten();
    let Some(user) = signed_in else { return Ok(()) };
    match sync_account(conn)? {
        None => {
            conn.execute("INSERT INTO sync_account (id, anilist_user_id) VALUES (1, ?)", [user])?;
        }
        Some(last) if last != user => {
            let tx = conn.unchecked_transaction()?;
            switch_account(&tx, user)?;
            tx.commit()?;
        }
        _ => {}
    }
    Ok(())
}

/// Whose a score snapshot is. True when it wasn't kept until now.
fn add_account_columns(conn: &Connection) -> DbResult<bool> {
    let mut added = false;
    for table in ["edit", "rating_history"] {
        let has: bool = conn.query_row("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = 'account'", [table], |r| r.get(0))?;
        if !has {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN account INTEGER"))?;
            log::info!("migrated: added {table}.account");
            added = table == "rating_history";
        }
    }
    Ok(added)
}

/// CREATE TABLE IF NOT EXISTS is a no-op on an existing table, so an older
/// library.db gets these columns added here, idempotently.
fn migrate_existing_media_columns(conn: &Connection) -> DbResult<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(media)")?;
    let cols: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>("name"))?
        .collect::<DbResult<_>>()?;
    for col in ["updated_at", "last_synced_at", "remote_synced_at", "push_rejected"] {
        if !cols.contains(col) {
            conn.execute_batch(&format!("ALTER TABLE media ADD COLUMN {col} TEXT"))?;
            log::info!("migrated: added media.{col}");
        }
    }
    if !cols.contains("pending_conflict") {
        conn.execute_batch("ALTER TABLE media ADD COLUMN pending_conflict INTEGER NOT NULL DEFAULT 0")?;
        log::info!("migrated: added media.pending_conflict");
    }
    // FR-77's tie-break; NULL until the next Pull.
    if !cols.contains("popularity") {
        conn.execute_batch("ALTER TABLE media ADD COLUMN popularity INTEGER")?;
        log::info!("migrated: added media.popularity");
    }
    // Backlog idea 36: dates start unknown and are filled in from AniList
    // by the next Pull or push lookup (dates_synced).
    for col in ["started_at", "completed_at"] {
        if !cols.contains(col) {
            conn.execute_batch(&format!("ALTER TABLE media ADD COLUMN {col} TEXT"))?;
            log::info!("migrated: added media.{col}");
        }
    }
    if !cols.contains("dates_synced") {
        conn.execute_batch("ALTER TABLE media ADD COLUMN dates_synced INTEGER NOT NULL DEFAULT 0")?;
        log::info!("migrated: added media.dates_synced");
    }
    // Backlog idea 35: notes start empty and never compared (notes_synced
    // NULL), so AniList's come in before anything here is sent.
    if !cols.contains("notes") {
        conn.execute_batch("ALTER TABLE media ADD COLUMN notes TEXT NOT NULL DEFAULT ''")?;
        log::info!("migrated: added media.notes");
    }
    for col in ["notes_synced", "notes_conflict"] {
        if !cols.contains(col) {
            conn.execute_batch(&format!("ALTER TABLE media ADD COLUMN {col} TEXT"))?;
            log::info!("migrated: added media.{col}");
        }
    }
    // PRD 4.63. Until now only the last change of any kind was kept: AniList's
    // time for one that's been synced, since a Pull dates it by the Pull.
    if !cols.contains("active_at") {
        conn.execute_batch(
            "ALTER TABLE media ADD COLUMN active_at TEXT;
             UPDATE media SET active_at = CASE WHEN remote_synced_at IS NOT NULL AND (updated_at IS NULL OR updated_at <= last_synced_at)
                 THEN remote_synced_at ELSE updated_at END",
        )?;
        log::info!("migrated: added media.active_at");
    }
    for (table, col) in [("media", "kept_at"), ("airing", "ended_on"), ("edit_title", "active_before")] {
        let has: bool = conn.query_row("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?", [table, col], |r| r.get(0))?;
        if !has {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} TEXT"))?;
            log::info!("migrated: added {table}.{col}");
        }
    }
    Ok(())
}

/// PRD §5: a `friend` table from before FR-79 (no `source`) gains the new
/// columns without any existing value changing. The rename is schema-only,
/// and the UPDATE only fills the new `fetched_at`. One from before the queue
/// remembered its skips (no `retry_at`) just gains that column.
fn migrate_friend_table(conn: &Connection) -> DbResult<()> {
    let has = |col: &str| conn.query_row("SELECT COUNT(*) FROM pragma_table_info('friend') WHERE name = ?", [col], |r| r.get::<_, bool>(0));
    if !has("source")? {
        migrate_friend_table_v1(conn)?;
    }
    if !has("retry_at")? {
        conn.execute_batch("ALTER TABLE friend ADD COLUMN retry_at TEXT")?;
        log::info!("migrated: added friend.retry_at");
    }
    let entry_has = |col: &str| conn.query_row("SELECT COUNT(*) FROM pragma_table_info('friend_entry') WHERE name = ?", [col], |r| r.get::<_, bool>(0));
    for col in ["popularity", "progress"] {
        if !entry_has(col)? {
            conn.execute_batch(&format!("ALTER TABLE friend_entry ADD COLUMN {col} INTEGER"))?;
            log::info!("migrated: added friend_entry.{col}");
        }
    }
    // Criteria vs. friends: NULL until that friend's next list fetch.
    if !entry_has("criteria")? {
        conn.execute_batch("ALTER TABLE friend_entry ADD COLUMN criteria TEXT")?;
        log::info!("migrated: added friend_entry.criteria");
    }
    Ok(())
}

/// A question from before AniList's overall was kept has none until the next
/// Pull, which finds every open one again.
fn migrate_criteria_conflict(conn: &Connection) -> DbResult<()> {
    let has = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('criteria_conflict') WHERE name = 'overall'", [], |r| r.get::<_, bool>(0))?;
    if !has {
        conn.execute_batch("ALTER TABLE criteria_conflict ADD COLUMN overall REAL")?;
        log::info!("migrated: added criteria_conflict.overall");
    }
    Ok(())
}

/// FR-95: a `comparison` table from before margins gains the column. Older
/// answers keep NULL, read as "slightly", which is what they meant.
fn migrate_comparison_margin(conn: &Connection) -> DbResult<()> {
    let has = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('comparison') WHERE name = 'margin'", [], |r| r.get::<_, bool>(0))?;
    if !has {
        conn.execute_batch("ALTER TABLE comparison ADD COLUMN margin TEXT CHECK (margin IN ('slightly','clearly','way'))")?;
        log::info!("migrated: added comparison.margin");
    }
    Ok(())
}

/// PRD §5: `rating.source` is added, and existing ratings are classified once
/// by rule: all active criteria equal (how Pull seeds them) means 'anilist',
/// anything else 'app'. A NULL animation never compares equal, so 'app'. Only
/// the new column is written.
fn migrate_rating_source(conn: &Connection) -> DbResult<()> {
    let has: bool = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('rating') WHERE name = 'source'", [], |r| r.get(0))?;
    if has {
        return Ok(());
    }
    conn.execute_batch(
        "BEGIN;
         ALTER TABLE rating ADD COLUMN source TEXT NOT NULL DEFAULT 'app' CHECK (source IN ('app','anilist'));
         UPDATE rating SET source = 'anilist' WHERE media_id IN (
             SELECT r.media_id FROM rating r JOIN media m ON m.id = r.media_id
             WHERE r.story = r.characters AND r.characters = r.animation AND r.animation = r.enjoyment
               AND (m.media_type = 'manga' OR r.audio = r.story));
         COMMIT;",
    )?;
    log::info!("migrated: added rating.source (uniform criteria classified as 'anilist')");
    Ok(())
}

fn migrate_friend_table_v1(conn: &Connection) -> DbResult<()> {
    conn.execute_batch(
        "BEGIN;
         ALTER TABLE friend RENAME COLUMN fetched_at TO added_at;
         ALTER TABLE friend ADD COLUMN source TEXT NOT NULL DEFAULT 'manual' CHECK (source IN ('anilist','manual'));
         ALTER TABLE friend ADD COLUMN fetched_at TEXT;
         ALTER TABLE friend ADD COLUMN private_at TEXT;
         ALTER TABLE friend ADD COLUMN hidden INTEGER NOT NULL DEFAULT 0;
         UPDATE friend SET fetched_at = added_at;
         COMMIT;",
    )?;
    log::info!("migrated: friend gained added_at/source/fetched_at/private_at/hidden");
    Ok(())
}

fn sort_by_rating(results: &mut [Media], sort: &str) {
    let key = if ["story", "characters", "animation", "audio", "enjoyment"].contains(&sort) {
        sort
    } else {
        "overall"
    };
    let value = |m: &Media| m.rating.as_ref().and_then(|r| r.criterion(key)).unwrap_or(0.0);
    // Stable, descending: equal scores keep insertion order (same as Python).
    results.sort_by(|a, b| value(b).total_cmp(&value(a)));
}

fn overall_of(m: &Media) -> f64 {
    m.rating.as_ref().map(|r| r.overall).unwrap_or(0.0)
}

fn insights_by_genre(rated: &[Media]) -> Vec<Value> {
    // (genre, media_type) are separate groups: FR-60 never blends them.
    let mut order: Vec<(String, String)> = Vec::new();
    let mut groups: HashMap<(String, String), Vec<f64>> = HashMap::new();
    for r in rated {
        for genre in &r.fields.genres {
            let key = (genre.clone(), r.fields.media_type.clone());
            groups
                .entry(key.clone())
                .or_insert_with(|| {
                    order.push(key);
                    Vec::new()
                })
                .push(overall_of(r));
        }
    }
    order
        .into_iter()
        .map(|key| {
            let scores = &groups[&key];
            json!({
                "genre": key.0, "media_type": key.1,
                "avg_overall": scores.iter().sum::<f64>() / scores.len() as f64,
                "count": scores.len(),
            })
        })
        .collect()
}

fn insights_top_criterion(rated: &[Media], media_type: &str) -> Value {
    // Audio is simply absent from manga's criteria, never averaged as zero.
    let subset: Vec<&Media> = rated.iter().filter(|r| r.fields.media_type == media_type).collect();
    if subset.is_empty() {
        return Value::Null;
    }
    let mut best: Option<(&str, f64)> = None;
    for c in criteria_for(media_type) {
        let avg = subset
            .iter()
            .map(|r| r.rating.as_ref().and_then(|x| x.criterion(c)).unwrap_or(0.0))
            .sum::<f64>()
            / subset.len() as f64;
        // First maximum wins on ties, like Python's max().
        if best.is_none_or(|(_, b)| avg > b) {
            best = Some((c, avg));
        }
    }
    let (criterion, avg_score) = best.expect("criteria list is non-empty");
    json!({"criterion": criterion, "avg_score": avg_score})
}

/// Over everything, and per media type for the Stats page (FR-217).
fn insights_divergence(rated: &[Media]) -> Value {
    let mut out = divergence_of(rated.iter());
    for mt in ["anime", "manga"] {
        out["by_type"][mt] = divergence_of(rated.iter().filter(|r| r.fields.media_type == mt));
    }
    out
}

fn divergence_of<'a>(rated: impl Iterator<Item = &'a Media>) -> Value {
    let entries: Vec<(f64, Value)> = rated
        .filter_map(|r| {
            let avg = r.fields.avg_score?;
            let yours = overall_of(r);
            let delta = yours - avg;
            Some((
                delta,
                json!({
                    "media_id": r.id, "title": r.fields.title, "title_english": r.fields.title_english,
                    "your_score": yours, "avg_score": avg, "delta": delta,
                }),
            ))
        })
        .collect();
    let avg_divergence = if entries.is_empty() {
        0.0
    } else {
        entries.iter().map(|e| e.0).sum::<f64>() / entries.len() as f64
    };
    let mut above = entries.clone();
    above.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut below = entries;
    below.sort_by(|a, b| a.0.total_cmp(&b.0));
    let top5 = |v: Vec<(f64, Value)>| v.into_iter().take(5).map(|e| e.1).collect::<Vec<_>>();
    json!({"avg_divergence": avg_divergence, "most_above": top5(above), "most_below": top5(below)})
}

/// Visible friends only; callers add `AND ...` / `ORDER BY`.
const FRIEND_SELECT: &str = "SELECT f.anilist_user_id, f.name, f.avatar_url, f.source,
    CASE WHEN f.private_at IS NOT NULL THEN 'private' WHEN f.fetched_at IS NOT NULL THEN 'fetched' ELSE 'pending' END,
    f.fetched_at,
    (SELECT COUNT(*) FROM friend_entry e WHERE e.friend_id = f.anilist_user_id AND e.media_type = 'anime'),
    (SELECT COUNT(*) FROM friend_entry e WHERE e.friend_id = f.anilist_user_id AND e.media_type = 'manga')
    FROM friend f WHERE f.hidden = 0";

fn row_to_friend(r: &Row) -> DbResult<Friend> {
    Ok(Friend {
        anilist_user_id: r.get(0)?,
        name: r.get(1)?,
        avatar_url: r.get(2)?,
        source: r.get(3)?,
        list_status: r.get(4)?,
        fetched_at: r.get(5)?,
        anime_count: r.get(6)?,
        manga_count: r.get(7)?,
    })
}

/// Replaces a friend's stored entries, inside the caller's transaction.
fn write_friend_entries(tx: &rusqlite::Transaction, list: &FriendList) -> DbResult<()> {
    tx.execute("DELETE FROM friend_entry WHERE friend_id = ?", [list.anilist_user_id])?;
    let mut stmt = tx.prepare(
        "INSERT INTO friend_entry (friend_id, anilist_id, media_type, status, score, title, title_english, cover_url, genres, popularity, progress, criteria)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    for e in &list.entries {
        let genres = serde_json::to_string(&e.genres).unwrap_or_else(|_| "[]".into());
        let criteria = e.criteria.as_ref().and_then(|c| serde_json::to_string(c).ok());
        stmt.execute(params![
            list.anilist_user_id, e.anilist_id, e.media_type, e.status, e.score,
            e.title, e.title_english, e.cover_url, genres, e.popularity, e.progress, criteria,
        ])?;
    }
    Ok(())
}

/// FR-80/FR-81: a stored friend list older than this is fetched again.
const FRIEND_LIST_MAX_AGE_HOURS: i64 = 24;
/// FR-73/FR-80: how long a private friend's list is left alone.
const PRIVATE_RETRY_DAYS: i64 = 7;
/// FR-80: how long a friend whose fetch failed is left alone.
const FAILED_FETCH_SKIP_HOURS: i64 = 1;

/// FR-80/FR-81: never fetched, or fetched more than 24 hours ago.
pub fn friend_list_is_stale(fetched_at: Option<&str>) -> bool {
    let cutoff = Utc::now() - Duration::hours(FRIEND_LIST_MAX_AGE_HOURS);
    fetched_at.and_then(|t| DateTime::parse_from_rfc3339(t).ok()).is_none_or(|t| t < cutoff)
}

/// FR-77: statuses that mean you've finished a title at least once.
pub const FINISHED: [&str; 3] = ["completed", "rewatching", "rereading"];
/// FR-77: "rated highly".
pub const HIGHLY_RATED: f64 = 8.0;
/// FR-75: every gap at most this, and the two of you rarely disagree.
const CLOSE_GAP: f64 = 0.5;
/// FR-74: under this many shared titles a taste match is noise, so it's hidden.
pub const MIN_OVERLAP_FOR_MATCH: usize = 5;

/// A title both of you rated.
struct SharedTitle {
    anilist_id: i64,
    yours: f64,
    theirs: f64,
    row: Value,
}

impl SharedTitle {
    fn gap(&self) -> f64 {
        round1(self.yours - self.theirs).abs()
    }

    fn mean(&self) -> f64 {
        (self.yours + self.theirs) / 2.0
    }
}

/// FR-82: whether your rating has real category scores behind it.
fn rated_in_app(m: &Media) -> bool {
    m.rating.as_ref().is_some_and(|r| r.source == "app")
}

/// FR-82: your criteria under the rating table's names (manga's Art is
/// `animation`, and manga has no audio); None for a rating seeded from AniList.
fn your_criteria(m: &Media) -> Value {
    let Some(r) = m.rating.as_ref().filter(|_| rated_in_app(m)) else { return Value::Null };
    let mut c = json!({"story": r.story, "characters": r.characters, "animation": r.animation, "enjoyment": r.enjoyment});
    if m.fields.media_type == "anime" {
        c["audio"] = json!(r.audio);
    }
    c
}

/// FR-74 through FR-78, pure logic. `yours` and `theirs` are already one
/// media type: titles match on anilist_id only, never across anime/manga.
pub fn compare_lists(yours: &[Media], theirs: &[FriendEntry]) -> Value {
    // FR-72: your side is your local overall, on the same 1.0-10.0 scale.
    let your_score = |m: &Media| m.rating.as_ref().map(|r| r.overall.clamp(1.0, 10.0));
    let your_by_id: HashMap<i64, &Media> = yours.iter().map(|m| (m.fields.anilist_id, m)).collect();
    let their_by_id: HashMap<i64, &FriendEntry> = theirs.iter().map(|e| (e.anilist_id, e)).collect();

    let mut shared: Vec<SharedTitle> = yours
        .iter()
        .filter_map(|m| {
            let mine = your_score(m)?;
            let t = their_by_id.get(&m.fields.anilist_id)?;
            let other = t.score?;
            Some(SharedTitle {
                anilist_id: m.fields.anilist_id,
                yours: mine,
                theirs: other,
                row: json!({
                    "anilist_id": m.fields.anilist_id, "media_id": m.id, "media_type": m.fields.media_type,
                    "title": m.fields.title, "title_english": m.fields.title_english,
                    "cover_url": m.fields.cover_url.as_ref().or(t.cover_url.as_ref()),
                    "your_score": mine, "their_score": other, "delta": round1(mine - other),
                    "rated_in_app": rated_in_app(m), "your_criteria": your_criteria(m),
                    "their_criteria": t.criteria, "their_status": t.status, "their_progress": t.progress,
                }),
            })
        })
        .collect();
    shared.sort_by(|a, b| b.yours.total_cmp(&a.yours).then(a.anilist_id.cmp(&b.anilist_id)));

    let n = shared.len();
    let taste_match = (n >= MIN_OVERLAP_FOR_MATCH).then(|| {
        let mean_gap = shared.iter().map(SharedTitle::gap).sum::<f64>() / n as f64;
        (100.0 * (1.0 - mean_gap / 9.0)).round() as i64
    });
    let skew = (n > 0).then(|| shared.iter().map(|s| s.yours - s.theirs).sum::<f64>() / n as f64);

    // FR-75: the 5 biggest gaps however small; ties go to the title you both
    // liked more.
    let mut order: Vec<&SharedTitle> = shared.iter().collect();
    order.sort_by(|a, b| b.gap().total_cmp(&a.gap()).then(b.mean().total_cmp(&a.mean())).then(a.anilist_id.cmp(&b.anilist_id)));
    let disagreements: Vec<&SharedTitle> = order.iter().copied().take(5).collect();
    let rarely_disagree = n > 0 && shared.iter().all(|s| s.gap() <= CLOSE_GAP);
    let mut rest: Vec<&SharedTitle> = order.into_iter().filter(|s| !disagreements.iter().any(|d| d.anilist_id == s.anilist_id)).collect();
    rest.sort_by(|a, b| a.gap().total_cmp(&b.gap()).then(b.mean().total_cmp(&a.mean())).then(a.anilist_id.cmp(&b.anilist_id)));
    let rows = |v: Vec<&SharedTitle>| v.into_iter().map(|s| s.row.clone()).collect::<Vec<_>>();

    let mut they_completed: Vec<(f64, Option<i64>, i64, Value)> = theirs
        .iter()
        .filter_map(|e| {
            let score = e.score.filter(|s| *s >= HIGHLY_RATED)?;
            let your_status = your_by_id.get(&e.anilist_id).map(|m| m.status.as_str());
            if !FINISHED.contains(&e.status.as_str()) || your_status.is_some_and(|s| s != "planning") {
                return None;
            }
            Some((score, e.popularity, e.anilist_id, json!({
                "anilist_id": e.anilist_id, "media_type": e.media_type, "title": e.title,
                "title_english": e.title_english, "cover_url": e.cover_url,
                "their_score": score, "your_status": your_status,
            })))
        })
        .collect();
    let mut you_completed: Vec<(f64, Option<i64>, i64, Value)> = yours
        .iter()
        .filter_map(|m| {
            let score = your_score(m).filter(|s| *s >= HIGHLY_RATED)?;
            let their_status = their_by_id.get(&m.fields.anilist_id).map(|e| e.status.as_str());
            if !FINISHED.contains(&m.status.as_str()) || their_status.is_some_and(|s| s != "planning") {
                return None;
            }
            Some((score, m.fields.popularity, m.fields.anilist_id, json!({
                "anilist_id": m.fields.anilist_id, "media_id": m.id, "media_type": m.fields.media_type,
                "title": m.fields.title, "title_english": m.fields.title_english, "cover_url": m.fields.cover_url,
                "your_score": score, "their_status": their_status,
            })))
        })
        .collect();
    // FR-77: that person's score, then the more popular title (unknown
    // counts as least popular), then id.
    let best_first = |v: &mut Vec<(f64, Option<i64>, i64, Value)>| {
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
        v.drain(..).map(|x| x.3).collect::<Vec<_>>()
    };

    json!({
        "overlap": n,
        "taste_match": taste_match,
        "skew": skew,
        "rarely_disagree": rarely_disagree,
        "disagreements": rows(disagreements),
        "agreements": rows(rest.into_iter().take(5).collect()),
        "shared": shared.iter().map(|s| s.row.clone()).collect::<Vec<_>>(),
        "they_completed": best_first(&mut they_completed),
        "you_completed": best_first(&mut you_completed),
        "genres": compare_genres(
            yours.iter().filter_map(|m| Some((&m.fields.genres, your_score(m)?))),
            theirs.iter().filter_map(|e| Some((&e.genres, e.score?))),
        ),
    })
}

/// (yours, theirs, your title, their entry) for one title both of you
/// scored on one criterion.
type CriterionPair<'a> = (f64, f64, &'a Media, &'a FriendEntry);

/// Criteria vs. friends: for each criterion of this media type, the titles
/// where you have real criteria (rated in the app, FR-82) and they gave that
/// category an advanced score on AniList. Per criterion: how many, both
/// averages, skew (yours − theirs), a match by FR-74's formula once there
/// are 5, and the single biggest gap (ties to the title you both liked
/// more, then id). `closest` / `furthest` name the criteria with the highest
/// and lowest match. `friend_scores_criteria` says whether any entry of
/// theirs in this media type carries advanced scores at all.
pub fn compare_criteria(media_type: &str, yours: &[Media], theirs: &[FriendEntry]) -> Value {
    let their_by_id: HashMap<i64, &FriendEntry> = theirs.iter().map(|e| (e.anilist_id, e)).collect();
    let mut rows = Vec::new();
    for key in criteria_for(media_type) {
        let mut pairs: Vec<CriterionPair> = yours
            .iter()
            .filter(|m| rated_in_app(m))
            .filter_map(|m| {
                let mine = m.rating.as_ref()?.criterion(key)?;
                let t = their_by_id.get(&m.fields.anilist_id)?;
                let other = *t.criteria.as_ref()?.get(*key)?;
                Some((mine, other, m, *t))
            })
            .collect();
        pairs.sort_by_key(|p| p.2.fields.anilist_id);
        let n = pairs.len();
        let gap = |p: &CriterionPair| round1(p.0 - p.1).abs();
        let avg = |f: &dyn Fn(&CriterionPair) -> f64| (n > 0).then(|| round1(pairs.iter().map(f).sum::<f64>() / n as f64));
        let matched = (n >= MIN_OVERLAP_FOR_MATCH).then(|| {
            let mean_gap = pairs.iter().map(gap).sum::<f64>() / n as f64;
            (100.0 * (1.0 - mean_gap / 9.0)).round() as i64
        });
        let biggest = pairs
            .iter()
            .max_by(|a, b| gap(a).total_cmp(&gap(b)).then((a.0 + a.1).total_cmp(&(b.0 + b.1))).then(b.2.fields.anilist_id.cmp(&a.2.fields.anilist_id)))
            .filter(|p| gap(p) > 0.0)
            .map(|(mine, other, m, t)| json!({
                "anilist_id": m.fields.anilist_id, "media_id": m.id,
                "title": m.fields.title, "title_english": m.fields.title_english,
                "cover_url": m.fields.cover_url.as_ref().or(t.cover_url.as_ref()),
                "yours": mine, "theirs": other, "delta": round1(mine - other),
            }));
        rows.push(json!({
            "key": key, "shared": n,
            "your_avg": avg(&|p| p.0), "their_avg": avg(&|p| p.1),
            "skew": avg(&|p| p.0 - p.1),
            "match": matched, "biggest": biggest,
        }));
    }
    let ranked: Vec<(&str, i64)> = rows.iter().filter_map(|r| Some((r["key"].as_str()?, r["match"].as_i64()?))).collect();
    // Ties go to the criterion that comes first in the stepper's order.
    let closest = ranked.iter().fold(None, |best: Option<(&str, i64)>, &(k, m)| match best { Some((_, b)) if b >= m => best, _ => Some((k, m)) });
    let furthest = ranked.iter().fold(None, |best: Option<(&str, i64)>, &(k, m)| match best { Some((_, b)) if b <= m => best, _ => Some((k, m)) });
    let distinct = ranked.len() >= 2 && closest.map(|c| c.1) != furthest.map(|f| f.1);
    json!({
        "friend_scores_criteria": theirs.iter().any(|e| e.criteria.is_some()),
        "rows": rows,
        "closest": closest.filter(|_| distinct).map(|c| c.0),
        "furthest": furthest.filter(|_| distinct).map(|f| f.0),
    })
}

/// FR-78: each side's average over its own rated titles, per genre, busiest
/// genres first.
fn compare_genres<'a>(
    yours: impl Iterator<Item = (&'a Vec<String>, f64)>,
    theirs: impl Iterator<Item = (&'a Vec<String>, f64)>,
) -> Vec<Value> {
    // genre -> [(sum, count) for you, (sum, count) for them]
    let mut totals: HashMap<&str, [(f64, i64); 2]> = HashMap::new();
    for (side, titles) in [(0, yours.collect::<Vec<_>>()), (1, theirs.collect())] {
        for (genres, score) in titles {
            for g in genres {
                let t = &mut totals.entry(g.as_str()).or_default()[side];
                t.0 += score;
                t.1 += 1;
            }
        }
    }
    let mut rows: Vec<(&str, [(f64, i64); 2])> = totals.into_iter().collect();
    rows.sort_by(|a, b| (b.1[0].1 + b.1[1].1).cmp(&(a.1[0].1 + a.1[1].1)).then(a.0.cmp(b.0)));
    let avg = |(sum, count): (f64, i64)| (count > 0).then(|| sum / count as f64);
    rows.into_iter()
        .map(|(genre, [y, t])| json!({"genre": genre, "your_avg": avg(y), "your_count": y.1, "their_avg": avg(t), "their_count": t.1}))
        .collect()
}

fn insights_distribution(rated: &[Media], media_type: &str) -> Vec<Value> {
    // 18 buckets, 0.5 wide, [1.0, 10.0]: real interval bucketing.
    let mut counts = [0usize; 18];
    for r in rated.iter().filter(|r| r.fields.media_type == media_type) {
        let idx = ((overall_of(r) - 1.0) / 0.5).trunc() as i64;
        counts[idx.clamp(0, 17) as usize] += 1;
    }
    (0..18)
        .map(|i| json!({"bucket": 1.0 + 0.5 * i as f64, "count": counts[i]}))
        .collect()
}

// --------------------------------------------------------- score history ----

/// What wrote a score-history snapshot. Stored as `as_str()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryCause {
    /// A rating that existed before score history did.
    Baseline,
    /// The rating stepper (also Rate Series).
    Rating,
    /// This or That's accepted suggestions.
    Duel,
    /// AniList's score or advanced scores, taken by a Pull or an import.
    Pull,
    /// The user picked AniList's side of a sync or criteria conflict.
    Conflict,
    /// Undo, or a restore to an earlier snapshot.
    Undo,
    /// Drag to reorder's applied suggestions (FR-124).
    Reorder,
}

impl HistoryCause {
    pub fn as_str(self) -> &'static str {
        match self {
            HistoryCause::Baseline => "baseline",
            HistoryCause::Rating => "rating",
            HistoryCause::Duel => "duel",
            HistoryCause::Pull => "pull",
            HistoryCause::Conflict => "conflict",
            HistoryCause::Undo => "undo",
            HistoryCause::Reorder => "reorder",
        }
    }
}

/// One criterion that moved between two snapshots ("overall" included).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HistoryChange {
    pub criterion: String,
    pub from: f64,
    pub to: f64,
}

/// One snapshot of a title's rating, as GET /media/{id}/rating/history
/// returns it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HistoryEntry {
    pub id: i64,
    pub story: f64,
    pub characters: f64,
    pub animation: Option<f64>,
    pub audio: f64,
    pub enjoyment: f64,
    pub overall: f64,
    /// The rating's source at that moment ('app' or 'anilist', see Rating).
    pub source: String,
    /// HistoryCause::as_str().
    pub cause: String,
    pub repeat_count: i64,
    /// For an undo or restore: the snapshot it went back to.
    pub restored_from: Option<i64>,
    pub changed_at: String,
    /// True for the title's first snapshot (nothing before it to compare).
    pub first: bool,
    /// What moved since the snapshot before this one, in criteria order with
    /// overall last. Empty for the first snapshot.
    pub changes: Vec<HistoryChange>,
    /// The rewatch count went up since the snapshot before this one.
    pub after_rewatch: bool,
}

/// A title waiting to be re-rated after a rewatch (Db::rerate_due).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RerateDue {
    pub id: i64,
    /// The rewatch count now.
    pub repeat_count: i64,
    /// The rewatch count when the rating last changed.
    pub rated_repeat_count: i64,
}

/// A title's overall over a window (Db::score_changes).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ScoreChange {
    pub media_id: i64,
    pub title: Option<String>,
    pub title_english: Option<String>,
    pub media_type: String,
    pub cover_url: Option<String>,
    /// The overall just before the window; None if first rated inside it.
    pub before: Option<f64>,
    /// The latest overall inside the window.
    pub after: f64,
    /// after - before, to one decimal; None when `before` is.
    pub delta: Option<f64>,
    /// How many recorded changes fell inside the window.
    pub changes: i64,
    pub first_changed_at: String,
    pub last_changed_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RestoreOutcome {
    NoMedia,
    /// No such snapshot for this title, or (undo) nothing before the latest.
    NoSnapshot,
    /// The rating already has those values; nothing was written.
    Unchanged(Rating),
    Restored(Rating),
}

struct Snapshot {
    id: i64,
    story: f64,
    characters: f64,
    animation: Option<f64>,
    audio: f64,
    enjoyment: f64,
    overall: f64,
    source: String,
    cause: String,
    repeat_count: i64,
    restored_from: Option<i64>,
    changed_at: String,
}

fn row_to_snapshot(row: &Row) -> DbResult<Snapshot> {
    Ok(Snapshot {
        id: row.get("id")?,
        story: row.get("story")?,
        characters: row.get("characters")?,
        animation: row.get("animation")?,
        audio: row.get("audio")?,
        enjoyment: row.get("enjoyment")?,
        overall: row.get("overall")?,
        source: row.get("source")?,
        cause: row.get("cause")?,
        repeat_count: row.get("repeat_count")?,
        restored_from: row.get("restored_from")?,
        changed_at: row.get("changed_at")?,
    })
}

fn same_value(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

impl Snapshot {
    fn value(&self, name: &str) -> Option<f64> {
        match name {
            "story" => Some(self.story),
            "characters" => Some(self.characters),
            "animation" => self.animation,
            "audio" => Some(self.audio),
            "enjoyment" => Some(self.enjoyment),
            "overall" => Some(self.overall),
            _ => None,
        }
    }

    fn same_as(&self, r: &Rating) -> bool {
        ["story", "characters", "animation", "audio", "enjoyment", "overall"].iter().all(|k| match (self.value(k), r.criterion(k)) {
            (Some(a), Some(b)) => same_value(a, b),
            (None, None) => true,
            _ => false,
        }) && self.source == r.source
    }

    fn entry(&self, media_type: &str, prev: Option<&Snapshot>) -> HistoryEntry {
        let changes = prev
            .map(|p| {
                criteria_for(media_type)
                    .iter()
                    .chain(std::iter::once(&"overall"))
                    .filter_map(|k| match (p.value(k), self.value(k)) {
                        (Some(from), Some(to)) if !same_value(from, to) => Some(HistoryChange { criterion: k.to_string(), from, to }),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        HistoryEntry {
            id: self.id,
            story: self.story,
            characters: self.characters,
            animation: self.animation,
            audio: self.audio,
            enjoyment: self.enjoyment,
            overall: self.overall,
            source: self.source.clone(),
            cause: self.cause.clone(),
            repeat_count: self.repeat_count,
            restored_from: self.restored_from,
            changed_at: self.changed_at.clone(),
            first: prev.is_none(),
            changes,
            after_rewatch: prev.is_some_and(|p| self.repeat_count > p.repeat_count),
        }
    }
}

/// Records the title's rating as it is now, unless it's the same as the
/// latest snapshot (a Pull that rewrote the same values, say). Call it in
/// the transaction that wrote the rating, after the write.
/// `repeat_count` is the rewatch the scores were given after: the current one
/// when None, an older one when they are put back.
pub(crate) fn record_history(conn: &Connection, media_id: i64, cause: HistoryCause, restored_from: Option<i64>, repeat_count: Option<i64>, ts: &str) -> DbResult<bool> {
    let Some(rating) = Db::rating_for(conn, media_id)? else { return Ok(false) };
    let last = conn
        .query_row(
            &format!("SELECT *, account IS {OWN} AS own FROM rating_history WHERE media_id = ? ORDER BY id DESC LIMIT 1"),
            [media_id],
            |r| Ok((row_to_snapshot(r)?, r.get::<_, bool>("own")?)),
        )
        .optional()?;
    if last.is_some_and(|(s, own)| own && s.same_as(&rating)) {
        return Ok(false);
    }
    conn.execute(
        &format!(
            "INSERT INTO rating_history (media_id, story, characters, animation, audio, enjoyment, overall, source, cause, repeat_count, restored_from, changed_at, account)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, COALESCE(?12, repeat_count), ?10, ?11, {OWN} FROM media WHERE id = ?1"
        ),
        params![
            media_id,
            rating.story,
            rating.characters,
            rating.animation,
            rating.audio,
            rating.enjoyment,
            rating.overall,
            rating.source,
            cause.as_str(),
            restored_from,
            ts,
            repeat_count
        ],
    )?;
    set_score_check(conn, media_id, None)?;
    Ok(true)
}

/// The overall here and AniList's, while it's an open question which is right.
pub(crate) fn score_check(conn: &Connection, media_id: i64) -> DbResult<Option<ScoreCheck>> {
    conn.prepare_cached(
        "SELECT c.here, c.anilist FROM score_check c JOIN rating r ON r.media_id = c.media_id
         WHERE c.media_id = ? AND r.source = 'app' AND abs(r.overall - c.here) < 1e-6",
    )?
    .query_row([media_id], |r| Ok(ScoreCheck { here: r.get(0)?, anilist: r.get(1)? }))
    .optional()
}

pub(crate) fn set_score_check(conn: &Connection, media_id: i64, asked: Option<ScoreCheck>) -> DbResult<()> {
    match asked {
        Some(ScoreCheck { here, anilist }) => {
            conn.execute("INSERT OR REPLACE INTO score_check (media_id, here, anilist) VALUES (?, ?, ?)", params![media_id, here, anilist])?
        }
        None => conn.execute("DELETE FROM score_check WHERE media_id = ?", [media_id])?,
    };
    Ok(())
}

/// Every rating without any history gets one 'baseline' snapshot, dated by
/// its own updated_at: on the first open after score history arrived, that
/// is every rating there is. Later opens find nothing to do.
fn seed_rating_history(conn: &Connection) -> DbResult<()> {
    let n = conn.execute(
        &format!("INSERT INTO rating_history (media_id, story, characters, animation, audio, enjoyment, overall, source, cause, repeat_count, changed_at, account)
         SELECT r.media_id, r.story, r.characters, r.animation, r.audio, r.enjoyment, r.overall, r.source, 'baseline', m.repeat_count, r.updated_at, {OWN}
         FROM rating r JOIN media m ON m.id = r.media_id
         WHERE NOT EXISTS (SELECT 1 FROM rating_history h WHERE h.media_id = r.media_id)
         ORDER BY r.media_id"),
        [],
    )?;
    if n > 0 {
        log::info!("score history: recorded a baseline for {n} existing ratings");
    }
    Ok(())
}
