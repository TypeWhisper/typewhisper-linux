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
//! or a damaged one has been moved aside, nothing is saved to it. Nor is
//! anything saved while the app's data folder cannot be had.

use std::borrow::Cow;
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
/// How many words a workflow's language model is told to keep, as on macOS.
pub const PROMPT_VOCABULARY_MAX: usize = 400;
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
    /// The app's data folder cannot be found or made, with the reason.
    NoFolder(String),
    /// The file is there but cannot be read, with the system's reason.
    Unreadable(String),
    /// The file is damaged and cannot be moved aside, with the reason.
    Damaged(String),
}

impl LoadError {
    /// What `save` returns while the file stays unread.
    fn refused(&self) -> io::Error {
        io::Error::other(match self.problem {
            LoadProblem::NoFolder(_) => format!(
                "the data folder for {} could not be opened, so nothing is saved",
                self.path.display()
            ),
            _ => format!(
                "{} could not be read, so it is not written over",
                self.path.display()
            ),
        })
    }
}

/// The app's data folder, or why it cannot be had.
pub fn data_dir() -> Result<PathBuf, String> {
    tw_platform::data_dir().map_err(|error| error.to_string())
}

/// What [`read_json`] found.
enum Found<T> {
    Read(T),
    /// There is no file yet.
    Nothing,
    /// The file was damaged and is now at this path.
    MovedAside(PathBuf),
}

/// Reads the JSON file at `path`. Unless it is read, a new file may be
/// written there: there is none, or a damaged one was moved aside.
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Found<T>, LoadError> {
    let failed = |problem| LoadError {
        path: path.to_owned(),
        problem,
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Found::Nothing),
        Err(error) => {
            eprintln!("typewhisper: {} cannot be read: {error}", path.display());
            return Err(failed(LoadProblem::Unreadable(error.to_string())));
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Found::Read(value)),
        Err(error) => {
            eprintln!("typewhisper: {} is damaged: {error}", path.display());
            match move_aside(path) {
                Ok(aside) => {
                    eprintln!("typewhisper: it was moved to {}", aside.display());
                    Ok(Found::MovedAside(aside))
                }
                Err(error) => {
                    eprintln!("typewhisper: it cannot be moved aside: {error}");
                    Err(failed(LoadProblem::Damaged(error.to_string())))
                }
            }
        }
    }
}

/// How many damaged copies of a file are kept at most.
const DAMAGED_COPIES: usize = 100;

/// Moves a damaged file to `<name>.damaged`, or `<name>.damaged-2` and so
/// on, so that an earlier damaged copy stays.
fn move_aside(path: &Path) -> io::Result<PathBuf> {
    move_aside_with(path, |from, to| std::fs::hard_link(from, to))
}

/// [`move_aside`] with `link`, which gives the file at `from` the second
/// name `to` and fails when that name is taken. A name that is free when
/// looked at can be taken before a rename, which would replace that file;
/// a new link to the name fails instead.
fn move_aside_with(
    path: &Path,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default();
    for number in 1..=DAMAGED_COPIES {
        let mut aside = OsString::from(name);
        aside.push(".damaged");
        if number > 1 {
            aside.push(format!("-{number}"));
        }
        let aside = path.with_file_name(aside);
        match link(path, &aside) {
            Ok(()) => {
                return match std::fs::remove_file(path) {
                    Ok(()) => Ok(aside),
                    Err(error) => {
                        let _ = std::fs::remove_file(&aside);
                        Err(error)
                    }
                };
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => {}
        }
        // A file system without hard links: an empty file takes the name,
        // which only one can create, and the rename replaces it.
        match std::fs::File::create_new(&aside) {
            Ok(_) => {
                return match std::fs::rename(path, &aside) {
                    Ok(()) => Ok(aside),
                    Err(error) => {
                        let _ = std::fs::remove_file(&aside);
                        Err(error)
                    }
                };
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("there are {DAMAGED_COPIES} damaged copies already"),
    ))
}

/// The file a list is kept in, and what reading it found. Nothing is
/// written while it could not be read.
#[derive(Default)]
pub(crate) struct Storage {
    /// The folder of the file; `None` for a list only in memory, or while
    /// the app's data folder cannot be had.
    dir: Option<PathBuf>,
    name: &'static str,
    load_error: Option<LoadError>,
    /// Where a damaged file was moved when it was read, until the user
    /// dismisses the notice.
    moved_aside: Option<PathBuf>,
}

impl Storage {
    /// Reads `name` in `dir`, the app's data folder or why there is none.
    pub(crate) fn open<T: DeserializeOwned>(
        dir: Result<PathBuf, String>,
        name: &'static str,
    ) -> (Self, Option<T>) {
        let mut storage = Self {
            name,
            ..Self::default()
        };
        let dir = match dir {
            Ok(dir) => dir,
            Err(reason) => {
                storage.load_error = Some(LoadError {
                    path: PathBuf::from(name),
                    problem: LoadProblem::NoFolder(reason),
                });
                return (storage, None);
            }
        };
        let read = match read_json(&dir.join(name)) {
            Ok(Found::Read(value)) => Some(value),
            Ok(Found::Nothing) => None,
            Ok(Found::MovedAside(aside)) => {
                storage.moved_aside = Some(aside);
                None
            }
            Err(error) => {
                storage.load_error = Some(error);
                None
            }
        };
        storage.dir = Some(dir);
        (storage, read)
    }

    pub(crate) fn load_error(&self) -> Option<&LoadError> {
        self.load_error.as_ref()
    }

    pub(crate) fn moved_aside(&self) -> Option<&Path> {
        self.moved_aside.as_deref()
    }

    pub(crate) fn dismiss_moved_aside(&mut self) {
        self.moved_aside = None;
    }

    /// Where to read again while the file could not be read: its folder,
    /// or the app's data folder, looked for again.
    pub(crate) fn retry_dir(&self) -> Option<Result<PathBuf, String>> {
        self.load_error.as_ref()?;
        Some(self.dir.clone().map_or_else(data_dir, Ok))
    }

    pub(crate) fn write(&self, text: &str) -> io::Result<()> {
        if let Some(error) = &self.load_error {
            return Err(error.refused());
        }
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        tw_platform::files::write_private(&dir.join(self.name), text.as_bytes())
    }
}

/// The dictionary and its file.
#[derive(Default)]
pub struct Dictionary {
    storage: Storage,
    entries: Vec<Entry>,
    extra: Map<String, Value>,
    /// The enabled corrections in the order they apply.
    prepared: Vec<Prepared>,
}

impl Dictionary {
    /// Reads the file in `dir`, as [`Self::open`] does.
    #[cfg(test)]
    pub fn load(dir: &Path) -> Self {
        Self::open(Ok(dir.to_owned()))
    }

    /// Reads the file in `dir`, the app's data folder or why there is none.
    /// A damaged file is moved aside; one that cannot be read or moved stays
    /// as it is, and the dictionary starts empty without saving until
    /// [`Self::load_error`] is gone. So it does without a data folder.
    pub fn open(dir: Result<PathBuf, String>) -> Self {
        let (storage, stored) = Storage::open::<Stored>(dir, FILE);
        let mut dictionary = Self {
            storage,
            ..Self::default()
        };
        if let Some(stored) = stored {
            dictionary.entries = stored.entries;
            dictionary.extra = stored.extra;
        }
        dictionary.prepare();
        dictionary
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
        let stored = Stored {
            schema_version: SCHEMA_VERSION,
            entries: self.entries.clone(),
            extra: self.extra.clone(),
        };
        self.storage.write(&serde_json::to_string_pretty(&stored)?)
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

    /// The words a workflow's language model is told to keep as they are:
    /// the enabled terms, then the replacements of the enabled corrections,
    /// trimmed, each once regardless of case and accents, sorted without
    /// regard to them, at most `limit`. As `vocabularyForPrompt` in the
    /// macOS app, which reads the escapes of a regular expression's
    /// replacement.
    pub fn prompt_vocabulary(&self, limit: usize) -> Vec<String> {
        let enabled = |kind| {
            self.entries
                .iter()
                .filter(move |e| e.enabled() && e.kind() == kind)
        };
        let terms = enabled(Kind::Term).map(|e| e.original().to_owned());
        let replacements = enabled(Kind::Correction).filter_map(|e| {
            let replacement = e.replacement()?;
            Some(if e.is_regex() {
                expanded_replacement(replacement)
            } else {
                replacement.to_owned()
            })
        });
        let mut seen = HashSet::new();
        let mut words: Vec<String> = terms
            .chain(replacements)
            .map(|word| word.trim().to_owned())
            .filter(|word| !word.is_empty() && seen.insert(tw_formats::normalized_key(word)))
            .collect();
        // Each key is unique by now.
        words.sort_by_cached_key(|word| tw_formats::normalized_key(word));
        words.truncate(limit);
        words
    }

    /// Applies the enabled corrections that are no regular expressions to
    /// `text`, without counting them, as the macOS app corrects the text
    /// before a workflow's language model (250): a regular expression could
    /// match its own output when all corrections run after it (600).
    /// Returns the text and the IDs of the corrections that changed it,
    /// which count with [`Self::apply_corrections`].
    pub fn preview_corrections(&self, text: &str) -> (String, Vec<String>) {
        let limit = TEXT_MAX_BYTES.max(text.len());
        let mut text = text.to_owned();
        let mut applied = Vec::new();
        for prepared in &self.prepared {
            if matches!(prepared.matcher, Matcher::Regex(_)) {
                continue;
            }
            let after = match prepared.apply(&text, limit) {
                Some(Cow::Owned(after)) => Some(after),
                Some(Cow::Borrowed(_)) => None,
                None => {
                    eprintln!(
                        "typewhisper: a correction would make the text longer than {limit} \
                         bytes; it is skipped"
                    );
                    continue;
                }
            };
            if let Some(after) = after.filter(|after| *after != text) {
                if let Some(entry) = self.entries.get(prepared.index) {
                    applied.push(entry.id.clone());
                }
                text = after;
            }
        }
        (text, applied)
    }

    /// Applies the enabled corrections to `text`, and counts each one that
    /// changed it. Returns the text and whether a count changed. A
    /// correction that would make the text longer than [`TEXT_MAX_BYTES`]
    /// is skipped, as the macOS app skips a regular expression that runs
    /// out of time. `previewed` are the IDs from
    /// [`Self::preview_corrections`] before a workflow's language model:
    /// each correction counts once, as on macOS, so one of them that this
    /// pass does not count counts now.
    pub fn apply_corrections(&mut self, text: &str, previewed: &[String]) -> (String, bool) {
        let mut texts = [text.to_owned()];
        let counted = self.correct_all(&mut texts);
        let mut changed = !counted.is_empty();
        for (index, entry) in self.entries.iter_mut().enumerate() {
            let earlier = entry.enabled()
                && entry.kind() == Kind::Correction
                && previewed.contains(&entry.id)
                && !counted.contains(&index);
            if earlier {
                entry.usage_count += 1;
                changed = true;
            }
        }
        let [text] = texts;
        (text, changed)
    }

    /// Applies the enabled corrections to each of `texts`, as the macOS app
    /// corrects a file's transcript and its segments: a correction counts
    /// once if it changed any of them, and one that would make any of them
    /// longer than [`TEXT_MAX_BYTES`] is skipped for all, so that they stay
    /// alike. Returns whether a count changed.
    pub fn apply_corrections_to_all(&mut self, texts: &mut [String]) -> bool {
        !self.correct_all(texts).is_empty()
    }

    /// As [`Self::apply_corrections_to_all`]; returns the indexes of the
    /// entries it counted.
    fn correct_all(&mut self, texts: &mut [String]) -> Vec<usize> {
        let limits: Vec<usize> = texts
            .iter()
            .map(|text| TEXT_MAX_BYTES.max(text.len()))
            .collect();
        let mut counted = Vec::new();
        for prepared in &self.prepared {
            // The texts it changes; the others are not copied.
            let applied: Option<Vec<Option<String>>> = texts
                .iter()
                .zip(&limits)
                .map(|(text, limit)| {
                    prepared.apply(text, *limit).map(|after| match after {
                        Cow::Owned(after) if after != *text => Some(after),
                        _ => None,
                    })
                })
                .collect();
            let Some(applied) = applied else {
                eprintln!(
                    "typewhisper: a correction would make the text longer than {} bytes; \
                     it is skipped",
                    limits.iter().max().copied().unwrap_or(TEXT_MAX_BYTES)
                );
                continue;
            };
            if applied.iter().any(Option::is_some) {
                if let Some(entry) = self.entries.get_mut(prepared.index) {
                    entry.usage_count += 1;
                    counted.push(prepared.index);
                }
                for (text, after) in texts.iter_mut().zip(applied) {
                    if let Some(after) = after {
                        *text = after;
                    }
                }
            }
        }
        counted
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
        Ok(self.add_imported(&parsed))
    }

    /// Adds the entries of a settings backup, as [`Dictionary::import_json`]
    /// reads them. One that cannot be read counts as skipped.
    pub fn import_values(&mut self, items: &[Value]) -> Imported {
        let parsed: Vec<ImportItem> = items.iter().filter_map(|i| parse_item(i).ok()).collect();
        let mut imported = self.add_imported(&parsed);
        imported.skipped += items.len() - parsed.len();
        imported
    }

    fn add_imported(&mut self, parsed: &[ImportItem]) -> Imported {
        let mut known: HashSet<String> = self.entries.iter().map(Entry::identity).collect();
        let mut imported = 0;
        let time = now();
        for item in parsed {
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
        Imported {
            imported,
            skipped: parsed.len() - imported,
        }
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
    items.iter().map(parse_item).collect()
}

/// One entry of an export or a settings backup.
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
    let flag = |name: &str, default: bool| field(name).and_then(Value::as_bool).unwrap_or(default);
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
    /// be longer than `limit` bytes. A text it cannot match is not copied.
    fn apply<'t>(&self, text: &'t str, limit: usize) -> Option<Cow<'t, str>> {
        if !self.may_match(text) {
            return Some(Cow::Borrowed(text));
        }
        self.replace(text, limit).map(Cow::Owned)
    }

    /// Whether `text` holds a match of the original. A quick search, so
    /// that a long file's segments are not copied for each correction.
    fn may_match(&self, text: &str) -> bool {
        match &self.matcher {
            Matcher::Regex(regex) => regex.is_match(text),
            // Only whitespace can equal an original that is only whitespace.
            Matcher::Literal {
                policy: Policy::Exact,
                ..
            } => text.trim().is_empty(),
            Matcher::Literal { search, .. } => search.is_match(text),
        }
    }

    fn replace(&self, text: &str, limit: usize) -> Option<String> {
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
    use std::fs;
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
        Dictionary::with_entries(entries)
            .apply_corrections(text, &[])
            .0
    }

    #[test]
    fn the_language_model_keeps_terms_and_replacements_once() {
        let mut off = entry(Kind::Term, "Hidden", None);
        off.synced.is_enabled = false;
        let dictionary = Dictionary::with_entries(vec![
            entry(Kind::Term, " TypeWhisper ", None),
            entry(Kind::Term, "lima", None),
            off,
            correction("tw", "typewhisper"),
            correction("kube", "Kubernetes"),
            regex(r"(\d+) ?pct", r"$1\spercent"),
            entry(Kind::Term, "Ångström", None),
            correction("angstrom", "Angstrom"),
        ]);
        assert_eq!(
            dictionary.prompt_vocabulary(PROMPT_VOCABULARY_MAX),
            [
                "$1 percent",
                "Ångström",
                "Kubernetes",
                "lima",
                "TypeWhisper"
            ]
        );
        assert_eq!(dictionary.prompt_vocabulary(2), ["$1 percent", "Ångström"]);
    }

    #[test]
    fn corrections_before_the_language_model_skip_regexes_and_count_once() {
        let mut dictionary = Dictionary::with_entries(vec![
            correction("teh", "the"),
            correction("recieve", "receive"),
            regex(r"\bfoo\b", "bar"),
        ]);
        let (text, previewed) = dictionary.preview_corrections("teh foo recieve");
        assert_eq!(text, "the foo receive");
        assert_eq!(previewed.len(), 2);
        // Nothing counts before the dictation is done.
        assert!(dictionary.entries().iter().all(|e| e.usage_count == 0));
        // The language model wrote "teh" again, and dropped "receive".
        let (text, counted) = dictionary.apply_corrections("teh foo got it", &previewed);
        assert_eq!(text, "the bar got it");
        assert!(counted);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [1, 1, 1]);
        // Without a language model, only what changed counts.
        let (_, counted) = dictionary.apply_corrections("nothing", &[]);
        assert!(!counted);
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
            dictionary.apply_corrections("Wait. Then", &[]).0
        });
        assert_eq!(text, expected);
    }

    #[test]
    fn a_correction_that_would_make_the_text_too_long_is_skipped() {
        let mut dictionary = Dictionary::with_entries(vec![
            regex(".", &"x".repeat(1000)),
            correction("teh", "the"),
        ]);
        let (text, counted) = dictionary.apply_corrections(&"teh ".repeat(2500), &[]);
        assert_eq!(text, "the ".repeat(2500));
        assert!(counted);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [0, 1]);
    }

    #[test]
    fn a_transcript_and_its_segments_count_a_correction_once() {
        let mut dictionary = Dictionary::with_entries(vec![
            correction("teh", "the"),
            correction("recieve", "receive"),
        ]);
        let mut texts = [
            "teh cat. teh dog.".to_owned(),
            "teh cat.".to_owned(),
            "teh dog.".to_owned(),
        ];
        assert!(dictionary.apply_corrections_to_all(&mut texts));
        assert_eq!(texts, ["the cat. the dog.", "the cat.", "the dog."]);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [1, 0]);

        // One that would make one of them too long changes none of them,
        // also where it misses some.
        let mut dictionary = Dictionary::with_entries(vec![regex("z", &"x".repeat(10_000))]);
        let mut texts = ["z".repeat(1000), "z".to_owned(), "y".to_owned()];
        assert!(!dictionary.apply_corrections_to_all(&mut texts));
        assert_eq!(texts, ["z".repeat(1000), "z".to_owned(), "y".to_owned()]);
    }

    #[test]
    fn corrections_leave_the_segments_they_miss_alone() {
        let mut dictionary = Dictionary::with_entries(vec![
            correction("teh", "the"),
            regex(r"\bcolour\b", "color"),
            correction("...", "…"),
            correction("  ", " "),
        ]);
        let mut texts = [
            "teh colour...".to_owned(),
            "no match here".to_owned(),
            "colour".to_owned(),
            "  ".to_owned(),
        ];
        assert!(dictionary.apply_corrections_to_all(&mut texts));
        assert_eq!(texts, ["the color…", "no match here", "color", " "]);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [1, 1, 1, 1]);
        // None of them matches: nothing changes and nothing counts.
        let mut texts = ["nothing to correct".to_owned()];
        assert!(!dictionary.apply_corrections_to_all(&mut texts));
        assert_eq!(texts, ["nothing to correct"]);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [1, 1, 1, 1]);
    }

    /// What `save` says while the file at `path` could not be read. A save
    /// that was tried and failed says something else.
    fn refused(path: &Path) -> String {
        format!(
            "{} could not be read, so it is not written over",
            path.display()
        )
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        let folder = Folder::new("unreadable");
        let path = folder.0.join(FILE);
        // A folder in the file's place cannot be read, by root either.
        fs::create_dir(&path).unwrap();
        fs::write(path.join("kept"), "kept").unwrap();
        let mut dictionary = Dictionary::load(&folder.0);
        let error = dictionary.load_error().cloned().unwrap();
        assert!(matches!(error.problem, LoadProblem::Unreadable(_)));
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        let saved = dictionary.save().unwrap_err();
        assert_eq!(saved.to_string(), refused(&path));
        assert_eq!(fs::read_to_string(path.join("kept")).unwrap(), "kept");
    }

    #[test]
    fn says_why_the_file_cannot_be_read_and_reads_it_once_it_can() {
        let folder = Folder::new("retry");
        let path = folder.0.join(FILE);
        fs::create_dir(&path).unwrap();
        let mut dictionary = Dictionary::load(&folder.0);
        let error = dictionary.load_error().cloned().unwrap();
        assert_eq!(error.path, path);
        assert!(matches!(error.problem, LoadProblem::Unreadable(_)));
        assert!(dictionary.entries().is_empty());
        dictionary.retry_load();
        assert!(dictionary.load_error().is_some());

        fs::remove_dir(&path).unwrap();
        let text = json!({"schemaVersion": 1, "entries": [correction("teh", "the")]}).to_string();
        fs::write(&path, &text).unwrap();
        dictionary.retry_load();
        assert_eq!(dictionary.load_error(), None);
        assert_eq!(dictionary.entries()[0].original(), "teh");
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        assert!(dictionary.save().is_ok());
        assert_eq!(Dictionary::load(&folder.0).entries().len(), 2);
    }

    #[test]
    fn a_damaged_file_that_cannot_be_moved_aside_is_not_written_over() {
        let folder = Folder::new("stuck");
        let path = folder.0.join(FILE);
        fs::write(&path, "{ damaged").unwrap();
        // Every name for a damaged copy is taken, for root too.
        fs::write(folder.0.join("dictionary.json.damaged"), "earlier").unwrap();
        for number in 2..=DAMAGED_COPIES {
            let name = format!("dictionary.json.damaged-{number}");
            fs::write(folder.0.join(name), "earlier").unwrap();
        }
        let mut dictionary = Dictionary::load(&folder.0);
        let error = dictionary.load_error().cloned().unwrap();
        assert!(matches!(error.problem, LoadProblem::Damaged(_)));
        assert_eq!(dictionary.moved_aside(), None);
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        let saved = dictionary.save().unwrap_err();
        assert_eq!(saved.to_string(), refused(&path));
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
        assert_eq!(fs::read_to_string(&aside).unwrap(), "{ damaged");
        assert!(!path.exists());
        // The page says where it went until the notice is dismissed.
        assert_eq!(dictionary.moved_aside(), Some(aside.as_path()));
        // A new file may be written once the damaged one is aside.
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        assert!(dictionary.save().is_ok());
        assert_eq!(dictionary.moved_aside(), Some(aside.as_path()));
        dictionary.dismiss_moved_aside();
        assert_eq!(dictionary.moved_aside(), None);
        let again = Dictionary::load(&folder.0);
        assert_eq!(again.entries().len(), 1);
        assert_eq!(again.moved_aside(), None);
    }

    #[test]
    fn a_damaged_copy_made_meanwhile_is_not_replaced() {
        let folder = Folder::new("race");
        let path = folder.0.join(FILE);
        fs::write(&path, "{ damaged").unwrap();
        let first = folder.0.join("dictionary.json.damaged");
        // Another copy takes the first name just before this one does.
        let aside = move_aside_with(&path, |from, to| {
            if to == first {
                fs::write(to, "other")?;
            }
            fs::hard_link(from, to)
        })
        .unwrap();
        assert_eq!(aside, folder.0.join("dictionary.json.damaged-2"));
        assert_eq!(fs::read_to_string(&first).unwrap(), "other");
        assert_eq!(fs::read_to_string(&aside).unwrap(), "{ damaged");
        assert!(!path.exists());
    }

    #[test]
    fn a_damaged_file_is_moved_aside_without_hard_links() {
        let folder = Folder::new("no-links");
        let path = folder.0.join(FILE);
        fs::write(&path, "{ damaged").unwrap();
        let earlier = folder.0.join("dictionary.json.damaged");
        fs::write(&earlier, "earlier").unwrap();
        let unsupported = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));
        let aside = move_aside_with(&path, unsupported).unwrap();
        assert_eq!(aside, folder.0.join("dictionary.json.damaged-2"));
        assert_eq!(fs::read_to_string(&earlier).unwrap(), "earlier");
        assert_eq!(fs::read_to_string(&aside).unwrap(), "{ damaged");
        assert!(!path.exists());
    }

    #[test]
    fn without_a_data_folder_nothing_is_saved_and_the_page_says_why() {
        let reason = "neither XDG_DATA_HOME nor HOME is set";
        let mut dictionary = Dictionary::open(Err(reason.into()));
        let error = dictionary.load_error().cloned().unwrap();
        assert_eq!(error.problem, LoadProblem::NoFolder(reason.into()));
        dictionary.add(Kind::Term, &term("TypeWhisper")).unwrap();
        let saved = dictionary.save().unwrap_err();
        assert_eq!(
            saved.to_string(),
            "the data folder for dictionary.json could not be opened, so nothing is saved"
        );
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
        let (text, counted) = dictionary.apply_corrections("I recieve mail", &[]);
        assert_eq!(text, "I receive mail");
        assert!(counted);
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [1, 0]);
        assert!(!dictionary.apply_corrections("nothing", &[]).1);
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
        assert_eq!(dictionary.apply_corrections("ab teh", &[]).0, "ab the");
    }

    #[test]
    fn writes_times_as_the_mac_does() {
        let time = now();
        assert_eq!(time.len(), "2026-07-16T10:00:00.000Z".len());
        assert!(time.ends_with('Z') && time.as_bytes()[19] == b'.');
    }
}
