//! The dictionary, as on macOS: terms, which go to the engines that take
//! them, and corrections, which replace text after the transcription.
//!
//! Each entry keeps exactly what the macOS app syncs for it, the
//! `dictionary` object of a `typewhisper-sync` operation in `tw-formats`,
//! plus its local ID and usage count. So the sync can later write its
//! operations from the file as it is.
//!
//! Corrections apply as in the macOS app's `DictionaryService`: the longest
//! original first, literal text only where it stands as a word, never again
//! inside a place that already reads as the replacement, and regular
//! expressions with a literal replacement.
//!
//! A file that cannot be read is never written over: until it can be read,
//! or a damaged one has been moved aside, nothing is saved to it.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use gtk::glib;
use regex::{Regex, RegexBuilder};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unicode_segmentation::UnicodeSegmentation;

/// The file in the app's data folder.
pub const FILE: &str = "dictionary.json";
const SCHEMA_VERSION: u32 = 1;
/// The longest list of terms for an engine that names no limit, as on macOS.
pub const PROMPT_MAX_CHARS: usize = 600;
/// What an export is called, as on macOS.
pub const EXPORT_NAME: &str = "dictionary-export.json";
/// Imports larger than this are refused, as on Windows.
pub const IMPORT_MAX_BYTES: usize = 5_000_000;
/// The longest text, in bytes, that snippets and corrections may make of a
/// dictation, eight times the clipboard text a snippet may put in. A
/// dictation that is longer already may keep its length. The macOS app has
/// no such limit; it only stops regular expressions after 250 ms.
pub const TEXT_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Term,
    Correction,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Term => "term",
            Kind::Correction => "correction",
        }
    }

    /// The macOS app reads an unknown type as a term.
    fn parse(value: &str) -> Self {
        if value == "correction" {
            Kind::Correction
        } else {
            Kind::Term
        }
    }
}

/// One entry as it is saved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    #[serde(default)]
    pub usage_count: u64,
    #[serde(flatten)]
    pub synced: tw_formats::DictionaryEntry,
}

impl Entry {
    pub fn kind(&self) -> Kind {
        Kind::parse(&self.synced.entry_type)
    }

    pub fn original(&self) -> &str {
        &self.synced.original
    }

    pub fn replacement(&self) -> Option<&str> {
        self.synced.replacement.as_deref()
    }

    pub fn case_sensitive(&self) -> bool {
        self.synced.case_sensitive
    }

    pub fn is_regex(&self) -> bool {
        self.kind() == Kind::Correction && self.synced.is_regex
    }

    pub fn enabled(&self) -> bool {
        self.synced.is_enabled
    }

    /// Learned from the user's edits on another device.
    pub fn auto_learned(&self) -> bool {
        self.synced.extra.get("source").and_then(Value::as_str) == Some("autoLearned")
    }

    fn identity(&self) -> String {
        identity(self.kind(), self.original(), self.is_regex())
    }
}

/// What the editor fills in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub original: String,
    /// For corrections only.
    pub replacement: String,
    pub case_sensitive: bool,
    /// For corrections only.
    pub is_regex: bool,
}

/// Why an entry cannot be saved, in the macOS app's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invalid {
    Empty,
    Regex,
    Duplicate,
}

/// When two entries count as the same, as on macOS: a regular expression by
/// its exact pattern, other entries by their original in lower case.
fn identity(kind: Kind, original: &str, is_regex: bool) -> String {
    if kind == Kind::Correction && is_regex {
        return tw_formats::dictionary_item_id("correction", original, true);
    }
    format!("{}:{}", kind.as_str(), original.to_lowercase())
}

/// The time now as the macOS app writes it, `2026-07-16T10:00:00.000Z`.
pub fn now() -> String {
    let now = glib::DateTime::now_utc().expect("the clock gives a valid time");
    let seconds = now
        .format("%Y-%m-%dT%H:%M:%S")
        .map(|s| s.to_string())
        .unwrap_or_default();
    format!("{seconds}.{:03}Z", now.microsecond() / 1000)
}

pub fn new_id() -> String {
    glib::uuid_string_random().to_uppercase()
}

/// A pattern this build can apply, or `None`.
pub fn compile(pattern: &str, case_sensitive: bool) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .ok()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    schema_version: u32,
    #[serde(default)]
    entries: Vec<Entry>,
    /// What a newer version wrote, kept.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// Why the dictionary or the snippets could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError {
    pub path: PathBuf,
    pub problem: LoadProblem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadProblem {
    /// The file is there but cannot be read, with the system's reason.
    Unreadable(String),
    /// The file is damaged and cannot be moved aside, with the reason.
    Damaged(String),
}

impl LoadError {
    /// What `save` returns while the file stays unread.
    fn refused(&self) -> io::Error {
        io::Error::other(format!(
            "{} could not be read, so it is not written over",
            self.path.display()
        ))
    }
}

/// Reads the JSON file at `path`. `Ok(None)` means a new file may be
/// written there: there is none, or a damaged one was moved aside.
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, LoadError> {
    let failed = |problem| LoadError {
        path: path.to_owned(),
        problem,
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            eprintln!("typewhisper: {} cannot be read: {error}", path.display());
            return Err(failed(LoadProblem::Unreadable(error.to_string())));
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Some(value)),
        Err(error) => {
            eprintln!("typewhisper: {} is damaged: {error}", path.display());
            match move_aside(path) {
                Ok(aside) => {
                    eprintln!("typewhisper: it was moved to {}", aside.display());
                    Ok(None)
                }
                Err(error) => {
                    eprintln!("typewhisper: it cannot be moved aside: {error}");
                    Err(failed(LoadProblem::Damaged(error.to_string())))
                }
            }
        }
    }
}

/// Renames a damaged file to `<name>.damaged`, or `<name>.damaged-2` and
/// so on, so that an earlier damaged copy stays.
fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default();
    for number in 1..=100 {
        let mut aside = OsString::from(name);
        aside.push(".damaged");
        if number > 1 {
            aside.push(format!("-{number}"));
        }
        let aside = path.with_file_name(aside);
        match std::fs::symlink_metadata(&aside) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return std::fs::rename(path, &aside).map(|()| aside);
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "there are 100 damaged copies already",
    ))
}

/// The dictionary and its file.
#[derive(Default)]
pub struct Dictionary {
    path: Option<PathBuf>,
    /// Set while the file cannot be read; nothing is saved then.
    load_error: Option<LoadError>,
    entries: Vec<Entry>,
    extra: Map<String, Value>,
    /// The enabled corrections in the order they apply.
    prepared: Vec<Prepared>,
}

impl Dictionary {
    /// Reads the file in `dir`. A damaged file is moved aside; one that
    /// cannot be read or moved stays as it is, and the dictionary starts
    /// empty without saving until [`Self::load_error`] is gone.
    pub fn load(dir: &Path) -> Self {
        Self::read(dir.join(FILE))
    }

    fn read(path: PathBuf) -> Self {
        let mut dictionary = match read_json::<Stored>(&path) {
            Ok(Some(stored)) => Self {
                entries: stored.entries,
                extra: stored.extra,
                ..Self::default()
            },
            Ok(None) => Self::default(),
            Err(error) => Self {
                load_error: Some(error),
                ..Self::default()
            },
        };
        dictionary.path = Some(path);
        dictionary.prepare();
        dictionary
    }

    /// Why the file could not be read, while it cannot.
    pub fn load_error(&self) -> Option<&LoadError> {
        self.load_error.as_ref()
    }

    /// Reads the file again after it could not be read.
    pub fn retry_load(&mut self) {
        if self.load_error.is_some()
            && let Some(path) = self.path.clone()
        {
            *self = Self::read(path);
        }
    }

    #[cfg(test)]
    pub fn with_entries(entries: Vec<Entry>) -> Self {
        let mut dictionary = Self {
            entries,
            ..Self::default()
        };
        dictionary.prepare();
        dictionary
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn save(&self) -> io::Result<()> {
        if let Some(error) = &self.load_error {
            return Err(error.refused());
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        let stored = Stored {
            schema_version: SCHEMA_VERSION,
            entries: self.entries.clone(),
            extra: self.extra.clone(),
        };
        let text = serde_json::to_string_pretty(&stored)?;
        tw_platform::files::write_private(path, text.as_bytes())
    }

    /// Checks an entry before it is saved; `editing` is the entry it replaces.
    pub fn check(&self, kind: Kind, draft: &Draft, editing: Option<&str>) -> Result<(), Invalid> {
        if draft.original.is_empty() {
            return Err(Invalid::Empty);
        }
        let is_regex = kind == Kind::Correction && draft.is_regex;
        if is_regex && compile(&draft.original, draft.case_sensitive).is_none() {
            return Err(Invalid::Regex);
        }
        let key = identity(kind, &draft.original, is_regex);
        if self
            .entries
            .iter()
            .any(|e| Some(e.id.as_str()) != editing && e.identity() == key)
        {
            return Err(Invalid::Duplicate);
        }
        Ok(())
    }

    /// Adds an entry the user made; returns its ID.
    pub fn add(&mut self, kind: Kind, draft: &Draft) -> Result<String, Invalid> {
        self.check(kind, draft, None)?;
        let time = now();
        let entry = Entry {
            id: new_id(),
            usage_count: 0,
            synced: tw_formats::DictionaryEntry {
                entry_type: kind.as_str().to_owned(),
                original: draft.original.clone(),
                replacement: (kind == Kind::Correction).then(|| draft.replacement.clone()),
                case_sensitive: draft.case_sensitive,
                is_enabled: true,
                is_regex: kind == Kind::Correction && draft.is_regex,
                created_at: time.clone(),
                updated_at: time,
                extra: Map::new(),
            },
        };
        let id = entry.id.clone();
        self.entries.push(entry);
        self.prepare();
        Ok(id)
    }

    pub fn update(&mut self, id: &str, draft: &Draft) -> Result<(), Invalid> {
        let Some(kind) = self.get(id).map(Entry::kind) else {
            return Ok(());
        };
        self.check(kind, draft, Some(id))?;
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            let synced = &mut entry.synced;
            synced.original = draft.original.clone();
            synced.replacement = (kind == Kind::Correction).then(|| draft.replacement.clone());
            synced.case_sensitive = draft.case_sensitive;
            synced.is_regex = kind == Kind::Correction && draft.is_regex;
            synced.updated_at = now();
        }
        self.prepare();
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id)
            && entry.synced.is_enabled != enabled
        {
            entry.synced.is_enabled = enabled;
            entry.synced.updated_at = now();
            self.prepare();
        }
    }

    pub fn delete(&mut self, id: &str) {
        self.entries.retain(|e| e.id != id);
        self.prepare();
    }

    fn prepare(&mut self) {
        let mut corrections: Vec<(usize, &Entry)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.enabled() && e.kind() == Kind::Correction)
            .collect();
        corrections.sort_by(|(_, a), (_, b)| application_order(a, b));
        self.prepared = corrections
            .into_iter()
            .filter_map(|(index, entry)| Prepared::new(index, entry))
            .collect();
    }

    /// The enabled terms, trimmed, each once regardless of case and accents,
    /// sorted as the macOS app loads them.
    pub fn terms(&self) -> Vec<String> {
        let mut terms: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| e.enabled() && e.kind() == Kind::Term)
            .map(|e| e.original().trim())
            .filter(|t| !t.is_empty())
            .collect();
        terms.sort_unstable();
        let mut seen = HashSet::new();
        terms
            .into_iter()
            .filter(|t| seen.insert(tw_formats::normalized_key(t)))
            .map(str::to_owned)
            .collect()
    }

    /// The terms for an engine as one line, as many as fit in `max_chars`,
    /// or `None` without terms. As in `PluginDictionaryTerms.prompt`.
    pub fn terms_prompt(&self, max_chars: usize) -> Option<String> {
        let mut prompt = String::new();
        let mut length = 0;
        for term in self.terms() {
            let separator = if prompt.is_empty() { 0 } else { 2 };
            let next = length + separator + term.chars().count();
            if next > max_chars {
                break;
            }
            if separator > 0 {
                prompt.push_str(", ");
            }
            prompt.push_str(&term);
            length = next;
        }
        (!prompt.is_empty()).then_some(prompt)
    }

    /// Applies the enabled corrections to `text`, and counts each one that
    /// changed it. Returns the text and whether a count changed. A
    /// correction that would make the text longer than [`TEXT_MAX_BYTES`]
    /// is skipped, as the macOS app skips a regular expression that runs
    /// out of time.
    pub fn apply_corrections(&mut self, text: &str) -> (String, bool) {
        let limit = TEXT_MAX_BYTES.max(text.len());
        let mut result = text.to_owned();
        let mut counted = false;
        for prepared in &self.prepared {
            let Some(after) = prepared.apply(&result, limit) else {
                eprintln!(
                    "typewhisper: a correction would make the text longer than {limit} bytes; \
                     it is skipped"
                );
                continue;
            };
            if after != result {
                if let Some(entry) = self.entries.get_mut(prepared.index) {
                    entry.usage_count += 1;
                    counted = true;
                }
                result = after;
            }
        }
        (result, counted)
    }

    /// The whole dictionary in the macOS app's export format.
    pub fn export_json(&self) -> String {
        let entries: Vec<Value> = self.entries.iter().map(exported).collect();
        // serde_json keeps the order of insertion; the macOS export sorts the keys.
        serde_json::to_string_pretty(&entries).unwrap_or_else(|_| "[]".into())
    }

    /// Adds the entries of an export from macOS, Windows or this app.
    /// Entries that are there already are skipped, as on macOS.
    pub fn import_json(&mut self, bytes: &[u8]) -> Result<Imported, ImportError> {
        let parsed = parse_import(bytes)?;
        if parsed.is_empty() {
            return Err(ImportError::Empty);
        }
        let mut known: HashSet<String> = self.entries.iter().map(Entry::identity).collect();
        let mut imported = 0;
        let time = now();
        for item in &parsed {
            if !known.insert(identity(item.kind, &item.original, item.is_regex)) {
                continue;
            }
            let mut extra = Map::new();
            if let Some(source) = &item.source {
                extra.insert("source".into(), Value::String(source.clone()));
            }
            if let Some(similarity) = item.ctc_min_similarity {
                extra.insert("ctcMinSimilarity".into(), similarity.into());
            }
            self.entries.push(Entry {
                id: new_id(),
                usage_count: 0,
                synced: tw_formats::DictionaryEntry {
                    entry_type: item.kind.as_str().to_owned(),
                    original: item.original.clone(),
                    replacement: item.replacement.clone(),
                    case_sensitive: item.case_sensitive,
                    is_enabled: item.is_enabled,
                    is_regex: item.is_regex,
                    created_at: time.clone(),
                    updated_at: time.clone(),
                    extra,
                },
            });
            imported += 1;
        }
        self.prepare();
        Ok(Imported {
            imported,
            skipped: parsed.len() - imported,
        })
    }
}

/// What an import added.
#[derive(Debug, PartialEq, Eq)]
pub struct Imported {
    pub imported: usize,
    pub skipped: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportError {
    /// Not a JSON array of entries.
    Format,
    /// An entry lacks a field, by its name.
    Missing(&'static str),
    Empty,
    TooLarge,
}

/// Longest original first, then the original's UTF-8 bytes, and literal
/// text before a regular expression with the same original, as on macOS.
fn application_order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    let length = |e: &Entry| e.original().trim().graphemes(true).count();
    length(b)
        .cmp(&length(a))
        .then_with(|| a.original().as_bytes().cmp(b.original().as_bytes()))
        .then_with(|| a.is_regex().cmp(&b.is_regex()))
}

fn exported(entry: &Entry) -> Value {
    let mut map = std::collections::BTreeMap::new();
    map.insert("type", Value::from(entry.kind().as_str()));
    map.insert("original", Value::from(entry.original()));
    map.insert("caseSensitive", Value::from(entry.case_sensitive()));
    map.insert("isEnabled", Value::from(entry.enabled()));
    if let Some(replacement) = entry.replacement() {
        map.insert("replacement", Value::from(replacement));
    }
    if entry.is_regex() {
        map.insert("isRegex", Value::from(true));
    }
    if entry.kind() == Kind::Term
        && let Some(similarity) = entry.synced.extra.get("ctcMinSimilarity")
        && similarity.is_number()
    {
        map.insert("ctcMinSimilarity", similarity.clone());
    }
    if entry.kind() == Kind::Correction && entry.auto_learned() {
        map.insert("source", Value::from("autoLearned"));
    }
    Value::Object(map.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

struct ImportItem {
    kind: Kind,
    original: String,
    replacement: Option<String>,
    case_sensitive: bool,
    is_regex: bool,
    is_enabled: bool,
    ctc_min_similarity: Option<f64>,
    source: Option<String>,
}

/// Reads the macOS export (`type`, `original`, …) and the Windows one
/// (`EntryType`, `Original`, …), whose names differ in case.
fn parse_import(bytes: &[u8]) -> Result<Vec<ImportItem>, ImportError> {
    if bytes.len() > IMPORT_MAX_BYTES {
        return Err(ImportError::TooLarge);
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ImportError::Format)?;
    let Value::Array(items) = value else {
        return Err(ImportError::Format);
    };
    items
        .iter()
        .map(|item| {
            let Value::Object(fields) = item else {
                return Err(ImportError::Format);
            };
            let field = |name: &str| {
                fields
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value)
            };
            let original = field("original")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or(ImportError::Missing("original"))?;
            let kind = match field("type").or_else(|| field("entryType")) {
                Some(Value::String(kind)) => Kind::parse(kind),
                // Windows writes its enum as a number when no converter is set.
                Some(Value::Number(n)) if n.as_u64() == Some(1) => Kind::Correction,
                _ => Kind::Term,
            };
            let replacement = if kind == Kind::Correction {
                Some(
                    field("replacement")
                        .and_then(Value::as_str)
                        .ok_or(ImportError::Missing("replacement"))?
                        .to_owned(),
                )
            } else {
                None
            };
            let flag =
                |name: &str, default: bool| field(name).and_then(Value::as_bool).unwrap_or(default);
            let is_regex = kind == Kind::Correction && flag("isRegex", false);
            // A pattern the `regex` crate cannot compile, such as one with
            // lookaround from the macOS or Windows app, is kept: it stays in
            // the list and changes nothing (`Prepared::new` skips it).
            let case_sensitive = flag("caseSensitive", false);
            let ctc_min_similarity = (kind == Kind::Term)
                .then(|| {
                    field("ctcMinSimilarity")
                        .or_else(|| field("ctc_min_similarity"))
                        .and_then(Value::as_f64)
                })
                .flatten()
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 1.0));
            let source = match field("source") {
                Some(Value::String(s)) if s == "autoLearned" => Some(s.clone()),
                Some(Value::Number(n)) if n.as_u64() == Some(1) => Some("autoLearned".into()),
                _ => None,
            }
            .filter(|_| kind == Kind::Correction);
            Ok(ImportItem {
                kind,
                original: original.to_owned(),
                replacement,
                case_sensitive,
                is_regex,
                is_enabled: flag("isEnabled", true),
                ctc_min_similarity,
                source,
            })
        })
        .collect()
}

/// How a literal correction finds its original, as on macOS.
#[derive(Debug, PartialEq, Eq)]
enum Policy {
    /// Only whitespace: the whole text must be it.
    Exact,
    /// Letters, digits or CJK: only where it stands as a word.
    Boundary,
    /// Only symbols, such as `...`: anywhere.
    Substring,
}

fn policy(original: &str) -> Policy {
    let trimmed = original.trim();
    if trimmed.is_empty() {
        Policy::Exact
    } else if trimmed.graphemes(true).any(is_word_like) {
        Policy::Boundary
    } else {
        Policy::Substring
    }
}

/// Where the original matches inside its own replacement, overlapping
/// places too, by their byte ranges in the replacement. A match in the text
/// whose surroundings read as the rest of the replacement is not replaced
/// again, which would turn `GitHub.com` into `GitHub.com.com`. Only the
/// ranges are kept, so that a replacement that holds its original many
/// times takes no more memory than its own length.
struct Contexts {
    /// By start; the ends rise with them.
    ranges: Vec<Range<usize>>,
    case_sensitive: bool,
    /// How many bytes of the replacement one byte of the text can match
    /// at most: 1 when only the same bytes match, otherwise the longest
    /// character of the replacement.
    stretch: usize,
}

impl Contexts {
    /// A match of the whole replacement is left out: replacing it again
    /// gives the same text.
    fn new(search: &Regex, replacement: &str, case_sensitive: bool) -> Self {
        let mut ranges = Vec::new();
        let mut start = 0;
        while start < replacement.len() {
            let Some(m) = search.find_at(replacement, start) else {
                break;
            };
            if m.is_empty() {
                break;
            }
            if !(m.start() == 0 && m.end() == replacement.len()) {
                ranges.push(m.range());
            }
            start = next_boundary(replacement, m.start());
        }
        let stretch = if case_sensitive {
            1
        } else {
            replacement.chars().map(char::len_utf8).max().unwrap_or(1)
        };
        Self {
            ranges,
            case_sensitive,
            stretch,
        }
    }

    /// Whether the match at `range` of `text` sits inside text that reads as
    /// `replacement`.
    fn hold(&self, replacement: &str, text: &str, range: &Range<usize>) -> bool {
        // Places whose rest of the replacement cannot fit around the match
        // are skipped without comparing.
        let before = range.start.saturating_mul(self.stretch);
        let after = (text.len() - range.end).saturating_mul(self.stretch);
        let last = self.ranges.partition_point(|r| r.start <= before);
        let first = self
            .ranges
            .partition_point(|r| replacement.len() - r.end > after);
        self.ranges[first..last.max(first)].iter().any(|place| {
            reads_backward(
                &text[..range.start],
                &replacement[..place.start],
                self.case_sensitive,
            ) && reads_forward(
                &text[range.end..],
                &replacement[place.end..],
                self.case_sensitive,
            )
        })
    }
}

/// Whether `text` ends with `part`, in either case unless `case_sensitive`.
fn reads_backward(text: &str, part: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        return text.ends_with(part);
    }
    let mut chars = text.chars().rev();
    part.chars()
        .rev()
        .all(|p| chars.next().is_some_and(|c| same_letter(c, p)))
}

/// Whether `text` starts with `part`, in either case unless `case_sensitive`.
fn reads_forward(text: &str, part: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        return text.starts_with(part);
    }
    let mut chars = text.chars();
    part.chars()
        .all(|p| chars.next().is_some_and(|c| same_letter(c, p)))
}

/// Two characters that differ at most in case, close to the case folding of
/// the search: `K` and the Kelvin sign, `s` and `ſ`, `σ` and `ς`. The
/// dotless `ı` and the dotted `İ` match only themselves there, though their
/// upper or lower case is an ASCII letter.
fn same_letter(a: char, b: char) -> bool {
    if a == b {
        return true;
    }
    let turkish_i = |c: char| matches!(c, '\u{130}' | '\u{131}');
    !turkish_i(a)
        && !turkish_i(b)
        && (a.to_lowercase().eq(b.to_lowercase()) || a.to_uppercase().eq(b.to_uppercase()))
}

/// A text being built that gives up past `limit` bytes.
pub(crate) struct Limited {
    pub(crate) text: String,
    limit: usize,
}

impl Limited {
    pub(crate) fn new(capacity: usize, limit: usize) -> Self {
        Self {
            text: String::with_capacity(capacity.min(limit)),
            limit,
        }
    }

    /// The bytes that may still be added.
    pub(crate) fn room(&self) -> usize {
        self.limit - self.text.len()
    }

    pub(crate) fn push(&mut self, piece: &str) -> Option<()> {
        if piece.len() > self.room() {
            return None;
        }
        self.text.push_str(piece);
        Some(())
    }
}

enum Matcher {
    Regex(Regex),
    Literal {
        policy: Policy,
        search: Regex,
        contexts: Contexts,
    },
}

struct Prepared {
    index: usize,
    matcher: Matcher,
    original: String,
    replacement: String,
    case_sensitive: bool,
}

impl Prepared {
    fn new(index: usize, entry: &Entry) -> Option<Self> {
        let replacement = entry.replacement()?.to_owned();
        let case_sensitive = entry.case_sensitive();
        let original = entry.original().to_owned();
        let matcher = if entry.is_regex() {
            // A pattern this build cannot compile does nothing, as on macOS.
            Matcher::Regex(compile(&original, case_sensitive)?)
        } else {
            let search = compile(&regex::escape(&original), case_sensitive)?;
            let contexts = Contexts::new(&search, &replacement, case_sensitive);
            Matcher::Literal {
                policy: policy(&original),
                search,
                contexts,
            }
        };
        Some(Self {
            index,
            matcher,
            original,
            replacement,
            case_sensitive,
        })
    }

    /// The text with this correction applied, or `None` when that would
    /// be longer than `limit` bytes.
    fn apply(&self, text: &str, limit: usize) -> Option<String> {
        match &self.matcher {
            Matcher::Regex(regex) => {
                // As `replace_all` with `NoExpand`, within the limit.
                let replacement = expanded_replacement(&self.replacement);
                let mut result = Limited::new(text.len(), limit);
                let mut start = 0;
                for found in regex.find_iter(text) {
                    result.push(&text[start..found.start()])?;
                    result.push(&replacement)?;
                    start = found.end();
                }
                result.push(&text[start..])?;
                Some(result.text)
            }
            Matcher::Literal {
                policy: Policy::Exact,
                ..
            } => {
                let same = if self.case_sensitive {
                    text == self.original
                } else {
                    text.to_lowercase() == self.original.to_lowercase()
                };
                if !same {
                    Some(text.to_owned())
                } else if self.replacement.len() <= limit {
                    Some(self.replacement.clone())
                } else {
                    None
                }
            }
            Matcher::Literal {
                policy: Policy::Boundary,
                search,
                contexts,
            } => self.replace_words(text, search, contexts, limit),
            Matcher::Literal {
                policy: Policy::Substring,
                search,
                contexts,
            } => {
                let mut result = Limited::new(text.len(), limit);
                let mut start = 0;
                for found in search.find_iter(text) {
                    if found.is_empty() {
                        break;
                    }
                    result.push(&text[start..found.start()])?;
                    if contexts.hold(&self.replacement, text, &found.range()) {
                        result.push(found.as_str())?;
                    } else {
                        result.push(&self.replacement)?;
                    }
                    start = found.end();
                }
                result.push(&text[start..])?;
                Some(result.text)
            }
        }
    }

    /// `replacingBoundaryMatches` of the macOS app.
    fn replace_words(
        &self,
        text: &str,
        search: &Regex,
        contexts: &Contexts,
        limit: usize,
    ) -> Option<String> {
        let trimmed = self.original.trim();
        if trimmed.is_empty() {
            return Some(text.to_owned());
        }
        let mut result = Limited::new(text.len(), limit);
        // Text before `start` is in `result`; the search goes on from `from`,
        // which a rejected match moves only one character on, so it cannot
        // hide an overlapping match that stands as a word.
        let mut start = 0;
        let mut from = 0;
        while let Some(found) = search.find_at(text, from) {
            if found.is_empty() {
                break;
            }
            let range = found.range();
            let word = trim_whitespace(text, &range);
            if !word.is_empty()
                && !contexts.hold(&self.replacement, text, &range)
                && is_word_match(text, &word, trimmed)
            {
                let (replaced, with) = if self.replacement.is_empty() {
                    let deleted = deletion_range(text, &range, start);
                    let separator = separator_after_deleting(text, &deleted);
                    (deleted, separator)
                } else {
                    (range, self.replacement.as_str())
                };
                result.push(&text[start..replaced.start])?;
                result.push(with)?;
                start = replaced.end;
                from = start;
            } else {
                from = next_boundary(text, range.start);
            }
        }
        result.push(&text[start..])?;
        Some(result.text)
    }
}

fn next_boundary(text: &str, at: usize) -> usize {
    text[at..]
        .chars()
        .next()
        .map_or(text.len(), |c| at + c.len_utf8())
}

/// The replacement of a regular expression: literal, `$1` included, with
/// `\s`, `\n`, `\r`, `\t` and `\\` as on macOS and Windows.
fn expanded_replacement(replacement: &str) -> String {
    let mut result = String::with_capacity(replacement.len());
    let mut chars = replacement.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            result.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => result.push(' '),
            Some('n') => result.push('\n'),
            Some('r') => result.push('\r'),
            Some('t') => result.push('\t'),
            Some('\\') => result.push('\\'),
            Some(other) => {
                result.push('\\');
                result.push(other);
            }
            None => result.push('\\'),
        }
    }
    result
}

fn trim_whitespace(text: &str, range: &Range<usize>) -> Range<usize> {
    let slice = &text[range.clone()];
    let start = range.start + (slice.len() - slice.trim_start().len());
    let end = range.end - (slice.len() - slice.trim_end().len());
    start..end.max(start)
}

/// The grapheme before `at` and the one at it.
fn neighbours<'a>(text: &'a str, range: &Range<usize>) -> (Option<&'a str>, Option<&'a str>) {
    (
        text[..range.start].graphemes(true).next_back(),
        text[range.end..].graphemes(true).next(),
    )
}

/// `isBoundaryMatch` of the macOS app.
fn is_word_match(text: &str, range: &Range<usize>, original: &str) -> bool {
    let (previous, next) = neighbours(text, range);
    if is_all(original, is_katakana) {
        return !previous.is_some_and(is_katakana) && !next.is_some_and(is_katakana);
    }
    if is_all(original, is_latin_or_number) {
        return !previous.is_some_and(is_latin_or_number) && !next.is_some_and(is_latin_or_number);
    }
    let starts = !previous.is_some_and(is_word_like) || previous.is_some_and(is_particle);
    let ends = !next.is_some_and(is_word_like)
        || next.is_some_and(is_particle)
        || (original.graphemes(true).count() > 1 && starts_with_particle(&text[range.end..]));
    starts && ends
}

/// What a correction with an empty replacement removes: the match and the
/// whitespace after it, or before it at the end of a phrase.
fn deletion_range(text: &str, range: &Range<usize>, lower_limit: usize) -> Range<usize> {
    let mut start = range.start;
    let mut end = range.end;
    let after = &text[end..];
    if after.starts_with(char::is_whitespace) {
        end += after.len() - after.trim_start().len();
    } else if consumes_leading_whitespace(text, range) {
        let before = &text[lower_limit..start];
        start -= before.len() - before.trim_end().len();
    }
    start..end
}

fn consumes_leading_whitespace(text: &str, range: &Range<usize>) -> bool {
    let matched = &text[range.clone()];
    !matched.is_empty() && (!matched.ends_with(char::is_whitespace) || range.end == text.len())
}

/// A space where removing a word would join two others.
fn separator_after_deleting(text: &str, range: &Range<usize>) -> &'static str {
    let (previous, next) = neighbours(text, range);
    let next_is_word = next.is_some_and(is_latin_or_number);
    if next_is_word
        && previous.is_some_and(|p| {
            is_latin_or_number(p) || matches!(p, "," | "." | "!" | "?" | ";" | ":")
        })
    {
        " "
    } else {
        ""
    }
}

fn is_all(text: &str, test: fn(&str) -> bool) -> bool {
    !text.is_empty()
        && text
            .graphemes(true)
            .all(|g| test(g) || g.chars().all(char::is_whitespace))
}

/// Combining marks, which `CharacterSet.alphanumerics` counts with the
/// letters; the common blocks are enough after a letter.
fn is_mark(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

fn is_alphanumeric(c: char) -> bool {
    c.is_alphanumeric() || is_mark(c)
}

fn is_katakana(grapheme: &str) -> bool {
    grapheme
        .chars()
        .all(|c| matches!(c as u32, 0x30A0..=0x30FF | 0x31F0..=0x31FF | 0xFF66..=0xFF9D))
}

fn is_latin_or_number(grapheme: &str) -> bool {
    grapheme
        .chars()
        .all(|c| is_alphanumeric(c) && (c as u32) < 0x3000)
}

pub(crate) fn is_word_like(grapheme: &str) -> bool {
    grapheme.chars().any(|c| {
        is_alphanumeric(c)
            || matches!(c as u32,
                0x3040..=0x30FF | 0x3400..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x323AF
                    | 0xFF66..=0xFF9D)
    })
}

/// Japanese particles after which a word may follow without a space.
fn is_particle(grapheme: &str) -> bool {
    matches!(
        grapheme,
        "で" | "に" | "の" | "は" | "を" | "が" | "も" | "と" | "へ" | "よ"
    )
}

fn starts_with_particle(text: &str) -> bool {
    [
        "から", "まで", "より", "には", "では", "にも", "でも", "とは", "との", "へは", "への",
        "だけ", "など",
    ]
    .iter()
    .any(|p| text.starts_with(p))
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use super::*;
    use serde_json::json;

    /// A folder of its own for a test, gone after it.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tw-dictionary-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// `work`'s result, or a failure when it takes longer than `seconds`.
    fn within<T: Send + 'static>(seconds: u64, work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(seconds))
            .expect("the work ends in time")
    }

    fn term(original: &str) -> Draft {
        Draft {
            original: original.into(),
            ..Draft::default()
        }
    }

    fn entry(kind: Kind, original: &str, replacement: Option<&str>) -> Entry {
        Entry {
            id: new_id(),
            usage_count: 0,
            synced: tw_formats::DictionaryEntry {
                entry_type: kind.as_str().into(),
                original: original.into(),
                replacement: replacement.map(Into::into),
                case_sensitive: false,
                is_enabled: true,
                is_regex: false,
                created_at: "2026-12-03T10:00:00.000Z".into(),
                updated_at: "2026-12-03T10:00:00.000Z".into(),
                extra: Map::new(),
            },
        }
    }

    fn correction(original: &str, replacement: &str) -> Entry {
        entry(Kind::Correction, original, Some(replacement))
    }

    fn regex(pattern: &str, replacement: &str) -> Entry {
        let mut e = correction(pattern, replacement);
        e.synced.is_regex = true;
        e
    }

    fn corrected(entries: Vec<Entry>, text: &str) -> String {
        Dictionary::with_entries(entries).apply_corrections(text).0
    }

    #[test]
    fn replaces_whole_words_only_and_ignores_case() {
        let entries = || vec![correction("kubernetees", "Kubernetes")];
        assert_eq!(
            corrected(entries(), "Deploy to Kubernetees today."),
            "Deploy to Kubernetes today."
        );
        assert_eq!(corrected(entries(), "kuberneteesx"), "kuberneteesx");
        let mut sensitive = correction("Kubernetees", "Kubernetes");
        sensitive.synced.case_sensitive = true;
        assert_eq!(corrected(vec![sensitive], "kubernetees"), "kubernetees");
    }

    #[test]
    fn does_not_correct_text_that_reads_as_the_replacement_already() {
        let entries = || vec![correction("github", "GitHub.com")];
        assert_eq!(corrected(entries(), "on github"), "on GitHub.com");
        assert_eq!(corrected(entries(), "on GitHub.com"), "on GitHub.com");
        let dots = || vec![correction("...", "…")];
        assert_eq!(corrected(dots(), "wait... now"), "wait… now");
    }

    #[test]
    fn text_that_reads_as_the_replacement_stays_in_any_case_and_where_matches_overlap() {
        let entries = || vec![correction("github", "GitHub.com")];
        assert_eq!(corrected(entries(), "on GITHUB.COM"), "on GITHUB.COM");
        let entries = || vec![correction("über", "Über-Daten")];
        assert_eq!(
            corrected(entries(), "ÜBER-DATEN über"),
            "ÜBER-DATEN Über-Daten"
        );
        let dashes = || vec![correction("-", "--")];
        assert_eq!(corrected(dashes(), "a - b"), "a -- b");
        assert_eq!(corrected(dashes(), "a -- b"), "a -- b");
        assert_eq!(corrected(dashes(), "a --- b"), "a --- b");
        // A correction of the case alone still applies.
        assert_eq!(
            corrected(vec![correction("github", "GitHub")], "github"),
            "GitHub"
        );
    }

    #[test]
    fn the_dotless_i_reads_as_itself_alone_as_in_the_search() {
        let entries = || vec![correction("com", "altın.com")];
        assert_eq!(corrected(entries(), "altın.com"), "altın.com");
        assert_eq!(corrected(entries(), "ALTIN.COM"), "ALTIN.altın.com");
        assert_eq!(corrected(entries(), "altin.com"), "altin.altın.com");
    }

    #[test]
    fn a_replacement_that_holds_its_original_many_times_prepares_quickly() {
        // A copy of the text before and after each of these places, and a
        // pattern for each, took 100 MB and minutes before.
        let dots = ".".repeat(10_000);
        let expected = format!("Wait{dots} Then");
        let text = within(10, move || {
            let mut dictionary = Dictionary::with_entries(vec![correction(".", &dots)]);
            dictionary.apply_corrections("Wait. Then").0
        });
        assert_eq!(text, expected);
    }

    #[test]
    fn a_correction_that_would_make_the_text_too_long_is_skipped() {
        let mut dictionary = Dictionary::with_entries(vec![
            regex(".", &"x".repeat(1000)),
            correction("teh", "the"),
        ]);
        let (text, counted) = dictionary.apply_corrections(&"teh ".repeat(2500));
        assert_eq!(text, "the ".repeat(2500));
        assert!(counted);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [0, 1]);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        let folder = Folder::new("unreadable");
        let path = folder.0.join(FILE);
        let text = json!({"schemaVersion": 1, "entries": [correction("teh", "the")]}).to_string();
        fs::write(&path, &text).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
        // Root reads it anyway, and the case cannot happen.
        let readable = fs::read(&path).is_ok();
        let mut dictionary = Dictionary::load(&folder.0);
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        let saved = dictionary.save();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        if readable {
            return;
        }
        assert!(saved.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn says_why_the_file_cannot_be_read_and_reads_it_once_it_can() {
        let folder = Folder::new("retry");
        let path = folder.0.join(FILE);
        let text = json!({"schemaVersion": 1, "entries": [correction("teh", "the")]}).to_string();
        fs::write(&path, &text).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read(&path).is_ok();
        let mut dictionary = Dictionary::load(&folder.0);
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        if readable {
            return;
        }
        let error = dictionary.load_error().cloned().unwrap();
        assert_eq!(error.path, path);
        assert!(matches!(error.problem, LoadProblem::Unreadable(_)));
        assert!(dictionary.entries().is_empty());
        dictionary.retry_load();
        assert_eq!(dictionary.load_error(), None);
        assert_eq!(dictionary.entries()[0].original(), "teh");
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        assert!(dictionary.save().is_ok());
    }

    #[test]
    fn a_damaged_file_that_cannot_be_moved_aside_is_not_written_over() {
        let folder = Folder::new("stuck");
        let path = folder.0.join(FILE);
        fs::write(&path, "{ damaged").unwrap();
        fs::set_permissions(&folder.0, Permissions::from_mode(0o500)).unwrap();
        // Root may rename anyway, and the case cannot happen.
        let writable = fs::File::create(folder.0.join("probe")).is_ok();
        let mut dictionary = Dictionary::load(&folder.0);
        fs::set_permissions(&folder.0, Permissions::from_mode(0o700)).unwrap();
        if writable {
            return;
        }
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        let _ = dictionary.save();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ damaged");
    }

    #[test]
    fn a_damaged_file_is_moved_aside_next_to_an_earlier_one() {
        let folder = Folder::new("damaged");
        let path = folder.0.join(FILE);
        let earlier = folder.0.join("dictionary.json.damaged");
        fs::write(&earlier, "earlier").unwrap();
        fs::write(&path, "{ damaged").unwrap();
        let mut dictionary = Dictionary::load(&folder.0);
        assert_eq!(fs::read_to_string(&earlier).unwrap(), "earlier");
        let aside = folder.0.join("dictionary.json.damaged-2");
        assert_eq!(fs::read_to_string(aside).unwrap(), "{ damaged");
        // A new file may be written once the damaged one is aside.
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        assert!(dictionary.save().is_ok());
        assert_eq!(Dictionary::load(&folder.0).entries().len(), 1);
    }

    #[test]
    fn an_empty_replacement_removes_the_word_and_its_space() {
        let entries = || vec![correction("um", "")];
        assert_eq!(corrected(entries(), "So um we start"), "So we start");
        assert_eq!(corrected(entries(), "We start um"), "We start");
        assert_eq!(corrected(entries(), "Well, um yes"), "Well, yes");
        assert_eq!(corrected(entries(), "umbrella"), "umbrella");
    }

    #[test]
    fn a_rejected_match_does_not_hide_an_overlapping_word() {
        let entries = || vec![correction("no no", "no")];
        assert_eq!(corrected(entries(), "piano no no"), "piano no");
        let entries = || vec![correction("no no", "")];
        assert_eq!(corrected(entries(), "piano no no today"), "piano today");
    }

    #[test]
    fn the_longest_original_applies_first() {
        let entries = vec![
            correction("type", "Type"),
            correction("type whisper", "TypeWhisper"),
        ];
        assert_eq!(
            corrected(entries, "I use type whisper"),
            "I use TypeWhisper"
        );
    }

    #[test]
    fn regular_expressions_replace_literally_with_escapes() {
        let entries = vec![regex(r"(\d+) ?percent", r"$1\s%")];
        assert_eq!(corrected(entries, "50 percent"), "$1 %");
        let entries = vec![regex(r"\bteh\b", "the")];
        assert_eq!(
            corrected(entries, "Teh end of teh day"),
            "the end of the day"
        );
        // A pattern this build cannot compile does nothing.
        let entries = vec![regex(r"(?<=a)b", "c")];
        assert_eq!(corrected(entries, "ab"), "ab");
    }

    #[test]
    fn japanese_words_end_at_particles() {
        let entries = || vec![correction("タイプ", "TypeWhisper")];
        assert_eq!(corrected(entries(), "タイプを使う"), "TypeWhisperを使う");
        assert_eq!(corrected(entries(), "タイプライター"), "タイプライター");
    }

    #[test]
    fn counts_corrections_that_changed_the_text() {
        let mut dictionary = Dictionary::with_entries(vec![
            correction("recieve", "receive"),
            correction("teh", "the"),
        ]);
        let (text, counted) = dictionary.apply_corrections("I recieve mail");
        assert_eq!(text, "I receive mail");
        assert!(counted);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [1, 0]);
        assert!(!dictionary.apply_corrections("nothing").1);
    }

    #[test]
    fn the_prompt_takes_terms_once_until_the_limit() {
        let dictionary = Dictionary::with_entries(vec![
            entry(Kind::Term, " Kubernetes ", None),
            entry(Kind::Term, "kubernetes", None),
            entry(Kind::Term, "Café", None),
            entry(Kind::Term, "cafe", None),
            entry(Kind::Term, "TypeWhisper", None),
            correction("x", "y"),
        ]);
        assert_eq!(
            dictionary.terms_prompt(PROMPT_MAX_CHARS).as_deref(),
            Some("Café, Kubernetes, TypeWhisper")
        );
        assert_eq!(
            dictionary.terms_prompt(16).as_deref(),
            Some("Café, Kubernetes")
        );
        assert_eq!(dictionary.terms_prompt(3), None);
    }

    #[test]
    fn checks_entries_like_the_mac() {
        let mut dictionary = Dictionary::with_entries(vec![correction("Teh", "the")]);
        let draft = |original: &str, is_regex| Draft {
            original: original.into(),
            replacement: "x".into(),
            case_sensitive: false,
            is_regex,
        };
        assert_eq!(
            dictionary.add(Kind::Correction, &draft("", false)),
            Err(Invalid::Empty)
        );
        assert_eq!(
            dictionary.add(Kind::Correction, &draft("teh", false)),
            Err(Invalid::Duplicate)
        );
        assert_eq!(
            dictionary.add(Kind::Correction, &draft("(", true)),
            Err(Invalid::Regex)
        );
        assert!(
            dictionary
                .add(Kind::Correction, &draft("teh", true))
                .is_ok()
        );
        assert!(dictionary.add(Kind::Term, &draft("teh", false)).is_ok());
        let id = dictionary.entries()[0].id.clone();
        assert!(dictionary.update(&id, &draft("TEH", false)).is_ok());
    }

    #[test]
    fn keeps_unknown_fields_and_writes_the_sync_object() {
        let text = json!({
            "id": "A", "usageCount": 3, "entryType": "correction", "original": "recieve",
            "replacement": "receive", "caseSensitive": false, "isEnabled": true,
            "createdAt": "2026-07-16T10:00:00.000Z", "updatedAt": "2026-07-16T10:05:00.000Z",
            "source": "autoLearned", "futureField": [1]
        });
        let entry: Entry = serde_json::from_value(text.clone()).unwrap();
        assert_eq!(entry.usage_count, 3);
        assert!(entry.auto_learned());
        assert!(!entry.synced.extra.contains_key("id"));
        assert_eq!(serde_json::to_value(&entry).unwrap(), text);
        // The part the sync writes is the macOS `dictionary` object.
        let synced = serde_json::to_value(&entry.synced).unwrap();
        assert_eq!(synced["source"], "autoLearned");
        assert!(synced.get("id").is_none() && synced.get("usageCount").is_none());
    }

    #[test]
    fn exports_and_imports_the_mac_format() {
        let mut term = entry(Kind::Term, "TypeWhisper", None);
        term.synced
            .extra
            .insert("ctcMinSimilarity".into(), json!(0.65));
        let mut learned = correction("recieve", "receive");
        learned
            .synced
            .extra
            .insert("source".into(), json!("autoLearned"));
        let dictionary = Dictionary::with_entries(vec![term, learned, regex(r"\d+", "#")]);
        let exported: Value = serde_json::from_str(&dictionary.export_json()).unwrap();
        assert_eq!(
            exported,
            json!([
                {"caseSensitive": false, "ctcMinSimilarity": 0.65, "isEnabled": true,
                 "original": "TypeWhisper", "type": "term"},
                {"caseSensitive": false, "isEnabled": true, "original": "recieve",
                 "replacement": "receive", "source": "autoLearned", "type": "correction"},
                {"caseSensitive": false, "isEnabled": true, "isRegex": true,
                 "original": "\\d+", "replacement": "#", "type": "correction"}
            ])
        );

        let mut other = Dictionary::with_entries(vec![entry(Kind::Term, "typewhisper", None)]);
        let result = other
            .import_json(dictionary.export_json().as_bytes())
            .unwrap();
        assert_eq!(
            result,
            Imported {
                imported: 2,
                skipped: 1
            }
        );
        assert!(other.entries()[1].auto_learned());
        assert!(other.entries()[2].is_regex());

        // Windows writes the same fields in PascalCase.
        let windows = json!([{"Id": "x", "EntryType": "correction", "Original": "teh",
                              "Replacement": "the", "CaseSensitive": true, "IsEnabled": false}]);
        let mut empty = Dictionary::default();
        empty.import_json(windows.to_string().as_bytes()).unwrap();
        let imported = &empty.entries()[0];
        assert!(imported.case_sensitive() && !imported.enabled());
        assert_eq!(imported.replacement(), Some("the"));
    }

    #[test]
    fn refuses_imports_it_cannot_take_whole() {
        let mut dictionary = Dictionary::default();
        assert_eq!(dictionary.import_json(b"{}"), Err(ImportError::Format));
        assert_eq!(dictionary.import_json(b"[]"), Err(ImportError::Empty));
        assert_eq!(
            dictionary.import_json(br#"[{"type": "correction", "original": "a"}]"#),
            Err(ImportError::Missing("replacement"))
        );
        assert!(dictionary.entries().is_empty());
    }

    #[test]
    fn keeps_imported_patterns_it_cannot_compile() {
        let mut dictionary = Dictionary::default();
        let json = br#"[
            {"type": "correction", "original": "(?<=a)b", "replacement": "c", "isRegex": true},
            {"type": "correction", "original": "(\\w)\\1", "replacement": "d", "isRegex": true},
            {"type": "correction", "original": "teh", "replacement": "the"}
        ]"#;
        dictionary.import_json(json).unwrap();
        assert_eq!(dictionary.entries().len(), 3);
        assert_eq!(dictionary.apply_corrections("ab teh").0, "ab the");
    }

    #[test]
    fn writes_times_as_the_mac_does() {
        let time = now();
        assert_eq!(time.len(), "2026-07-16T10:00:00.000Z".len());
        assert!(time.ends_with('Z') && time.as_bytes()[19] == b'.');
    }
}
