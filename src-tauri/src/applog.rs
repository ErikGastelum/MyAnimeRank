//! App logs and bug reports (backlog idea 41).
//!
//! Every log record still goes to stderr through env_logger (`RUST_LOG`
//! works as before), and Info and above is also kept here:
//! - in a ring of the newest `CAPACITY` records, which Settings shows;
//! - in `myanimerank.log` next to the library (desktop app only), so a
//!   session that crashed can still be reported. The file rolls over to
//!   `myanimerank.old.log` at `FILE_LIMIT` bytes, so two at most are kept.
//!
//! The AniList login token never reaches either. Every message is redacted
//! as it's captured (`redact`): the token itself once the app has loaded it
//! (`register_secret`, called by `Db::get_auth`/`save_auth`), plus anything
//! shaped like one (a JWT, or the value after `Bearer`/`access_token`).
//! A bug report runs the same redaction again over everything it packs, with
//! the current token passed in, and never includes the database or config.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use chrono::{Datelike, SecondsFormat, Timelike, Utc};
use log::{Level, LevelFilter, Log, Metadata, Record};
use serde::Serialize;

/// Records kept in memory for Settings.
pub const CAPACITY: usize = 1000;
/// A message longer than this is cut, so one huge response body can't crowd
/// out the rest of the ring.
pub const MAX_MESSAGE: usize = 4000;
/// `myanimerank.log` rolls over past this many bytes.
pub const FILE_LIMIT: u64 = 1024 * 1024;
pub const FILE_NAME: &str = "myanimerank.log";
pub const OLD_FILE_NAME: &str = "myanimerank.old.log";
pub const REDACTED: &str = "[redacted]";

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Entry {
    /// RFC 3339, UTC, milliseconds.
    pub at: String,
    /// "ERROR", "WARN" or "INFO".
    pub level: String,
    pub target: String,
    pub message: String,
}

impl Entry {
    pub fn line(&self) -> String {
        format!("{} {:<5} {}: {}", self.at, self.level, self.target, self.message)
    }
}

struct LogFile {
    dir: PathBuf,
    file: File,
    bytes: u64,
}

static RING: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static SECRETS: RwLock<Vec<String>> = RwLock::new(Vec::new());
static FILE: Mutex<Option<LogFile>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ logger ----

struct AppLogger {
    stderr: env_logger::Logger,
}

impl Log for AppLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= Level::Info || self.stderr.enabled(metadata)
    }

    fn log(&self, record: &Record) {
        let to_stderr = self.stderr.matches(record);
        let to_ring = record.level() <= Level::Info;
        if !to_stderr && !to_ring {
            return;
        }
        // Redacted once, for the console too.
        let message = redact(&record.args().to_string(), &[]);
        if to_stderr {
            self.stderr.log(
                &Record::builder()
                    .args(format_args!("{message}"))
                    .level(record.level())
                    .target(record.target())
                    .module_path(record.module_path())
                    .file(record.file())
                    .line(record.line())
                    .build(),
            );
        }
        if to_ring {
            capture(record.level(), record.target(), &message);
        }
    }

    fn flush(&self) {
        self.stderr.flush();
        if let Some(f) = lock(&FILE).as_mut() {
            let _ = f.file.flush();
        }
    }
}

/// Installs the logger (once; later calls do nothing) and a panic hook that
/// logs the panic first, so a crash shows up in the log file.
pub fn init() {
    let stderr = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).build();
    let max = stderr.filter().max(LevelFilter::Info);
    if log::set_boxed_logger(Box::new(AppLogger { stderr })).is_err() {
        return;
    }
    log::set_max_level(max);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        default_hook(info);
    }));
}

/// Adds one record, redacted, to the ring and the log file.
pub fn capture(level: Level, target: &str, message: &str) {
    let mut message = redact(message, &[]);
    if message.len() > MAX_MESSAGE {
        let mut cut = MAX_MESSAGE;
        while !message.is_char_boundary(cut) {
            cut -= 1;
        }
        message.truncate(cut);
        message.push_str(" …");
    }
    let entry = Entry {
        at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        level: level.as_str().to_string(),
        target: target.to_string(),
        message,
    };
    write_file(&entry.line());
    let mut ring = lock(&RING);
    if ring.len() >= CAPACITY {
        ring.pop_front();
    }
    ring.push_back(entry);
}

/// The newest `limit` records at `min` or more severe, oldest first.
pub fn recent(min: Level, limit: usize) -> Vec<Entry> {
    let ring = lock(&RING);
    let mut out: Vec<Entry> = ring
        .iter()
        .rev()
        .filter(|e| e.level.parse::<Level>().map(|l| l <= min).unwrap_or(true))
        .take(limit)
        .cloned()
        .collect();
    out.reverse();
    out
}

// -------------------------------------------------------------- log file ----

/// Starts writing captured records to `dir/myanimerank.log`. Desktop app
/// only; tests and `--serve` keep logs in memory.
pub fn set_file_dir(dir: &Path) {
    let open = || -> std::io::Result<LogFile> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(FILE_NAME);
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata()?.len();
        Ok(LogFile { dir: dir.to_path_buf(), file, bytes })
    };
    match open() {
        Ok(f) => *lock(&FILE) = Some(f),
        // Logged to stderr and the ring only, which is all there is now.
        Err(e) => log::warn!("can't write the log file in {}: {e}", dir.display()),
    }
}

/// Where the log file is, if one is being written.
pub fn file_dir() -> Option<PathBuf> {
    lock(&FILE).as_ref().map(|f| f.dir.clone())
}

fn write_file(line: &str) {
    let mut guard = lock(&FILE);
    let Some(f) = guard.as_mut() else { return };
    if f.bytes >= FILE_LIMIT {
        let _ = f.file.flush();
        let current = f.dir.join(FILE_NAME);
        let _ = std::fs::rename(&current, f.dir.join(OLD_FILE_NAME));
        match OpenOptions::new().create(true).append(true).open(&current) {
            Ok(file) => {
                f.file = file;
                f.bytes = 0;
            }
            Err(_) => {
                *guard = None;
                return;
            }
        }
    }
    if writeln!(f.file, "{line}").is_ok() {
        f.bytes += line.len() as u64 + 1;
    }
}

fn read_capped(path: &Path) -> Option<String> {
    let mut buf = Vec::new();
    File::open(path).ok()?.take(FILE_LIMIT * 2).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

// ------------------------------------------------------------- redaction ----

/// Remembers the login token so it's cut from every later message. Short
/// strings are ignored: redacting them would mangle ordinary text.
pub fn register_secret(secret: &str) {
    if secret.len() < 8 {
        return;
    }
    if SECRETS.read().unwrap_or_else(|e| e.into_inner()).iter().any(|s| s == secret) {
        return;
    }
    SECRETS.write().unwrap_or_else(|e| e.into_inner()).push(secret.to_string());
}

/// A JWT's characters (base64url plus the dots between its parts).
fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '/' | '=')
}

/// Where a value after a key like `access_token=` stops.
fn value_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';' | '}' | ')' | ']' | '<' | '>')
}

const KEYS: [&str; 5] = ["bearer ", "access_token=", "access_token\":\"", "access_token\": \"", "access_token: "];

/// `text` without the registered secrets, `extra`, any JWT, or the value
/// after `Bearer ` or an `access_token` key.
pub fn redact(text: &str, extra: &[&str]) -> String {
    let mut out = text.to_string();
    let secrets = SECRETS.read().unwrap_or_else(|e| e.into_inner()).clone();
    for s in secrets.iter().map(String::as_str).chain(extra.iter().copied()) {
        if s.len() >= 8 && out.contains(s) {
            out = out.replace(s, REDACTED);
        }
    }
    out = redact_after_keys(&out);
    redact_jwts(&out)
}

fn redact_after_keys(text: &str) -> String {
    let lower = text.to_ascii_lowercase(); // same byte offsets as `text`
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let hit = KEYS.iter().filter_map(|k| lower[i..].find(k).map(|at| (i + at, k.len()))).min();
        let Some((at, key_len)) = hit else { break };
        let start = at + key_len;
        out.push_str(&text[i..start]);
        if text[start..].starts_with(REDACTED) {
            // Already cut (a registered secret): keep it as it is.
            out.push_str(REDACTED);
            i = start + REDACTED.len();
            continue;
        }
        let end = text[start..].find(value_end).map(|n| start + n).unwrap_or(text.len());
        if end > start {
            out.push_str(REDACTED);
        }
        i = end;
    }
    out.push_str(&text[i.min(text.len())..]);
    out
}

fn redact_jwts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("eyJ") {
        // Only at the start of a token, not inside a longer word.
        let boundary = rest[..at].chars().next_back().map(|c| !token_char(c)).unwrap_or(true);
        let len = rest[at..].find(|c: char| !token_char(c)).unwrap_or(rest.len() - at);
        let run = &rest[at..at + len];
        out.push_str(&rest[..at]);
        if boundary && len >= 20 && run.contains('.') {
            out.push_str(REDACTED);
        } else {
            out.push_str(run);
        }
        rest = &rest[at + len..];
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------- bug report ----

/// A zip for a bug report: `about.txt` (the `about` text), `recent.log` (the
/// ring) and the log files, each redacted again with `secrets` (the current
/// token). Nothing else: no database, no config.
pub fn bug_report(about: &str, secrets: &[&str]) -> Vec<u8> {
    let recent: String = recent(Level::Info, CAPACITY).iter().map(|e| e.line() + "\n").collect();
    let mut files: Vec<(String, String)> = vec![
        ("about.txt".into(), redact(about, secrets)),
        ("recent.log".into(), redact(&recent, secrets)),
    ];
    if let Some(dir) = file_dir() {
        if let Some(f) = lock(&FILE).as_mut() {
            let _ = f.file.flush();
        }
        for name in [OLD_FILE_NAME, FILE_NAME] {
            if let Some(text) = read_capped(&dir.join(name)) {
                files.push((name.into(), redact(&text, secrets)));
            }
        }
    }
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(n, t)| (n.as_str(), t.as_bytes())).collect();
    zip_stored(&refs)
}

/// The default file name for a bug report saved now.
pub fn bug_report_name() -> String {
    format!("myanimerank-bug-report-{}.zip", Utc::now().format("%Y%m%d-%H%M%S"))
}

// --------------------------------------------------------------------- zip ----
// A plain (stored, uncompressed) zip: a bug report is a few hundred KB of
// text at most, which isn't worth a compression dependency in a binary that's
// meant to stay small.

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// Builds a zip of `files` with no compression.
pub fn zip_stored(files: &[(&str, &[u8])]) -> Vec<u8> {
    let now = Utc::now();
    let dos_time = ((now.hour() << 11) | (now.minute() << 5) | (now.second() / 2)) as u16;
    let dos_date = (((now.year().max(1980) - 1980) as u32) << 9 | now.month() << 5 | now.day()) as u16;
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let size = data.len() as u32;
        let name = name.as_bytes();
        // Local file header. Flag bit 11: the name is UTF-8.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&dos_time.to_le_bytes());
        out.extend_from_slice(&dos_date.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        // Central directory entry.
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&dos_time.to_le_bytes());
        central.extend_from_slice(&dos_date.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0u8; 8]); // extra, comment, disk, internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let central_offset = out.len() as u32;
    let count = files.len() as u16;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 4]); // disk numbers
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn redacts_values_after_keys_and_jwts() {
        let jwt = "eyJ0eXAiOiJKV1QiLCJhbGciOiJSUzI1NiJ9.eyJhdWQiOiIxIn0.c2lnbmF0dXJl";
        assert_eq!(redact("Authorization: Bearer abc.def-123", &[]), "Authorization: Bearer [redacted]");
        assert_eq!(redact("cb?access_token=XYZ123&token_type=Bearer", &[]), "cb?access_token=[redacted]&token_type=Bearer");
        assert_eq!(redact(r#"{"access_token":"s3cret"}"#, &[]), r#"{"access_token":"[redacted]"}"#);
        assert_eq!(redact(&format!("got {jwt} back"), &[]), "got [redacted] back");
        assert_eq!(redact("plain text, nothing here", &[]), "plain text, nothing here");
        // Redacting twice changes nothing.
        let once = redact("Bearer abc&access_token=xyz", &[]);
        assert_eq!(once, "Bearer [redacted]&access_token=[redacted]");
        assert_eq!(redact(&once, &[]), once);
        assert_eq!(redact("Bearer opaque-token-1234567890", &["opaque-token-1234567890"]), "Bearer [redacted]");
        // Not a JWT: too short, or no dots.
        assert_eq!(redact("eyJhbGci", &[]), "eyJhbGci");
        assert_eq!(redact("abc opaque-token-1234567890 xyz", &["opaque-token-1234567890"]), "abc [redacted] xyz");
    }
}
