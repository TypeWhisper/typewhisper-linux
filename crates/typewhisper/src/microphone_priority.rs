//! The microphone priority list, as in the macOS app's `AudioDeviceService`.
//! Dictations record from the first microphone of the list that is connected,
//! and from the system's default input when none is. Choosing a microphone as
//! the input device makes it the only entry, choosing the system default
//! empties the list. A microphone that is not connected stays in the list
//! under the name it had.

use serde_json::{Map, Value};
use tw_platform::microphones::{Microphone, Microphones};
use tw_platform::settings::{self, Settings};

/// A microphone in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The PulseAudio source name, the macOS format's `uid`.
    pub id: String,
    /// Its name while it is connected, otherwise the name it had then.
    pub name: String,
}

/// What the user does with the list, on Dictation or in the status menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    /// The input device: one microphone alone, or `None` for the system
    /// default. Choosing the microphone in use again keeps the list, as on
    /// macOS.
    Choose(Option<String>),
    /// Adds a connected microphone at the end.
    Add(String),
    Remove(String),
    /// Moves an entry by one place, up for a negative offset.
    Move(String, isize),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Priority {
    entries: Vec<Entry>,
    connected: Microphones,
}

impl Priority {
    /// The list as saved. An empty list with a saved input device starts with
    /// that device, as on macOS, where older versions saved only the device.
    pub fn load(settings: &Settings) -> Self {
        let mut entries = settings
            .value(settings::INPUT_DEVICE_PRIORITY_LIST)
            .map(parse)
            .unwrap_or_default();
        if entries.is_empty()
            && let Some(id) = settings.string(settings::SELECTED_INPUT_DEVICE_UID)
        {
            entries.push(Entry {
                name: id.clone(),
                id,
            });
        }
        Self::new(entries)
    }

    pub fn new(entries: Vec<Entry>) -> Self {
        let mut priority = Self {
            entries,
            connected: Microphones::default(),
        };
        priority.normalize();
        priority
    }

    /// The keys and values to save: the list, which is removed while it is
    /// empty, and the microphone in use, removed for the system default.
    pub fn stored(&self) -> Vec<(&'static str, Value)> {
        let list = self
            .entries
            .iter()
            .map(|entry| {
                // In the order of the macOS app's sorted keys.
                let mut item = Map::new();
                item.insert("name".into(), Value::String(entry.name.clone()));
                item.insert("uid".into(), Value::String(entry.id.clone()));
                Value::Object(item)
            })
            .collect::<Vec<_>>();
        vec![
            (
                settings::INPUT_DEVICE_PRIORITY_LIST,
                if list.is_empty() {
                    Value::Null
                } else {
                    Value::Array(list)
                },
            ),
            (
                settings::SELECTED_INPUT_DEVICE_UID,
                self.active()
                    .map_or(Value::Null, |e| Value::String(e.id.clone())),
            ),
        ]
    }

    /// Whether `settings` already holds what [`Priority::stored`] gives.
    pub fn is_saved_in(&self, settings: &Settings) -> bool {
        self.stored()
            .iter()
            .all(|(key, value)| settings.value(key).unwrap_or(&Value::Null) == value)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn connected(&self) -> &Microphones {
        &self.connected
    }

    /// Takes in the microphones that are connected now; a connected entry
    /// gets the microphone's current name.
    pub fn set_connected(&mut self, connected: Microphones) {
        self.connected = connected;
        self.normalize();
    }

    pub fn is_connected(&self, entry: &Entry) -> bool {
        self.connected.is_connected(&entry.id)
    }

    /// The microphone dictations record from, the first of the list that is
    /// connected; `None` for the system's default input.
    pub fn active(&self) -> Option<&Entry> {
        self.entries.iter().find(|e| self.is_connected(e))
    }

    /// The source a recording opens: the active microphone's, or `None` for
    /// the default.
    pub fn source(&self) -> Option<String> {
        self.active().map(|e| e.id.clone())
    }

    /// The list shows once it says more than the input device does: with
    /// several entries, or with one that is not connected. As on macOS.
    pub fn shows_list(&self) -> bool {
        match self.entries.as_slice() {
            [] => false,
            [only] => !self.is_connected(only),
            _ => true,
        }
    }

    /// The connected microphones that are not in the list yet.
    pub fn candidates(&self) -> Vec<&Microphone> {
        self.connected
            .inputs
            .iter()
            .filter(|m| !self.entries.iter().any(|e| e.id == m.id))
            .collect()
    }

    /// Carries out `edit` and says whether the list changed.
    pub fn apply(&mut self, edit: Edit) -> bool {
        let before = self.entries.clone();
        match edit {
            Edit::Choose(None) => self.entries.clear(),
            Edit::Choose(Some(id)) => {
                let in_use = self.active().is_some_and(|e| e.id == id);
                if let Some(microphone) = self.connected.get(&id).filter(|_| !in_use) {
                    self.entries = vec![entry(microphone)];
                }
            }
            Edit::Add(id) => {
                if let Some(microphone) = self.connected.get(&id)
                    && !self.entries.iter().any(|e| e.id == id)
                {
                    self.entries.push(entry(microphone));
                }
            }
            Edit::Remove(id) => self.entries.retain(|e| e.id != id),
            Edit::Move(id, offset) => {
                if let Some(index) = self.entries.iter().position(|e| e.id == id) {
                    let last = self.entries.len() - 1;
                    let target = index.saturating_add_signed(offset).min(last);
                    let moved = self.entries.remove(index);
                    self.entries.insert(target, moved);
                }
            }
        }
        self.entries != before
    }

    /// Trims the IDs, drops empty and repeated ones and refreshes the names
    /// of connected microphones, as the macOS app does.
    fn normalize(&mut self) {
        let mut seen: Vec<String> = Vec::new();
        let mut normalized = Vec::new();
        for entry in &self.entries {
            let id = entry.id.trim();
            if id.is_empty() || seen.iter().any(|s| s == id) {
                continue;
            }
            seen.push(id.to_owned());
            let name = self
                .connected
                .get(id)
                .map_or_else(|| entry.name.trim(), |m| m.name.as_str());
            normalized.push(Entry {
                id: id.to_owned(),
                name: if name.is_empty() { id } else { name }.to_owned(),
            });
        }
        self.entries = normalized;
    }
}

fn entry(microphone: &Microphone) -> Entry {
    Entry {
        id: microphone.id.clone(),
        name: microphone.name.clone(),
    }
}

/// The saved list. Items without a `uid` are skipped, and one without a name
/// gets its ID as name.
fn parse(value: &Value) -> Vec<Entry> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let id = item.get("uid")?.as_str()?;
            let name = item.get("name").and_then(Value::as_str).unwrap_or(id);
            Some(Entry {
                id: id.to_owned(),
                name: name.to_owned(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn microphone(id: &str, name: &str) -> Microphone {
        Microphone {
            id: id.to_owned(),
            name: name.to_owned(),
            bluetooth: false,
        }
    }

    fn connected(ids: &[(&str, &str)]) -> Microphones {
        Microphones {
            inputs: ids.iter().map(|(id, name)| microphone(id, name)).collect(),
            default: ids.first().map(|(id, name)| microphone(id, name)),
        }
    }

    fn entry(id: &str, name: &str) -> Entry {
        Entry {
            id: id.to_owned(),
            name: name.to_owned(),
        }
    }

    fn ids(priority: &Priority) -> Vec<&str> {
        priority.entries().iter().map(|e| e.id.as_str()).collect()
    }

    fn settings_with(name: &str, text: &str) -> (Settings, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tw-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, text).unwrap();
        (Settings::load_from(path), dir)
    }

    #[test]
    fn records_from_the_first_connected_entry_then_the_default() {
        let mut priority =
            Priority::new(vec![entry("usb", "USB Mic"), entry("headset", "Headset")]);
        // Nothing is known to be connected yet: the default input.
        assert_eq!(priority.source(), None);
        priority.set_connected(connected(&[
            ("builtin", "Built-in"),
            ("headset", "Headset"),
        ]));
        assert_eq!(priority.source().as_deref(), Some("headset"));
        priority.set_connected(connected(&[("usb", "USB Mic"), ("headset", "Headset")]));
        assert_eq!(priority.source().as_deref(), Some("usb"));
        priority.set_connected(connected(&[("builtin", "Built-in")]));
        assert_eq!(priority.source(), None);
        assert_eq!(priority.active(), None);
        // Microphones that went away stay in the list.
        assert_eq!(ids(&priority), ["usb", "headset"]);
    }

    #[test]
    fn choosing_an_input_device_replaces_the_list() {
        let mut priority = Priority::new(vec![entry("usb", "USB Mic"), entry("gone", "Old")]);
        priority.set_connected(connected(&[("usb", "USB Mic"), ("builtin", "Built-in")]));
        // The microphone in use again: nothing changes.
        assert!(!priority.apply(Edit::Choose(Some("usb".into()))));
        assert_eq!(ids(&priority), ["usb", "gone"]);
        assert!(priority.apply(Edit::Choose(Some("builtin".into()))));
        assert_eq!(ids(&priority), ["builtin"]);
        // One that is not connected cannot be chosen.
        assert!(!priority.apply(Edit::Choose(Some("gone".into()))));
        assert!(priority.apply(Edit::Choose(None)));
        assert!(priority.entries().is_empty());
        assert!(!priority.apply(Edit::Choose(None)));
    }

    #[test]
    fn adds_moves_and_removes_entries() {
        let mut priority = Priority::default();
        priority.set_connected(connected(&[("a", "A"), ("b", "B"), ("c", "C")]));
        assert!(priority.apply(Edit::Add("a".into())));
        assert!(priority.apply(Edit::Add("b".into())));
        assert!(!priority.apply(Edit::Add("a".into())));
        assert!(!priority.apply(Edit::Add("missing".into())));
        assert!(priority.apply(Edit::Add("c".into())));
        assert_eq!(ids(&priority), ["a", "b", "c"]);
        assert!(priority.apply(Edit::Move("c".into(), -1)));
        assert_eq!(ids(&priority), ["a", "c", "b"]);
        assert!(priority.apply(Edit::Move("a".into(), 1)));
        assert_eq!(ids(&priority), ["c", "a", "b"]);
        // The ends stay the ends.
        assert!(!priority.apply(Edit::Move("c".into(), -1)));
        assert!(!priority.apply(Edit::Move("b".into(), 1)));
        assert!(priority.apply(Edit::Remove("a".into())));
        assert_eq!(ids(&priority), ["c", "b"]);
        assert_eq!(priority.active().unwrap().id, "c");
    }

    #[test]
    fn shows_the_list_only_when_it_says_more_than_the_input_device() {
        let mut priority = Priority::new(vec![entry("usb", "USB Mic")]);
        priority.set_connected(connected(&[("usb", "USB Mic"), ("builtin", "Built-in")]));
        assert!(!priority.shows_list());
        let candidates: Vec<&str> = priority
            .candidates()
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(candidates, ["builtin"]);
        priority.set_connected(connected(&[("builtin", "Built-in")]));
        assert!(priority.shows_list());
        priority.apply(Edit::Remove("usb".into()));
        assert!(!priority.shows_list());
        priority.apply(Edit::Add("builtin".into()));
        priority.set_connected(connected(&[("builtin", "Built-in"), ("usb", "USB Mic")]));
        priority.apply(Edit::Add("usb".into()));
        assert!(priority.shows_list());
        assert!(priority.candidates().is_empty());
    }

    #[test]
    fn keeps_the_names_of_microphones_that_went_away() {
        let mut priority = Priority::new(vec![
            entry(" usb ", "  "),
            entry("usb", "Duplicate"),
            entry("", "Empty"),
            entry("old", " Old Mic "),
        ]);
        assert_eq!(
            priority.entries(),
            [entry("usb", "usb"), entry("old", "Old Mic")]
        );
        priority.set_connected(connected(&[("usb", "USB Mic")]));
        assert_eq!(priority.entries()[0].name, "USB Mic");
        priority.set_connected(Microphones::default());
        assert_eq!(priority.entries()[0].name, "USB Mic");
    }

    #[test]
    fn reads_and_writes_the_macos_format() {
        let (mut settings, dir) = settings_with(
            "microphone-format",
            r#"{"inputDevicePriorityList": [{"name": "USB Mic", "uid": "usb"}, {"uid": "bare"}, {"name": "x"}, 3]}"#,
        );
        let mut priority = Priority::load(&settings);
        assert_eq!(
            priority.entries(),
            [entry("usb", "USB Mic"), entry("bare", "bare")]
        );
        priority.set_connected(connected(&[("bare", "Bare Mic")]));
        assert!(!priority.is_saved_in(&settings));
        settings.set_values(priority.stored()).unwrap();
        assert!(priority.is_saved_in(&settings));
        let text = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        let saved: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({
                "inputDevicePriorityList": [
                    {"name": "USB Mic", "uid": "usb"},
                    {"name": "Bare Mic", "uid": "bare"},
                ],
                "selectedInputDeviceUID": "bare",
            })
        );
        // The keys come in the order of the macOS app's sorted keys.
        assert!(text.find("\"name\"").unwrap() < text.find("\"uid\"").unwrap());

        priority.apply(Edit::Choose(None));
        settings.set_values(priority.stored()).unwrap();
        let text = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        assert_eq!(text.trim(), "{}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn starts_with_a_device_saved_without_a_list() {
        let (settings, dir) = settings_with(
            "microphone-migration",
            r#"{"selectedInputDeviceUID": "usb"}"#,
        );
        let mut priority = Priority::load(&settings);
        assert_eq!(priority.entries(), [entry("usb", "usb")]);
        priority.set_connected(connected(&[("usb", "USB Mic")]));
        assert_eq!(priority.entries(), [entry("usb", "USB Mic")]);
        assert_eq!(priority.source().as_deref(), Some("usb"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
