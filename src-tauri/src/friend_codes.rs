//! Friend codes (PRD 4.57 and 4.58, backlog ideas 86 and 87): how a friend
//! duel, its answers and a recommendation get from one app to another. The
//! app has no server and AniList has no place for them, so each is a short
//! code inside a message that you send however you like, and that your friend
//! pastes into their app.
//!
//! `MAR-<version>-<body>`. The body is bytes in base 62: only letters and
//! digits, because chat apps turn `_`, `*` and `--` into formatting. Its last
//! four bytes are a checksum, so a cut or altered code is told apart from a
//! good one. A code comes from someone else: everything in it is checked here,
//! and nothing in it can name a score or change the library.

use serde::{Deserialize, Serialize};

use crate::db::{criteria_for, MediaFields};
use crate::duel::{Margin, Outcome};

/// Bump it when the body changes in a way this version can't read. An older
/// app then says the code needs an update instead of misreading it.
pub const VERSION: u32 = 1;
const PREFIX: &str = "MAR-";
/// The longest pasted text looked through, and the longest body in it.
pub const MAX_TEXT: usize = 20_000;
const MAX_BODY_CHARS: usize = 3_000;

/// The pairs a duel asks, and the most a code may hold: 50 titles is one
/// AniList request.
pub const DUEL_PAIRS: usize = 10;
pub const MAX_PAIRS: usize = 25;
/// Characters in a recommendation's note.
pub const NOTE_MAX: usize = 280;
pub const NAME_MAX: usize = 40;
const DUEL_ID_BYTES: usize = 6;

/// One title of a duel, with what it takes to show it without AniList.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Title {
    pub anilist_id: i64,
    pub title: Option<String>,
    pub title_english: Option<String>,
    pub cover_url: Option<String>,
    pub year: Option<i64>,
    pub format: Option<String>,
}

impl From<&MediaFields> for Title {
    fn from(f: &MediaFields) -> Self {
        Title {
            anilist_id: f.anilist_id,
            title: f.title.clone(),
            title_english: f.title_english.clone(),
            cover_url: f.cover_url.clone(),
            year: f.year,
            format: f.format.clone(),
        }
    }
}

/// What a duel asks: which of two titles is better at one thing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question<T> {
    pub criterion: String,
    pub a: T,
    pub b: T,
}

/// An answer, as in This or That (FR-89, FR-95).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pick {
    pub result: Outcome,
    pub margin: Option<Margin>,
}

impl Pick {
    const MARGINS: [Margin; 3] = [Margin::Slightly, Margin::Clearly, Margin::Way];

    /// 0-2: `a` by each margin, 3-5: `b`, 6: about equal, 7: skipped.
    fn code(self) -> u8 {
        let margin = Self::MARGINS.iter().position(|m| *m == self.margin.unwrap_or_default()).unwrap_or(0) as u8;
        match self.result {
            Outcome::A => margin,
            Outcome::B => 3 + margin,
            Outcome::Tie => 6,
            Outcome::Skip => 7,
        }
    }

    fn from_code(code: u8) -> Option<Pick> {
        let (result, margin) = match code {
            0..=2 => (Outcome::A, Some(Self::MARGINS[code as usize])),
            3..=5 => (Outcome::B, Some(Self::MARGINS[code as usize - 3])),
            6 => (Outcome::Tie, None),
            7 => (Outcome::Skip, None),
            _ => return None,
        };
        Some(Pick { result, margin })
    }

    /// Whether two people said the same: the same title, however much better,
    /// or both about equal. None when either skipped.
    pub fn agrees(self, other: Pick) -> Option<bool> {
        (self.result != Outcome::Skip && other.result != Outcome::Skip).then_some(self.result == other.result)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Code {
    /// A duel to answer, with the sender's own picks.
    Duel { id: String, from: String, media_type: String, questions: Vec<Question<i64>>, picks: Vec<Pick> },
    /// The answers to a duel, in its order.
    Answers { id: String, from: String, picks: Vec<Pick> },
    Recommendation { from: String, anilist_id: i64, note: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeError {
    /// Nothing that looks like a code.
    Missing,
    /// Cut short, altered, or holding something that can't be.
    Damaged,
    /// Made by a version of the app that writes codes this one can't read.
    Newer,
}

const KIND_DUEL: u8 = 1;
const KIND_ANSWERS: u8 = 2;
const KIND_RECOMMENDATION: u8 = 3;

pub fn encode(code: &Code) -> String {
    let mut out = Vec::new();
    match code {
        Code::Duel { id, from, media_type, questions, picks } => {
            out.push(KIND_DUEL);
            out.extend(id_bytes(id));
            put_text(&mut out, from);
            out.push((media_type == "manga") as u8);
            out.push(questions.len() as u8);
            let criteria = criteria_for(media_type);
            for (q, pick) in questions.iter().zip(picks) {
                put_int(&mut out, q.a as u64);
                put_int(&mut out, q.b as u64);
                let criterion = criteria.iter().position(|c| *c == q.criterion).unwrap_or(0) as u8;
                out.push(criterion << 3 | pick.code());
            }
        }
        Code::Answers { id, from, picks } => {
            out.push(KIND_ANSWERS);
            out.extend(id_bytes(id));
            put_text(&mut out, from);
            out.push(picks.len() as u8);
            out.extend(picks.iter().map(|p| p.code()));
        }
        Code::Recommendation { from, anilist_id, note } => {
            out.push(KIND_RECOMMENDATION);
            put_text(&mut out, from);
            put_int(&mut out, *anilist_id as u64);
            put_text(&mut out, note);
        }
    }
    out.extend(checksum(&out).to_be_bytes());
    format!("{PREFIX}{VERSION}-{}", to_base62(&out))
}

/// Finds the code in whatever was pasted, usually the whole message. A line
/// break or space that crept into the code is read past.
pub fn decode(text: &str) -> Result<Code, CodeError> {
    let mut problem = CodeError::Missing;
    for (at, _) in text.match_indices(PREFIX) {
        let rest = &text[at + PREFIX.len()..];
        let Some((version, body)) = rest.split_once('-') else { continue };
        if version.is_empty() || version.len() > 4 || !version.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if version.parse() != Ok(VERSION) {
            // Something as long as a code, not any "MAR-2-" in a sentence.
            if body.bytes().take_while(u8::is_ascii_alphanumeric).count() >= 8 {
                problem = CodeError::Newer;
            }
            continue;
        }
        match read_body(body) {
            Ok(code) => return Ok(code),
            Err(CodeError::Newer) => problem = CodeError::Newer,
            Err(_) if problem == CodeError::Missing => problem = CodeError::Damaged,
            Err(_) => {}
        }
    }
    Err(problem)
}

fn read_body(text: &str) -> Result<Code, CodeError> {
    let mut chars = String::new();
    let is_gap = |c: char| c.is_whitespace() || matches!(c, '\u{200b}' | '\u{2060}' | '\u{feff}' | '\u{ad}');
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_alphanumeric() {
            chars.push(c);
            if chars.len() > MAX_BODY_CHARS {
                break;
            }
            continue;
        }
        // Where the code may end.
        if let Some(bytes) = from_base62(&chars).and_then(checked) {
            return parse(&bytes);
        }
        if !is_gap(c) {
            break;
        }
    }
    Err(CodeError::Damaged)
}

/// The body without its checksum, if that fits.
fn checked(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    let sum = bytes.split_off(bytes.len().checked_sub(4)?);
    (!bytes.is_empty() && checksum(&bytes).to_be_bytes()[..] == sum[..]).then_some(bytes)
}

fn parse(bytes: &[u8]) -> Result<Code, CodeError> {
    if !matches!(bytes[0], KIND_DUEL | KIND_ANSWERS | KIND_RECOMMENDATION) {
        return Err(CodeError::Newer);
    }
    parse_known(bytes[0], &mut Reader(&bytes[1..])).ok_or(CodeError::Damaged)
}

fn parse_known(kind: u8, r: &mut Reader) -> Option<Code> {
    let code = match kind {
        KIND_DUEL => {
            let (id, from) = (r.id()?, r.name()?);
            let media_type = match r.byte()? {
                0 => "anime",
                1 => "manga",
                _ => return None,
            };
            let criteria = criteria_for(media_type);
            let count = r.count()?;
            let (mut questions, mut picks) = (Vec::new(), Vec::new());
            for _ in 0..count {
                let (a, b, what) = (r.anilist_id()?, r.anilist_id()?, r.byte()?);
                let criterion = criteria.get((what >> 3) as usize)?.to_string();
                if a == b {
                    return None;
                }
                questions.push(Question { criterion, a, b });
                picks.push(Pick::from_code(what & 7)?);
            }
            Code::Duel { id, from, media_type: media_type.into(), questions, picks }
        }
        KIND_ANSWERS => {
            let (id, from, count) = (r.id()?, r.name()?, r.count()?);
            let picks = (0..count).map(|_| Pick::from_code(r.byte()?)).collect::<Option<_>>()?;
            Code::Answers { id, from, picks }
        }
        _ => {
            let (from, anilist_id) = (r.name()?, r.anilist_id()?);
            let note = clean_note(&r.text()?);
            if note.chars().count() > NOTE_MAX {
                return None;
            }
            Code::Recommendation { from, anilist_id, note }
        }
    };
    r.0.is_empty().then_some(code)
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let (head, tail) = self.0.split_at_checked(n)?;
        self.0 = tail;
        Some(head)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn int(&mut self) -> Option<u64> {
        let mut n = 0;
        for shift in (0..35).step_by(7) {
            let b = self.byte()?;
            n |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(n);
            }
        }
        None
    }
    /// AniList's ids are 32-bit.
    fn anilist_id(&mut self) -> Option<i64> {
        self.int().filter(|n| (1..=i32::MAX as u64).contains(n)).map(|n| n as i64)
    }
    fn count(&mut self) -> Option<usize> {
        self.byte().map(usize::from).filter(|n| (1..=MAX_PAIRS).contains(n))
    }
    fn text(&mut self) -> Option<String> {
        let len = usize::try_from(self.int()?).ok()?;
        Some(std::str::from_utf8(self.take(len)?).ok()?.to_string())
    }
    fn name(&mut self) -> Option<String> {
        let name = plain(&self.text()?).replace('\n', " ").trim().to_string();
        (!name.is_empty() && name.chars().count() <= NAME_MAX).then_some(name)
    }
    fn id(&mut self) -> Option<String> {
        Some(self.take(DUEL_ID_BYTES)?.iter().map(|b| format!("{b:02x}")).collect())
    }
}

fn put_int(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn put_text(out: &mut Vec<u8>, s: &str) {
    put_int(out, s.len() as u64);
    out.extend(s.as_bytes());
}

/// `id` as `Db::new_duel_id` makes it: 12 hex digits.
fn id_bytes(id: &str) -> [u8; DUEL_ID_BYTES] {
    std::array::from_fn(|i| id.get(i * 2..i * 2 + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(0))
}

/// Text without control characters, or the ones that reverse the text around
/// them and so could disguise it.
fn plain(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| *c == '\n' || !(c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')))
        .collect()
}

/// A note as it's sent and shown: plain text, with at most one empty line in
/// a row and nothing around it.
pub fn clean_note(s: &str) -> String {
    let mut out = plain(s);
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out.trim().to_string()
}

/// FNV-1a. It guards against accidents, not against someone making a code up,
/// which anyone can.
fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5, |h, b| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193))
}

const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// Digits that hold 0 to 8 bytes. Each count is different, so the length of
/// the last block says how many bytes it holds.
const BLOCK: [usize; 9] = [0, 2, 3, 5, 6, 7, 9, 10, 11];

/// Eight bytes at a time as 11 digits, about the length base64 has.
fn to_base62(bytes: &[u8]) -> String {
    let mut out: Vec<u8> = Vec::new();
    for block in bytes.chunks(8) {
        let mut n = block.iter().fold(0u64, |n, b| n << 8 | u64::from(*b));
        let mut digits = [0; 11];
        let len = BLOCK[block.len()];
        for d in digits[..len].iter_mut().rev() {
            *d = DIGITS[(n % 62) as usize];
            n /= 62;
        }
        out.extend(&digits[..len]);
    }
    out.into_iter().map(char::from).collect()
}

fn from_base62(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for block in s.as_bytes().chunks(11) {
        let len = BLOCK.iter().position(|n| *n == block.len())?;
        let mut n = 0u128;
        for c in block {
            n = n * 62 + DIGITS.iter().position(|d| d == c)? as u128;
        }
        if n >> (len * 8) != 0 {
            return None;
        }
        out.extend(&(n as u64).to_be_bytes()[8 - len..]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick(result: Outcome, margin: Option<Margin>) -> Pick {
        Pick { result, margin }
    }

    fn duel(pairs: usize) -> Code {
        let criteria = criteria_for("anime");
        Code::Duel {
            id: "00ff12ab9c7d".into(),
            from: "Erik".into(),
            media_type: "anime".into(),
            questions: (0..pairs)
                .map(|i| Question { criterion: criteria[i % 5].into(), a: 1 + i as i64 * 17_001, b: 199_999 - i as i64 })
                .collect(),
            picks: (0..pairs).map(|i| Pick::from_code((i % 8) as u8).unwrap()).collect(),
        }
    }

    fn rec(note: &str) -> Code {
        Code::Recommendation { from: "Erik".into(), anilist_id: 154_587, note: note.into() }
    }

    /// A body as an app that writes something else would seal it.
    fn sealed(mut body: Vec<u8>) -> String {
        body.extend(checksum(&body).to_be_bytes());
        format!("MAR-1-{}", to_base62(&body))
    }

    #[test]
    fn every_kind_comes_back_as_it_was() {
        let answers = Code::Answers { id: "00ff12ab9c7d".into(), from: "Aiko".into(), picks: (0..8).map(|i| Pick::from_code(i).unwrap()).collect() };
        for code in [duel(1), duel(10), duel(MAX_PAIRS), answers, rec(""), rec("Watch it 🔥\n\nTrust me, <b>really</b>")] {
            let text = encode(&code);
            assert_eq!(decode(&text), Ok(code.clone()), "{text}");
            assert!(text["MAR-1-".len()..].bytes().all(|b| b.is_ascii_alphanumeric()), "{text}");
        }
    }

    #[test]
    fn codes_are_short_enough_to_send() {
        assert!(encode(&duel(DUEL_PAIRS)).len() < 140, "{}", encode(&duel(DUEL_PAIRS)).len());
        // The longest note there is, all emoji, still fits one Discord message.
        assert!(encode(&rec(&"🔥".repeat(NOTE_MAX))).len() < 1_700);
    }

    #[test]
    fn base62_holds_any_bytes() {
        for len in 0..40usize {
            for fill in [0u8, 1, 0x7f, 0xff] {
                let bytes: Vec<u8> = (0..len).map(|i| fill.wrapping_mul(i as u8 | 1)).collect();
                assert_eq!(from_base62(&to_base62(&bytes)), Some(bytes));
                let same = vec![fill; len];
                assert_eq!(from_base62(&to_base62(&same)), Some(same));
            }
        }
        assert_eq!(from_base62("zz"), None); // more than a byte holds
        assert_eq!(from_base62("a"), None); // no block is this short
    }

    #[test]
    fn it_is_found_in_the_message_around_it() {
        let code = encode(&duel(10));
        let (head, tail) = code.split_at(40);
        for text in [
            format!("Erik challenges you!\n\n{code}\n\nsee you tonight"),
            format!("{head}\r\n{tail} and more words"),
            format!("{head}\u{200b}{tail}."),
            format!("**{code}**"),
            format!("MAR-1-notacode, sorry, this one: {code}"),
        ] {
            assert_eq!(decode(&text), Ok(duel(10)), "{text}");
        }
    }

    #[test]
    fn a_cut_or_altered_code_is_never_read() {
        let code = encode(&duel(10));
        for cut in "MAR-1-".len()..code.len() {
            assert_eq!(decode(&code[..cut]), Err(CodeError::Damaged), "cut at {cut}");
        }
        for at in "MAR-1-".len()..code.len() {
            let mut changed = code.clone().into_bytes();
            changed[at] = if changed[at] == b'x' { b'y' } else { b'x' };
            assert_eq!(decode(std::str::from_utf8(&changed).unwrap()), Err(CodeError::Damaged), "changed at {at}");
        }
        assert_eq!(decode(&code.to_lowercase().replace("mar-", "MAR-")), Err(CodeError::Damaged));
        for none in ["", "hello", "MAR-", "MAR-1", "MAR-x-abcdefghijk", "MARVEL-1-abcdefghijk"] {
            assert_eq!(decode(none), Err(CodeError::Missing), "{none}");
        }
        assert_eq!(decode(&format!("MAR-1-{}", "a".repeat(15_000))), Err(CodeError::Damaged));
    }

    #[test]
    fn a_newer_code_says_so() {
        assert_eq!(decode(&encode(&duel(3)).replace("MAR-1-", "MAR-2-")), Err(CodeError::Newer));
        // The same format with a kind of code this version hasn't heard of.
        assert_eq!(decode(&sealed(vec![9, 1, 2, 3])), Err(CodeError::Newer));
        assert_eq!(decode("MAR-2-3"), Err(CodeError::Missing));
    }

    #[test]
    fn a_made_up_code_cant_hold_what_the_app_never_writes() {
        let id = [0u8; 6];
        let with = |kind: u8, parts: &[&[u8]]| sealed([&[kind][..], &parts.concat()].concat());
        for (why, code) in [
            ("no name", with(KIND_DUEL, &[&id, &[0], &[0, 1, 5, 6, 0]])),
            ("a name of control characters", with(KIND_DUEL, &[&id, &[1, 7], &[0, 1, 5, 6, 0]])),
            ("neither anime nor manga", with(KIND_DUEL, &[&id, &[1, b'E'], &[2, 1, 5, 6, 0]])),
            ("no pairs", with(KIND_DUEL, &[&id, &[1, b'E'], &[0, 0]])),
            ("a title against itself", with(KIND_DUEL, &[&id, &[1, b'E'], &[0, 1, 5, 5, 0]])),
            ("title 0", with(KIND_DUEL, &[&id, &[1, b'E'], &[0, 1, 0, 5, 0]])),
            ("a manga's audio", with(KIND_DUEL, &[&id, &[1, b'E'], &[1, 1, 5, 6, 4 << 3]])),
            ("more pairs than fit", with(KIND_ANSWERS, &[&id, &[1, b'E'], &[26], &[0; 26]])),
            ("a pick that isn't one", with(KIND_ANSWERS, &[&id, &[1, b'E'], &[1, 8]])),
            ("something after the end", with(KIND_ANSWERS, &[&id, &[1, b'E'], &[1, 0, 0]])),
            ("an id past 32 bits", with(KIND_RECOMMENDATION, &[&[1, b'E'], &[0xff, 0xff, 0xff, 0xff, 0x7f], &[0]])),
            ("an endless number", with(KIND_RECOMMENDATION, &[&[1, b'E'], &[0xff; 12], &[0]])),
            ("a note longer than the code", with(KIND_RECOMMENDATION, &[&[1, b'E'], &[5], &[200, b'a']])),
            ("a note that isn't text", with(KIND_RECOMMENDATION, &[&[1, b'E'], &[5], &[1, 0xff]])),
        ] {
            assert_eq!(decode(&code), Err(CodeError::Damaged), "{why}");
        }
        assert_eq!(decode(&encode(&rec(&"a".repeat(NOTE_MAX + 1)))), Err(CodeError::Damaged));
    }

    #[test]
    fn hidden_characters_are_dropped_from_names_and_notes() {
        let code = Code::Recommendation { from: "Er\u{202e}ik\n".into(), anilist_id: 5, note: "\u{0}a\r\nb\n\n\n\n\u{2066}c\u{7}\n".into() };
        let Ok(Code::Recommendation { from, note, .. }) = decode(&encode(&code)) else { panic!() };
        assert_eq!((from.as_str(), note.as_str()), ("Erik", "a\nb\n\nc"));
    }

    #[test]
    fn agreeing_is_the_same_title_however_much_better() {
        use Outcome::*;
        let a = pick(A, Some(Margin::Slightly));
        assert_eq!(a.agrees(pick(A, Some(Margin::Way))), Some(true));
        assert_eq!(a.agrees(pick(B, Some(Margin::Slightly))), Some(false));
        assert_eq!(a.agrees(pick(Tie, None)), Some(false));
        assert_eq!(pick(Tie, None).agrees(pick(Tie, None)), Some(true));
        assert_eq!(a.agrees(pick(Skip, None)), None);
        assert_eq!(pick(Skip, None).agrees(pick(Skip, None)), None);
    }
}
