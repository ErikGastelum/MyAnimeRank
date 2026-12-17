//! Rankings export (backlog idea 39): every rated title with each criterion,
//! the overall, status, progress and media type, as CSV or JSON.
//!
//! The rows are `/rankings` (`Db::get_rankings`, overall sort). Ranks count
//! within a media type, because anime and manga are never ranked against
//! each other (FR-60), so an "all" export lists the anime, then the manga,
//! each from #1.

use std::collections::HashMap;

use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};

use crate::db::{Db, DbResult, Media};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Csv,
    Json,
}

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        match s {
            "csv" => Some(Format::Csv),
            "json" => Some(Format::Json),
            _ => None,
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Csv => "csv",
            Format::Json => "json",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Format::Csv => "text/csv; charset=utf-8",
            Format::Json => "application/json",
        }
    }
}

pub const CSV_COLUMNS: [&str; 17] = [
    "rank",
    "anilist_id",
    "media_type",
    "title",
    "title_english",
    "status",
    "progress",
    "length",
    "story",
    "characters",
    "animation",
    "audio",
    "enjoyment",
    "overall",
    "rewatches",
    "scored_from",
    "rated_at",
];

/// One finished export.
pub struct Export {
    pub file_name: String,
    pub content: String,
    pub count: usize,
}

/// Scores as the app shows them, to two decimals at most.
fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Episodes for anime, chapters for manga.
fn length(m: &Media) -> Option<i64> {
    if m.fields.media_type == "manga" {
        m.fields.chapters
    } else {
        m.fields.episodes
    }
}

/// Each title's rank inside its own media type, in `items` order.
fn ranks(items: &[Media]) -> Vec<usize> {
    let mut next: HashMap<&str, usize> = HashMap::new();
    items
        .iter()
        .map(|m| {
            let n = next.entry(m.fields.media_type.as_str()).or_insert(0);
            *n += 1;
            *n
        })
        .collect()
}

/// A CSV field, quoted when it needs to be. Text starting with a formula
/// character gets a leading apostrophe, so a spreadsheet shows it as text
/// instead of running it.
fn csv_text(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{s}") } else { s.to_string() };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

fn num(v: Option<f64>) -> String {
    v.map(|v| format!("{}", round2(v))).unwrap_or_default()
}

fn int(v: Option<i64>) -> String {
    v.map(|v| v.to_string()).unwrap_or_default()
}

pub fn rankings_csv(items: &[Media]) -> String {
    // A BOM so Excel reads the file as UTF-8 (Japanese titles otherwise
    // come out garbled); other tools skip it.
    let mut out = String::from("\u{feff}");
    out.push_str(&CSV_COLUMNS.join(","));
    out.push_str("\r\n");
    for (m, rank) in items.iter().zip(ranks(items)) {
        let r = m.rating.as_ref();
        let row = [
            rank.to_string(),
            m.fields.anilist_id.to_string(),
            m.fields.media_type.clone(),
            csv_text(m.fields.title.as_deref().unwrap_or("")),
            csv_text(m.fields.title_english.as_deref().unwrap_or("")),
            m.status.clone(),
            m.progress.to_string(),
            int(length(m)),
            num(r.map(|r| r.story)),
            num(r.map(|r| r.characters)),
            num(r.and_then(|r| r.animation)),
            num(r.map(|r| r.audio)),
            num(r.map(|r| r.enjoyment)),
            num(r.map(|r| r.overall)),
            m.repeat_count.to_string(),
            r.map(|r| r.source.clone()).unwrap_or_default(),
            csv_text(r.map(|r| r.updated_at.as_str()).unwrap_or("")),
        ];
        out.push_str(&row.join(","));
        out.push_str("\r\n");
    }
    out
}

pub fn rankings_json(items: &[Media], media_type: Option<&str>) -> Value {
    let rankings: Vec<Value> = items
        .iter()
        .zip(ranks(items))
        .map(|(m, rank)| {
            let r = m.rating.as_ref();
            json!({
                "rank": rank,
                "anilist_id": m.fields.anilist_id,
                "media_type": m.fields.media_type,
                "title": m.fields.title,
                "title_english": m.fields.title_english,
                "status": m.status,
                "progress": m.progress,
                "length": length(m),
                "rewatches": m.repeat_count,
                "scores": {
                    "story": r.map(|r| round2(r.story)),
                    "characters": r.map(|r| round2(r.characters)),
                    "animation": r.and_then(|r| r.animation).map(round2),
                    "audio": r.map(|r| round2(r.audio)),
                    "enjoyment": r.map(|r| round2(r.enjoyment)),
                    "overall": r.map(|r| round2(r.overall)),
                },
                "scored_from": r.map(|r| r.source.as_str()),
                "rated_at": r.map(|r| r.updated_at.as_str()),
            })
        })
        .collect();
    json!({
        "app": "MyAnimeRank",
        "app_version": env!("CARGO_PKG_VERSION"),
        "exported_at": Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        "media_type": media_type.unwrap_or("all"),
        "count": rankings.len(),
        "rankings": rankings,
    })
}

/// Builds the export of every rated title (of `media_type`, if given).
pub fn rankings(db: &Db, format: Format, media_type: Option<&str>) -> DbResult<Export> {
    let mut items = db.get_rankings(media_type, None, None, "overall", None)?;
    // "All": anime first, then manga, each best first (the sort is stable).
    items.sort_by_key(|m| m.fields.media_type != "anime");
    let content = match format {
        Format::Csv => rankings_csv(&items),
        Format::Json => serde_json::to_string_pretty(&rankings_json(&items, media_type)).unwrap_or_default(),
    };
    let file_name = format!(
        "myanimerank-{}-rankings-{}.{}",
        media_type.unwrap_or("all"),
        Utc::now().format("%Y-%m-%d"),
        format.extension()
    );
    Ok(Export { file_name, content, count: items.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_text_quotes_and_defuses_formulas() {
        assert_eq!(csv_text("Frieren"), "Frieren");
        assert_eq!(csv_text("Hello, World"), "\"Hello, World\"");
        assert_eq!(csv_text("Say \"hi\""), "\"Say \"\"hi\"\"\"");
        assert_eq!(csv_text("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(csv_text("=a,b"), "\"'=a,b\"");
    }
}
