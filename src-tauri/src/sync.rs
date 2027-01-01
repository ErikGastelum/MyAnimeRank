//! FR-23 (Pull + per-entry conflict resolution), FR-24/FR-26 (Push + retry
//! queue) and FR-79/FR-80 (friend sync + friend-list queue). Port of sync.py:
//! db.rs stays pure data access, anilist.rs stays a pure external-API client,
//! and this module is where the two meet.

use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::watch;

use serde_json::{json, Value};

use crate::anilist::{AlError, AniList, DateChanges, EntryState, FriendLookup, ListEntry};
use crate::db::{detect_conflict_on_both_clocks, now_iso, ListDates, Media, Scores, SyncOutcome};
use crate::limiter::{Lane, Priority};
use crate::scoring::{self, ListOptions};
use crate::Shared;

const PUSH_RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// FR-86: within a retry round, one title at most this often.
pub const PUSH_RETRY_SPACING: Duration = Duration::from_secs(5);
/// FR-80: one queue turn (one friend, two requests) at most this often: at
/// most 10 requests a minute, on top of the shared limiter (FR-86).
pub const FRIEND_QUEUE_SPACING: Duration = Duration::from_secs(12);

#[derive(Debug)]
pub enum SyncError {
    NotConnected,
    /// Python's ValueError: the media (or its remote entry) doesn't exist.
    NotFound(String),
    AniList(AlError),
    Db(rusqlite::Error),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::NotConnected => f.write_str("not connected"),
            SyncError::NotFound(m) => f.write_str(m),
            SyncError::AniList(e) => write!(f, "{e}"),
            SyncError::Db(e) => write!(f, "database error: {e}"),
        }
    }
}

impl From<AlError> for SyncError {
    fn from(e: AlError) -> Self {
        SyncError::AniList(e)
    }
}

impl From<rusqlite::Error> for SyncError {
    fn from(e: rusqlite::Error) -> Self {
        SyncError::Db(e)
    }
}

pub type SyncResult<T> = Result<T, SyncError>;

fn auth(st: &Shared) -> SyncResult<crate::db::Auth> {
    st.db.get_auth()?.ok_or(SyncError::NotConnected)
}

/// An answer asked for as one account is never recorded once another has
/// signed in: it would pass for the new account's. Logged out is fine, since
/// the sync state is still that account's.
fn same_account(st: &Shared, auth: &crate::db::Auth) -> SyncResult<()> {
    match st.db.sync_account()? {
        Some(user) if user != auth.anilist_user_id => Err(SyncError::NotConnected),
        _ => Ok(()),
    }
}

/// The sign-in after a wait (for another push, or for request budget): `auth`
/// is from before it. NotConnected when you logged out or switched accounts
/// meanwhile, as what waited was meant for the account it started with.
fn still_signed_in(st: &Shared, auth: &crate::db::Auth) -> SyncResult<crate::db::Auth> {
    let now = self::auth(st)?;
    if now.anilist_user_id != auth.anilist_user_id {
        return Err(SyncError::NotConnected);
    }
    Ok(now)
}

fn local(st: &Shared, media_id: i64) -> SyncResult<Media> {
    st.db.get_media_by_id(media_id)?.map(as_synced).ok_or_else(|| SyncError::NotFound("media not found".into()))
}

/// The title as far as AniList is concerned: while it's asked which overall is
/// right (`Db::check_score`), AniList keeps its own. So no push replaces it with
/// the one in question, and it's no difference between the two sides.
fn as_synced(mut m: Media) -> Media {
    if let (Some(rating), Some(asked)) = (m.rating.as_mut(), m.score_check) {
        rating.overall = asked.anilist;
    }
    m
}

fn conflict_entry(local: &Media, remote: Option<&ListEntry>) -> Value {
    json!({
        "media_id": local.id,
        "title": local.fields.title,
        "title_english": local.fields.title_english,
        "local": {
            "status": local.status,
            "progress": local.progress,
            "updated_at": local.updated_at,
            "started_at": local.dates.started_at,
            "completed_at": local.dates.completed_at,
            "notes": local.notes,
            "score": local.rating.as_ref().map(|r| r.overall),
        },
        "remote": {
            "status": remote.map(|r| &r.status),
            "progress": remote.map(|r| r.progress),
            "updatedAt": remote.and_then(|r| r.updated_at.as_deref()),
            "started_at": remote.and_then(|r| r.dates.started_at.as_deref()),
            "completed_at": remote.and_then(|r| r.dates.completed_at.as_deref()),
            "notes": remote.map(|r| &r.notes),
            // AniList's 0 is "no score".
            "score": remote.and_then(|r| r.score).filter(|s| *s != 0.0),
        },
    })
}

/// What one pulled entry did locally.
enum Pulled {
    Imported(i64),
    /// `finished`: it wasn't Completed here, and now is.
    Updated { id: i64, finished: bool },
    Conflict(Value),
    Unchanged,
}

/// FR-23. One-sided changes apply automatically; both-sides-changed entries
/// come back as conflicts and are NOT auto-resolved. At normal priority (FR-86).
///
/// Criteria come from AniList's advanced scores (see `criteria_step`). A
/// title whose real local criteria differ from AniList's, where it can't be
/// told which side changed them, is changed on neither side and listed in
/// `criteria_conflicts` for the user to settle (`resolve_criteria`). Every
/// rating saved before advanced scores were read is in that position the
/// first time it's compared.
pub async fn pull(st: &Shared) -> SyncResult<Value> {
    let auth = auth(st)?;
    // Backlog 38: every Pull can rewrite many rows at once, so the library
    // is snapshotted first. A failed snapshot is logged and the Pull goes on.
    st.db.backup_quietly(crate::backup::Kind::Pull);
    let got = pull_lists(st, &auth, None).await?;
    Ok(json!({
        "imported": got.imported.len(),
        "updated": got.updated.len(),
        "finished": got.finished,
        "conflicts": got.conflicts,
        "criteria_conflicts": st.db.get_criteria_conflicts()?,
    }))
}

/// What a Pull or a check changed here, as media ids.
#[derive(Default)]
struct Got {
    imported: Vec<i64>,
    updated: Vec<i64>,
    finished: Vec<i64>,
    conflicts: Vec<Value>,
    /// Titles that joined or left the scores to check.
    scores: Vec<i64>,
    /// The entries dealt with: AniList id and updatedAt.
    seen: Vec<(i64, String)>,
}

impl Got {
    fn add(&mut self, pulled: Pulled) {
        match pulled {
            Pulled::Imported(id) => self.imported.push(id),
            Pulled::Updated { id, finished } => {
                self.updated.push(id);
                if finished {
                    self.finished.push(id);
                }
            }
            Pulled::Conflict(c) => self.conflicts.push(c),
            Pulled::Unchanged => {}
        }
    }
}

/// Both lists, read whole and applied title by title: for a Pull, or for a
/// `check`.
async fn pull_lists(st: &Shared, auth: &crate::db::Auth, check: Option<Check>) -> SyncResult<Got> {
    let mut got = Got::default();
    let mut read_to = None;
    let now = now_iso();
    let anilist = st.anilist.at(Priority::Normal);
    for media_type in ["anime", "manga"] {
        let asked_at = now_iso();
        let entries = anilist
            .get_media_list_collection(&auth.access_token, auth.anilist_user_id, media_type)
            .await?;
        same_account(st, auth)?;
        // Only as far as the list asked for first: the other one can have a
        // later change than one made here since.
        if media_type == "anime" {
            read_to = entries.iter().fold(None, |to, e| latest(to, e.updated_at.clone()));
        }
        let wait = if check.is_some() { Duration::ZERO } else { PULL_WAITS_FOR_PUSHES };
        let ctx = PullContext {
            now: &now,
            asked_at: &asked_at,
            format: auth.score_format.as_deref(),
            wait_until: tokio::time::Instant::now() + wait,
        };
        for entry in entries {
            take_entry(st, auth, &entry, &ctx, check, &mut got).await;
        }
    }
    set_lists_read(st, auth, read_to, &got);
    Ok(got)
}

/// In all, per list.
const PULL_WAITS_FOR_PUSHES: Duration = Duration::from_secs(3);

/// A check, rather than a Pull, is reading the lists.
#[derive(Clone, Copy)]
struct Check {
    /// `AppState::deletions` before AniList was asked.
    deletions: usize,
    /// Both lists are read, not just the latest changes.
    whole: bool,
}

/// Applies one entry. One failing (say, a write that fails for a moment) must
/// not stop the rest: it's left untouched locally, so the next look tries it
/// again.
async fn take_entry(st: &Shared, auth: &crate::db::Auth, entry: &ListEntry, ctx: &PullContext<'_>, check: Option<Check>, got: &mut Got) {
    match try_entry(st, auth, entry, ctx, check, got).await {
        Ok(true) => got.seen.extend(entry.updated_at.clone().map(|at| (entry.media.anilist_id, at))),
        Ok(false) => {}
        Err(e) => log::error!("skipped AniList media {} ({}): {e}", entry.media.anilist_id, entry.media.media_type),
    }
}

/// False when the entry is left for later.
///
/// A title that's being pushed is read once that push is over, or else, in a
/// check at once and in a Pull after a few seconds, left to it: a push
/// compares both sides itself (`push_guarded_locked`). AniList may have just
/// taken an earlier +1 whose answer isn't in yet, and beside the next one that
/// would look like a change made there. A check, which nobody asked for, also
/// leaves one whose push is still waiting.
async fn try_entry(st: &Shared, auth: &crate::db::Auth, entry: &ListEntry, ctx: &PullContext<'_>, check: Option<Check>, got: &mut Got) -> SyncResult<bool> {
    // Seen before, it's no news, also when a backup restored since took it back.
    if check.is_some() && was_seen(st, auth, entry) {
        return Ok(true);
    }
    let local = st.db.get_media_by_anilist_id(entry.media.anilist_id)?;
    let _turn = match &local {
        Some(local) => match tokio::time::timeout_at(ctx.wait_until, push_lock(st, local.id)).await {
            Ok(turn) => Some(turn),
            Err(_) => return Ok(false),
        },
        None => None,
    };
    same_account(st, auth)?; // it may have waited
    // As it is now that no push of it is running.
    let local = local.map(|l| self::local(st, l.id)).transpose()?;
    if let Some(local) = local.as_ref().filter(|l| from_before_our_save(l, entry, ctx)) {
        if local.pending_conflict && check.is_none() {
            got.add(Pulled::Conflict(conflict_entry(local, Some(entry)))); // still to be listed
        }
        return Ok(false);
    }
    if let Some(check) = check {
        match &local {
            // Deleted here while AniList was answering, it would come back.
            None if st.deletions.load(Ordering::SeqCst) != check.deletions => return Ok(false),
            None => {}
            Some(local) => {
                if st.db.push_queued_at(local.id)?.is_some() {
                    return Ok(false);
                }
                let moved = matches!(
                    detect_conflict_on_both_clocks(
                        local.updated_at.as_deref(),
                        entry.updated_at.as_deref(),
                        local.last_synced_at.as_deref(),
                        local.remote_synced_at.as_deref(),
                    ),
                    SyncOutcome::Remote | SyncOutcome::Conflict
                );
                // A conflict you haven't settled yet waits for you.
                if !check.whole && (!moved || local.pending_conflict) {
                    return Ok(true);
                }
            }
        }
        if !check.whole && got.imported.is_empty() && got.updated.is_empty() {
            backup_before_check(st);
        }
    }
    let pulled = pull_entry(st, entry, ctx)?;
    // Added and finished since the last look, as a movie is.
    if let (Pulled::Imported(id), Some(Check { whole: false, .. }), "completed") = (&pulled, check, entry.status.as_str()) {
        got.finished.push(*id);
    }
    got.add(pulled);
    if let Some(local) = local {
        if check_score(st, &local, entry)? {
            got.scores.push(local.id);
        }
    }
    Ok(true)
}

/// `Db::check_score` for an entry just read, with the title as it was before.
/// A title with something still to be sent or settled is left for later.
fn check_score(st: &Shared, before: &Media, entry: &ListEntry) -> SyncResult<bool> {
    let now = local(st, before.id)?;
    if now.pending_conflict || now.push_rejected.is_some() || st.db.push_queued_at(now.id)?.is_some() {
        return Ok(false);
    }
    let outcome = detect_conflict_on_both_clocks(
        before.updated_at.as_deref(),
        entry.updated_at.as_deref(),
        before.last_synced_at.as_deref(),
        before.remote_synced_at.as_deref(),
    );
    let settled = before.last_synced_at.is_some() && outcome == SyncOutcome::None;
    Ok(st.db.check_score(now.id, entry.score.filter(|s| *s != 0.0), entry.criteria.as_ref(), settled)?)
}

/// Whether the entry can be from before a save of ours that has gone through
/// since. Applying it could take back what was just saved, a rating for one,
/// whose criteria are compared by value and not by time. updatedAt alone won't
/// do: it counts whole seconds, and two saves can share one. Should it hold a
/// change made after our save, the next look finds it.
fn from_before_our_save(local: &Media, entry: &ListEntry, ctx: &PullContext) -> bool {
    let after = |a: Option<&str>, b: Option<&str>| a.zip(b).is_some_and(|(a, b)| crate::db::ts_after(a, b));
    after(local.last_synced_at.as_deref(), Some(ctx.asked_at)) || after(local.remote_synced_at.as_deref(), entry.updated_at.as_deref())
}

/// What has been read of this account's lists. Kept while the app runs, so
/// its first read is always a Pull.
pub struct ListsRead {
    user: i64,
    /// Everything up to this updatedAt has been read (None: the lists were
    /// empty).
    to: Option<String>,
    /// AniList id -> the updatedAt it was last seen with, our own saves included.
    seen: std::collections::HashMap<i64, String>,
}

impl ListsRead {
    fn saw(&mut self, anilist_id: i64, at: &str) {
        let before = self.seen.remove(&anilist_id);
        self.seen.extend(latest(before, Some(at.to_string())).map(|at| (anilist_id, at)));
    }
}

fn lists_read(st: &Shared) -> std::sync::MutexGuard<'_, Option<ListsRead>> {
    st.lists_read.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_lists_read(st: &Shared, auth: &crate::db::Auth, to: Option<String>, got: &Got) {
    let mut read = lists_read(st);
    let mut now = read.take().filter(|r| r.user == auth.anilist_user_id).unwrap_or_else(|| ListsRead {
        user: auth.anilist_user_id,
        to: None,
        seen: Default::default(),
    });
    now.to = latest(now.to, to);
    for (id, at) in &got.seen {
        now.saw(*id, at);
    }
    *read = Some(now);
}

fn was_seen(st: &Shared, auth: &crate::db::Auth, entry: &ListEntry) -> bool {
    lists_read(st)
        .as_ref()
        .filter(|r| r.user == auth.anilist_user_id)
        .and_then(|r| r.seen.get(&entry.media.anilist_id))
        .is_some_and(|at| Some(at) == entry.updated_at.as_ref())
}

/// The updatedAt a title has after a save or an answer of ours.
fn saw_own(st: &Shared, auth: &crate::db::Auth, anilist_id: i64, at: Option<&str>) {
    if let (Some(read), Some(at)) = (lists_read(st).as_mut().filter(|r| r.user == auth.anilist_user_id), at) {
        read.saw(anilist_id, at);
    }
}

/// How many of the latest changes a check asks for. With more than that since
/// the last look, both lists are read whole.
pub const CHECK_ENTRIES: usize = 25;

/// FR-335: what changed on AniList since the last Pull or check, such as an
/// episode a browser extension logged. The page asks every few minutes, so
/// it's one request, and nothing is written unless something changed. Entries
/// go through the same steps as in a Pull. None when nothing changed here.
pub async fn check(st: &Shared) -> SyncResult<Option<Value>> {
    let Ok(_only) = st.checking.try_lock() else { return Ok(None) };
    let auth = auth(st)?;
    let asked = st.db.get_criteria_conflicts()?.len();
    let read = lists_read(st).as_ref().filter(|r| r.user == auth.anilist_user_id).map(|r| r.to.clone());
    let got = match read {
        Some(to) => check_latest(st, &auth, to).await?,
        // The Pull at launch didn't get through.
        None => check_all(st, &auth).await?,
    };
    let differing = st.db.get_criteria_conflicts()?;
    if got.imported.is_empty() && got.updated.is_empty() && got.scores.is_empty() && got.conflicts.is_empty() && differing.len() == asked {
        return Ok(None);
    }
    let mut changed = [got.imported, got.updated].concat();
    changed.extend(got.scores.iter().filter(|id| !changed.contains(id)).copied().collect::<Vec<_>>());
    Ok(Some(json!({
        "changed": changed,
        "finished": got.finished,
        "conflicts": got.conflicts,
        "criteria_conflicts": differing,
    })))
}

/// A check keeps the last 10 "before Pull" backups for real Pulls: it makes
/// one only when there's none from today.
fn backup_before_check(st: &Shared) {
    st.db.backup_if_due(crate::backup::Kind::Pull, crate::DAILY_BACKUP_EVERY);
}

async fn check_all(st: &Shared, auth: &crate::db::Auth) -> SyncResult<Got> {
    backup_before_check(st);
    let deletions = st.deletions.load(Ordering::SeqCst);
    pull_lists(st, auth, Some(Check { deletions, whole: true })).await
}

async fn check_latest(st: &Shared, auth: &crate::db::Auth, read_to: Option<String>) -> SyncResult<Got> {
    let deletions = st.deletions.load(Ordering::SeqCst);
    let asked_at = now_iso();
    let entries = st
        .anilist
        .at(Priority::Normal)
        .get_latest_list_entries(&auth.access_token, auth.anilist_user_id, CHECK_ENTRIES)
        .await?;
    let auth = &still_signed_in(st, auth)?;
    let newest = entries.first().and_then(|e| e.updated_at.clone());
    let after = |e: &ListEntry| match (&e.updated_at, &read_to) {
        (Some(at), Some(to)) => crate::db::ts_after(at, to),
        _ => true,
    };
    let mut got = Got::default();
    if entries.len() == CHECK_ENTRIES && entries.last().is_some_and(after) {
        got = check_all(st, auth).await?;
    } else {
        let now = now_iso();
        let ctx = PullContext {
            now: &now,
            asked_at: &asked_at,
            format: auth.score_format.as_deref(),
            wait_until: tokio::time::Instant::now(),
        };
        for entry in &entries {
            take_entry(st, auth, entry, &ctx, Some(Check { deletions, whole: false }), &mut got).await;
        }
    }
    // After reading both lists too: these were read first, so nothing up to
    // here is missed.
    set_lists_read(st, auth, newest, &got);
    Ok(got)
}

struct PullContext<'a> {
    now: &'a str,
    /// When AniList was asked for these entries, by our clock.
    asked_at: &'a str,
    /// How long a title's running push is waited for.
    wait_until: tokio::time::Instant,
    format: Option<&'a str>,
}

/// What a pull does with AniList's criteria (advanced scores) for a title
/// already in the library.
#[derive(Debug, PartialEq)]
enum CriteriaStep {
    /// They become the title's real criteria.
    Take(Scores),
    /// Real local criteria differ and it can't be told which side changed
    /// them: neither side changes, and the user is asked.
    Ask(Scores),
    /// Both sides already agree: remembered as the agreed criteria.
    Agree(Scores),
    /// Only this app changed them; its next push sends them.
    Leave,
}

/// Decides by the criteria both sides last agreed on (`synced`), never by
/// the entry's updatedAt, which moves for any change. A real local rating
/// is only replaced when it is still what was agreed and AniList's differ;
/// with nothing agreed yet (any rating from before advanced scores were
/// read), or both sides changed, or a question already open (`asking`),
/// the user is asked.
fn criteria_step(local: &Media, remote: Option<&Scores>, synced: Option<&Scores>, asking: bool) -> CriteriaStep {
    let Some(remote) = remote.copied() else { return CriteriaStep::Leave };
    let mt = &local.fields.media_type;
    let same = |a: &Scores, b: &Scores| scoring::same_criteria(mt, a, b);
    // Copied values (or no rating) carry nothing AniList's real ones don't,
    // unless those were let go of here.
    let Some(real) = local.rating.as_ref().filter(|r| r.source == "app") else {
        return if synced.is_some_and(|base| same(&remote, base)) { CriteriaStep::Leave } else { CriteriaStep::Take(remote) };
    };
    let mine = real.scores();
    if same(&mine, &remote) {
        return CriteriaStep::Agree(remote);
    }
    match synced {
        _ if asking => CriteriaStep::Ask(remote),
        // AniList's are still the agreed ones: only this app changed.
        Some(base) if same(&remote, base) => CriteriaStep::Leave,
        // This app's are still the agreed ones: only AniList changed.
        Some(base) if same(&mine, base) => CriteriaStep::Take(remote),
        // Both changed, or never compared.
        _ => CriteriaStep::Ask(remote),
    }
}

/// What a sync does with the note AniList has for a title (backlog idea 35).
#[derive(Debug, Clone, Copy, PartialEq)]
enum NotesStep {
    /// Only AniList's changed: it becomes the note here.
    Take,
    /// Both sides already have the same note.
    Agree,
    /// Only the note here changed; the next push sends it.
    Leave,
    /// Both changed: neither side's is touched until the user picks.
    Ask,
}

/// Decides by the note both sides last agreed on, never by updatedAt, which
/// moves for any change. Before the first comparison (`synced` None) a note
/// on one side only wins over none, and two different ones are asked about.
fn notes_step(local: &str, remote: &str, synced: Option<&str>) -> NotesStep {
    let base = synced.unwrap_or_default();
    if local == remote {
        NotesStep::Agree
    } else if remote == base {
        NotesStep::Leave
    } else if local == base {
        NotesStep::Take
    } else {
        NotesStep::Ask
    }
}

/// Compares the title's note with the one just read from AniList, before
/// anything is pushed or shown as a conflict, and records what follows. A
/// note taken here is never a local edit, so nothing is pushed for it. An
/// answer AniList gave before the last recorded sync (`remote_updated_at`
/// older than it) says nothing new and is ignored: taking its note would
/// undo one that was pushed while that answer was on its way.
fn settle_notes(st: &Shared, media_id: i64, remote: &str, remote_updated_at: Option<&str>) -> SyncResult<NotesStep> {
    loop {
        let local = local(st, media_id)?;
        if let (Some(theirs), Some(synced)) = (remote_updated_at, local.remote_synced_at.as_deref()) {
            if crate::db::ts_after(synced, theirs) {
                let changed = local.notes != local.notes_synced.unwrap_or_default();
                return Ok(if changed { NotesStep::Leave } else { NotesStep::Agree });
            }
        }
        let step = notes_step(&local.notes, remote, local.notes_synced.as_deref());
        match step {
            // Edited in the moment since it was read: decide again.
            NotesStep::Take if !st.db.take_notes(media_id, remote, Some(&local.notes))? => continue,
            NotesStep::Take => {}
            NotesStep::Agree | NotesStep::Leave => st.db.set_notes_synced(media_id, remote)?,
            NotesStep::Ask => st.db.save_notes_conflict(media_id, remote)?,
        }
        return Ok(step);
    }
}

/// FR-23 with FR-25's conversion: when AniList's score is just what pushing
/// the local overall in `format` left there (7.9 pushed as POINT_10 reads
/// back 8.0), the local decimal stays.
fn remote_score(local: &Media, remote: Option<f64>, format: Option<&str>) -> Option<f64> {
    match (local.rating.as_ref(), remote) {
        (Some(r), Some(s)) if scoring::same_on_anilist(r.overall, s, format) => Some(r.overall),
        _ => remote,
    }
}

fn pull_entry(st: &Shared, entry: &ListEntry, ctx: &PullContext) -> SyncResult<Pulled> {
    let (now, format) = (ctx.now, ctx.format);
    let Some(local) = st.db.get_media_by_anilist_id(entry.media.anilist_id)?.map(as_synced) else {
        // New AniList entry with no local row: import directly. Its
        // status/progress/score land exactly as AniList has them, with
        // updated_at == last_synced_at, so the row starts in sync. Its
        // advanced scores, when complete, are its real criteria; otherwise
        // the criteria are copied from the overall.
        let media_id = st.db.import_remote_entry(
            &entry.media,
            entry.list_entry_id,
            &entry.status,
            entry.progress,
            entry.repeat_count,
            &entry.dates,
            entry.score,
            entry.criteria.as_ref(),
            now,
        )?;
        st.db.take_notes(media_id, &entry.notes, None)?;
        st.db.set_synced(media_id, now, entry.updated_at.as_deref())?;
        st.db.set_active(media_id, entry.updated_at.as_deref().unwrap_or(now))?;
        return Ok(Pulled::Imported(media_id));
    };
    let notes = settle_notes(st, local.id, &entry.notes, entry.updated_at.as_deref())?;
    let local = if notes == NotesStep::Take { self::local(st, local.id)? } else { local };
    // Backlog idea 36: the first time the dates are compared, AniList's win
    // over any date here, whichever side changed since (see backfill_dates).
    let local = if local.dates_synced {
        local
    } else {
        st.db.backfill_dates(local.id, Some(&entry.dates))?;
        self::local(st, local.id)?
    };

    // Backfill for rows imported before anilist_list_entry_id existed.
    if local.anilist_list_entry_id.is_none() {
        st.db.set_anilist_list_entry_id(local.id, entry.list_entry_id)?;
    }
    // FR-77's tie-break, from this same request.
    if let Some(popularity) = entry.media.popularity.filter(|p| local.fields.popularity != Some(*p)) {
        st.db.set_media_popularity(local.id, popularity)?;
    }
    // FR-62: today's community score, also from this same request. A title
    // AniList has no average for right now keeps the last one.
    if let Some(avg) = entry.media.avg_score.filter(|a| local.fields.avg_score != Some(*a)) {
        st.db.set_media_avg_score(local.id, avg)?;
    }

    let outcome = detect_conflict_on_both_clocks(
        local.updated_at.as_deref(),
        entry.updated_at.as_deref(),
        local.last_synced_at.as_deref(),
        local.remote_synced_at.as_deref(),
    );
    let asking = st.db.get_criteria_conflict(local.id)?.is_some();
    let synced = st.db.get_criteria_synced(local.id)?;
    let queued = st.db.push_queued_at(local.id)?.is_some();
    let step = match st.db.rating_cleared_at(local.id)? {
        // Taken back here, and its push hasn't cleared them there yet.
        Some(_) => CriteriaStep::Leave,
        None => criteria_step(&local, entry.criteria.as_ref(), synced.as_ref(), asking),
    };
    // Criteria let go of (`Db::take_anilist_side`): no part of the rating here.
    let let_go = step == CriteriaStep::Leave
        && entry.criteria.is_some()
        && local.rating.as_ref().is_none_or(|r| r.source != "app")
        && st.db.rating_cleared_at(local.id)?.is_none();
    match &step {
        CriteriaStep::Ask(remote) => st.db.save_criteria_conflict(local.id, remote, entry.score)?,
        CriteriaStep::Agree(remote) => st.db.set_criteria_synced(local.id, remote)?,
        _ => {}
    }
    // A queued title holds a change AniList doesn't have yet, and a flagged
    // one a conflict the user hasn't settled, whatever the sync times say
    // ("keep mine" moves them before its push goes out): an AniList change on
    // top is a conflict, never applied over it. Unless the two already match:
    // then there's nothing to ask. A queued one that matches is our own save,
    // with the app closed before it could record the sync (see
    // push_guarded_locked). Likewise one never synced with this account.
    let criteria_agree = match (&entry.criteria, &step) {
        (Some(_), step) => let_go || matches!(step, CriteriaStep::Agree(_)),
        // No complete set on AniList: a queued push still sends ours, but
        // without one, criteria AniList used to have are a difference.
        (None, _) => queued || synced.is_none(),
    };
    // The first time a title is compared, the same criteria are the same
    // rating: the overall here is worked out from them, and AniList's own
    // score can be off from that by rounding. Further off, it was set apart
    // there, and only the user can say which one counts.
    let score = match (&step, &local.rating) {
        (CriteriaStep::Agree(_), Some(r))
            if local.last_synced_at.is_none() && entry.score.is_none_or(|s| s == 0.0 || (s - r.overall).abs() < 0.15) =>
        {
            Some(r.overall)
        }
        _ => entry.score,
    };
    let matches = criteria_agree
        && same_entry(&local, &entry.status, (entry.progress, entry.repeat_count), &entry.dates, &entry.notes, score, format);
    if local.pending_conflict && matches {
        st.db.set_pending_conflict(local.id, false)?;
    }
    let outcome = match outcome {
        SyncOutcome::Remote | SyncOutcome::Conflict if queued || local.pending_conflict || local.last_synced_at.is_none() => {
            if matches { SyncOutcome::Local } else { SyncOutcome::Conflict }
        }
        // Both sides changed the note, whatever the sync times say.
        _ if notes == NotesStep::Ask => SyncOutcome::Conflict,
        other => other,
    };
    Ok(match outcome {
        SyncOutcome::Remote => {
            let (score, criteria) = match &step {
                CriteriaStep::Take(c) => (entry.score, Some(c)),
                // Neither rating side changes while the user is asked.
                CriteriaStep::Ask(_) => (None, None),
                // This app's criteria are the newer ones: its overall stays too.
                CriteriaStep::Leave if entry.criteria.is_some() && !let_go => (None, None),
                // Nor while it's asked which overall is right, and AniList's
                // is still the one asked about.
                CriteriaStep::Leave | CriteriaStep::Agree(_)
                    if local.score_check.zip(entry.score).is_some_and(|(q, s)| (q.anilist - s).abs() < 1e-6 || scoring::same_on_anilist(q.anilist, s, format)) =>
                {
                    (None, None)
                }
                CriteriaStep::Leave | CriteriaStep::Agree(_) => (remote_score(&local, entry.score, format), None),
            };
            st.db.apply_remote_entry(local.id, &entry.status, entry.progress, entry.repeat_count, &entry.dates, score, criteria, now)?;
            st.db.set_synced(local.id, now, entry.updated_at.as_deref())?;
            if (&local.status, local.progress) != (&entry.status, entry.progress) {
                st.db.set_active(local.id, entry.updated_at.as_deref().unwrap_or(now))?;
            }
            Pulled::Updated { id: local.id, finished: local.status != "completed" && entry.status == "completed" }
        }
        other => {
            let updated = Pulled::Updated { id: local.id, finished: false };
            // Taking AniList's criteria isn't a local edit, so nothing is
            // pushed for it.
            let took = match &step {
                CriteriaStep::Take(c) => {
                    st.db.set_criteria_from_anilist(local.id, c, entry.score)?;
                    true
                }
                _ => notes == NotesStep::Take,
            };
            match other {
                SyncOutcome::Conflict => {
                    // FR-58: same as push_now_guarded(): flagged, and off
                    // the queue until the user settles it.
                    st.db.set_pending_conflict(local.id, true)?;
                    st.db.unqueue_push(local.id)?;
                    Pulled::Conflict(conflict_entry(&local, Some(entry)))
                }
                // Local wins but is pushed separately (FR-24); just mark seen.
                // Not while that push is still queued: it records the sync
                // when AniList takes it, and until then an AniList change
                // must still read as a conflict.
                SyncOutcome::Local => {
                    if !queued {
                        st.db.set_synced(local.id, now, entry.updated_at.as_deref())?;
                    }
                    if took { updated } else { Pulled::Unchanged }
                }
                _ if took => updated,
                _ => Pulled::Unchanged,
            }
        }
    })
}

/// Settles one criteria conflict the backfill found. "anilist": AniList's
/// criteria replace the local ones (nothing is pushed). "local": the local
/// criteria stay and are pushed to AniList as advanced scores right away.
/// The answer is about the rating alone: see `push_kept_rating`.
pub async fn resolve_criteria(st: &Shared, media_id: i64, winner: &str) -> SyncResult<Value> {
    let none = || SyncError::NotFound("no criteria conflict for this title".into());
    if winner == "anilist" {
        return if st.db.take_criteria_conflict(media_id)? { Ok(json!({"pushed": false})) } else { Err(none()) };
    }
    st.db.get_criteria_conflict(media_id)?.ok_or_else(none)?;
    let auth = auth(st)?;
    let _turn = push_lock(st, media_id).await;
    push_kept_rating(st, &auth, media_id).await?;
    Ok(json!({"pushed": true}))
}

/// Sends the rating the user kept over AniList's. When AniList's status,
/// progress, repeats, dates or note are a conflict, or changed since the last
/// sync, only the rating is sent and the rest is left as it was: an open
/// conflict stays open, and any other change on AniList still comes in with
/// the next Pull. Otherwise it's a push like any other. The rating question
/// is closed once the rating is on AniList or its push is queued. The look-up
/// and the save go one right after the other, as in `push_guarded_locked`.
async fn push_kept_rating(st: &Shared, auth: &crate::db::Auth, media_id: i64) -> SyncResult<()> {
    let mut again = crate::anilist::MAX_429_RETRIES;
    loop {
        let local = local(st, media_id)?;
        let looked_up = match st.anilist.holding(Priority::Interactive, 2).await {
            Ok(anilist) => anilist
                .get_list_entry(&auth.access_token, auth.anilist_user_id, local.fields.anilist_id, &local.fields.media_type)
                .await
                .map(|entry| (anilist, entry)),
            Err(e) => Err(e),
        };
        let auth = still_signed_in(st, auth)?;
        let sent = match looked_up {
            Ok((anilist, (remote, options))) => send_kept_rating(st, &anilist, &auth, media_id, remote, options).await,
            Err(AlError::TurnLost) if again > 0 => Err(AlError::TurnLost.into()),
            Err(e) => {
                // The retry checks for a conflict before it sends anything. One
                // that's already open would take it off the queue again, so there
                // the question stays instead, and the next Pull asks it again.
                if e.is_network() && !local.pending_conflict {
                    enqueue(st, media_id);
                    st.db.keep_local_criteria(media_id)?;
                }
                return Err(e.into());
            }
        };
        match sent {
            Err(SyncError::AniList(AlError::TurnLost)) if again > 0 => again -= 1,
            sent => return sent,
        }
    }
}

/// `push_kept_rating` once the title has been looked up, on the turn `anilist`
/// still holds.
async fn send_kept_rating(
    st: &Shared,
    anilist: &AniList,
    auth: &crate::db::Auth,
    media_id: i64,
    remote: Option<EntryState>,
    options: Option<ListOptions>,
) -> SyncResult<()> {
    let local = local(st, media_id)?;
    if let Some(remote) = &remote {
        let options = options.clone().unwrap_or_default();
        let format = options.score_format.as_deref();
        let notes = settle_notes(st, media_id, &remote.notes, remote.updated_at.as_deref())?;
        let local = self::local(st, media_id)?;
        let overall = local.rating.as_ref().map(|r| r.overall);
        let only_rating_differs =
            same_entry(&local, &remote.status, (remote.progress, remote.repeat_count), &remote.dates, &remote.notes, overall, format);
        let outcome = detect_conflict_on_both_clocks(
            local.updated_at.as_deref(),
            remote.updated_at.as_deref(),
            local.last_synced_at.as_deref(),
            local.remote_synced_at.as_deref(),
        );
        let conflict = local.pending_conflict || notes == NotesStep::Ask || outcome == SyncOutcome::Conflict;
        if !only_rating_differs && (conflict || outcome == SyncOutcome::Remote) {
            let rating = local.rating.as_ref();
            let score = format.filter(|f| scoring::can_push_in(Some(f))).and_then(|f| rating.and_then(|r| scoring::to_anilist_score(r.overall, f)));
            let advanced = rating
                .and_then(|r| scoring::advanced_scores(&local.fields.media_type, r, &options, remote.advanced_scores.as_ref()));
            if let Some(score) = score {
                anilist.push_rating(&auth.access_token, local.fields.anilist_id, score, advanced.as_deref()).await?;
                same_account(st, auth)?;
                st.db.settle_local_criteria(media_id, rating.filter(|_| advanced.is_some()).map(|r| r.scores()).as_ref())?;
            }
            if conflict {
                // As in push_guarded_locked: only the user can settle it.
                st.db.set_pending_conflict(media_id, true)?;
                st.db.unqueue_push(media_id)?;
            }
            return Ok(());
        }
    }
    let was_conflict = local.pending_conflict;
    enqueue(st, media_id);
    st.db.keep_local_criteria(media_id)?;
    let Some(remote) = remote else {
        // Off the list, so a push of the whole title, with a turn more to it.
        push_guarded_locked(st, auth, media_id, Priority::Interactive).await?;
        return Ok(());
    };
    let lookup = PushLookup {
        options: options.unwrap_or_default(),
        remote_dates: Some(remote.dates),
        remote_notes: Some(remote.notes),
        remote_updated_at: remote.updated_at,
        remote_advanced: remote.advanced_scores,
    };
    push_now_locked(st, anilist, auth, media_id, Some(lookup)).await?;
    if was_conflict {
        // Only the rating differed, and that has just been answered.
        st.db.set_pending_conflict(media_id, false)?;
    }
    Ok(())
}

async fn find_remote(st: &Shared, auth: &crate::db::Auth, local: &Media) -> SyncResult<Option<ListEntry>> {
    let entries = st
        .anilist
        .get_media_list_collection(&auth.access_token, auth.anilist_user_id, &local.fields.media_type)
        .await?;
    Ok(entries.into_iter().find(|e| e.media.anilist_id == local.fields.anilist_id))
}

/// FR-23's per-entry conflict resolution.
pub async fn resolve(st: &Shared, media_id: i64, winner: &str) -> SyncResult<Value> {
    let auth = auth(st)?;
    let local = local(st, media_id)?;
    let now = now_iso();
    if winner == "remote" {
        let remote = find_remote(st, &auth, &local)
            .await?
            .ok_or_else(|| SyncError::NotFound("remote entry not found".into()))?;
        same_account(st, &auth)?;
        let score = remote_score(&local, remote.score, auth.score_format.as_deref());
        st.db.take_anilist_side(media_id, &remote, score, &now)?;
        saw_own(st, &auth, local.fields.anilist_id, remote.updated_at.as_deref());
        return Ok(json!({"status": remote.status, "progress": remote.progress}));
    }
    // Queued before the flag goes: at every moment one of the two keeps a
    // Pull from taking AniList's side.
    enqueue(st, media_id);
    st.db.keep_local_notes(media_id)?;
    st.db.set_last_synced(media_id, &now)?;
    st.db.set_pending_conflict(media_id, false)?;
    // Explicit user choice already made: push directly, deliberately
    // bypassing push_now_guarded()'s conflict check.
    push_now(st, media_id, None, Priority::Interactive).await?;
    let refreshed = local_after(st, media_id)?;
    Ok(json!({"status": refreshed.status, "progress": refreshed.progress}))
}

fn local_after(st: &Shared, media_id: i64) -> SyncResult<Media> {
    local(st, media_id)
}

/// The user's answers to which overall is right (`Db::settle_scores`). Keeping
/// this app's sends it to AniList; AniList's is already there.
pub fn settle_scores(st: &Shared, titles: &[(i64, f64)], winner: &str) -> SyncResult<Value> {
    let (changed, edit) = st.db.settle_scores(titles, winner == "anilist")?;
    let pushed = if winner == "anilist" { Vec::new() } else { changed.clone() };
    match pushed[..] {
        [one] => spawn_push(st, one),
        _ => {
            for &id in &pushed {
                enqueue(st, id);
            }
            spawn_pushes(st, pushed.clone());
        }
    }
    Ok(json!({"changed": changed, "pushed": pushed, "edit": edit}))
}

/// FR-26: the push queue is saved in the library (backlog idea 46), so a
/// push that hasn't gone through, because it failed or because the app was
/// closed first, is still sent after a restart. A failed queue write is
/// logged and never hides the push's own error. Returns whether it's queued.
fn enqueue(st: &Shared, media_id: i64) -> bool {
    st.db.queue_push(media_id).inspect_err(|e| log::error!("could not queue the push for media_id={media_id}: {e}")).is_ok()
}

/// `enqueue` for a push that failed: its account's change never goes on the
/// queue of another one that has signed in since.
fn requeue(st: &Shared, auth: &crate::db::Auth, media_id: i64) -> SyncResult<()> {
    same_account(st, auth)?;
    enqueue(st, media_id);
    Ok(())
}

/// FR-26: AniList refused this title's push outright, so it leaves the
/// retry queue (retrying would fail the same way forever) and the title is
/// flagged with AniList's reason for the user to see. The local edit stays.
fn reject(st: &Shared, media_id: i64, queued_at: Option<&str>, e: &AlError) {
    log::warn!("AniList refused the push for media_id={media_id}; not retrying: {e}");
    // Flagged before it leaves the queue, so it never looks sent (Db::unsent).
    if let Err(db) = st.db.set_push_rejected(media_id, Some(&e.to_string())) {
        log::error!("could not flag media_id={media_id} as refused by AniList: {db}");
    }
    dequeue(st, media_id, queued_at);
}

/// Takes a push that's settled off the queue. `queued_at` is the title's
/// place there, read BEFORE the push read the title: an edit made while the
/// push was on its way queued the title again, and stays queued.
fn dequeue(st: &Shared, media_id: i64, queued_at: Option<&str>) {
    let Some(queued_at) = queued_at else { return };
    if let Err(e) = st.db.unqueue_push_from(media_id, queued_at) {
        log::error!("could not take media_id={media_id} off the push queue: {e}");
    }
}

/// What a push needs to know about the account and the entry on AniList,
/// fetched fresh for every push (FR-28).
#[derive(Debug, Clone, Default)]
pub struct PushLookup {
    /// scoreFormat and the advanced-scoring categories.
    pub options: ListOptions,
    /// The entry's advanced scores as AniList has them now, if it's on the list.
    pub remote_advanced: Option<std::collections::BTreeMap<String, f64>>,
    /// Backlog idea 36: the entry's dates on AniList now; None when it isn't
    /// on the list.
    pub remote_dates: Option<ListDates>,
    /// Backlog idea 35: the entry's note on AniList now; None when it isn't
    /// on the list.
    pub remote_notes: Option<String>,
    /// FR-58: the entry's updatedAt on AniList now (AniList's clock); None
    /// when it isn't on the list.
    pub remote_updated_at: Option<String>,
}

/// Backlog idea 36: only the dates that differ from AniList's are sent, so
/// a push never rewrites a date nobody changed. Off the list, both are sent,
/// a date that isn't known as an empty one: left out, AniList fills in the
/// day it's saved.
fn date_changes(local: &ListDates, remote: Option<&ListDates>) -> DateChanges {
    let change = |mine: &Option<String>, theirs: Option<&Option<String>>| match theirs {
        Some(theirs) if theirs == mine => None,
        Some(_) => Some(mine.clone()),
        None => Some(mine.clone()),
    };
    DateChanges {
        started_at: change(&local.started_at, remote.map(|r| &r.started_at)),
        completed_at: change(&local.completed_at, remote.map(|r| &r.completed_at)),
    }
}

async fn lookup(anilist: &AniList, auth: &crate::db::Auth, local: &Media) -> SyncResult<PushLookup> {
    let (remote, options) = anilist
        .get_list_entry(&auth.access_token, auth.anilist_user_id, local.fields.anilist_id, &local.fields.media_type)
        .await?;
    let options = match options {
        Some(o) => o,
        // AniList nulls Viewer when the title isn't on the list.
        None => anilist.get_viewer(&auth.access_token).await?.options,
    };
    Ok(PushLookup {
        options,
        remote_dates: remote.as_ref().map(|r| r.dates.clone()),
        remote_notes: remote.as_ref().map(|r| r.notes.clone()),
        remote_updated_at: remote.as_ref().and_then(|r| r.updated_at.clone()),
        remote_advanced: remote.and_then(|r| r.advanced_scores),
    })
}

/// FR-24/FR-25/FR-28. Transient network failures are queued for retry
/// (FR-26); permanent errors are not, since retrying them never succeeds.
/// `lookup` is one the caller already fetched fresh for this push; when
/// None it is fetched here. Either way the format is re-checked every push.
/// It's queued first, so closing the app meanwhile doesn't lose it.
pub async fn push_now(st: &Shared, media_id: i64, lookup: Option<PushLookup>, priority: Priority) -> SyncResult<Value> {
    let auth = auth(st)?;
    enqueue(st, media_id);
    let _turn = push_lock(st, media_id).await;
    let auth = still_signed_in(st, &auth)?;
    let pushed = push_now_locked(st, &st.anilist.at(priority), &auth, media_id, lookup).await;
    note_sign_in(st, pushed.as_ref().err());
    pushed
}

/// Keeps track of whether AniList still takes the sign-in, from how a push
/// went: nothing goes out until you log in again when it doesn't.
fn note_sign_in(st: &Shared, err: Option<&SyncError>) {
    match err {
        None => st.sign_in_refused.store(false, Ordering::SeqCst),
        Some(SyncError::AniList(e @ AlError::Api { .. })) => st.sign_in_refused.store(!e.is_rejection(), Ordering::SeqCst),
        Some(_) => {} // says nothing about it
    }
}

/// FR-58: waits for this title's turn to push. Two pushes of one title must
/// never overlap: a second one that read the title before the first one's
/// save recorded the sync, and looked AniList up after that save landed,
/// would take our own save for a change made on AniList and raise a false
/// conflict. Pushes of different titles still run side by side.
pub async fn push_lock(st: &Shared, media_id: i64) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut locks = st.push_locks.lock().unwrap_or_else(|e| e.into_inner());
        // Drop locks no push holds or waits on, so the map stays small.
        locks.retain(|_, l| std::sync::Arc::strong_count(l) > 1);
        locks.entry(media_id).or_default().clone()
    };
    lock.lock_owned().await
}

async fn push_now_locked(st: &Shared, anilist: &AniList, auth: &crate::db::Auth, media_id: i64, lookup: Option<PushLookup>) -> SyncResult<Value> {
    let queued_at = st.db.push_queued_at(media_id)?;
    let local = local(st, media_id)?;
    match push_inner(st, anilist, auth, &local, lookup, queued_at.as_deref()).await {
        Err(SyncError::AniList(e)) if e.is_network() => {
            requeue(st, auth, media_id)?;
            log::warn!("push failed for media_id={media_id} (network), queued for retry");
            Err(SyncError::AniList(e))
        }
        Err(SyncError::AniList(e)) if e.is_rejection() => {
            same_account(st, auth)?;
            reject(st, media_id, queued_at.as_deref(), &e);
            Err(SyncError::AniList(e))
        }
        other => other,
    }
}

async fn push_inner(
    st: &Shared,
    anilist: &AniList,
    auth: &crate::db::Auth,
    local: &Media,
    lookup: Option<PushLookup>,
    queued_at: Option<&str>,
) -> SyncResult<Value> {
    let lookup = match lookup {
        Some(l) => l,
        None => self::lookup(anilist, auth, local).await?,
    };
    same_account(st, auth)?;
    // Backlog idea 36: the first time the dates are compared, AniList's
    // win, so a date stamped here before then never overwrites a real one.
    let backfilled;
    let local = if local.dates_synced {
        local
    } else {
        st.db.backfill_dates(local.id, lookup.remote_dates.as_ref())?;
        backfilled = self::local(st, local.id)?;
        &backfilled
    };
    let dates = date_changes(&local.dates, lookup.remote_dates.as_ref());
    // Backlog idea 35: AniList's note is compared before any push, and only
    // a note changed here and nowhere else is sent. Off the list, there's
    // none there to lose. Sent as read for this push: a later edit has its
    // own push.
    let notes_step = match &lookup.remote_notes {
        Some(remote) => settle_notes(st, local.id, remote, lookup.remote_updated_at.as_deref())?,
        None => NotesStep::Leave,
    };
    let sent_notes = match (notes_step, &lookup.remote_notes) {
        (NotesStep::Leave, Some(_)) => Some(self::local(st, local.id)?.notes),
        (NotesStep::Leave, None) => Some(local.notes.clone()).filter(|n| !n.is_empty()),
        _ => None,
    };
    let score_format = lookup.options.score_format.as_deref();
    if auth.score_format.as_deref() != score_format {
        st.db.update_score_format(score_format)?;
    }
    // FR-28: only formats with an explicit conversion are written to.
    let Some(format) = score_format.filter(|f| scoring::can_push_in(Some(f))) else {
        return Ok(json!({"synced_at": null, "score_format_drift": true}));
    };
    // While a criteria conflict is open, neither side's rating is settled:
    // pushing the local overall or criteria would overwrite AniList's, and
    // "Use AniList's" would then take back this app's own values. Status,
    // progress and repeats still push; the rating waits for the user.
    let rating = if st.db.get_criteria_conflict(local.id)?.is_some() { None } else { local.rating.as_ref() };
    // The local overall keeps its decimal; only the pushed copy is converted.
    let score = rating.and_then(|r| scoring::to_anilist_score(r.overall, format));
    let advanced = rating
        .and_then(|r| scoring::advanced_scores(&local.fields.media_type, r, &lookup.options, lookup.remote_advanced.as_ref()));
    // PRD 4.53: scores taken back here go from AniList too, instead of just
    // not being sent. `local` can be from before a rating saved since, which
    // has its own push.
    let own_scores = local.rating.as_ref().is_some_and(|r| r.source == "app");
    let cleared_at = if own_scores || st.db.get_criteria_conflict(local.id)?.is_some() { None } else { st.db.rating_cleared_at(local.id)? };
    let (score, advanced) = match &cleared_at {
        Some(_) => (score.or(Some(0.0)), scoring::cleared_advanced_scores(&local.fields.media_type, &lookup.options, lookup.remote_advanced.as_ref())),
        None => (score, advanced),
    };
    let saved = anilist
        .push_list_entry(
            &auth.access_token,
            local.fields.anilist_id,
            &local.status,
            local.progress,
            local.repeat_count,
            &dates,
            score,
            advanced.as_deref(),
            sent_notes.as_deref(),
        )
        .await?;
    same_account(st, auth)?;
    // FR-58: the sync is recorded on both clocks: ours, and the updatedAt
    // AniList stamped on this save with its own. The next check compares
    // each side with its own clock, so our own save never reads as a
    // change on AniList, and a real one is never missed, however far apart
    // the two clocks are.
    // AniList's stamp after our save can't be older than the one the lookup
    // just saw, so the later of the two is kept should it send an odd one.
    let now = now_iso();
    let remote_now = latest(saved.updated_at, lookup.remote_updated_at);
    st.db.set_synced(local.id, &now, remote_now.as_deref())?;
    saw_own(st, auth, local.fields.anilist_id, remote_now.as_deref());
    // What AniList says it stored is what the next comparison goes by, so a
    // note it altered never replaces the one written here.
    if let Some(sent) = &sent_notes {
        st.db.set_notes_synced(local.id, saved.notes.as_ref().unwrap_or(sent))?;
    }
    // A forced push (resolve, retry) leaves a note changed on both sides
    // alone, so the title is still the user's to settle.
    if notes_step == NotesStep::Ask {
        st.db.set_pending_conflict(local.id, true)?;
    }
    let entry_id = saved.id;
    // AniList now has exactly these criteria.
    if let Some(at) = &cleared_at {
        st.db.settle_cleared_rating(local.id, at)?;
    } else if let (Some(_), Some(r)) = (&advanced, rating) {
        st.db.set_criteria_synced(local.id, &r.scores())?;
    }
    // A brand-new local-only entry gets its list entry id from its first push.
    if local.anilist_list_entry_id.is_none() {
        st.db.set_anilist_list_entry_id(local.id, entry_id)?;
    }
    // Before it leaves the queue, so it never looks refused (Db::unsent).
    if local.push_rejected.is_some() {
        st.db.set_push_rejected(local.id, None)?;
    }
    // AniList can fill in a date all the same. The save is on record by now,
    // so if this fails the next push finds just the date to clear.
    let started = filled_in(&local.dates.started_at, &saved.dates.started_at);
    let completed = filled_in(&local.dates.completed_at, &saved.dates.completed_at);
    if started || completed {
        match clear_filled_in(anilist, auth, local, &saved.dates, (started, completed), remote_now.as_deref()).await {
            Ok(Some(updated_at)) => {
                same_account(st, auth)?;
                st.db.set_synced(local.id, &now, Some(&updated_at))?;
                saw_own(st, auth, local.fields.anilist_id, Some(&updated_at));
            }
            Ok(None) => {}
            Err(e) if e.is_network() => return Err(e.into()),
            Err(e) => log::warn!("clearing the date AniList filled in for media_id={} failed: {e}", local.id),
        }
    }
    dequeue(st, local.id, queued_at);
    Ok(json!({"synced_at": now, "score_format_drift": false}))
}

/// Clears the dates AniList filled in (`filled`: start, finish) on the save
/// that answered with `saved`. The wait for budget can take a minute, so the
/// entry is read again right before: a date that's another one by now was set
/// by someone, and stays. Answers with the entry's new updatedAt, or None when
/// it also changed since our save (`ours`), for the next Pull to find.
async fn clear_filled_in(anilist: &AniList, auth: &crate::db::Auth, local: &Media, saved: &ListDates, filled: (bool, bool), ours: Option<&str>) -> Result<Option<String>, AlError> {
    let f = &local.fields;
    let anilist = anilist.holding_again(2).await?;
    let (Some(entry), _) = anilist.get_list_entry(&auth.access_token, auth.anilist_user_id, f.anilist_id, &f.media_type).await? else {
        return Ok(None);
    };
    let started = filled.0 && entry.dates.started_at == saved.started_at;
    let completed = filled.1 && entry.dates.completed_at == saved.completed_at;
    if !started && !completed {
        return Ok(None);
    }
    let updated_at = anilist.clear_dates(&auth.access_token, f.anilist_id, started, completed).await?;
    Ok(updated_at.filter(|_| entry.updated_at.as_deref() == ours))
}

/// Whether AniList put the day of the save where there's no date here. It
/// goes by its own time zone, so a day off counts. Any other date is one
/// somebody set.
fn filled_in(local: &Option<String>, saved: &Option<String>) -> bool {
    let day = |d: &str| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok();
    let (None, Some(saved), Some(today)) = (local, saved.as_deref().and_then(day), day(&crate::db::today())) else { return false };
    (saved - today).num_days().abs() <= 1
}

/// The later of two optional timestamps.
fn latest(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if crate::db::ts_after(&b, &a) { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// Deletes the entry from the real AniList list BEFORE the caller deletes the
/// local row, so a failed AniList call never leaves the two diverged. A row
/// that was never synced has nothing on AniList to remove.
pub async fn delete_remote_entry(st: &Shared, media_id: i64) -> SyncResult<()> {
    let auth = auth(st)?;
    let local = local(st, media_id)?;
    if let Some(entry_id) = local.anilist_list_entry_id {
        st.anilist.delete_list_entry(&auth.access_token, entry_id).await?;
    }
    Ok(())
}

/// FR-58. Automatic pushes (background on local edits, and retries) must not
/// blindly overwrite a remote change made in the same window. A local entry
/// with NO remote counterpart is the ordinary first push, not a conflict.
/// Your edits push at interactive priority, retries in the background (FR-86).
pub async fn push_now_guarded(st: &Shared, media_id: i64, priority: Priority) -> SyncResult<Value> {
    let auth = auth(st)?;
    // The title is read only once it's this push's turn, so it sees the
    // sync the previous push recorded.
    let _turn = push_lock(st, media_id).await;
    let pushed = push_guarded_locked(st, &auth, media_id, priority).await?;
    Ok(pushed.unwrap_or_else(|| json!({"synced_at": null, "score_format_drift": false})))
}

/// `push_now_guarded` for a title on the push queue. None when it isn't
/// there any more by this push's turn: another push sent the change first.
async fn push_queued(st: &Shared, media_id: i64, priority: Priority) -> SyncResult<Option<Value>> {
    let _turn = push_lock(st, media_id).await;
    // Before the queue: another account's sign-in empties it, so what's on it
    // is this account's.
    let auth = auth(st)?;
    if st.db.push_queued_at(media_id)?.is_none() {
        return Ok(None);
    }
    push_guarded_locked(st, &auth, media_id, priority).await
}

/// Holds the turns of the look-up and the save before the look-up goes, so
/// the save never waits for budget while the entry changes on AniList. When
/// those turns are lost to a 429, a push you're waiting for looks the title up
/// again; one in the background is left to the retries. It only ever goes to
/// `auth`'s account, however long it waits. None when the change was dropped
/// from the queue in the wait (another sign-in, a restored backup).
async fn push_guarded_locked(st: &Shared, auth: &crate::db::Auth, media_id: i64, priority: Priority) -> SyncResult<Option<Value>> {
    // Off the list, the score format is a request of its own.
    let on_list = local(st, media_id)?.anilist_list_entry_id.is_some();
    let queued = st.db.push_queued_at(media_id)?.is_some();
    let mut turns = if on_list { 2 } else { 3 };
    let mut again = if priority == Priority::Background { 0 } else { crate::anilist::MAX_429_RETRIES };
    loop {
        let held = st.anilist.holding(priority, turns).await;
        let auth = still_signed_in(st, auth)?;
        if queued && st.db.push_queued_at(media_id)?.is_none() {
            return Ok(None);
        }
        let pushed = match held {
            Ok(anilist) => push_looked_up(st, &anilist, &auth, media_id, turns).await,
            Err(e) => {
                requeue(st, &auth, media_id)?;
                return Err(e.into());
            }
        };
        note_sign_in(st, pushed.as_ref().err());
        match pushed {
            Ok(Some(v)) => return Ok(Some(v)),
            Ok(None) => turns = 3, // it was on the list as far as we knew
            Err(SyncError::AniList(AlError::TurnLost)) if again > 0 => again -= 1,
            Err(e) => return Err(e),
        }
    }
}

/// One look-up and save on the turns `anilist` holds. None when the title
/// turned out to be off the list and `turns` has none for the score format.
async fn push_looked_up(st: &Shared, anilist: &AniList, auth: &crate::db::Auth, media_id: i64, turns: usize) -> SyncResult<Option<Value>> {
    let queued_at = st.db.push_queued_at(media_id)?;
    let local = local(st, media_id)?;
    let (remote, options) = match anilist
        .get_list_entry(&auth.access_token, auth.anilist_user_id, local.fields.anilist_id, &local.fields.media_type)
        .await
    {
        Ok(r) => r,
        Err(e) if e.is_network() => {
            requeue(st, auth, media_id)?;
            log::warn!("pre-push lookup failed for media_id={media_id} (network), queued for retry");
            return Err(e.into());
        }
        Err(e) => {
            same_account(st, auth)?;
            if e.is_rejection() {
                reject(st, media_id, queued_at.as_deref(), &e);
            }
            return Err(e.into());
        }
    };
    let Some(remote) = remote else {
        if turns < 3 {
            return Ok(None);
        }
        // Not on the list: AniList nulled Viewer too, so fetch it alone.
        let options = match anilist.get_viewer(&auth.access_token).await {
            Ok(viewer) => viewer.options,
            Err(e) => {
                same_account(st, auth)?;
                if e.is_network() {
                    enqueue(st, media_id);
                } else if e.is_rejection() {
                    reject(st, media_id, queued_at.as_deref(), &e);
                }
                return Err(e.into());
            }
        };
        let lookup = PushLookup { options, remote_advanced: None, remote_dates: None, remote_notes: None, remote_updated_at: None };
        return push_now_locked(st, anilist, auth, media_id, Some(lookup)).await.map(Some);
    };
    same_account(st, auth)?;
    let options = options.unwrap_or_default();
    let notes = settle_notes(st, media_id, &remote.notes, remote.updated_at.as_deref())?;
    let local = self::local(st, media_id)?;
    // An entry that already has everything this push would send is no
    // conflict: most likely our own save, with the app closed before it
    // could record the sync. Pushing it again changes nothing and records it.
    let matches = st.db.get_criteria_conflict(media_id)?.is_none() && already_on_anilist(&local, &remote, &options);
    if local.pending_conflict && matches {
        st.db.set_pending_conflict(media_id, false)?;
    }
    let outcome = detect_conflict_on_both_clocks(
        local.updated_at.as_deref(),
        remote.updated_at.as_deref(),
        local.last_synced_at.as_deref(),
        local.remote_synced_at.as_deref(),
    );
    // A flagged title waits for the user even when only AniList looks changed,
    // and so does a note changed on both sides, whatever the sync times say.
    // So does one still queued though its last change was saved, as when
    // clearing a date AniList filled in failed: the change there is newer.
    let conflict = notes == NotesStep::Ask || outcome == SyncOutcome::Conflict || (outcome == SyncOutcome::Remote && (local.pending_conflict || queued_at.is_some()));
    if conflict && !matches {
        st.db.set_pending_conflict(media_id, true)?;
        // Only an explicit POST /sync/resolve can settle a conflict.
        st.db.unqueue_push(media_id)?;
        log::warn!("automatic push skipped for media_id={media_id}: conflict with remote change");
        return Ok(Some(json!({"synced_at": null, "score_format_drift": false, "conflict": true})));
    }
    let lookup = PushLookup {
        options,
        remote_dates: Some(remote.dates),
        remote_notes: Some(remote.notes),
        remote_updated_at: remote.updated_at,
        remote_advanced: remote.advanced_scores,
    };
    push_now_locked(st, anilist, auth, media_id, Some(lookup)).await.map(Some)
}

/// Whether an AniList entry matches `local` in everything but the criteria.
/// `counts` are its progress and repeats, `score` its overall as a decimal.
fn same_entry(local: &Media, status: &str, counts: (i64, i64), dates: &ListDates, notes: &str, score: Option<f64>, format: Option<&str>) -> bool {
    let score = score.unwrap_or(0.0); // AniList's 0 is "no score"
    local.status == status
        && (local.progress, local.repeat_count) == counts
        && local.dates == *dates
        && local.notes == notes
        && local.rating.as_ref().map_or(score == 0.0, |r| scoring::same_on_anilist(r.overall, score, format))
}

/// Whether AniList's entry already holds everything a push of `local` sends.
fn already_on_anilist(local: &Media, remote: &EntryState, options: &ListOptions) -> bool {
    let mt = &local.fields.media_type;
    let theirs = remote.advanced_scores.as_ref();
    let mine = local.rating.as_ref().and_then(|r| scoring::advanced_scores(mt, r, options, theirs));
    let same_criteria = mine.is_none_or(|mine| {
        let categories = &options.for_type(mt).categories;
        categories.iter().zip(mine).all(|(c, v)| (theirs.and_then(|t| t.get(c)).copied().unwrap_or(0.0) - v).abs() < 1e-6)
    });
    let format = options.score_format.as_deref();
    same_criteria && same_entry(local, &remote.status, (remote.progress, remote.repeat_count), &remote.dates, &remote.notes, remote.score, format)
}

/// Background push for a local edit: never awaited by the request, so a slow
/// or unreachable AniList never blocks the response. It's on the saved queue
/// before this returns, so closing the app before it goes out only delays it
/// until the next run (FR-26).
pub fn spawn_push(st: &Shared, media_id: i64) {
    spawn_push_at(st, media_id, Priority::Interactive);
}

/// spawn_push at a chosen priority: FR-93 pushes a round's accepted changes
/// in the background so they never crowd out what you're doing.
pub fn spawn_push_at(st: &Shared, media_id: i64, priority: Priority) {
    let queued = st.db.is_connected() && enqueue(st, media_id);
    let st = st.clone();
    tokio::spawn(async move {
        let pushed = if queued {
            push_queued(&st, media_id, priority).await.map(|_| ())
        } else {
            push_now_guarded(&st, media_id, priority).await.map(|_| ())
        };
        if let Err(e) = pushed {
            log::warn!("background push for media_id={media_id} failed: {e}");
        }
    });
}

/// Bulk edit (PRD 4.48): sends titles already on the push queue in the
/// background, one after another. Each is looked up right before its own save
/// (`push_guarded_locked`), so a change made on AniList meanwhile is still
/// found (FR-58), and at
/// background priority a long list never holds up what you're doing (FR-86).
/// When AniList can't be reached, says to slow down, or would answer the same
/// for every title, the rest stay queued for `retry_loop`.
pub fn spawn_pushes(st: &Shared, ids: Vec<i64>) {
    let st = st.clone();
    tokio::spawn(async move {
        for (i, &media_id) in ids.iter().enumerate() {
            let stop = match push_queued(&st, media_id, Priority::Background).await {
                Ok(Some(v)) => v["score_format_drift"] == true,
                Ok(None) => false, // sent meanwhile, or the title is gone
                Err(e) => {
                    log::warn!("background push for media_id={media_id} failed: {e}");
                    // What only this title gets was refused, and left the queue.
                    st.db.push_queued_at(media_id).map_or(true, |at| at.is_some())
                }
            };
            if stop {
                log::info!("{} push(es) of a bulk edit are left to the retries", ids.len() - i);
                break;
            }
        }
    });
}

/// FR-26: runs for the app's lifetime. The queue is saved in the library, so
/// pushes left from the last run are logged at startup and retried in the
/// first round, 30 seconds in.
pub async fn retry_loop(st: Shared) {
    match st.db.queued_pushes() {
        Ok(ids) if !ids.is_empty() => log::info!("{} push(es) left from the last run will be retried", ids.len()),
        Ok(_) => {}
        Err(e) => log::error!("could not read the saved push queue: {e}"),
    }
    loop {
        tokio::time::sleep(PUSH_RETRY_INTERVAL).await;
        if st.db.is_connected() {
            retry_pushes(&st, PUSH_RETRY_SPACING).await;
        }
    }
}

/// One round of FR-26 retries at background priority (FR-86): one title at
/// a time, `spacing` apart, stopping for this round as soon as background
/// work can't go (no spare budget, or a 429 paused requests), or when
/// AniList's answer would be the same for every title (a sign-in it won't
/// take, a score format this app can't write). Returns how many titles it
/// tried.
pub async fn retry_pushes(st: &Shared, spacing: Duration) -> usize {
    let ids = match st.db.queued_pushes() {
        Ok(ids) => ids,
        Err(e) => {
            log::error!("could not read the push queue: {e}");
            return 0;
        }
    };
    let mut tried = 0;
    for media_id in ids {
        if tried > 0 {
            tokio::time::sleep(spacing).await;
        }
        if !st.anilist.is_quiet() {
            let left = st.db.queued_pushes().map(|q| q.len()).unwrap_or(0);
            log::info!("push retries wait for spare AniList budget; {left} still queued");
            break;
        }
        tried += 1;
        match push_queued(st, media_id, Priority::Background).await {
            Ok(Some(v)) if v["score_format_drift"] == true => {
                log::warn!("pushes wait: this app can't write scores in the account's score format");
                break;
            }
            Ok(Some(v)) if v["conflict"] == true => {}
            Ok(Some(_)) => log::info!("retry succeeded for media_id={media_id}"),
            Ok(None) => {} // sent meanwhile by the edit's own push
            Err(e) => {
                let queued = st.db.queued_pushes().map(|q| q.contains(&media_id)).unwrap_or(true);
                log::error!("retry failed for media_id={media_id}; {}: {e}", if queued { "still queued" } else { "given up" });
                if matches!(&e, SyncError::AniList(AlError::Api { .. })) && queued {
                    break; // a sign-in problem
                }
            }
        }
    }
    tried
}

/// FR-58. Same shape as Pull's conflicts, built from a live remote fetch.
pub async fn get_pending_conflicts(st: &Shared) -> SyncResult<Vec<Value>> {
    let auth = auth(st)?;
    let rows = st.db.get_pending_conflict_rows()?;
    let mut by_type: std::collections::HashMap<String, Vec<ListEntry>> = Default::default();
    let mut conflicts = Vec::new();
    for local in rows {
        let mt = local.fields.media_type.clone();
        if !by_type.contains_key(&mt) {
            let entries = st.anilist.get_media_list_collection(&auth.access_token, auth.anilist_user_id, &mt).await?;
            by_type.insert(mt.clone(), entries);
        }
        let remote = by_type[&mt].iter().find(|e| e.media.anilist_id == local.fields.anilist_id);
        // The user picks between the notes as they are now.
        let local = match remote {
            Some(remote) => {
                settle_notes(st, local.id, &remote.notes, remote.updated_at.as_deref())?;
                self::local(st, local.id)?
            }
            None => local,
        };
        conflicts.push(conflict_entry(&local, remote));
    }
    Ok(conflicts)
}

// ---------------------------------------------------------------- friends ----

/// FR-79: imports who you follow (everyone, or mutual follows only, per the
/// setting), and fetches no lists. Logged out, except that mutual only reads
/// your own following list with your token (see AniList::get_following).
/// At normal priority (FR-86).
pub async fn sync_friends(st: &Shared) -> SyncResult<()> {
    let auth = auth(st)?;
    let (mutual_only, _) = st.db.friend_sync_state()?;
    let token = mutual_only.then_some(auth.access_token.as_str());
    let followed = st.anilist.at(Priority::Normal).get_following(auth.anilist_user_id, mutual_only, token).await?;
    st.db.sync_followed(&followed, &now_iso())?;
    Ok(())
}

/// FR-79 after a Pull (login included: the page Pulls right after it), in the
/// background, and a failure is only logged.
pub fn sync_friends_later(st: &Shared) {
    let st = st.clone();
    tokio::spawn(async move {
        if let Err(e) = sync_friends(&st).await {
            log::warn!("friend sync failed: {e}");
        }
    });
}

/// FR-71/FR-73: fetches one friend's lists without the token and stores
/// them. `id` is set for someone who's already a friend (Refresh, the queue,
/// a comparison): they show as "fetching" meanwhile, keep their source, and
/// are marked private if AniList says so. Only one such fetch per friend
/// runs at a time: a caller arriving during one waits for it and gets its
/// answer, without a request of its own, after raising that fetch to its
/// own `priority` (FR-86). Without `id`, it's an add by username: stored as
/// a manual friend. Your own account is never stored.
pub async fn fetch_friend(st: &Shared, name: &str, id: Option<i64>, priority: Priority) -> SyncResult<FriendLookup> {
    let auth = auth(st)?;
    let anilist = st.anilist.at(priority);
    let fetching = match id {
        Some(id) => match Fetching::join(st, id, anilist.lane()).await {
            Joined::Running(fetching) => Some(fetching),
            Joined::Answered(answer) => return Ok(answer?),
        },
        None => None,
    };
    let answer = anilist.get_friend_list(name, id).await;
    match (&answer, id) {
        (Ok(FriendLookup::Found(list)), _) if list.anilist_user_id == auth.anilist_user_id => {}
        (Ok(FriendLookup::Found(list)), None) => st.db.replace_friend_list(list, &now_iso())?,
        (Ok(FriendLookup::Found(list)), Some(_)) => {
            st.db.store_friend_list(list, &now_iso())?;
        }
        (Ok(FriendLookup::Private(_)), Some(id)) => st.db.mark_friend_private(id, &now_iso())?,
        _ => {}
    }
    // Stored first, so whoever waited reads the new list.
    if let Some(fetching) = &fetching {
        fetching.answer.send_replace(Some(answer.clone()));
    }
    Ok(answer?)
}

/// Where a running friend fetch's answer arrives: None until it's in.
pub type FetchAnswer = watch::Receiver<Option<Result<FriendLookup, AlError>>>;

/// A running friend fetch: its answer, and the lane its requests go in, for
/// a caller who joins it to raise.
#[derive(Clone)]
pub struct RunningFetch {
    answer: FetchAnswer,
    lane: Lane,
}

/// A friend shows as "fetching" (GET /friends) until this is dropped, and
/// anyone fetching them meanwhile gets this fetch's answer.
struct Fetching<'a> {
    st: &'a Shared,
    id: i64,
    answer: watch::Sender<Option<Result<FriendLookup, AlError>>>,
}

enum Joined<'a> {
    Running(Fetching<'a>),
    Answered(Result<FriendLookup, AlError>),
}

impl<'a> Fetching<'a> {
    /// Starts fetching `id` in `lane`, or, if that's already running, raises
    /// it to `lane`'s priority and waits for its answer. One dropped half-way
    /// answers nothing, so this one runs then.
    async fn join(st: &'a Shared, id: i64, lane: &Lane) -> Joined<'a> {
        loop {
            let RunningFetch { answer: mut running, lane: theirs } = {
                let mut all = st.friend_fetching.lock().unwrap_or_else(|e| e.into_inner());
                match all.get(&id) {
                    Some(running) => running.clone(),
                    None => {
                        let (answer, running) = watch::channel(None);
                        all.insert(id, RunningFetch { answer: running, lane: lane.clone() });
                        return Joined::Running(Fetching { st, id, answer });
                    }
                }
            };
            st.anilist.limiter().raise(&theirs, lane.get());
            let answer = running.wait_for(Option::is_some).await.ok().and_then(|answer| answer.clone());
            if let Some(answer) = answer {
                return Joined::Answered(answer);
            }
        }
    }
}

impl Drop for Fetching<'_> {
    fn drop(&mut self) {
        self.st.friend_fetching.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

/// FR-80: the background friend-list queue, one turn per `spacing`.
pub async fn friend_queue_loop(st: Shared, spacing: Duration) {
    loop {
        tokio::time::sleep(spacing).await;
        if let Err(e) = friend_queue_step(&st).await {
            log::warn!("friend list queue: {e}");
        }
    }
}

/// One queue turn: fetches at most one friend's lists (two requests) at
/// background priority, and only while logged in, when background work could
/// go at once (FR-86: nothing else waiting or running, no 429 in the last
/// minute, spare budget). Returns whose fetch it tried.
pub async fn friend_queue_step(st: &Shared) -> SyncResult<Option<i64>> {
    if !st.db.is_connected() || !st.anilist.is_quiet() {
        return Ok(None);
    }
    let Some((id, name)) = st.db.next_friend_to_fetch()? else { return Ok(None) };
    let failed = match fetch_friend(st, &name, Some(id), Priority::Background).await {
        Ok(FriendLookup::NoSuchUser) => true,
        Ok(_) => false,
        // Not reaching AniList is the queue's problem, not this friend's:
        // the next turn tries again (after a 429, a minute later).
        Err(SyncError::AniList(e)) if e.is_network() => return Err(SyncError::AniList(e)),
        Err(SyncError::AniList(_)) => true,
        Err(e) => return Err(e),
    };
    if failed {
        st.db.skip_friend(id)?;
    }
    Ok(Some(id))
}
