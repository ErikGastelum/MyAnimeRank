//! Local backup and restore of `library.db` (backlog idea 38).
//!
//! Snapshots live in a `backups` folder next to the database, one SQLite file
//! each, named `library-YYYYMMDD-HHMMSS-mmm-<kind>.db` (UTC). The name is the
//! whole record: the time and reason are read back from it, so there's no
//! index file to drift out of step with the folder.
//!
//! Snapshots are taken:
//! - before every schema migration, when an existing library is opened by a
//!   build with a newer schema (`Kind::Migration`, see `Db::open`);
//! - before every Pull (`Kind::Pull`);
//! - before an app update installs (`Kind::Update`);
//! - once a day at launch (`Kind::Daily`);
//! - from Settings, by hand (`Kind::Manual`);
//! - before a restore, so a restore can itself be undone (`Kind::Restore`).
//!
//! Each kind keeps its newest `KEEP_PER_KIND` files; older ones are pruned
//! after every new snapshot of that kind, so a busy Pull habit can't push
//! out the migration or manual snapshots.
//!
//! An in-memory database (tests) has no folder, so every call is a no-op
//! there.

use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

pub const KEEP_PER_KIND: usize = 10;
pub const FOLDER: &str = "backups";
const PREFIX: &str = "library-";
const STAMP: &str = "%Y%m%d-%H%M%S-%3f";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Manual,
    Daily,
    Pull,
    Update,
    Migration,
    Restore,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Manual, Kind::Daily, Kind::Pull, Kind::Update, Kind::Migration, Kind::Restore];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Manual => "manual",
            Kind::Daily => "daily",
            Kind::Pull => "pull",
            Kind::Update => "update",
            Kind::Migration => "migration",
            Kind::Restore => "restore",
        }
    }

    fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// One snapshot, as the Settings list shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Backup {
    pub name: String,
    pub kind: Kind,
    pub created_at: String,
    pub bytes: u64,
    /// Titles and rated titles in the snapshot; None if it can't be read.
    pub titles: Option<i64>,
    pub rated: Option<i64>,
}

#[derive(Debug)]
pub enum BackupError {
    /// In-memory database: there's nothing on disk to back up.
    NoFolder,
    /// The name isn't one of this folder's snapshots.
    NotFound,
    Io(std::io::Error),
    Db(rusqlite::Error),
}

impl std::fmt::Display for BackupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackupError::NoFolder => write!(f, "this library isn't stored in a file, so it has no backups"),
            BackupError::NotFound => write!(f, "no such backup"),
            BackupError::Io(e) => write!(f, "{e}"),
            BackupError::Db(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<std::io::Error> for BackupError {
    fn from(e: std::io::Error) -> Self {
        BackupError::Io(e)
    }
}

impl From<rusqlite::Error> for BackupError {
    fn from(e: rusqlite::Error) -> Self {
        BackupError::Db(e)
    }
}

pub type BackupResult<T> = Result<T, BackupError>;

/// The folder snapshots of the database at `db_path` go in.
pub fn folder_for(db_path: &Path) -> PathBuf {
    db_path.parent().unwrap_or_else(|| Path::new(".")).join(FOLDER)
}

fn file_name(kind: Kind, at: DateTime<Utc>) -> String {
    format!("{PREFIX}{}-{}.db", at.format(STAMP), kind.as_str())
}

/// (kind, time) from a snapshot's file name; None for any other file.
fn parse_name(name: &str) -> Option<(Kind, DateTime<Utc>)> {
    let rest = name.strip_prefix(PREFIX)?.strip_suffix(".db")?;
    let (stamp, kind) = rest.rsplit_once('-')?;
    let at = NaiveDateTime::parse_from_str(stamp, STAMP).ok()?.and_utc();
    Some((Kind::parse(kind)?, at))
}

/// Writes a consistent copy of `conn`'s database into `folder` and prunes
/// that kind's oldest files. `VACUUM INTO` reads inside one transaction, so
/// the copy is whole even while other code is between writes, and it comes
/// out compacted.
pub fn snapshot(conn: &Connection, folder: &Path, kind: Kind) -> BackupResult<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let mut at = Utc::now();
    let mut path = folder.join(file_name(kind, at));
    // Two of one kind within a millisecond: step the stamp, never overwrite.
    while path.exists() {
        at += chrono::Duration::milliseconds(1);
        path = folder.join(file_name(kind, at));
    }
    let target = path.to_str().ok_or_else(|| std::io::Error::other("backup path isn't valid UTF-8"))?;
    conn.execute("VACUUM INTO ?1", [target])?;
    log::info!("backup ({}) written: {}", kind.as_str(), path.display());
    prune(folder, kind, KEEP_PER_KIND)?;
    Ok(path)
}

/// Every snapshot in `folder`, newest first. A missing folder is an empty list.
pub fn list(folder: &Path) -> BackupResult<Vec<Backup>> {
    let entries = match std::fs::read_dir(folder) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some((kind, at)) = parse_name(&name) else { continue };
        let bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let (titles, rated) = counts(&entry.path()).map_or((None, None), |(t, r)| (Some(t), Some(r)));
        out.push(Backup { name, kind, created_at: at.to_rfc3339_opts(SecondsFormat::Secs, true), bytes, titles, rated });
    }
    out.sort_by(|a, b| b.name_time().cmp(&a.name_time()).then_with(|| b.name.cmp(&a.name)));
    Ok(out)
}

impl Backup {
    fn name_time(&self) -> DateTime<Utc> {
        parse_name(&self.name).map(|(_, at)| at).unwrap_or_default()
    }
}

/// Titles and rated titles in a snapshot, read-only.
fn counts(path: &Path) -> Option<(i64, i64)> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    let titles = conn.query_row("SELECT COUNT(*) FROM media", [], |r| r.get(0)).ok()?;
    let rated = conn.query_row("SELECT COUNT(*) FROM rating", [], |r| r.get(0)).ok()?;
    Some((titles, rated))
}

/// The path of the snapshot called `name` in `folder`. Only names this module
/// writes are accepted, so a request can't reach any other file.
pub fn resolve(folder: &Path, name: &str) -> BackupResult<PathBuf> {
    if parse_name(name).is_none() || name.contains(['/', '\\']) {
        return Err(BackupError::NotFound);
    }
    let path = folder.join(name);
    if !path.is_file() {
        return Err(BackupError::NotFound);
    }
    Ok(path)
}

/// Deletes all but the newest `keep` snapshots of `kind`.
fn prune(folder: &Path, kind: Kind, keep: usize) -> BackupResult<()> {
    let mut same: Vec<Backup> = list_names(folder)?.into_iter().filter(|b| b.kind == kind).collect();
    same.sort_by_key(|b| std::cmp::Reverse(b.name_time()));
    for old in same.into_iter().skip(keep) {
        let path = folder.join(&old.name);
        match std::fs::remove_file(&path) {
            Ok(()) => log::info!("backup pruned: {}", path.display()),
            Err(e) => log::warn!("could not prune backup {}: {e}", path.display()),
        }
    }
    Ok(())
}

/// `list` without opening each file (pruning only needs names).
fn list_names(folder: &Path) -> BackupResult<Vec<Backup>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some((kind, _)) = parse_name(&name) {
            out.push(Backup { name, kind, created_at: String::new(), bytes: 0, titles: None, rated: None });
        }
    }
    Ok(out)
}

/// The newest snapshot of `kind`, if any.
pub fn newest(folder: &Path, kind: Kind) -> Option<DateTime<Utc>> {
    list_names(folder).ok()?.iter().filter(|b| b.kind == kind).map(|b| b.name_time()).max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        let at = NaiveDateTime::parse_from_str("20261215-044351-123", STAMP).unwrap().and_utc();
        let name = file_name(Kind::Migration, at);
        assert_eq!(name, "library-20261215-044351-123-migration.db");
        assert_eq!(parse_name(&name), Some((Kind::Migration, at)));
    }

    #[test]
    fn foreign_names_are_ignored() {
        for name in ["library.db", "library-20261215-044351-123-other.db", "x-20261215-044351-123-pull.db", "library-garbage-pull.db", "library-20261215-044351-123-pull.db-journal"] {
            assert_eq!(parse_name(name), None, "{name}");
        }
    }
}
