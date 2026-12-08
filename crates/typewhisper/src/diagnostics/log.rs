//! The local diagnostic log, as on Windows: a JSON Lines file of events
//! without content, kept for a number of days, for the support report and
//! to export for support.
//!
//! Each line has the time, an event name such as `dictation.recording`,
//! optionally the milliseconds a step took, and data under known keys, each
//! with flag, number or short token values. None of these can hold
//! dictated text, clipboard contents, a window title, a path or an error
//! message: [`admit`] drops anything else, when it is written and again
//! when it is read. Nothing is ever sent anywhere.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use tw_platform::files;
use tw_platform::settings::{self, Settings};

/// The file in the state folder.
pub const FILE: &str = "diagnostics.jsonl";
/// The retention choices, in days, as on Windows.
pub const RETENTION_CHOICES: [u32; 5] = [1, 3, 7, 14, 30];
pub const DEFAULT_RETENTION_DAYS: u32 = 7;
/// The file is cut to its newest lines once it grows beyond this, as on
/// Windows.
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const TRIMMED_BYTES: usize = 3 * MAX_BYTES as usize / 4;
const MAX_DATA_ENTRIES: usize = 16;
const MAX_TOKEN: usize = 80;
/// How often the retention applies while events are written.
const PRUNE_INTERVAL: i64 = 60 * 60;
const DAY: i64 = 24 * 60 * 60;

#[derive(Clone, Copy)]
enum Kind {
    Flag,
    Number,
    Token,
}

/// The keys data may have. A key that is not here is dropped, so that a new
/// one cannot carry content by accident.
const KEYS: &[(&str, Kind)] = &[
    // States and choices.
    ("approved", Kind::Flag),
    ("bound", Kind::Flag),
    ("connected", Kind::Flag),
    ("enabled", Kind::Flag),
    ("extension", Kind::Flag),
    ("hurried", Kind::Flag),
    ("kwinScript", Kind::Flag),
    ("paused", Kind::Flag),
    ("ready", Kind::Flag),
    ("sandboxed", Kind::Flag),
    ("tray", Kind::Flag),
    // Counts, settings values and HTTP statuses.
    ("count", Kind::Number),
    ("retentionDays", Kind::Number),
    ("status", Kind::Number),
    ("step", Kind::Number),
    // Plugin, engine and model identifiers, states and versions.
    ("arch", Kind::Token),
    ("category", Kind::Token),
    ("delivery", Kind::Token),
    ("desktop", Kind::Token),
    ("engine", Kind::Token),
    ("kind", Kind::Token),
    ("language", Kind::Token),
    ("mode", Kind::Token),
    ("model", Kind::Token),
    ("packaging", Kind::Token),
    ("plugin", Kind::Token),
    ("reason", Kind::Token),
    ("session", Kind::Token),
    ("state", Kind::Token),
    ("task", Kind::Token),
    ("version", Kind::Token),
];

/// Whether the log is kept, and for how many days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub enabled: bool,
    pub retention_days: u32,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }
}

impl Preferences {
    /// A stored retention the settings do not offer gives the default.
    pub fn load(settings: &Settings) -> Self {
        let days = settings
            .integer(settings::DIAGNOSTIC_LOG_RETENTION_DAYS)
            .and_then(|days| u32::try_from(days).ok())
            .filter(|days| RETENTION_CHOICES.contains(days))
            .unwrap_or(DEFAULT_RETENTION_DAYS);
        Self {
            enabled: settings.bool(settings::DIAGNOSTIC_LOG_ENABLED, true),
            retention_days: days,
        }
    }
}

pub struct DiagnosticLog {
    path: Option<PathBuf>,
    preferences: Preferences,
    /// When the retention applies next, in seconds since 1970.
    next_prune: i64,
}

impl DiagnosticLog {
    /// The log in the state folder; nothing is read or written yet. While
    /// the log is off, a file that an earlier run left is deleted.
    pub fn open(preferences: Preferences) -> Self {
        let path = match tw_platform::state_dir() {
            Ok(dir) => Some(dir.join(FILE)),
            Err(error) => {
                eprintln!("typewhisper: no folder for the diagnostic log: {error}");
                None
            }
        };
        Self::at(path, preferences)
    }

    fn at(path: Option<PathBuf>, preferences: Preferences) -> Self {
        let mut log = Self {
            path,
            preferences,
            next_prune: i64::MIN,
        };
        // Turning the log off saves the setting before it deletes the file,
        // so a run that ended in between leaves it behind.
        if !preferences.enabled
            && let Err(error) = log.delete()
        {
            eprintln!("typewhisper: deleting the diagnostic log: {error}");
        }
        log
    }

    pub fn preferences(&self) -> Preferences {
        self.preferences
    }

    /// Applies new preferences: turning the log off deletes it, a shorter
    /// retention removes the older lines now.
    pub fn configure(&mut self, preferences: Preferences) -> std::io::Result<()> {
        self.preferences = preferences;
        if !preferences.enabled {
            return self.delete();
        }
        self.prune(super::now_unix())
    }

    /// Appends an event, reduced to what [`admit`] lets through. Failures
    /// are logged to the terminal only: the log never stops a dictation.
    pub fn write(&mut self, event: &str, elapsed_ms: Option<u64>, data: &[(&str, &str)]) {
        let now = super::now_unix();
        let Some(line) = admit(&json!({
            "time": super::now_iso8601(),
            "event": event,
            "elapsedMs": elapsed_ms,
            "data": data.iter().map(|(k, v)| ((*k).to_owned(), json!(v))).collect::<Map<_, _>>(),
        })) else {
            return;
        };
        if let Err(error) = self.append(&line, now) {
            eprintln!("typewhisper: writing the diagnostic log: {error}");
        }
    }

    fn append(&mut self, line: &Value, now: i64) -> std::io::Result<()> {
        if !self.preferences.enabled {
            return Ok(());
        }
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        if now >= self.next_prune {
            self.prune(now)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(format!("{line}\n").as_bytes())?;
        drop(file);
        if std::fs::metadata(&path)?.len() > MAX_BYTES {
            let lines = read(&path);
            rewrite(&path, newest(&lines, TRIMMED_BYTES))?;
        }
        Ok(())
    }

    /// Applies the retention once an hour has passed since it last did.
    pub fn prune_if_due(&mut self) {
        let now = super::now_unix();
        if self.preferences.enabled
            && now >= self.next_prune
            && let Err(error) = self.prune(now)
        {
            eprintln!("typewhisper: cleaning up the diagnostic log: {error}");
        }
    }

    fn prune(&mut self, now: i64) -> std::io::Result<()> {
        self.next_prune = now + PRUNE_INTERVAL;
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        if !path.exists() {
            return Ok(());
        }
        let lines = read(path);
        let kept = self.retained(&lines, now);
        if kept.len() != lines.len() {
            rewrite(path, &kept)?;
        }
        Ok(())
    }

    fn retained(&self, lines: &[Value], now: i64) -> Vec<Value> {
        let cutoff = now - i64::from(self.preferences.retention_days) * DAY;
        lines
            .iter()
            .filter(|line| {
                line["time"]
                    .as_str()
                    .and_then(super::unix_seconds)
                    .is_some_and(|time| time >= cutoff)
            })
            .cloned()
            .collect()
    }

    /// The lines within the retention, oldest first; none while the log is
    /// off, even if a file was left behind.
    pub fn snapshot(&self) -> Vec<Value> {
        match (&self.path, self.preferences.enabled) {
            (Some(path), true) => self.retained(&read(path), super::now_unix()),
            _ => Vec::new(),
        }
    }

    /// Writes a header line and the retained lines to `destination`, and
    /// returns how many lines were retained.
    pub fn export(&self, destination: &Path, header: &Value) -> std::io::Result<usize> {
        let lines = self.snapshot();
        let mut text = String::new();
        if let Some(header) = admit(header) {
            text.push_str(&format!("{header}\n"));
        }
        for line in &lines {
            text.push_str(&format!("{line}\n"));
        }
        files::write_private(destination, text.as_bytes())?;
        Ok(lines.len())
    }

    pub fn delete(&mut self) -> std::io::Result<()> {
        match self.path.as_deref().map(std::fs::remove_file) {
            Some(Err(error)) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// A line reduced to the allowed fields and values, or `None` when its time
/// or event name is not one.
pub fn admit(line: &Value) -> Option<Value> {
    let time = line["time"]
        .as_str()
        .filter(|t| super::unix_seconds(t).is_some())?;
    let event = line["event"].as_str().filter(|e| is_event(e))?;
    let mut admitted = json!({ "time": time, "event": event });
    if let Some(elapsed) = line["elapsedMs"].as_u64() {
        admitted["elapsedMs"] = json!(elapsed.min(DAY as u64 * 1000));
    }
    let data: Map<String, Value> = line["data"]
        .as_object()
        .map(|data| {
            data.iter()
                .filter_map(|(key, value)| {
                    let kind = KEYS.iter().find(|(k, _)| k == key)?.1;
                    let value = value.as_str()?;
                    allowed(kind, value).then(|| (key.clone(), json!(value)))
                })
                .take(MAX_DATA_ENTRIES)
                .collect()
        })
        .unwrap_or_default();
    if !data.is_empty() {
        admitted["data"] = Value::Object(data);
    }
    Some(admitted)
}

/// Dotted lower-case words, such as `dictation.recording`.
fn is_event(event: &str) -> bool {
    event.len() <= MAX_TOKEN
        && event
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric()))
        && event.starts_with(|c: char| c.is_ascii_lowercase())
}

fn allowed(kind: Kind, value: &str) -> bool {
    match kind {
        Kind::Flag => value == "true" || value == "false",
        Kind::Number => {
            !value.is_empty()
                && value.len() <= 20
                && value
                    .trim_start_matches('-')
                    .chars()
                    .all(|c| c.is_ascii_digit())
                && value != "-"
        }
        Kind::Token => is_token(value),
    }
}

/// A technical identifier, such as a plugin ID or a version: no spaces, no
/// path, no URL.
pub fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_TOKEN
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !value.contains("..")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | ':'))
}

/// The admitted lines of the file, oldest first.
fn read(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|line| admit(&line))
        .collect()
}

/// The newest lines whose text fits in `bytes`, oldest first.
fn newest(lines: &[Value], bytes: usize) -> &[Value] {
    let mut used = 0;
    let mut start = lines.len();
    while start > 0 {
        let size = lines[start - 1].to_string().len() + 1;
        if used + size > bytes {
            break;
        }
        used += size;
        start -= 1;
    }
    &lines[start..]
}

fn rewrite(path: &Path, lines: &[Value]) -> std::io::Result<()> {
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    files::write_private(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tw-diagnostic-log-{}",
            gtk::glib::uuid_string_random()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn line(time: &str, event: &str) -> Value {
        json!({ "time": time, "event": event })
    }

    #[test]
    fn admits_only_known_keys_and_harmless_values() {
        let admitted = admit(&json!({
            "time": "2026-12-03T14:00:00Z",
            "event": "dictation.finished",
            "elapsedMs": 1200,
            "data": {
                "engine": "com.typewhisper.parakeet",
                "model": "/home/someone/models/x.bin",
                "delivery": "inserted",
                "approved": "yes",
                "count": "-3",
                "text": "hello world",
                "state": "two words",
            },
        }))
        .unwrap();
        assert_eq!(
            admitted,
            json!({
                "time": "2026-12-03T14:00:00Z",
                "event": "dictation.finished",
                "elapsedMs": 1200,
                "data": {
                    "engine": "com.typewhisper.parakeet",
                    "delivery": "inserted",
                    "count": "-3",
                },
            })
        );
        assert!(admit(&line("2026-12-03T14:00:00Z", "Dictation finished")).is_none());
        assert!(admit(&line("soon", "app.started")).is_none());
        assert!(admit(&line("2026-12-03T14:00:00Z", "app..started")).is_none());
    }

    #[test]
    fn tokens_are_identifiers() {
        assert!(is_token("com.typewhisper.parakeet"));
        assert!(is_token("0.1.0+flatpak"));
        assert!(is_token("ggml-large-v3-turbo"));
        assert!(!is_token("../etc"));
        assert!(!is_token("/usr/lib"));
        assert!(!is_token("https://example.com"));
        assert!(!is_token("two words"));
        assert!(!is_token(""));
    }

    #[test]
    fn writes_while_on_and_deletes_when_turned_off() {
        let dir = folder();
        let path = dir.join(FILE);
        let mut log = DiagnosticLog::at(Some(path.clone()), Preferences::default());
        log.write("app.started", None, &[("version", "0.1.0")]);
        log.write(
            "dictation.recording",
            Some(5),
            &[("engine", "com.typewhisper.groq")],
        );
        let lines = log.snapshot();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["data"]["engine"], "com.typewhisper.groq");
        assert_eq!(lines[1]["elapsedMs"], 5);
        let export = dir.join("export.jsonl");
        let header = line(&crate::diagnostics::now_iso8601(), "diagnostics.exported");
        assert_eq!(log.export(&export, &header).unwrap(), 2);
        assert_eq!(std::fs::read_to_string(&export).unwrap().lines().count(), 3);

        log.configure(Preferences {
            enabled: false,
            retention_days: 7,
        })
        .unwrap();
        assert!(!path.exists());
        log.write("app.started", None, &[]);
        assert!(!path.exists());
        assert!(log.snapshot().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deletes_a_leftover_log_at_a_start_while_it_is_off() {
        let dir = folder();
        let path = dir.join(FILE);
        std::fs::write(
            &path,
            format!("{}\n", line("2026-12-03T14:00:00Z", "app.started")),
        )
        .unwrap();
        let off = Preferences {
            enabled: false,
            retention_days: 7,
        };
        let log = DiagnosticLog::at(Some(path.clone()), off);
        assert!(!path.exists());
        assert!(log.snapshot().is_empty());
        // Nothing to delete is no error, and a log that is on stays.
        DiagnosticLog::at(Some(path.clone()), off);
        std::fs::write(&path, "").unwrap();
        DiagnosticLog::at(Some(path.clone()), Preferences::default());
        assert!(path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drops_lines_past_the_retention() {
        let dir = folder();
        let path = dir.join(FILE);
        let now = crate::diagnostics::unix_seconds("2026-12-10T12:00:00Z").unwrap();
        std::fs::write(
            &path,
            [
                line("2026-12-01T12:00:00Z", "app.started"),
                line("2026-12-08T12:00:00Z", "app.started"),
                line("2026-12-10T11:00:00Z", "app.started"),
            ]
            .iter()
            .map(|l| format!("{l}\nnot json\n"))
            .collect::<String>(),
        )
        .unwrap();
        let mut log = DiagnosticLog::at(
            Some(path.clone()),
            Preferences {
                enabled: true,
                retention_days: 3,
            },
        );
        log.prune(now).unwrap();
        let kept = read(&path);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0]["time"], "2026-12-08T12:00:00Z");
        log.preferences.retention_days = 1;
        log.prune(now).unwrap();
        assert_eq!(read(&path).len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_the_newest_lines_that_fit() {
        let lines: Vec<Value> = (0..10)
            .map(|i| json!({ "time": "2026-12-03T14:00:00Z", "event": format!("e{i}") }))
            .collect();
        let size = lines[0].to_string().len() + 1;
        let kept = newest(&lines, size * 3 + 1);
        assert_eq!(kept.len(), 3);
        assert_eq!(kept[0]["event"], "e7");
        assert!(newest(&lines, 0).is_empty());
    }

    #[test]
    fn reads_the_settings_choices() {
        let dir = folder();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"diagnosticLogEnabled": false, "diagnosticLogRetentionDays": 5}"#,
        )
        .unwrap();
        let preferences = Preferences::load(&Settings::load_from(path.clone()));
        assert_eq!(
            preferences,
            Preferences {
                enabled: false,
                retention_days: DEFAULT_RETENTION_DAYS,
            }
        );
        std::fs::write(&path, r#"{"diagnosticLogRetentionDays": 14}"#).unwrap();
        assert_eq!(
            Preferences::load(&Settings::load_from(path)),
            Preferences {
                enabled: true,
                retention_days: 14,
            }
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
