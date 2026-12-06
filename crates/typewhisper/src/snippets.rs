//! Snippets, as on macOS: a spoken trigger that stands as a word becomes its
//! replacement, with placeholders for the date, the time and the clipboard.
//!
//! Each snippet keeps exactly what the macOS app syncs for it, the `snippet`
//! object of a `typewhisper-sync` operation in `tw-formats`, plus its local
//! ID and usage count.

use std::collections::HashSet;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gtk::glib;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use crate::dictionary::{
    IMPORT_MAX_BYTES, Limited, LoadError, Storage, TEXT_MAX_BYTES, new_id, now,
};

pub const FILE: &str = "snippets.json";
const SCHEMA_VERSION: u32 = 1;
pub const EXPORT_NAME: &str = "snippets-export.json";

/// The placeholders the editor offers, as on macOS.
pub const DATE: &str = "{{DATE}}";
pub const TIME: &str = "{{TIME}}";
pub const CLIPBOARD: &str = "{{CLIPBOARD}}";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snippet {
    pub id: String,
    #[serde(default)]
    pub usage_count: u64,
    #[serde(flatten)]
    pub synced: tw_formats::Snippet,
}

impl Snippet {
    pub fn trigger(&self) -> &str {
        &self.synced.trigger
    }

    pub fn replacement(&self) -> &str {
        &self.synced.replacement
    }

    pub fn case_sensitive(&self) -> bool {
        self.synced.case_sensitive
    }

    pub fn enabled(&self) -> bool {
        self.synced.is_enabled
    }
}

/// What the editor fills in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub trigger: String,
    pub replacement: String,
    pub case_sensitive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invalid {
    Empty,
    Duplicate,
}

/// Triggers that differ only in case or accents are one snippet, as for
/// sync between the apps.
fn identity(trigger: &str) -> String {
    tw_formats::normalized_key(trigger)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    schema_version: u32,
    #[serde(default)]
    snippets: Vec<Snippet>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Default)]
pub struct Snippets {
    storage: Storage,
    /// By trigger, the order in which they apply on macOS.
    snippets: Vec<Snippet>,
    extra: Map<String, Value>,
}

/// Why expanding stopped early.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    /// A snippet that matched puts in the clipboard, which is not read yet.
    Clipboard,
    /// The text would grow past [`TEXT_MAX_BYTES`].
    TooLong,
}

impl Snippets {
    /// Reads the file in `dir`, as [`Self::open`] does.
    #[cfg(test)]
    pub fn load(dir: &Path) -> Self {
        Self::open(Ok(dir.to_owned()))
    }

    /// Reads the file in `dir`, the app's data folder or why there is none,
    /// as the dictionary does: a damaged file is moved aside, and one that
    /// cannot be read or moved stays as it is while nothing is saved.
    pub fn open(dir: Result<PathBuf, String>) -> Self {
        let (storage, stored) = Storage::open::<Stored>(dir, FILE);
        let mut snippets = Self {
            storage,
            ..Self::default()
        };
        if let Some(stored) = stored {
            snippets.snippets = stored.snippets;
            snippets.extra = stored.extra;
        }
        snippets.sort();
        snippets
    }

    /// Why the file could not be read, while it cannot.
    pub fn load_error(&self) -> Option<&LoadError> {
        self.storage.load_error()
    }

    /// Where a damaged file was moved when it was read, until dismissed.
    pub fn moved_aside(&self) -> Option<&Path> {
        self.storage.moved_aside()
    }

    pub fn dismiss_moved_aside(&mut self) {
        self.storage.dismiss_moved_aside();
    }

    /// Reads the file again after it could not be read.
    pub fn retry_load(&mut self) {
        if let Some(dir) = self.storage.retry_dir() {
            *self = Self::open(dir);
        }
    }

    #[cfg(test)]
    pub fn with(snippets: Vec<Snippet>) -> Self {
        let mut this = Self {
            snippets,
            ..Self::default()
        };
        this.sort();
        this
    }

    fn sort(&mut self) {
        self.snippets.sort_by(|a, b| a.trigger().cmp(b.trigger()));
    }

    pub fn all(&self) -> &[Snippet] {
        &self.snippets
    }

    pub fn get(&self, id: &str) -> Option<&Snippet> {
        self.snippets.iter().find(|s| s.id == id)
    }

    pub fn save(&self) -> io::Result<()> {
        let stored = Stored {
            schema_version: SCHEMA_VERSION,
            snippets: self.snippets.clone(),
            extra: self.extra.clone(),
        };
        self.storage.write(&serde_json::to_string_pretty(&stored)?)
    }

    pub fn check(&self, draft: &Draft, editing: Option<&str>) -> Result<(), Invalid> {
        if draft.trigger.is_empty() || draft.replacement.is_empty() {
            return Err(Invalid::Empty);
        }
        let key = identity(&draft.trigger);
        if self
            .snippets
            .iter()
            .any(|s| Some(s.id.as_str()) != editing && identity(s.trigger()) == key)
        {
            return Err(Invalid::Duplicate);
        }
        Ok(())
    }

    pub fn add(&mut self, draft: &Draft) -> Result<String, Invalid> {
        self.check(draft, None)?;
        let time = now();
        let snippet = Snippet {
            id: new_id(),
            usage_count: 0,
            synced: tw_formats::Snippet {
                trigger: draft.trigger.clone(),
                replacement: draft.replacement.clone(),
                case_sensitive: draft.case_sensitive,
                is_enabled: true,
                tags: Some(Vec::new()),
                created_at: time.clone(),
                updated_at: time,
                extra: Map::new(),
            },
        };
        let id = snippet.id.clone();
        self.snippets.push(snippet);
        self.sort();
        Ok(id)
    }

    pub fn update(&mut self, id: &str, draft: &Draft) -> Result<(), Invalid> {
        self.check(draft, Some(id))?;
        if let Some(snippet) = self.snippets.iter_mut().find(|s| s.id == id) {
            let synced = &mut snippet.synced;
            synced.trigger = draft.trigger.clone();
            synced.replacement = draft.replacement.clone();
            synced.case_sensitive = draft.case_sensitive;
            synced.updated_at = now();
        }
        self.sort();
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        if let Some(snippet) = self.snippets.iter_mut().find(|s| s.id == id)
            && snippet.synced.is_enabled != enabled
        {
            snippet.synced.is_enabled = enabled;
            snippet.synced.updated_at = now();
        }
    }

    pub fn delete(&mut self, id: &str) {
        self.snippets.retain(|s| s.id != id);
    }

    /// Whether expanding `text` reads the clipboard, so that it is read only
    /// then. It expands in the same order as `apply`, since one snippet can
    /// put in the trigger of a later one.
    pub fn need_clipboard(&self, text: &str, now: &glib::DateTime) -> bool {
        self.expand_text(text, now, None) == Err(Stop::Clipboard)
    }

    /// Expands every enabled snippet in `text`, as `SnippetService.applySnippets`
    /// on macOS, and counts each one that matched. Returns the text and
    /// whether a count changed. When the snippets would make the text longer
    /// than [`TEXT_MAX_BYTES`], which one that puts in two triggers of the
    /// next can do in a few steps, the text stays as dictated and nothing
    /// is counted.
    pub fn apply(&mut self, text: &str, now: &glib::DateTime, clipboard: &str) -> (String, bool) {
        match self.expand_text(text, now, Some(clipboard)) {
            Ok((result, used)) => {
                for index in &used {
                    self.snippets[*index].usage_count += 1;
                }
                (result, !used.is_empty())
            }
            Err(_) => {
                eprintln!(
                    "typewhisper: the snippets would make the text longer than {} bytes; \
                     it stays as dictated",
                    TEXT_MAX_BYTES.max(text.len())
                );
                (text.to_owned(), false)
            }
        }
    }

    /// The text with the snippets expanded in order, and the indices of
    /// those that matched. Without `clipboard`, stops at the first snippet
    /// that matches and puts the clipboard in. Each step counts its matches
    /// and the size they give first, and goes on only within the limit.
    fn expand_text(
        &self,
        text: &str,
        now: &glib::DateTime,
        clipboard: Option<&str>,
    ) -> Result<(String, Vec<usize>), Stop> {
        let limit = TEXT_MAX_BYTES.max(text.len());
        let mut result = text.to_owned();
        let mut used = Vec::new();
        for (index, snippet) in self.snippets.iter().enumerate() {
            if !snippet.enabled() || snippet.trigger().is_empty() {
                continue;
            }
            let Some(search) = trigger_search(snippet) else {
                continue;
            };
            let (count, matched) = Matches::new(&search, &result)
                .fold((0usize, 0usize), |(count, bytes), range| {
                    (count + 1, bytes + range.len())
                });
            if count == 0 {
                continue;
            }
            let replacement = snippet.replacement();
            if clipboard.is_none() && CLIPBOARD_PLACEHOLDER.is_match(replacement) {
                return Err(Stop::Clipboard);
            }
            let replacement = expand_within(replacement, now, clipboard.unwrap_or(""), limit)
                .ok_or(Stop::TooLong)?;
            let size = count
                .checked_mul(replacement.len())
                .and_then(|added| (result.len() - matched).checked_add(added))
                .filter(|size| *size <= limit)
                .ok_or(Stop::TooLong)?;
            let mut expanded = String::with_capacity(size);
            let mut start = 0;
            for range in Matches::new(&search, &result) {
                expanded.push_str(&result[start..range.start]);
                expanded.push_str(&replacement);
                start = range.end;
            }
            expanded.push_str(&result[start..]);
            result = expanded;
            used.push(index);
        }
        Ok((result, used))
    }

    /// All snippets as a JSON array with the fields the macOS app syncs.
    pub fn export_json(&self) -> String {
        let snippets: Vec<Value> = self
            .snippets
            .iter()
            .map(|s| {
                serde_json::json!({
                    "trigger": s.trigger(),
                    "replacement": s.replacement(),
                    "caseSensitive": s.case_sensitive(),
                    "isEnabled": s.enabled(),
                    "tags": s.synced.tags.clone().unwrap_or_default(),
                })
            })
            .collect();
        serde_json::to_string_pretty(&snippets).unwrap_or_else(|_| "[]".into())
    }

    /// Adds the snippets of an export from this app or from Windows, whose
    /// field names start in upper case. Triggers that are there already
    /// are skipped.
    pub fn import_json(&mut self, bytes: &[u8]) -> Result<Imported, ImportError> {
        if bytes.len() > IMPORT_MAX_BYTES {
            return Err(ImportError::TooLarge);
        }
        let value: Value = serde_json::from_slice(bytes).map_err(|_| ImportError::Format)?;
        let Value::Array(items) = value else {
            return Err(ImportError::Format);
        };
        let parsed = items
            .iter()
            .map(parse_item)
            .collect::<Result<Vec<_>, _>>()?;
        if parsed.is_empty() {
            return Err(ImportError::Empty);
        }
        Ok(self.add_imported(&parsed))
    }

    /// Adds the snippets of a settings backup, as [`Snippets::import_json`]
    /// reads them. One that cannot be read counts as skipped.
    pub fn import_values(&mut self, items: &[Value]) -> Imported {
        let parsed: Vec<ImportItem> = items.iter().filter_map(|i| parse_item(i).ok()).collect();
        let mut imported = self.add_imported(&parsed);
        imported.skipped += items.len() - parsed.len();
        imported
    }

    fn add_imported(&mut self, parsed: &[ImportItem]) -> Imported {
        let mut known: HashSet<String> = self
            .snippets
            .iter()
            .map(|s| identity(s.trigger()))
            .collect();
        let time = now();
        let mut imported = 0;
        for item in parsed {
            if !known.insert(identity(&item.trigger)) {
                continue;
            }
            self.snippets.push(Snippet {
                id: new_id(),
                usage_count: 0,
                synced: tw_formats::Snippet {
                    trigger: item.trigger.clone(),
                    replacement: item.replacement.clone(),
                    case_sensitive: item.case_sensitive,
                    is_enabled: item.is_enabled,
                    tags: Some(item.tags.clone()),
                    created_at: time.clone(),
                    updated_at: time.clone(),
                    extra: Map::new(),
                },
            });
            imported += 1;
        }
        self.sort();
        Imported {
            imported,
            skipped: parsed.len() - imported,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Imported {
    pub imported: usize,
    pub skipped: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    Format,
    Missing(&'static str),
    Empty,
    TooLarge,
}

struct ImportItem {
    trigger: String,
    replacement: String,
    case_sensitive: bool,
    is_enabled: bool,
    tags: Vec<String>,
}

fn parse_item(item: &Value) -> Result<ImportItem, ImportError> {
    let Value::Object(fields) = item else {
        return Err(ImportError::Format);
    };
    let field = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    };
    let text = |name: &'static str| {
        field(name)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or(ImportError::Missing(name))
    };
    let flag = |name: &str, default: bool| field(name).and_then(Value::as_bool).unwrap_or(default);
    let tags = match field("tags") {
        Some(Value::Array(tags)) => tags
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        // Windows keeps its tags in one text, separated by commas.
        Some(Value::String(tags)) => tags
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    Ok(ImportItem {
        trigger: text("trigger")?,
        replacement: text("replacement")?,
        case_sensitive: flag("caseSensitive", false),
        is_enabled: flag("isEnabled", true),
        tags,
    })
}

fn trigger_search(snippet: &Snippet) -> Option<Regex> {
    RegexBuilder::new(&regex::escape(snippet.trigger()))
        .case_insensitive(!snippet.case_sensitive())
        .build()
        .ok()
}

/// Where the snippet's trigger stands as a word in `text`, as
/// `snippetMatchRanges` on macOS: next to neither a letter, a digit, `_`
/// nor a mark. One at a time, so that counting them takes no memory.
struct Matches<'a> {
    search: &'a Regex,
    text: &'a str,
    start: usize,
}

impl<'a> Matches<'a> {
    fn new(search: &'a Regex, text: &'a str) -> Self {
        Self {
            search,
            text,
            start: 0,
        }
    }
}

impl Iterator for Matches<'_> {
    type Item = Range<usize>;

    fn next(&mut self) -> Option<Range<usize>> {
        let text = self.text;
        while self.start < text.len() {
            let found = self.search.find_at(text, self.start)?;
            if found.is_empty() {
                self.start = text.len();
                return None;
            }
            let range = found.range();
            if !is_boundary(text, range.start) || !is_boundary(text, range.end) {
                self.start = range.end;
                continue;
            }
            let previous = text[..range.start].graphemes(true).next_back();
            let next = text[range.end..].graphemes(true).next();
            if !previous.is_some_and(is_word_character) && !next.is_some_and(is_word_character) {
                self.start = range.end;
                return Some(range);
            }
            // A refused place can overlap a later one that fits.
            self.start = range.start + text[range.start..].chars().next().map_or(1, char::len_utf8);
        }
        None
    }
}

fn is_boundary(text: &str, at: usize) -> bool {
    GraphemeCursor::new(at, text.len(), true)
        .is_boundary(text, 0)
        .unwrap_or(true)
}

/// `isSnippetWordCharacter` of the macOS app.
fn is_word_character(grapheme: &str) -> bool {
    // Keycap emoji contain a digit, but separate words like other emoji.
    if grapheme.contains('\u{20E3}') {
        return false;
    }
    let Some(base) = grapheme.chars().next() else {
        return false;
    };
    base.is_alphanumeric()
        || is_connector(base)
        || is_mark(base)
        || matches!(base, '\u{200C}' | '\u{200D}')
}

/// Connector punctuation, Unicode category Pc.
fn is_connector(c: char) -> bool {
    matches!(
        c,
        '_' | '\u{203F}'
            | '\u{2040}'
            | '\u{2054}'
            | '\u{FE33}'
            | '\u{FE34}'
            | '\u{FE4D}'
            | '\u{FE4E}'
            | '\u{FE4F}'
            | '\u{FF3F}'
    )
}

fn is_mark(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

static DOUBLE: LazyLock<[(&str, Regex); 3]> = LazyLock::new(|| {
    ["DATE", "TIME", "DATETIME"].map(|name| {
        let pattern = format!(r"\{{\{{{name}(?::([^}}]+))?\}}\}}");
        (name, Regex::new(&pattern).expect("a valid pattern"))
    })
});

static SINGLE: LazyLock<[(&str, Regex); 3]> = LazyLock::new(|| {
    ["date", "time", "datetime"].map(|name| {
        let pattern = format!(r"\{{{name}(?::([^}}]+))?\}}");
        (name, Regex::new(&pattern).expect("a valid pattern"))
    })
});

/// The replacement with its placeholders filled in, in the macOS app's order.
pub fn expand(replacement: &str, now: &glib::DateTime, clipboard: &str) -> String {
    expand_within(replacement, now, clipboard, usize::MAX).unwrap_or_default()
}

/// [`expand`], or `None` when the result would be longer than `limit`
/// bytes. Each step stops as soon as its text would be longer than that,
/// and than the text it started from, so that a large date pattern takes
/// no more memory either. The clipboard goes in last, after its copies
/// are counted.
fn expand_within(
    replacement: &str,
    now: &glib::DateTime,
    clipboard: &str,
    limit: usize,
) -> Option<String> {
    let mut result = replacement.to_owned();
    for (name, regex) in DOUBLE.iter() {
        result = replace_within(&result, regex, limit, |captures, room| {
            match captures.get(1) {
                Some(format) => format_date_within(now, format.as_str(), room),
                None => Some(match *name {
                    "DATE" => locale_date(now),
                    "TIME" => locale_time(now),
                    _ => format!("{} {}", locale_date(now), locale_time(now)),
                }),
            }
        })?;
    }
    for (name, regex) in SINGLE.iter() {
        let default = match *name {
            "date" => "yyyy-MM-dd",
            "time" => "HH:mm",
            _ => "yyyy-MM-dd HH:mm",
        };
        result = replace_within(&result, regex, limit, |captures, room| {
            format_date_within(now, captures.get(1).map_or(default, |f| f.as_str()), room)
        })?;
    }
    let day = format_date(now, "EEEE");
    result = replace_within(&result, &DAY, limit, |_, _| Some(day.clone()))?;
    let year = now.year().to_string();
    result = replace_within(&result, &YEAR, limit, |_, _| Some(year.clone()))?;
    // The placeholders' own bytes make way for the clipboard's.
    let (copies, placeholders) = CLIPBOARD_PLACEHOLDER
        .find_iter(&result)
        .fold((0usize, 0usize), |(copies, bytes), found| {
            (copies + 1, bytes + found.len())
        });
    copies
        .checked_mul(clipboard.len())
        .and_then(|added| (result.len() - placeholders).checked_add(added))
        .filter(|size| *size <= limit)?;
    // One pass, so placeholders in the clipboard text stay as they are.
    Some(
        CLIPBOARD_PLACEHOLDER
            .replace_all(&result, regex::NoExpand(clipboard))
            .into_owned(),
    )
}

/// `regex.replace_all` with what `with` gives for each match, or `None` as
/// soon as the text would grow past `limit` bytes. `with` gets the room
/// that is left and may give up too.
fn replace_within(
    text: &str,
    regex: &Regex,
    limit: usize,
    mut with: impl FnMut(&regex::Captures, usize) -> Option<String>,
) -> Option<String> {
    let mut result = Limited::new(text.len(), limit.max(text.len()));
    let mut start = 0;
    for captures in regex.captures_iter(text) {
        let found = captures.get(0)?;
        result.push(&text[start..found.start()])?;
        let piece = with(&captures, result.room())?;
        result.push(&piece)?;
        start = found.end();
    }
    result.push(&text[start..])?;
    Some(result.text)
}

static CLIPBOARD_PLACEHOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{\{CLIPBOARD\}\}|\{clipboard\}").expect("a valid pattern"));
static DAY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{day\}").expect("a valid pattern"));
static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{year\}").expect("a valid pattern"));

fn glib_format(now: &glib::DateTime, format: &str) -> String {
    now.format(format)
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// The date as the locale writes it.
fn locale_date(now: &glib::DateTime) -> String {
    glib_format(now, "%x")
}

/// The hour and minute, with AM or PM where the locale uses them.
fn locale_time(now: &glib::DateTime) -> String {
    if glib_format(now, "%p").is_empty() {
        glib_format(now, "%H:%M")
    } else {
        glib_format(now, "%-I:%M %p")
    }
}

/// Formats `now` with a Unicode date pattern such as `dd.MM.yyyy`, as the
/// macOS app's `DateFormatter.dateFormat` does. Text in single quotes is
/// literal; `''` is a quote.
pub fn format_date(now: &glib::DateTime, pattern: &str) -> String {
    format_date_within(now, pattern, usize::MAX).unwrap_or_default()
}

/// [`format_date`], or `None` as soon as the text would be longer than
/// `limit` bytes.
fn format_date_within(now: &glib::DateTime, pattern: &str, limit: usize) -> Option<String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = Limited::new(pattern.len(), limit);
    let push = |out: &mut Limited, c: char| out.push(c.encode_utf8(&mut [0; 4]));
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                push(&mut out, '\'')?;
                i += 2;
                continue;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        push(&mut out, '\'')?;
                        i += 2;
                        continue;
                    }
                    break;
                }
                push(&mut out, chars[i])?;
                i += 1;
            }
            i += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            push(&mut out, c)?;
            i += 1;
            continue;
        }
        let mut count = 1;
        while chars.get(i + count) == Some(&c) {
            count += 1;
        }
        out.push(&field(now, c, count))?;
        i += count;
    }
    Some(out.text)
}

fn padded(value: i32, width: usize) -> String {
    format!("{value:0width$}")
}

fn field(now: &glib::DateTime, letter: char, count: usize) -> String {
    let text = |format: &str| glib_format(now, format);
    let initial = |format: &str| {
        text(format)
            .chars()
            .next()
            .map(String::from)
            .unwrap_or_default()
    };
    match letter {
        'y' | 'u' => match count {
            2 => padded(now.year() % 100, 2),
            _ => padded(now.year(), count),
        },
        'Y' => match count {
            2 => padded(now.week_numbering_year() % 100, 2),
            _ => padded(now.week_numbering_year(), count),
        },
        'M' | 'L' => match count {
            1 | 2 => padded(now.month(), count),
            3 => text("%b"),
            4 => text("%B"),
            _ => initial("%B"),
        },
        'd' => padded(now.day_of_month(), count),
        'D' => padded(now.day_of_year(), count),
        'E' => match count {
            1..=3 => text("%a"),
            4 => text("%A"),
            _ => initial("%A"),
        },
        'e' | 'c' => match count {
            1 | 2 => padded(now.day_of_week(), count),
            3 => text("%a"),
            4 => text("%A"),
            _ => initial("%A"),
        },
        'a' => {
            let marker = text("%p");
            if marker.is_empty() {
                if now.hour() < 12 { "AM" } else { "PM" }.to_owned()
            } else {
                marker
            }
        }
        'h' => padded((now.hour() + 11) % 12 + 1, count),
        'H' => padded(now.hour(), count),
        'k' => padded(if now.hour() == 0 { 24 } else { now.hour() }, count),
        'K' => padded(now.hour() % 12, count),
        'm' => padded(now.minute(), count),
        's' => padded(now.second(), count),
        'S' => {
            let micros = format!("{:06}", now.microsecond());
            micros
                .chars()
                .chain(std::iter::repeat('0'))
                .take(count)
                .collect()
        }
        'w' => padded(now.week_of_year(), count),
        'G' => "AD".to_owned(),
        'z' | 'Z' | 'O' | 'X' | 'x' => zone(now, letter, count),
        'v' | 'V' => text("%Z"),
        other => std::iter::repeat_n(other, count).collect(),
    }
}

/// A time zone field as ICU writes it for `DateFormatter`, by token and
/// width. Names glib does not know fall back to the GMT format, as in ICU.
fn zone(now: &glib::DateTime, letter: char, count: usize) -> String {
    let offset = now.utc_offset().as_seconds();
    match (letter, count) {
        ('z', 1..=3) => {
            // An abbreviation such as CET. For a zone without one, tzdata
            // has an offset such as "+03" there.
            let name = glib_format(now, "%Z");
            if !name.is_empty() && name.chars().all(char::is_alphabetic) {
                name
            } else {
                gmt_offset(offset, false)
            }
        }
        ('z', _) | ('Z', 4) => gmt_offset(offset, true),
        ('O', 4..) => gmt_offset(offset, true),
        ('O', _) => gmt_offset(offset, false),
        ('Z', 1..=3) => iso_offset(offset, false, false, true),
        ('Z', _) if offset == 0 => "Z".to_owned(),
        ('Z', _) => iso_offset(offset, true, false, true),
        ('X', _) if offset == 0 => "Z".to_owned(),
        (_, 1) => iso_offset(offset, false, true, false),
        (_, 2) => iso_offset(offset, false, false, false),
        (_, 3) => iso_offset(offset, true, false, false),
        (_, 4) => iso_offset(offset, false, false, true),
        _ => iso_offset(offset, true, false, true),
    }
}

fn offset_parts(offset: i64) -> (char, i64, i64, i64) {
    let sign = if offset < 0 { '-' } else { '+' };
    let seconds = offset.abs();
    (sign, seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// An offset in ISO 8601: `+01`, `+0100` or, `extended`, `+01:00`. Minutes
/// that are zero go where they are optional, and seconds show only where
/// they may and are not zero.
fn iso_offset(offset: i64, extended: bool, optional_minutes: bool, seconds: bool) -> String {
    let (sign, h, m, s) = offset_parts(offset);
    let separator = if extended { ":" } else { "" };
    let mut out = format!("{sign}{h:02}");
    if !(optional_minutes && m == 0) {
        out.push_str(&format!("{separator}{m:02}"));
    }
    if seconds && s != 0 {
        out.push_str(&format!("{separator}{s:02}"));
    }
    out
}

/// An offset in the localized GMT format: `GMT+1` or `GMT+5:30`, or `long`
/// `GMT+01:00`. As on macOS, UTC is `GMT+0`.
fn gmt_offset(offset: i64, long: bool) -> String {
    let (sign, h, m, s) = offset_parts(offset);
    let mut out = if long {
        format!("GMT{sign}{h:02}:{m:02}")
    } else if m != 0 || s != 0 {
        format!("GMT{sign}{h}:{m:02}")
    } else {
        format!("GMT{sign}{h}")
    };
    if s != 0 {
        out.push_str(&format!(":{s:02}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use serde_json::json;

    fn snippet(trigger: &str, replacement: &str) -> Snippet {
        Snippet {
            id: new_id(),
            usage_count: 0,
            synced: tw_formats::Snippet {
                trigger: trigger.into(),
                replacement: replacement.into(),
                case_sensitive: false,
                is_enabled: true,
                tags: Some(Vec::new()),
                created_at: "2026-12-03T10:00:00.000Z".into(),
                updated_at: "2026-12-03T10:00:00.000Z".into(),
                extra: Map::new(),
            },
        }
    }

    fn time() -> glib::DateTime {
        glib::DateTime::from_utc(2026, 3, 4, 9, 5, 7.25).unwrap()
    }

    fn expanded(snippets: Vec<Snippet>, text: &str) -> String {
        Snippets::with(snippets).apply(text, &time(), "copied").0
    }

    #[test]
    fn expands_triggers_that_stand_as_words() {
        let snippets = || vec![snippet("my address", "Main Street 1")];
        assert_eq!(
            expanded(snippets(), "Send it to My Address, please"),
            "Send it to Main Street 1, please"
        );
        assert_eq!(expanded(snippets(), "my addresses"), "my addresses");
        let symbols = || vec![snippet(";sig", "Best, Ada")];
        assert_eq!(expanded(symbols(), "Thanks ;sig"), "Thanks Best, Ada");
        assert_eq!(expanded(symbols(), "x;sig"), "x;sig");
        assert_eq!(expanded(symbols(), "_;sig"), "_;sig");
    }

    #[test]
    fn a_case_sensitive_trigger_needs_its_case() {
        let mut sensitive = snippet("BRB", "be right back");
        sensitive.synced.case_sensitive = true;
        let mut snippets = Snippets::with(vec![sensitive]);
        assert_eq!(snippets.apply("brb", &time(), "").0, "brb");
        let (text, counted) = snippets.apply("BRB and BRB", &time(), "");
        assert_eq!(text, "be right back and be right back");
        assert!(counted);
        assert_eq!(snippets.all()[0].usage_count, 1);
    }

    #[test]
    fn a_refused_place_does_not_hide_a_later_one() {
        assert_eq!(expanded(vec![snippet("::", "→")], "a:::b ::"), "a:::b →");
    }

    #[test]
    fn fills_in_the_placeholders() {
        let now = time();
        assert_eq!(
            expand("{date} {time} {datetime} {year}", &now, ""),
            "2026-03-04 09:05 2026-03-04 09:05 2026"
        );
        assert_eq!(
            expand("{{DATE:dd.MM.yy}} {date:d/M} {{TIME:h:mm a}}", &now, ""),
            "04.03.26 4/3 9:05 AM"
        );
        assert_eq!(expand("{{CLIPBOARD}}|{clipboard}", &now, "x"), "x|x");
        assert_eq!(
            expand("{{CLIPBOARD}}", &now, "literal {clipboard} $1"),
            "literal {clipboard} $1"
        );
        assert_eq!(
            expand("'{{DATE:'Week' w, yyyy-MM-dd'T'HH:mm:ss.SSS}}'", &now, ""),
            "'Week 10, 2026-03-04T09:05:07.250'"
        );
        // The weekday is the locale's.
        assert!(!expand("{day}", &now, "").is_empty());
        assert!(!expand("{{DATE}} {{TIME}}", &now, "").contains('{'));
    }

    #[test]
    fn writes_time_zones_by_token_and_width() {
        let at = |zone: &str| {
            let zone = glib::TimeZone::new(Some(zone));
            glib::DateTime::new(&zone, 2026, 3, 4, 9, 5, 7.0).unwrap()
        };
        // The RFC 3339 timestamp from the review.
        assert_eq!(
            format_date(&at("+01:00"), "yyyy-MM-dd'T'HH:mm:ssXXX"),
            "2026-03-04T09:05:07+01:00"
        );
        for (zone, cases) in [
            (
                "+01:00",
                [
                    ("Z", "+0100"),
                    ("ZZZ", "+0100"),
                    ("ZZZZ", "GMT+01:00"),
                    ("ZZZZZ", "+01:00"),
                    ("X", "+01"),
                    ("XX", "+0100"),
                    ("XXX", "+01:00"),
                    ("XXXX", "+0100"),
                    ("XXXXX", "+01:00"),
                    ("x", "+01"),
                    ("xxx", "+01:00"),
                    ("O", "GMT+1"),
                    ("OOOO", "GMT+01:00"),
                    ("z", "GMT+1"),
                    ("zzzz", "GMT+01:00"),
                ],
            ),
            (
                "-03:30",
                [
                    ("Z", "-0330"),
                    ("ZZZ", "-0330"),
                    ("ZZZZ", "GMT-03:30"),
                    ("ZZZZZ", "-03:30"),
                    ("X", "-0330"),
                    ("XX", "-0330"),
                    ("XXX", "-03:30"),
                    ("XXXX", "-0330"),
                    ("XXXXX", "-03:30"),
                    ("x", "-0330"),
                    ("xxx", "-03:30"),
                    ("O", "GMT-3:30"),
                    ("OOOO", "GMT-03:30"),
                    ("z", "GMT-3:30"),
                    ("zzzz", "GMT-03:30"),
                ],
            ),
            (
                "UTC",
                [
                    ("Z", "+0000"),
                    ("ZZZ", "+0000"),
                    ("ZZZZ", "GMT+00:00"),
                    ("ZZZZZ", "Z"),
                    ("X", "Z"),
                    ("XX", "Z"),
                    ("XXX", "Z"),
                    ("XXXX", "Z"),
                    ("XXXXX", "Z"),
                    ("x", "+00"),
                    ("xxx", "+00:00"),
                    ("O", "GMT+0"),
                    ("OOOO", "GMT+00:00"),
                    ("z", "UTC"),
                    ("zzzz", "GMT+00:00"),
                ],
            ),
        ] {
            let now = at(zone);
            for (pattern, expected) in cases {
                assert_eq!(format_date(&now, pattern), expected, "{zone}: {pattern}");
            }
        }
    }

    #[test]
    fn reads_the_clipboard_only_when_a_snippet_needs_it() {
        let snippets = Snippets::with(vec![
            snippet("paste here", "{{CLIPBOARD}}"),
            snippet("sig", "Ada"),
        ]);
        assert!(snippets.need_clipboard("please paste here", &time()));
        assert!(!snippets.need_clipboard("sig only", &time()));
    }

    #[test]
    fn reads_the_clipboard_for_a_snippet_another_one_puts_in() {
        let mut snippets = Snippets::with(vec![
            snippet("address", "paste here"),
            snippet("paste here", "{{CLIPBOARD}}"),
        ]);
        assert!(snippets.need_clipboard("address", &time()));
        assert_eq!(snippets.apply("address", &time(), "copied").0, "copied");
    }

    #[test]
    fn snippets_that_would_make_the_text_too_long_leave_it_as_dictated() {
        // Each step puts in two triggers of the next; the last one is large.
        let large = "x".repeat(3 * 1024 * 1024);
        let mut snippets = Snippets::with(vec![
            snippet("a1", "a2 a2"),
            snippet("a2", "a3 a3"),
            snippet("a3", &large),
            snippet("paste", "{{CLIPBOARD}}"),
        ]);
        assert!(!snippets.need_clipboard("say a1 paste", &time()));
        let (text, counted) = snippets.apply("say a1 paste", &time(), "copied");
        assert_eq!(text, "say a1 paste");
        assert!(!counted);
        assert!(snippets.all().iter().all(|s| s.usage_count == 0));
        // One step less fits.
        let (text, counted) = snippets.apply("say a2", &time(), "");
        assert_eq!(text.len(), "say ".len() + 2 * large.len() + 1);
        assert!(counted);
    }

    #[test]
    fn a_clipboard_put_in_too_often_leaves_the_text_as_dictated() {
        let mut snippets = Snippets::with(vec![snippet("paste", &"{{CLIPBOARD}}".repeat(10))]);
        let clipboard = "c".repeat(1024 * 1024);
        assert!(snippets.need_clipboard("paste", &time()));
        let (text, counted) = snippets.apply("paste", &time(), &clipboard);
        assert_eq!(text, "paste");
        assert!(!counted);
    }

    #[test]
    fn a_clipboard_that_fills_the_limit_exactly_goes_in() {
        // The placeholders, of both spellings, make way for the clipboard.
        let replacement = "{{CLIPBOARD}}{clipboard}".repeat(4);
        let mut snippets = Snippets::with(vec![snippet("paste", &replacement)]);
        let clipboard = "c".repeat(TEXT_MAX_BYTES / 8);
        let (text, counted) = snippets.apply("paste", &time(), &clipboard);
        assert_eq!(text.len(), TEXT_MAX_BYTES);
        assert!(counted);
        let clipboard = "c".repeat(TEXT_MAX_BYTES / 8 + 1);
        let (text, counted) = snippets.apply("paste", &time(), &clipboard);
        assert_eq!(text, "paste");
        assert!(!counted);
    }

    #[test]
    fn a_date_pattern_stops_once_it_would_be_too_long() {
        let now = time();
        assert_eq!(
            format_date_within(&now, "yyyy-MM-dd", 10).as_deref(),
            Some("2026-03-04")
        );
        assert_eq!(format_date_within(&now, "yyyy-MM-dd", 9), None);
        assert_eq!(format_date_within(&now, "'yyyy-MM-dd'", 9), None);
        // Each `ZO` gives `+0000GMT+0`, five times its length.
        let pattern = |repeat| format!("{{date:{}}}", "ZO".repeat(repeat));
        let fits = TEXT_MAX_BYTES / 10;
        let expanded = expand_within(&pattern(fits), &now, "", TEXT_MAX_BYTES);
        assert_eq!(expanded.map(|text| text.len()), Some(fits * 10));
        assert_eq!(
            expand_within(&pattern(fits + 1), &now, "", TEXT_MAX_BYTES),
            None
        );
        let mut snippets = Snippets::with(vec![snippet("today", &pattern(fits + 1))]);
        assert_eq!(snippets.apply("today", &now, "").0, "today");
        // A step that makes the text shorter is no problem.
        let long = "{year}".repeat(TEXT_MAX_BYTES / 4);
        let expanded = expand_within(&long, &now, "", TEXT_MAX_BYTES);
        assert_eq!(
            expanded.map(|text| text.len()),
            Some(TEXT_MAX_BYTES / 4 * 4)
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        let dir = std::env::temp_dir().join(format!("tw-snippets-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        // A folder in the file's place cannot be read, by root either.
        fs::create_dir(&path).unwrap();
        let mut snippets = Snippets::load(&dir);
        assert!(snippets.load_error().is_some());
        let draft = Draft {
            trigger: "addr".into(),
            replacement: "Main Street 1".into(),
            case_sensitive: false,
        };
        snippets.add(&draft).unwrap();
        // Refused, not a save that failed on the folder.
        let saved = snippets.save().map_err(|error| error.to_string());
        let refused = format!(
            "{} could not be read, so it is not written over",
            path.display()
        );
        let kept = path.is_dir();

        fs::remove_dir(&path).unwrap();
        let text = json!({"schemaVersion": 1, "snippets": [snippet("sig", "Ada")]}).to_string();
        fs::write(&path, &text).unwrap();
        snippets.retry_load();
        let error = snippets.load_error().cloned();
        let triggers: Vec<String> = snippets.all().iter().map(|s| s.trigger().into()).collect();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(saved, Err(refused));
        assert!(kept);
        assert_eq!(error, None);
        assert_eq!(triggers, ["sig"]);
    }

    #[test]
    fn a_damaged_file_is_moved_aside_and_without_a_folder_nothing_is_saved() {
        let dir = std::env::temp_dir().join(format!("tw-snippets-damaged-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(FILE), "{ damaged").unwrap();
        let snippets = Snippets::load(&dir);
        let aside = dir.join("snippets.json.damaged");
        let moved = snippets.moved_aside().map(Path::to_owned);
        let copy = fs::read_to_string(&aside);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(moved, Some(aside));
        assert_eq!(copy.unwrap(), "{ damaged");
        assert_eq!(snippets.load_error(), None);

        let snippets = Snippets::open(Err("HOME is not set".into()));
        assert!(snippets.load_error().is_some());
        assert_eq!(
            snippets.save().unwrap_err().to_string(),
            "the data folder for snippets.json could not be opened, so nothing is saved"
        );
    }

    #[test]
    fn checks_snippets() {
        let mut snippets = Snippets::with(vec![snippet("addr", "Main Street 1")]);
        let draft = |trigger: &str, replacement: &str| Draft {
            trigger: trigger.into(),
            replacement: replacement.into(),
            case_sensitive: false,
        };
        assert_eq!(snippets.add(&draft("", "x")), Err(Invalid::Empty));
        assert_eq!(snippets.add(&draft("x", "")), Err(Invalid::Empty));
        assert_eq!(snippets.add(&draft("ADDR", "x")), Err(Invalid::Duplicate));
        let id = snippets.all()[0].id.clone();
        assert!(snippets.update(&id, &draft("Addr", "y")).is_ok());
        assert!(snippets.add(&draft("sig", "Ada")).is_ok());
    }

    #[test]
    fn exports_and_imports() {
        let snippets = Snippets::with(vec![snippet("sig", "Best,\nAda")]);
        let exported: Value = serde_json::from_str(&snippets.export_json()).unwrap();
        assert_eq!(
            exported,
            json!([{"trigger": "sig", "replacement": "Best,\nAda", "caseSensitive": false,
                    "isEnabled": true, "tags": []}])
        );
        let mut other = Snippets::default();
        let windows = json!([
            {"Id": "1", "Trigger": "addr", "Replacement": "Main Street 1", "CaseSensitive": true,
             "IsEnabled": false, "UsageCount": 4, "Tags": "home, work"},
            {"trigger": "sig", "replacement": "Ada"},
            {"trigger": "SIG", "replacement": "Ada"}
        ]);
        let result = other.import_json(windows.to_string().as_bytes()).unwrap();
        assert_eq!(
            result,
            Imported {
                imported: 2,
                skipped: 1
            }
        );
        let addr = &other.all()[0];
        assert!(addr.case_sensitive() && !addr.enabled());
        assert_eq!(addr.synced.tags, Some(vec!["home".into(), "work".into()]));
        assert_eq!(
            other.import_json(br#"[{"trigger": "x"}]"#),
            Err(ImportError::Missing("replacement"))
        );
    }

    #[test]
    fn keeps_unknown_fields() {
        let text = json!({
            "id": "A", "usageCount": 2, "trigger": ";hello", "replacement": "Hello!",
            "caseSensitive": false, "isEnabled": true, "createdAt": "2026-07-16T09:00:00.000Z",
            "updatedAt": "2026-07-16T09:00:00.000Z", "futureField": true
        });
        let snippet: Snippet = serde_json::from_value(text.clone()).unwrap();
        assert_eq!(snippet.synced.tags, None);
        assert_eq!(serde_json::to_value(&snippet).unwrap(), text);
    }
}
