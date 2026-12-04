//! The error log, as the macOS app keeps it: every error the app shows a
//! dictation end with, and errors of the engine and the desktop, newest
//! first, at most 200. The Error Log window lists them and the support
//! report includes them.
//!
//! `error-log.json` in the data folder holds them as a JSON array with the
//! macOS app's field names: `id`, `timestamp`, `message`, `category` and
//! `code`. macOS stores the time as seconds since 2001; here it is ISO 8601,
//! as no other app reads the file.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tw_platform::files;
use tw_platform::i18n::{n_, tr};

/// The file in the data folder.
pub const FILE: &str = "error-log.json";
/// As many entries as the macOS app keeps.
pub const MAX_ENTRIES: usize = 200;

/// What an error was about, with the macOS app's stored values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Transcription,
    Recording,
    /// Pasting or copying the text, as on macOS.
    Insertion,
    /// A workflow's language model, as macOS files its post-processing.
    Prompt,
    Plugin,
    General,
}

impl Category {
    pub fn value(self) -> &'static str {
        match self {
            Category::Transcription => "transcription",
            Category::Recording => "recording",
            Category::Insertion => "insertion",
            Category::Prompt => "prompt",
            Category::Plugin => "plugin",
            Category::General => "general",
        }
    }

    /// An unknown value, such as one of a later version, is general.
    pub fn from_value(value: &str) -> Self {
        [
            Category::Transcription,
            Category::Recording,
            Category::Insertion,
            Category::Prompt,
            Category::Plugin,
        ]
        .into_iter()
        .find(|c| c.value() == value)
        .unwrap_or(Category::General)
    }

    /// The title in the user's language; `n_` puts the titles in the
    /// catalogs.
    pub fn title(self) -> String {
        tr(match self {
            Category::Transcription => n_("Transcription"),
            Category::Recording => n_("Recording"),
            Category::Insertion => n_("Insertion"),
            Category::Prompt => n_("Prompt"),
            Category::Plugin => n_("Plugin"),
            Category::General => n_("General"),
        })
    }

    pub fn icon(self) -> &'static str {
        match self {
            Category::Transcription => "audio-x-generic-symbolic",
            Category::Recording => "audio-input-microphone-symbolic",
            Category::Insertion => "edit-paste-symbolic",
            Category::Prompt => "chat-message-new-symbolic",
            Category::Plugin => "application-x-addon-symbolic",
            Category::General => "dialog-warning-symbolic",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// A UUID in upper case, as Swift writes them.
    pub id: String,
    /// ISO 8601 in UTC.
    pub timestamp: String,
    pub message: String,
    pub category: Category,
    /// A reason without words, for the support report, such as
    /// `portal-connection`.
    pub code: Option<String>,
}

impl Entry {
    fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            id: value["id"].as_str()?.to_owned(),
            timestamp: value["timestamp"].as_str()?.to_owned(),
            message: value["message"].as_str()?.to_owned(),
            category: Category::from_value(value["category"].as_str().unwrap_or_default()),
            code: value["code"].as_str().map(str::to_owned),
        })
    }

    pub fn to_json(&self) -> Value {
        let mut entry = json!({
            "id": self.id,
            "timestamp": self.timestamp,
            "message": self.message,
            "category": self.category.value(),
        });
        if let Some(code) = &self.code {
            entry["code"] = json!(code);
        }
        entry
    }
}

pub struct ErrorLog {
    path: Option<PathBuf>,
    entries: Vec<Entry>,
}

impl ErrorLog {
    /// The log in the data folder. A missing or unreadable file gives an
    /// empty log.
    pub fn load() -> Self {
        match tw_platform::data_dir() {
            Ok(dir) => Self::load_from(dir.join(FILE)),
            Err(error) => {
                eprintln!("typewhisper: no folder for the error log: {error}");
                Self {
                    path: None,
                    entries: Vec::new(),
                }
            }
        }
    }

    pub fn load_from(path: PathBuf) -> Self {
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<Value>>(&text).ok())
            .map(|values| values.iter().filter_map(Entry::from_json).collect())
            .unwrap_or_default();
        Self {
            path: Some(path),
            entries,
        }
    }

    /// Newest first.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Adds an entry as the newest and drops the oldest beyond
    /// [`MAX_ENTRIES`]. The entry stays for this run when the file cannot be
    /// written.
    pub fn add(
        &mut self,
        message: &str,
        category: Category,
        code: Option<&str>,
    ) -> std::io::Result<()> {
        self.add_at(message, category, code, &super::now_iso8601())
    }

    fn add_at(
        &mut self,
        message: &str,
        category: Category,
        code: Option<&str>,
        timestamp: &str,
    ) -> std::io::Result<()> {
        self.entries.insert(
            0,
            Entry {
                id: gtk::glib::uuid_string_random().to_uppercase(),
                timestamp: timestamp.to_owned(),
                message: message.trim().to_owned(),
                category,
                code: code.map(str::to_owned),
            },
        );
        self.entries.truncate(MAX_ENTRIES);
        self.save()
    }

    /// Empties the log. The entries stay when the file cannot be written,
    /// so that they do not come back at the next start unseen and the user
    /// can try again.
    pub fn clear(&mut self) -> std::io::Result<()> {
        if let Some(path) = self.path.as_deref() {
            write(path, &[])?;
        }
        self.entries.clear();
        Ok(())
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        write(path, &self.entries)
    }
}

fn write(path: &Path, entries: &[Entry]) -> std::io::Result<()> {
    let values: Vec<Value> = entries.iter().map(Entry::to_json).collect();
    let text = serde_json::to_string_pretty(&values).map_err(std::io::Error::other)?;
    files::write_private(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tw-error-log-{}", gtk::glib::uuid_string_random()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn keeps_the_newest_first_and_at_most_200() {
        let dir = folder();
        let path = dir.join(FILE);
        let mut log = ErrorLog::load_from(path.clone());
        for i in 0..205 {
            log.add_at(
                &format!("error {i}"),
                Category::Transcription,
                None,
                "2026-12-03T14:00:00Z",
            )
            .unwrap();
        }
        assert_eq!(log.entries().len(), MAX_ENTRIES);
        assert_eq!(log.entries()[0].message, "error 204");
        let again = ErrorLog::load_from(path);
        assert_eq!(again.entries(), log.entries());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn writes_the_macos_field_names() {
        let dir = folder();
        let path = dir.join(FILE);
        let mut log = ErrorLog::load_from(path.clone());
        log.add_at(
            " No speech detected \n",
            Category::Recording,
            Some("no-speech"),
            "2026-12-03T14:00:00Z",
        )
        .unwrap();
        log.add_at("Failed", Category::General, None, "2026-12-03T14:01:00Z")
            .unwrap();
        let written: Vec<Value> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written[1]["message"], "No speech detected");
        assert_eq!(written[1]["category"], "recording");
        assert_eq!(written[1]["code"], "no-speech");
        assert_eq!(written[1]["timestamp"], "2026-12-03T14:00:00Z");
        assert!(written[0].get("code").is_none());
        let id = written[0]["id"].as_str().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(id, id.to_uppercase());
        log.clear().unwrap();
        assert!(ErrorLog::load_from(path).entries().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reads_categories_it_does_not_know_as_general() {
        let dir = folder();
        let path = dir.join(FILE);
        std::fs::write(
            &path,
            r#"[{"id":"A","timestamp":"2026-12-03T14:00:00Z","message":"m","category":"future"},
                {"id":"B","message":"no time"},
                {"id":"C","timestamp":"2026-12-03T14:00:00Z","message":"p","category":"plugin"},
                {"id":"D","timestamp":"2026-12-03T14:00:00Z","message":"w","category":"prompt"}]"#,
        )
        .unwrap();
        let log = ErrorLog::load_from(path);
        let categories: Vec<Category> = log.entries().iter().map(|e| e.category).collect();
        assert_eq!(
            categories,
            [Category::General, Category::Plugin, Category::Prompt]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_the_entries_when_clearing_fails() {
        let dir = folder();
        let path = dir.join(FILE);
        let mut log = ErrorLog::load_from(path.clone());
        log.add_at("Failed", Category::General, None, "2026-12-03T14:00:00Z")
            .unwrap();
        // A folder in place of the temporary file stops the write.
        std::fs::create_dir(dir.join(format!("{FILE}.tmp"))).unwrap();
        assert!(log.clear().is_err());
        assert_eq!(log.entries().len(), 1);
        assert_eq!(ErrorLog::load_from(path).entries().len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
