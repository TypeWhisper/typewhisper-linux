//! History, as in the macOS app: each dictation's text with when, where and
//! how it was made, and its recording when the user keeps them.
//!
//! The entries are in `history.json` in the app's data folder, newest first,
//! with the field names of the macOS app's `TranscriptionRecord`, so that a
//! backup or sync can map them one to one. Recordings are 16 kHz mono PCM16
//! WAV files in `audio/`, named `<entry ID>.wav`, as on macOS. Fields this
//! version does not know are kept when the file is written, and an entry it
//! cannot read stays in the file as it is. Only the user can read the folder
//! and its files.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};
use tw_platform::files;
use tw_platform::i18n::tr;
use unicode_segmentation::UnicodeSegmentation;

use crate::recovery;

/// The file in the app's data folder.
pub const FILE: &str = "history.json";
/// The folder of the recordings, the macOS app's name.
pub const AUDIO_DIRECTORY: &str = "audio";
const SCHEMA_VERSION: u64 = 1;
const DAY_MILLIS: i64 = 24 * 60 * 60 * 1000;

/// A moment in UTC, to the millisecond, written as ISO 8601.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub i64);

impl Timestamp {
    pub fn now() -> Self {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        Self(since.as_millis() as i64)
    }

    pub fn seconds(self) -> i64 {
        self.0.div_euclid(1000)
    }

    /// `2026-12-03T13:05:09.123Z`.
    pub fn iso(self) -> String {
        let millis = self.0.rem_euclid(1000);
        format!("{}.{millis:03}Z", self.whole_seconds())
    }

    /// `2026-12-03T13:05:09Z`, as the macOS app's JSON export writes it.
    pub fn iso_seconds(self) -> String {
        format!("{}Z", self.whole_seconds())
    }

    fn whole_seconds(self) -> String {
        let seconds = self.seconds();
        let (year, month, day) = recovery::civil_date(seconds.div_euclid(86_400));
        let rest = seconds.rem_euclid(86_400);
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
            rest / 3600,
            rest / 60 % 60,
            rest % 60
        )
    }

    /// Reads ISO 8601 with a time zone, as [`Timestamp::iso`] writes it and
    /// other apps may.
    pub fn parse(text: &str) -> Option<Self> {
        let time = gtk::glib::DateTime::from_iso8601(text, None).ok()?;
        Some(Self(
            time.to_unix() * 1000 + i64::from(time.microsecond() / 1000),
        ))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.iso())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.iso())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("not an ISO 8601 time: {text}")))
    }
}

/// One dictation, with the macOS app's field names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    /// A UUID in capitals, as Swift writes them.
    pub id: String,
    /// When the text came back.
    pub timestamp: Timestamp,
    /// The engine's text.
    pub raw_text: String,
    /// The text after any processing, which the user may have edited since.
    pub final_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    /// The app's ID from its desktop file, where macOS has the bundle ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_bundle_identifier: Option<String>,
    pub duration_seconds: f64,
    /// A language code such as `de`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The plugin ID of the engine, such as `com.typewhisper.parakeet`.
    pub engine_used: String,
    /// The model's name, as the engine's page shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_used: Option<String>,
    #[serde(default)]
    pub words_count: u64,
    /// The recording's file in `audio/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_file_name: Option<String>,
    /// When the text last changed; missing means at `timestamp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_updated_at: Option<Timestamp>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Record {
    /// A new entry for a dictation's text, with a new ID.
    pub fn new(timestamp: Timestamp, raw_text: &str, final_text: &str, engine: &str) -> Self {
        Self {
            id: new_id(),
            timestamp,
            raw_text: raw_text.to_owned(),
            final_text: final_text.to_owned(),
            app_name: None,
            app_bundle_identifier: None,
            duration_seconds: 0.0,
            language: None,
            engine_used: engine.to_owned(),
            model_used: None,
            words_count: word_count(final_text),
            audio_file_name: None,
            content_updated_at: None,
            extra: Map::new(),
        }
    }

    /// Whether processing changed the text, which the export then shows
    /// next to the original, as on macOS.
    pub fn was_post_processed(&self) -> bool {
        self.raw_text.trim() != self.final_text.trim()
    }

    /// The first line of the text, shortened, for lists.
    pub fn preview(&self) -> String {
        let text = self.final_text.trim();
        let line = text.lines().next().unwrap_or_default();
        let mut preview: String = line.chars().take(100).collect();
        if preview.len() < line.len() || line.len() < text.len() {
            preview.push('…');
        }
        preview
    }
}

/// Whether the entry's text or app holds every one of `words`, which are in
/// lower case.
pub fn matches(record: &Record, words: &[String]) -> bool {
    let haystack = [
        record.final_text.as_str(),
        record.raw_text.as_str(),
        record.app_name.as_deref().unwrap_or_default(),
    ]
    .join("\n")
    .to_lowercase();
    words.iter().all(|word| haystack.contains(word.as_str()))
}

/// A random UUID in capitals.
pub fn new_id() -> String {
    gtk::glib::uuid_string_random().to_uppercase()
}

/// The words of a text, for History and Statistics.
pub fn word_count(text: &str) -> u64 {
    text.unicode_words().count() as u64
}

/// How long History keeps its entries, with the macOS app's stored values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retention {
    Unlimited,
    Days(u32),
}

impl Retention {
    /// In the order the settings list them.
    pub const ALL: [Retention; 5] = [
        Retention::Unlimited,
        Retention::Days(30),
        Retention::Days(60),
        Retention::Days(90),
        Retention::Days(180),
    ];
    pub const DEFAULT: Retention = Retention::Unlimited;

    /// A stored value the settings do not offer gives the default.
    pub fn from_value(value: Option<i64>) -> Self {
        Self::ALL
            .into_iter()
            .find(|r| Some(r.value()) == value)
            .unwrap_or(Self::DEFAULT)
    }

    pub fn value(self) -> i64 {
        match self {
            Retention::Unlimited => 0,
            Retention::Days(days) => i64::from(days),
        }
    }

    pub fn title(self) -> String {
        match self {
            Retention::Unlimited => tr("Unlimited"),
            Retention::Days(30) => tr("30 days"),
            Retention::Days(60) => tr("60 days"),
            Retention::Days(90) => tr("90 days"),
            Retention::Days(180) => tr("180 days"),
            Retention::Days(days) => days.to_string(),
        }
    }
}

/// The entries and their recordings.
pub struct History {
    file: PathBuf,
    audio: PathBuf,
    /// Newest first.
    records: Vec<Record>,
    /// Entries this version cannot read, written back as they were.
    unreadable: Vec<Value>,
    /// The file's other fields.
    extra: Map<String, Value>,
    /// How often History was cleared while the app runs.
    generation: u64,
}

impl History {
    /// Reads History from `dir`, the app's data folder. A file that cannot
    /// be read at all is moved aside, so that nothing in it is lost, and
    /// History starts empty.
    pub fn load(dir: &Path) -> Self {
        let mut history = Self {
            file: dir.join(FILE),
            audio: dir.join(AUDIO_DIRECTORY),
            records: Vec::new(),
            unreadable: Vec::new(),
            extra: Map::new(),
            generation: 0,
        };
        let text = match std::fs::read_to_string(&history.file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return history,
            Err(error) => {
                eprintln!("typewhisper: reading History: {error}");
                history.move_aside();
                return history;
            }
        };
        match serde_json::from_str::<Map<String, Value>>(&text) {
            Ok(mut fields) => {
                let records = match fields.remove("records") {
                    Some(Value::Array(records)) => records,
                    _ => Vec::new(),
                };
                fields.remove("schemaVersion");
                history.extra = fields;
                for value in records {
                    match serde_json::from_value::<Record>(value.clone()) {
                        Ok(record) => history.records.push(record),
                        Err(error) => {
                            eprintln!("typewhisper: an entry of History cannot be read: {error}");
                            history.unreadable.push(value);
                        }
                    }
                }
                history.sort();
            }
            Err(error) => {
                eprintln!("typewhisper: History cannot be read: {error}");
                history.move_aside();
            }
        }
        history
    }

    /// Keeps a file that cannot be read next to the new one.
    fn move_aside(&self) {
        let aside = self.file.with_file_name(format!(
            "history-unreadable-{}.json",
            Timestamp::now().seconds()
        ));
        if let Err(error) = std::fs::rename(&self.file, &aside) {
            eprintln!("typewhisper: moving the unreadable History aside: {error}");
        }
    }

    /// Newest first.
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    pub fn get(&self, id: &str) -> Option<&Record> {
        self.records.iter().find(|r| r.id == id)
    }

    /// The entries whose text or app holds every word of `query`, ignoring
    /// case, newest first. An empty query gives them all.
    #[cfg(test)]
    pub fn matching(&self, query: &str) -> Vec<&Record> {
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.records.iter().filter(|r| matches(r, &words)).collect()
    }

    /// Where an entry's recording is, while the file is there.
    pub fn audio_path(&self, record: &Record) -> Option<PathBuf> {
        let name = record.audio_file_name.as_deref()?;
        // Only a plain file name, never a path out of the folder.
        if name.contains('/') || name.starts_with('.') {
            return None;
        }
        let path = self.audio.join(name);
        path.is_file().then_some(path)
    }

    /// The file name a recording of the entry `id` gets.
    pub fn audio_file_name(id: &str) -> String {
        format!("{id}.wav")
    }

    /// Writes an entry's recording, for [`History::add`]. Runs on any
    /// thread; the main thread then adds the entry.
    pub fn write_audio(audio_dir: &Path, id: &str, samples: &[f32]) -> io::Result<String> {
        files::create_private_folder(audio_dir)?;
        files::make_folder_private(audio_dir)?;
        let name = Self::audio_file_name(id);
        files::write_private(&audio_dir.join(&name), &recovery::wav_bytes(samples))?;
        Ok(name)
    }

    pub fn audio_dir(&self) -> &Path {
        &self.audio
    }

    /// Adds an entry, in the order of time, and saves. Its recording, if it
    /// has one, must be written already; it is removed when saving fails.
    pub fn add(&mut self, record: Record) -> io::Result<()> {
        let position = self
            .records
            .iter()
            .position(|r| r.timestamp <= record.timestamp)
            .unwrap_or(self.records.len());
        self.records.insert(position, record);
        let saved = self.save();
        if saved.is_err() {
            let record = self.records.remove(position);
            self.remove_audio(&[record]);
        }
        saved
    }

    /// Adds entries without recordings, such as those of a settings
    /// backup, and saves once. When saving fails, none is added.
    pub fn add_all(&mut self, records: Vec<Record>) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let before = self.records.clone();
        self.records.extend(records);
        self.sort();
        let saved = self.save();
        if saved.is_err() {
            self.records = before;
        }
        saved
    }

    /// Changes each time History is cleared. An entry whose recording is
    /// written meanwhile is added with [`History::add_begun`].
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Adds an entry begun when History was at `generation`, as
    /// [`History::add`] does. If History was cleared since, the entry and
    /// its recording go instead, and the result is false.
    pub fn add_begun(&mut self, record: Record, generation: u64) -> io::Result<bool> {
        if generation != self.generation {
            self.remove_audio(&[record]);
            return Ok(false);
        }
        self.add(record).map(|()| true)
    }

    /// Replaces an entry's text, as the user edited it. False when there is
    /// no such entry or the text is the same.
    pub fn set_text(&mut self, id: &str, text: &str, now: Timestamp) -> io::Result<bool> {
        let Some(record) = self.records.iter_mut().find(|r| r.id == id) else {
            return Ok(false);
        };
        if record.final_text == text {
            return Ok(false);
        }
        let before = record.clone();
        record.final_text = text.to_owned();
        record.words_count = word_count(text);
        record.content_updated_at = Some(now);
        let saved = self.save();
        if saved.is_err()
            && let Some(record) = self.records.iter_mut().find(|r| r.id == id)
        {
            *record = before;
        }
        saved.map(|()| true)
    }

    /// Removes entries and their recordings.
    pub fn delete(&mut self, ids: &[String]) -> io::Result<()> {
        let ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let before = self.records.clone();
        let (gone, kept): (Vec<Record>, Vec<Record>) = std::mem::take(&mut self.records)
            .into_iter()
            .partition(|r| ids.contains(r.id.as_str()));
        self.records = kept;
        if let Err(error) = self.save() {
            self.records = before;
            return Err(error);
        }
        self.remove_audio(&gone);
        Ok(())
    }

    /// Removes every entry and recording.
    pub fn clear(&mut self) -> io::Result<()> {
        let ids: Vec<String> = self.records.iter().map(|r| r.id.clone()).collect();
        self.delete(&ids)?;
        self.generation += 1;
        self.unreadable.clear();
        self.save()?;
        // Recordings no entry names, such as those of entries removed by
        // hand from the file.
        if let Ok(entries) = std::fs::read_dir(&self.audio) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "wav") {
                    remove_logged(&path);
                }
            }
        }
        Ok(())
    }

    /// Removes the entries older than `retention` allows. Returns how many.
    pub fn purge(&mut self, retention: Retention, now: Timestamp) -> io::Result<usize> {
        let Retention::Days(days) = retention else {
            return Ok(0);
        };
        let cutoff = now.0 - i64::from(days) * DAY_MILLIS;
        let old: Vec<String> = self
            .records
            .iter()
            .filter(|r| r.timestamp.0 < cutoff)
            .map(|r| r.id.clone())
            .collect();
        if old.is_empty() {
            return Ok(0);
        }
        self.delete(&old)?;
        Ok(old.len())
    }

    fn remove_audio(&self, records: &[Record]) {
        for record in records {
            if let Some(path) = self.audio_path(record) {
                remove_logged(&path);
            }
        }
    }

    fn sort(&mut self) {
        // Stable, so entries of the same moment keep their order.
        self.records.sort_by_key(|r| std::cmp::Reverse(r.timestamp));
    }

    fn save(&self) -> io::Result<()> {
        let mut records: Vec<Value> = self
            .records
            .iter()
            .map(|r| serde_json::to_value(r).map_err(io::Error::other))
            .collect::<io::Result<_>>()?;
        records.extend(self.unreadable.iter().cloned());
        let mut file = Map::new();
        file.insert("schemaVersion".into(), json!(SCHEMA_VERSION));
        file.insert("records".into(), Value::Array(records));
        for (key, value) in &self.extra {
            file.insert(key.clone(), value.clone());
        }
        let text = serde_json::to_vec_pretty(&Value::Object(file)).map_err(io::Error::other)?;
        if let Some(dir) = self.file.parent() {
            files::create_private_folder(dir)?;
        }
        files::write_private(&self.file, &text)
    }
}

fn remove_logged(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("typewhisper: removing {}: {error}", path.display());
    }
}

/// The export formats of the macOS app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Markdown,
    PlainText,
    Json,
}

impl Format {
    pub const ALL: [Format; 3] = [Format::Markdown, Format::PlainText, Format::Json];

    pub fn extension(self) -> &'static str {
        match self {
            Format::Markdown => "md",
            Format::PlainText => "txt",
            Format::Json => "json",
        }
    }

    /// As the macOS app's menu names them.
    pub fn title(self) -> String {
        match self {
            Format::Markdown => tr("Markdown (.md)"),
            Format::PlainText => tr("Plain Text (.txt)"),
            Format::Json => tr("JSON (.json)"),
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Format::Markdown => "text/markdown",
            Format::PlainText => "text/plain",
            Format::Json => "application/json",
        }
    }
}

/// What the export needs that the entry does not hold: the date in the
/// user's format and the engine's name.
pub struct Shown {
    pub date: String,
    pub engine: String,
}

/// The entries in `format`, oldest first, as the macOS app exports them.
/// `shown` gives what each needs for Markdown.
pub fn export(records: &[&Record], format: Format, shown: impl Fn(&Record) -> Shown) -> String {
    let mut sorted: Vec<&Record> = records.to_vec();
    sorted.sort_by_key(|r| r.timestamp);
    if let [record] = sorted.as_slice() {
        return match format {
            Format::Markdown => markdown(record, &shown(record)),
            Format::PlainText => record.final_text.clone(),
            Format::Json => export_json(record),
        };
    }
    match format {
        Format::Markdown => sorted
            .iter()
            .map(|r| markdown(r, &shown(r)))
            .collect::<Vec<_>>()
            .join("\n\n---\n\n"),
        Format::PlainText => sorted
            .iter()
            .map(|r| r.final_text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        Format::Json => {
            let entries: Vec<String> = sorted.iter().map(|r| export_json(r)).collect();
            format!("[\n{}\n]", entries.join(",\n"))
        }
    }
}

/// `transcription-2026-12-03.md` for one entry, by its date;
/// `transcriptions-<today>.md` for several.
pub fn export_file_name(single: Option<&str>, today: &str, format: Format) -> String {
    match single {
        Some(date) => format!("transcription-{date}.{}", format.extension()),
        None => format!("transcriptions-{today}.{}", format.extension()),
    }
}

fn markdown(record: &Record, shown: &Shown) -> String {
    let mut lines = vec![format!("# Transcription - {}", shown.date), String::new()];
    lines.push(format!(
        "- **Duration:** {}",
        export_duration(record.duration_seconds)
    ));
    lines.push(format!("- **Words:** {}", record.words_count));
    if let Some(language) = &record.language {
        lines.push(format!("- **Language:** {}", language.to_uppercase()));
    }
    let engine = record.model_used.as_deref().unwrap_or(&shown.engine);
    lines.push(format!("- **Engine:** {engine}"));
    if let Some(app) = &record.app_name {
        lines.push(format!("- **App:** {app}"));
    }
    lines.extend([
        String::new(),
        "---".into(),
        String::new(),
        record.final_text.clone(),
    ]);
    if record.was_post_processed() {
        lines.extend([
            String::new(),
            "### Original".into(),
            String::new(),
            record.raw_text.clone(),
        ]);
    }
    lines.join("\n")
}

/// `12s` or `3m 4s`, as the macOS export writes durations.
fn export_duration(seconds: f64) -> String {
    let whole = if seconds.is_finite() && seconds > 0.0 {
        seconds as u64
    } else {
        0
    };
    if whole < 60 {
        format!("{whole}s")
    } else {
        format!("{}m {}s", whole / 60, whole % 60)
    }
}

/// One entry as the macOS app's JSON export has it, keys sorted.
fn export_json(record: &Record) -> String {
    let mut fields: Vec<(&str, Value)> = vec![
        ("duration", json!(record.duration_seconds)),
        ("engine", json!(record.engine_used)),
        ("rawText", json!(record.raw_text)),
        ("text", json!(record.final_text)),
        ("timestamp", json!(record.timestamp.iso_seconds())),
        ("words", json!(record.words_count)),
    ];
    if let Some(language) = &record.language {
        fields.push(("language", json!(language)));
    }
    if let Some(model) = &record.model_used {
        fields.push(("model", json!(model)));
    }
    if let Some(name) = &record.app_name {
        let mut app = Map::new();
        if let Some(id) = &record.app_bundle_identifier {
            app.insert("bundleId".into(), json!(id));
        }
        app.insert("name".into(), json!(name));
        fields.push(("app", Value::Object(app)));
    }
    fields.sort_by_key(|(key, _)| *key);
    let object: Map<String, Value> = fields
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    serde_json::to_string_pretty(&Value::Object(object)).unwrap_or_else(|_| "{}".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("tw-history-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn at(iso: &str) -> Timestamp {
        Timestamp::parse(iso).unwrap()
    }

    fn record(id: &str, iso: &str, text: &str) -> Record {
        let mut record = Record::new(at(iso), text, text, "com.typewhisper.parakeet");
        record.id = id.into();
        record
    }

    #[test]
    fn times_read_and_write_iso_8601() {
        let time = at("2026-12-03T13:05:09.123Z");
        assert_eq!(time.iso(), "2026-12-03T13:05:09.123Z");
        assert_eq!(time.iso_seconds(), "2026-12-03T13:05:09Z");
        assert_eq!(
            at("2026-12-03T14:05:09+01:00").iso(),
            "2026-12-03T13:05:09.000Z"
        );
        assert_eq!(Timestamp::parse("yesterday"), None);
        assert_eq!(Timestamp(0).iso(), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn records_use_the_macos_field_names() {
        let mut entry = record("A", "2026-12-03T13:05:09Z", "Hello world");
        entry.app_name = Some("Text Editor".into());
        entry.app_bundle_identifier = Some("org.gnome.TextEditor".into());
        entry.duration_seconds = 2.5;
        entry.language = Some("en".into());
        entry.model_used = Some("Parakeet TDT 0.6B v3".into());
        entry.audio_file_name = Some("A.wav".into());
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(
            value,
            json!({
                "id": "A",
                "timestamp": "2026-12-03T13:05:09.000Z",
                "rawText": "Hello world",
                "finalText": "Hello world",
                "appName": "Text Editor",
                "appBundleIdentifier": "org.gnome.TextEditor",
                "durationSeconds": 2.5,
                "language": "en",
                "engineUsed": "com.typewhisper.parakeet",
                "modelUsed": "Parakeet TDT 0.6B v3",
                "wordsCount": 2,
                "audioFileName": "A.wav",
            })
        );
        // Fields of a newer version stay.
        let mut newer = value.clone();
        newer["inboxStateRaw"] = json!("open");
        let read: Record = serde_json::from_value(newer.clone()).unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), newer);
    }

    #[test]
    fn adds_in_order_of_time_and_reads_back() {
        let folder = Folder::new("order");
        let mut history = History::load(&folder.0);
        history
            .add(record("B", "2026-12-02T10:00:00Z", "second"))
            .unwrap();
        history
            .add(record("C", "2026-12-03T10:00:00Z", "third"))
            .unwrap();
        history
            .add(record("A", "2026-12-01T10:00:00Z", "first"))
            .unwrap();
        let ids = |h: &History| h.records().iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&history), ["C", "B", "A"]);
        let again = History::load(&folder.0);
        assert_eq!(ids(&again), ["C", "B", "A"]);
        assert_eq!(again.records()[0].final_text, "third");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(folder.0.join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn keeps_what_it_cannot_read() {
        let folder = Folder::new("unknown");
        std::fs::write(
            folder.0.join(FILE),
            r#"{"schemaVersion": 1, "deviceName": "laptop", "records": [
                {"id": "A", "timestamp": "2026-12-01T10:00:00Z", "rawText": "a",
                 "finalText": "a", "durationSeconds": 1, "engineUsed": "x"},
                {"id": "B", "timestamp": "someday"}
            ]}"#,
        )
        .unwrap();
        let mut history = History::load(&folder.0);
        assert_eq!(history.records().len(), 1);
        history
            .add(record("C", "2026-12-02T10:00:00Z", "c"))
            .unwrap();
        let saved: Value =
            serde_json::from_str(&std::fs::read_to_string(folder.0.join(FILE)).unwrap()).unwrap();
        assert_eq!(saved["deviceName"], "laptop");
        assert_eq!(saved["records"].as_array().unwrap().len(), 3);
        assert_eq!(saved["records"][2]["timestamp"], "someday");
    }

    #[test]
    fn moves_a_broken_file_aside() {
        let folder = Folder::new("broken");
        std::fs::write(folder.0.join(FILE), "{ not json").unwrap();
        let mut history = History::load(&folder.0);
        assert!(history.records().is_empty());
        history
            .add(record("A", "2026-12-01T10:00:00Z", "a"))
            .unwrap();
        let aside: Vec<_> = std::fs::read_dir(&folder.0)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("history-unreadable-"))
            .collect();
        assert_eq!(aside.len(), 1);
        let kept = std::fs::read_to_string(folder.0.join(&aside[0])).unwrap();
        assert_eq!(kept, "{ not json");
    }

    #[test]
    fn edits_delete_and_clear() {
        let folder = Folder::new("edit");
        let mut history = History::load(&folder.0);
        let audio = history.audio_dir().to_owned();
        let name = History::write_audio(&audio, "A", &[0.0, 0.5, -0.5]).unwrap();
        let mut entry = record("A", "2026-12-01T10:00:00Z", "one two");
        entry.audio_file_name = Some(name);
        history.add(entry).unwrap();
        history
            .add(record("B", "2026-12-02T10:00:00Z", "three"))
            .unwrap();
        let path = history.audio_path(history.get("A").unwrap()).unwrap();
        assert_eq!(recovery::read_samples(&path).unwrap().len(), 3);

        let now = at("2026-12-03T10:00:00Z");
        assert!(history.set_text("A", "one two three", now).unwrap());
        assert!(!history.set_text("A", "one two three", now).unwrap());
        let edited = History::load(&folder.0).get("A").unwrap().clone();
        assert_eq!(edited.final_text, "one two three");
        assert_eq!(edited.raw_text, "one two");
        assert_eq!(edited.words_count, 3);
        assert_eq!(edited.content_updated_at, Some(now));
        assert!(edited.was_post_processed());

        history.delete(&["A".into()]).unwrap();
        assert!(!path.exists());
        assert!(history.get("A").is_none());
        history.clear().unwrap();
        assert!(History::load(&folder.0).records().is_empty());
    }

    #[test]
    fn deletes_several_and_keeps_the_fields_of_macos() {
        let folder = Folder::new("several");
        let mut history = History::load(&folder.0);
        let mut mac = record("M", "2026-12-04T10:00:00Z", "five dollars");
        mac.final_text = "$5".into();
        mac.extra
            .insert("pipelineSteps".into(), json!(["Recovered recording"]));
        mac.extra
            .insert("appURL".into(), json!("https://docs.example.com/page"));
        mac.extra.insert("inboxStateRaw".into(), json!("open"));
        history.add(mac.clone()).unwrap();
        for (id, day) in [("A", "01"), ("B", "02"), ("C", "03")] {
            history
                .add(record(id, &format!("2026-12-{day}T10:00:00Z"), id))
                .unwrap();
        }
        history.delete(&["A".into(), "C".into()]).unwrap();
        let again = History::load(&folder.0);
        let ids: Vec<&str> = again.records().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["M", "B"]);
        assert_eq!(again.get("M"), Some(&mac));
    }

    #[test]
    fn entries_begun_before_a_clear_stay_gone() {
        let folder = Folder::new("begun");
        let mut history = History::load(&folder.0);
        history
            .add(record("A", "2026-12-01T10:00:00Z", "one"))
            .unwrap();
        let begun = history.generation();
        history.clear().unwrap();

        // Its recording is written after History was cleared.
        let audio = history.audio_dir().to_owned();
        let mut late = record("B", "2026-12-02T10:00:00Z", "two");
        late.audio_file_name = Some(History::write_audio(&audio, "B", &[0.0, 0.5]).unwrap());
        let path = audio.join(late.audio_file_name.as_deref().unwrap());
        assert!(!history.add_begun(late, begun).unwrap());
        assert!(!path.exists());
        assert!(history.records().is_empty());
        assert!(History::load(&folder.0).records().is_empty());

        let now = history.generation();
        assert!(
            history
                .add_begun(record("C", "2026-12-03T10:00:00Z", "three"), now)
                .unwrap()
        );
        assert_eq!(History::load(&folder.0).records().len(), 1);
    }

    #[test]
    fn purges_by_retention() {
        let folder = Folder::new("purge");
        let mut history = History::load(&folder.0);
        for (id, iso) in [
            ("old", "2026-08-01T10:00:00Z"),
            ("edge", "2026-11-03T11:00:00Z"),
            ("new", "2026-12-01T10:00:00Z"),
        ] {
            history.add(record(id, iso, id)).unwrap();
        }
        let now = at("2026-12-03T10:00:00Z");
        assert_eq!(history.purge(Retention::Unlimited, now).unwrap(), 0);
        assert_eq!(history.purge(Retention::Days(30), now).unwrap(), 1);
        assert!(history.get("old").is_none());
        assert!(history.get("edge").is_some());
        assert_eq!(Retention::from_value(Some(90)), Retention::Days(90));
        assert_eq!(Retention::from_value(Some(7)), Retention::Unlimited);
        assert_eq!(Retention::from_value(None), Retention::Unlimited);
    }

    #[test]
    fn searches_text_and_app_for_every_word() {
        let folder = Folder::new("search");
        let mut history = History::load(&folder.0);
        let mut mail = record("A", "2026-12-01T10:00:00Z", "Meeting at noon");
        mail.app_name = Some("Thunderbird".into());
        history.add(mail).unwrap();
        history
            .add(record("B", "2026-12-02T10:00:00Z", "Lunch with Anna"))
            .unwrap();
        let ids = |query: &str| {
            history
                .matching(query)
                .iter()
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(""), ["B", "A"]);
        assert_eq!(ids("meeting"), ["A"]);
        assert_eq!(ids("thunder noon"), ["A"]);
        assert_eq!(ids("anna noon"), Vec::<String>::new());
    }

    #[test]
    fn audio_names_stay_in_the_folder() {
        let folder = Folder::new("names");
        let history = History::load(&folder.0);
        let mut entry = record("A", "2026-12-01T10:00:00Z", "a");
        entry.audio_file_name = Some("../settings.json".into());
        assert_eq!(history.audio_path(&entry), None);
    }

    #[test]
    fn exports_as_the_macos_app_does() {
        let mut first = record("A", "2026-12-01T10:00:00Z", "Hello world");
        first.duration_seconds = 75.6;
        first.language = Some("en".into());
        first.app_name = Some("Text Editor".into());
        first.app_bundle_identifier = Some("org.gnome.TextEditor".into());
        let mut second = record("B", "2026-12-02T09:30:00Z", "fixed text");
        second.raw_text = "raw text".into();
        second.duration_seconds = 4.0;
        second.model_used = Some("Large V3 Turbo".into());
        let shown = |r: &Record| Shown {
            date: format!("date of {}", r.id),
            engine: "NVIDIA Parakeet".into(),
        };
        assert_eq!(
            export(&[&first], Format::Markdown, shown),
            "# Transcription - date of A\n\n\
             - **Duration:** 1m 15s\n- **Words:** 2\n- **Language:** EN\n\
             - **Engine:** NVIDIA Parakeet\n- **App:** Text Editor\n\n---\n\nHello world"
        );
        assert_eq!(
            export(&[&second], Format::Markdown, shown),
            "# Transcription - date of B\n\n\
             - **Duration:** 4s\n- **Words:** 2\n- **Engine:** Large V3 Turbo\n\n---\n\n\
             fixed text\n\n### Original\n\nraw text"
        );
        assert_eq!(
            export(&[&second, &first], Format::PlainText, shown),
            "Hello world\n\nfixed text"
        );
        let json = export(&[&first], Format::Json, shown);
        assert_eq!(
            serde_json::from_str::<Value>(&json).unwrap(),
            json!({
                "app": {"bundleId": "org.gnome.TextEditor", "name": "Text Editor"},
                "duration": 75.6,
                "engine": "com.typewhisper.parakeet",
                "language": "en",
                "rawText": "Hello world",
                "text": "Hello world",
                "timestamp": "2026-12-01T10:00:00Z",
                "words": 2,
            })
        );
        // Sorted keys, as the macOS app writes them.
        assert!(json.find("\"app\"").unwrap() < json.find("\"duration\"").unwrap());
        let both = export(&[&second, &first], Format::Json, shown);
        let parsed: Value = serde_json::from_str(&both).unwrap();
        assert_eq!(parsed[0]["timestamp"], "2026-12-01T10:00:00Z");
        assert_eq!(parsed[1]["model"], "Large V3 Turbo");
        assert_eq!(
            export_file_name(Some("2026-12-01"), "2026-12-03", Format::Markdown),
            "transcription-2026-12-01.md"
        );
        assert_eq!(
            export_file_name(None, "2026-12-03", Format::Json),
            "transcriptions-2026-12-03.json"
        );
    }

    #[test]
    fn previews_the_first_line() {
        let entry = record("A", "2026-12-01T10:00:00Z", "  One line\nand more ");
        assert_eq!(entry.preview(), "One line…");
        assert_eq!(
            record("B", "2026-12-01T10:00:00Z", "Short").preview(),
            "Short"
        );
        let long = "word ".repeat(30);
        assert_eq!(
            record("C", "2026-12-01T10:00:00Z", &long)
                .preview()
                .chars()
                .count(),
            101
        );
    }

    #[test]
    fn counts_words() {
        assert_eq!(word_count("Hello, world! It's 3 o'clock."), 5);
        assert_eq!(word_count(""), 0);
    }
}
