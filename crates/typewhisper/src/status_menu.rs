//! The status menu, as in the macOS menu bar and the Windows tray: the GNOME
//! Shell extension shows it from its panel button, other desktops from the
//! tray icon.
//!
//! The menu is built from the app's state alone, without GTK, so that both
//! show the same entries in the same state and the tests can check them. Each
//! entry has an ID that stays the same from one menu to the next, so that a
//! click that arrives after the menu changed still finds its entry, and only
//! an entry that can be chosen in the current menu does anything.

use serde_json::{Value, json};
use tw_platform::i18n::{tr, tr_with};

use crate::engine_setup::ModelState;
use crate::languages::{self, LanguageSelection};

const STATUS: &str = "status";
const HOTKEY: &str = "hotkey";
const DICTATION: &str = "dictation";
const MICROPHONE: &str = "microphone";
/// The system's default input, in the microphone submenu.
const DEFAULT_MICROPHONE: &str = "microphone-default";
/// "Dictation Settings…" at the end of the microphone submenu, as on macOS.
const MICROPHONE_SETTINGS: &str = "microphone-settings";
const ENGINE: &str = "engine";
const MODEL: &str = "model";
const LANGUAGE: &str = "language";
/// The entry for the user's list of languages, while there are several.
const LANGUAGE_SELECTION: &str = "language-selection";
const MORE_LANGUAGES: &str = "more-languages";
const DICTATION_SETTINGS: &str = "dictation-settings";
const PAUSE: &str = "pause-hotkeys";
const TRANSCRIBE_FILE: &str = "transcribe-file";
const COPY_LAST: &str = "copy-last-transcription";
const HISTORY: &str = "history";
const SETTINGS: &str = "settings";
const ERROR_LOG: &str = "error-log";
const ABOUT: &str = "about";
const QUIT: &str = "quit";
/// The prefixes of the IDs of an engine's or a model's entry.
const ENGINE_PREFIX: &str = "engine:";
const MODEL_PREFIX: &str = "model:";
/// The prefix of a microphone's entry, followed by its source name.
const MICROPHONE_PREFIX: &str = "microphone:";
/// The prefix of a language's entry, followed by its code or `auto`.
const LANGUAGE_PREFIX: &str = "language:";
const AUTO: &str = "auto";
/// As many languages as the Mac's menu lists; with more, only those shown
/// first and those selected are listed.
const DIRECT_LANGUAGES: usize = 12;

/// What a dictation is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    Recording,
    Transcribing,
}

/// What the status line says. It follows the Home status card: what a
/// dictation is doing first, then paused hotkeys, then the model, without the
/// setup steps, which the hotkey line and Home show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NoConnection,
    Recording,
    Transcribing,
    /// The dictation hotkeys are paused, as on macOS.
    Paused,
    LoadingModel,
    DownloadingModel,
    Ready,
    NoModel,
}

impl Status {
    /// `connection_failed` is true when the desktop portals cannot be reached.
    pub fn new(
        connection_failed: bool,
        activity: Activity,
        paused: bool,
        model: &ModelState,
    ) -> Self {
        if connection_failed {
            return Status::NoConnection;
        }
        match (activity, model) {
            (Activity::Recording, _) => Status::Recording,
            (Activity::Transcribing, _) => Status::Transcribing,
            _ if paused => Status::Paused,
            (_, ModelState::Searching | ModelState::Loading) => Status::LoadingModel,
            (_, ModelState::Downloading(_)) => Status::DownloadingModel,
            // An unloaded model loads again with the next dictation.
            (_, ModelState::Ready | ModelState::Unloaded) => Status::Ready,
            _ => Status::NoModel,
        }
    }

    pub fn label(self) -> String {
        match self {
            Status::NoConnection => tr("No connection to the desktop"),
            Status::Recording => tr("Recording…"),
            Status::Transcribing => tr("Transcribing…"),
            Status::Paused => tr("Dictation hotkeys paused"),
            Status::LoadingModel => tr("Loading model…"),
            Status::DownloadingModel => tr("Downloading model…"),
            Status::Ready => tr("Ready"),
            Status::NoModel => tr("No model loaded"),
        }
    }
}

/// An engine or a model to choose from.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// The one in use.
    pub selected: bool,
}

/// A microphone in the menu: a connected one, or one of the priority list
/// that is not.
#[derive(Clone, Debug, PartialEq)]
pub struct MicrophoneChoice {
    /// The source name.
    pub id: String,
    pub label: String,
    /// Dictations record from it.
    pub selected: bool,
    pub connected: bool,
}

/// The app's state, as far as the menu shows it.
#[derive(Clone, Debug)]
pub struct MenuState {
    pub status: Status,
    /// The dictation hotkey, such as Ctrl+Alt+D; empty while none is set.
    pub hotkey: String,
    pub activity: Activity,
    /// A dictation can start now.
    pub can_start: bool,
    /// The name of the system's default input, if there is one.
    pub default_microphone: Option<String>,
    /// The connected microphones, then those of the priority list that are
    /// not. While none is selected, dictations use the default input.
    pub microphones: Vec<MicrophoneChoice>,
    /// The microphone can change: no dictation runs, as on macOS.
    pub microphone_enabled: bool,
    pub engines: Vec<Choice>,
    /// The running engine's models.
    pub models: Vec<Choice>,
    /// The engine and the model can change, as in the pickers on Dictation.
    pub choices_enabled: bool,
    /// The spoken language as saved.
    pub language: LanguageSelection,
    /// The languages the engine's model knows, or the Mac's list when it
    /// does not say.
    pub languages: Vec<String>,
    pub has_last_transcription: bool,
    /// The dictation hotkeys are paused.
    pub hotkeys_paused: bool,
    /// There are hotkeys to pause or to resume.
    pub can_pause: bool,
}

/// A spoken language chosen in the menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanguageChoice {
    Auto,
    /// The user's list of several languages, which is already in use.
    Selection,
    /// The language with this code, alone.
    Language(String),
}

/// What choosing an entry asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Starts a dictation, or stops the one that records.
    ToggleDictation,
    /// The microphone with this source name alone, or the system default.
    ChooseMicrophone(Option<String>),
    /// The engine with this plugin ID.
    ChooseEngine(String),
    /// The running engine's model with this ID.
    ChooseModel(String),
    ChooseLanguage(LanguageChoice),
    /// Opens Dictation, where all languages can be chosen.
    MoreLanguages,
    DictationSettings,
    /// Pauses the dictation hotkeys, or resumes them.
    TogglePause,
    /// Opens File Transcription and its file dialog.
    TranscribeFile,
    CopyLastTranscription,
    /// Opens the History window.
    History,
    Settings,
    /// Opens the Error Log window, as on macOS.
    ErrorLog,
    About,
    Quit,
}

impl Action {
    fn from_id(id: &str) -> Option<Self> {
        if let Some(microphone) = id.strip_prefix(MICROPHONE_PREFIX) {
            return Some(Action::ChooseMicrophone(Some(microphone.to_owned())));
        }
        if let Some(engine) = id.strip_prefix(ENGINE_PREFIX) {
            return Some(Action::ChooseEngine(engine.to_owned()));
        }
        if let Some(model) = id.strip_prefix(MODEL_PREFIX) {
            return Some(Action::ChooseModel(model.to_owned()));
        }
        if let Some(code) = id.strip_prefix(LANGUAGE_PREFIX) {
            return Some(Action::ChooseLanguage(if code == AUTO {
                LanguageChoice::Auto
            } else {
                LanguageChoice::Language(code.to_owned())
            }));
        }
        Some(match id {
            LANGUAGE_SELECTION => Action::ChooseLanguage(LanguageChoice::Selection),
            MORE_LANGUAGES => Action::MoreLanguages,
            DICTATION => Action::ToggleDictation,
            DEFAULT_MICROPHONE => Action::ChooseMicrophone(None),
            DICTATION_SETTINGS | MICROPHONE_SETTINGS => Action::DictationSettings,
            PAUSE => Action::TogglePause,
            TRANSCRIBE_FILE => Action::TranscribeFile,
            COPY_LAST => Action::CopyLastTranscription,
            HISTORY => Action::History,
            SETTINGS => Action::Settings,
            ERROR_LOG => Action::ErrorLog,
            ABOUT => Action::About,
            QUIT => Action::Quit,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// A line of text that cannot be chosen, such as the status.
    Info,
    Action,
    /// One of several, marked while it is in use.
    Choice {
        selected: bool,
    },
    Submenu(Vec<Item>),
    Separator,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    pub enabled: bool,
    /// Choosing it opens the window, which takes the focus. The desktop
    /// allows that only with the token the click gives.
    pub opens_window: bool,
}

impl Item {
    fn new(id: &str, label: String, kind: Kind, enabled: bool) -> Self {
        Self {
            id: id.to_owned(),
            label,
            kind,
            enabled,
            opens_window: false,
        }
    }

    fn info(id: &str, label: String) -> Self {
        Self::new(id, label, Kind::Info, true)
    }

    fn action(id: &str, label: String, enabled: bool) -> Self {
        Self::new(id, label, Kind::Action, enabled)
    }

    fn window(id: &str, label: String) -> Self {
        Self {
            opens_window: true,
            ..Self::action(id, label, true)
        }
    }

    fn separator(id: &str) -> Self {
        Self::new(id, String::new(), Kind::Separator, true)
    }

    fn choice(id: &str, label: String, selected: bool) -> Self {
        Self::new(id, label, Kind::Choice { selected }, true)
    }

    /// A submenu with one entry per choice, locked with it.
    fn choices(id: &str, label: String, prefix: &str, choices: &[Choice], enabled: bool) -> Self {
        let items = choices
            .iter()
            .map(|choice| {
                Item::new(
                    &format!("{prefix}{}", choice.id),
                    choice.label.clone(),
                    Kind::Choice {
                        selected: choice.selected,
                    },
                    enabled,
                )
            })
            .collect();
        Self::new(id, label, Kind::Submenu(items), enabled)
    }

    /// The format the GNOME Shell extension reads.
    fn to_json(&self) -> Value {
        let mut entry = json!({ "id": self.id });
        let fields = entry.as_object_mut().expect("an object");
        let kind = match &self.kind {
            Kind::Info => "info",
            Kind::Action => "action",
            Kind::Choice { .. } => "choice",
            Kind::Submenu(_) => "submenu",
            Kind::Separator => "separator",
        };
        fields.insert("type".into(), json!(kind));
        if self.kind != Kind::Separator {
            fields.insert("label".into(), json!(self.label));
        }
        if !matches!(self.kind, Kind::Info | Kind::Separator) {
            fields.insert("enabled".into(), json!(self.enabled));
        }
        if let Kind::Choice { selected } = self.kind {
            fields.insert("selected".into(), json!(selected));
        }
        if self.opens_window {
            fields.insert("window".into(), json!(true));
        }
        if let Kind::Submenu(items) = &self.kind {
            fields.insert(
                "items".into(),
                Value::Array(items.iter().map(Item::to_json).collect()),
            );
        }
        entry
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Menu {
    pub items: Vec<Item>,
    /// The status line, for a tray icon's tooltip.
    pub status: String,
    /// The icon turns red while a dictation records.
    pub recording: bool,
}

impl Menu {
    /// The entries from top to bottom. Later blocks of the app add theirs here:
    /// the history, the recorder and reading back.
    pub fn new(state: &MenuState) -> Self {
        let status = state.status.label();
        let hotkey = if state.hotkey.is_empty() {
            tr("No dictation hotkey set")
        } else {
            tr_with("Dictation Hotkey: {key}", &[("key", &state.hotkey)])
        };
        let mut items = vec![
            Item::info(STATUS, status.clone()),
            Item::info(HOTKEY, hotkey),
            match state.activity {
                Activity::Recording => Item::action(DICTATION, tr("Stop Dictation"), true),
                Activity::Transcribing => Item::action(DICTATION, tr("Start Dictation"), false),
                Activity::Idle => Item::action(DICTATION, tr("Start Dictation"), state.can_start),
            },
            // First of the dictation's choices, as on macOS.
            Item::new(
                MICROPHONE,
                tr("Microphone"),
                Kind::Submenu(microphone_items(state)),
                state.microphone_enabled,
            ),
        ];
        // As the pickers on Dictation: the engines once they are found, the
        // models only when there is a choice.
        if !state.engines.is_empty() {
            items.push(Item::choices(
                ENGINE,
                tr("Engine"),
                ENGINE_PREFIX,
                &state.engines,
                state.choices_enabled,
            ));
        }
        if state.models.len() > 1 {
            items.push(Item::choices(
                MODEL,
                tr("Model"),
                MODEL_PREFIX,
                &state.models,
                state.choices_enabled,
            ));
        }
        items.push(Item::new(
            LANGUAGE,
            tr("Language"),
            Kind::Submenu(language_items(&state.language, &state.languages)),
            true,
        ));
        items.extend([
            Item::window(DICTATION_SETTINGS, tr("Dictation Settings…")),
            Item::separator("separator-transcription"),
            // First in the transcription section, as on macOS.
            Item::action(
                PAUSE,
                if state.hotkeys_paused {
                    tr("Resume Dictation Hotkeys")
                } else {
                    tr("Pause Dictation Hotkeys")
                },
                state.can_pause,
            ),
            Item::window(TRANSCRIBE_FILE, tr("Transcribe File…")),
            Item::action(
                COPY_LAST,
                tr("Copy Last Transcription"),
                state.has_last_transcription,
            ),
            Item::separator("separator-app"),
            Item::window(HISTORY, tr("History")),
            Item::window(SETTINGS, tr("Settings…")),
            Item::window(ERROR_LOG, tr("Error Log")),
            Item::window(ABOUT, tr("About TypeWhisper")),
            Item::action(QUIT, tr("Quit"), true),
        ]);
        Self {
            items,
            status,
            recording: state.activity == Activity::Recording,
        }
    }

    /// What the entry with this ID asks for, if it can be chosen now.
    pub fn action(&self, id: &str) -> Option<Action> {
        let item = find(&self.items, id)?;
        let clickable = matches!(item.kind, Kind::Action | Kind::Choice { .. });
        if !clickable || !item.enabled {
            return None;
        }
        Action::from_id(id)
    }

    /// The menu in the format the GNOME Shell extension reads: the entries in
    /// order, each with an `id`, a `type` (`info`, `action`, `choice`,
    /// `submenu` or `separator`), its `label`, whether it is `enabled`,
    /// whether a choice is `selected`, `window` for an entry that opens the
    /// window, and a submenu's `items`.
    pub fn to_json(&self) -> String {
        json!({
            "recording": self.recording,
            "items": self.items.iter().map(Item::to_json).collect::<Vec<_>>(),
        })
        .to_string()
    }
}

/// The microphone submenu, as in the Mac's menu: the system default with the
/// name of the input it stands for, the connected microphones, and those of
/// the priority list that are not connected, so that it is clear why
/// dictations use another one.
fn microphone_items(state: &MenuState) -> Vec<Item> {
    let enabled = state.microphone_enabled;
    let default = match &state.default_microphone {
        Some(name) => tr_with("System Default ({microphone})", &[("microphone", name)]),
        None => tr("System Default"),
    };
    let mut items = vec![Item::new(
        DEFAULT_MICROPHONE,
        default,
        Kind::Choice {
            selected: !state.microphones.iter().any(|m| m.selected),
        },
        enabled,
    )];
    for microphone in &state.microphones {
        let label = if microphone.connected {
            microphone.label.clone()
        } else {
            tr_with(
                "{microphone} (disconnected)",
                &[("microphone", &microphone.label)],
            )
        };
        items.push(Item::new(
            &format!("{MICROPHONE_PREFIX}{}", microphone.id),
            label,
            Kind::Choice {
                selected: microphone.selected,
            },
            enabled && microphone.connected,
        ));
    }
    items.push(Item::separator("separator-microphones"));
    items.push(Item::window(MICROPHONE_SETTINGS, tr("Dictation Settings…")));
    items
}

/// The language submenu, as in the Mac's menu: automatic detection, the
/// user's list while it holds several languages, the languages shown first and
/// the selected ones, each to use alone, and the way to all of them. The
/// selection stays saved when the engine changes, so a language the model does
/// not know says so.
fn language_items(selection: &LanguageSelection, supported: &[String]) -> Vec<Item> {
    let mut items = vec![Item::choice(
        &format!("{LANGUAGE_PREFIX}{AUTO}"),
        tr("Auto-detect"),
        *selection == LanguageSelection::Auto,
    )];
    if let LanguageSelection::Hints(codes) = selection {
        items.push(Item::choice(
            LANGUAGE_SELECTION,
            languages::list(codes),
            true,
        ));
    }
    let selected = selection.codes();
    let mut codes = supported.to_vec();
    codes.extend(selected.iter().filter(|c| !supported.contains(c)).cloned());
    let all = codes.len();
    let (mut shown, rest): (Vec<String>, Vec<String>) = languages::sorted_by_name(&codes)
        .into_iter()
        .partition(|code| languages::featured_rank(code).is_some() || selected.contains(code));
    // Stable, so that languages of the same rank keep the order of their names.
    shown.sort_by_key(|code| languages::featured_rank(code).unwrap_or(usize::MAX));
    if all <= DIRECT_LANGUAGES {
        shown.extend(rest);
    }
    for code in shown {
        let name = languages::name(&code);
        let label = if supported.contains(&code) {
            name
        } else {
            tr_with(
                "{language} (not supported by the model)",
                &[("language", &name)],
            )
        };
        let alone = *selection == LanguageSelection::Exact(code.clone());
        items.push(Item::choice(
            &format!("{LANGUAGE_PREFIX}{code}"),
            label,
            alone,
        ));
    }
    items.push(Item::separator("separator-languages"));
    items.push(Item::window(MORE_LANGUAGES, tr("More Languages…")));
    items
}

/// The entry with this ID, in a submenu too. A submenu's entries can be
/// chosen only while the submenu can.
fn find<'a>(items: &'a [Item], id: &str) -> Option<&'a Item> {
    items.iter().find_map(|item| {
        if item.id == id {
            return Some(item);
        }
        match &item.kind {
            Kind::Submenu(children) if item.enabled => find(children, id),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(id: &str, label: &str, selected: bool) -> Choice {
        Choice {
            id: id.to_owned(),
            label: label.to_owned(),
            selected,
        }
    }

    fn ready() -> MenuState {
        MenuState {
            status: Status::Ready,
            hotkey: "Ctrl+Alt+D".to_owned(),
            activity: Activity::Idle,
            can_start: true,
            default_microphone: Some("Built-in Audio".to_owned()),
            microphones: vec![
                microphone("builtin", "Built-in Audio", false, true),
                microphone("usb", "USB Microphone", false, true),
            ],
            microphone_enabled: true,
            engines: vec![
                choice("com.typewhisper.parakeet", "NVIDIA Parakeet", true),
                choice("com.typewhisper.whisper-cpp", "Whisper", false),
            ],
            models: vec![choice("v3", "V3", true)],
            choices_enabled: true,
            language: LanguageSelection::Auto,
            languages: codes(&["de", "en"]),
            has_last_transcription: false,
            hotkeys_paused: false,
            can_pause: true,
        }
    }

    fn microphone(id: &str, label: &str, selected: bool, connected: bool) -> MicrophoneChoice {
        MicrophoneChoice {
            id: id.to_owned(),
            label: label.to_owned(),
            selected,
            connected,
        }
    }

    fn codes(list: &[&str]) -> Vec<String> {
        list.iter().map(|c| (*c).to_owned()).collect()
    }

    /// The language submenu's entries as IDs, labels and whether each is
    /// marked.
    fn language_entries(menu: &Menu) -> Vec<(String, String, bool)> {
        let Kind::Submenu(entries) = &item(menu, LANGUAGE).kind else {
            panic!("the languages are a submenu");
        };
        entries
            .iter()
            .map(|e| {
                let marked = matches!(e.kind, Kind::Choice { selected: true });
                (e.id.clone(), e.label.clone(), marked)
            })
            .collect()
    }

    fn ids(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.id.as_str()).collect()
    }

    fn item<'a>(menu: &'a Menu, id: &str) -> &'a Item {
        menu.items
            .iter()
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("no entry {id}"))
    }

    #[test]
    fn lists_the_entries_in_order() {
        let menu = Menu::new(&ready());
        assert_eq!(
            ids(&menu.items),
            [
                STATUS,
                HOTKEY,
                DICTATION,
                MICROPHONE,
                ENGINE,
                LANGUAGE,
                DICTATION_SETTINGS,
                "separator-transcription",
                PAUSE,
                TRANSCRIBE_FILE,
                COPY_LAST,
                "separator-app",
                HISTORY,
                SETTINGS,
                ERROR_LOG,
                ABOUT,
                QUIT
            ]
        );
        assert_eq!(item(&menu, STATUS).label, "Ready");
        assert_eq!(item(&menu, STATUS).kind, Kind::Info);
        assert_eq!(item(&menu, HOTKEY).label, "Dictation Hotkey: Ctrl+Alt+D");
        assert_eq!(item(&menu, DICTATION).label, "Start Dictation");
        assert!(item(&menu, DICTATION).enabled);
        assert_eq!(menu.status, "Ready");
        assert!(!menu.recording);
    }

    #[test]
    fn says_when_no_hotkey_is_set() {
        let state = MenuState {
            hotkey: String::new(),
            ..ready()
        };
        let menu = Menu::new(&state);
        assert_eq!(item(&menu, HOTKEY).label, "No dictation hotkey set");
        // Dictating from the menu needs no hotkey.
        assert_eq!(menu.action(DICTATION), Some(Action::ToggleDictation));
    }

    #[test]
    fn follows_the_dictation() {
        let recording = Menu::new(&MenuState {
            status: Status::Recording,
            activity: Activity::Recording,
            can_start: false,
            choices_enabled: false,
            ..ready()
        });
        assert_eq!(item(&recording, STATUS).label, "Recording…");
        assert_eq!(item(&recording, DICTATION).label, "Stop Dictation");
        assert_eq!(
            recording.action(DICTATION),
            Some(Action::ToggleDictation),
            "stops the recording"
        );
        assert!(recording.recording);

        let transcribing = Menu::new(&MenuState {
            status: Status::Transcribing,
            activity: Activity::Transcribing,
            can_start: false,
            choices_enabled: false,
            ..ready()
        });
        assert_eq!(item(&transcribing, DICTATION).label, "Start Dictation");
        assert_eq!(transcribing.action(DICTATION), None);
        assert!(!transcribing.recording);

        let loading = Menu::new(&MenuState {
            status: Status::LoadingModel,
            can_start: false,
            choices_enabled: false,
            ..ready()
        });
        assert!(!item(&loading, DICTATION).enabled);
        assert_eq!(loading.action(DICTATION), None);
    }

    /// The microphone submenu's entries as IDs, labels, whether each is
    /// marked and whether it can be chosen.
    fn microphone_entries(menu: &Menu) -> Vec<(String, String, bool, bool)> {
        let Kind::Submenu(entries) = &item(menu, MICROPHONE).kind else {
            panic!("the microphones are a submenu");
        };
        entries
            .iter()
            .map(|e| {
                let marked = matches!(e.kind, Kind::Choice { selected: true });
                (e.id.clone(), e.label.clone(), marked, e.enabled)
            })
            .collect()
    }

    fn entry(id: &str, label: &str, marked: bool, enabled: bool) -> (String, String, bool, bool) {
        (id.to_owned(), label.to_owned(), marked, enabled)
    }

    #[test]
    fn lists_the_default_the_microphones_and_those_that_went_away() {
        let state = MenuState {
            microphones: vec![
                microphone("builtin", "Built-in Audio", false, true),
                microphone("usb", "USB Microphone", true, true),
                microphone("headset", "Headset", false, false),
            ],
            ..ready()
        };
        let menu = Menu::new(&state);
        assert_eq!(
            microphone_entries(&menu),
            [
                entry(
                    DEFAULT_MICROPHONE,
                    "System Default (Built-in Audio)",
                    false,
                    true
                ),
                entry("microphone:builtin", "Built-in Audio", false, true),
                entry("microphone:usb", "USB Microphone", true, true),
                entry("microphone:headset", "Headset (disconnected)", false, false),
                entry("separator-microphones", "", false, true),
                entry(MICROPHONE_SETTINGS, "Dictation Settings…", false, true),
            ]
        );
        assert_eq!(
            menu.action("microphone:builtin"),
            Some(Action::ChooseMicrophone(Some("builtin".to_owned())))
        );
        assert_eq!(
            menu.action(DEFAULT_MICROPHONE),
            Some(Action::ChooseMicrophone(None))
        );
        assert_eq!(menu.action("microphone:headset"), None);
        assert_eq!(
            menu.action(MICROPHONE_SETTINGS),
            Some(Action::DictationSettings)
        );
    }

    #[test]
    fn marks_the_system_default_while_no_microphone_is_selected() {
        let menu = Menu::new(&MenuState {
            default_microphone: None,
            microphones: Vec::new(),
            ..ready()
        });
        let entries = microphone_entries(&menu);
        assert_eq!(
            entries[0],
            entry(DEFAULT_MICROPHONE, "System Default", true, true)
        );
        assert_eq!(entries.len(), 3);
        assert!(microphone_entries(&Menu::new(&ready()))[0].2);
    }

    #[test]
    fn locks_the_microphone_while_a_dictation_runs() {
        let menu = Menu::new(&MenuState {
            status: Status::Recording,
            activity: Activity::Recording,
            microphone_enabled: false,
            ..ready()
        });
        assert!(!item(&menu, MICROPHONE).enabled);
        let choices = microphone_entries(&menu);
        assert!(choices.iter().take(3).all(|e| !e.3), "{choices:?}");
        assert_eq!(menu.action("microphone:usb"), None);
        assert_eq!(menu.action(DEFAULT_MICROPHONE), None);
    }

    #[test]
    fn marks_the_engine_in_use() {
        let menu = Menu::new(&ready());
        let Kind::Submenu(engines) = &item(&menu, ENGINE).kind else {
            panic!("the engines are a submenu");
        };
        assert_eq!(
            ids(engines),
            [
                "engine:com.typewhisper.parakeet",
                "engine:com.typewhisper.whisper-cpp"
            ]
        );
        assert_eq!(engines[0].kind, Kind::Choice { selected: true });
        assert_eq!(engines[1].kind, Kind::Choice { selected: false });
        assert_eq!(engines[1].label, "Whisper");
        assert_eq!(
            menu.action("engine:com.typewhisper.whisper-cpp"),
            Some(Action::ChooseEngine("com.typewhisper.whisper-cpp".into()))
        );
    }

    #[test]
    fn shows_models_only_when_there_is_a_choice() {
        let menu = Menu::new(&ready());
        assert!(menu.items.iter().all(|i| i.id != MODEL));

        let state = MenuState {
            models: vec![
                choice("base", "Base", false),
                choice("small", "Small", true),
            ],
            ..ready()
        };
        let menu = Menu::new(&state);
        let Kind::Submenu(models) = &item(&menu, MODEL).kind else {
            panic!("the models are a submenu");
        };
        assert_eq!(ids(models), ["model:base", "model:small"]);
        assert_eq!(models[1].kind, Kind::Choice { selected: true });
        assert_eq!(
            menu.action("model:base"),
            Some(Action::ChooseModel("base".into()))
        );
        // The model submenu follows the engines.
        let position = |id| menu.items.iter().position(|i| i.id == id);
        assert_eq!(position(MODEL), position(ENGINE).map(|p| p + 1));
    }

    #[test]
    fn hides_the_engines_until_they_are_found() {
        let state = MenuState {
            engines: Vec::new(),
            models: Vec::new(),
            ..ready()
        };
        let menu = Menu::new(&state);
        assert!(menu.items.iter().all(|i| i.id != ENGINE && i.id != MODEL));
    }

    #[test]
    fn locks_the_choices_like_the_pickers() {
        let state = MenuState {
            status: Status::LoadingModel,
            models: vec![
                choice("base", "Base", true),
                choice("small", "Small", false),
            ],
            choices_enabled: false,
            ..ready()
        };
        let menu = Menu::new(&state);
        for id in [ENGINE, MODEL] {
            let submenu = item(&menu, id);
            assert!(!submenu.enabled, "{id} is locked");
            let Kind::Submenu(choices) = &submenu.kind else {
                panic!("{id} is a submenu");
            };
            assert!(choices.iter().all(|c| !c.enabled));
        }
        assert_eq!(menu.action("engine:com.typewhisper.whisper-cpp"), None);
        assert_eq!(menu.action("model:small"), None);
    }

    #[test]
    fn lists_auto_detect_the_selection_and_the_common_languages() {
        let whisper = codes(&[
            "en", "zh", "de", "es", "ru", "ko", "fr", "ja", "pt", "tr", "pl", "ca", "nl", "ar",
        ]);
        let state = MenuState {
            language: LanguageSelection::Hints(codes(&["de", "ko"])),
            languages: whisper.clone(),
            ..ready()
        };
        let menu = Menu::new(&state);
        let entries = language_entries(&menu);
        let shown: Vec<(&str, bool)> = entries
            .iter()
            .map(|(id, _, marked)| (id.as_str(), *marked))
            .collect();
        // More than twelve languages: those shown first in their order, then
        // the selected Korean, which is not among them.
        assert_eq!(
            shown,
            [
                ("language:auto", false),
                (LANGUAGE_SELECTION, true),
                ("language:de", false),
                ("language:en", false),
                ("language:fr", false),
                ("language:es", false),
                ("language:zh", false),
                ("language:ar", false),
                ("language:pt", false),
                ("language:ja", false),
                ("language:ko", false),
                ("separator-languages", false),
                (MORE_LANGUAGES, false),
            ]
        );
        assert_eq!(entries[1].1, "German, Korean");
        assert_eq!(
            menu.action(LANGUAGE_SELECTION),
            Some(Action::ChooseLanguage(LanguageChoice::Selection))
        );
        assert_eq!(
            menu.action("language:ko"),
            Some(Action::ChooseLanguage(LanguageChoice::Language(
                "ko".into()
            )))
        );
        assert_eq!(
            menu.action("language:auto"),
            Some(Action::ChooseLanguage(LanguageChoice::Auto))
        );
        assert_eq!(menu.action(MORE_LANGUAGES), Some(Action::MoreLanguages));
        assert!(
            find(&menu.items, MORE_LANGUAGES).unwrap().opens_window,
            "opens Dictation"
        );
        // Languages that are neither shown first nor selected wait on Dictation.
        assert_eq!(menu.action("language:pl"), None);
    }

    #[test]
    fn marks_a_single_language_and_one_the_model_does_not_know() {
        let state = MenuState {
            language: LanguageSelection::Exact("ja".into()),
            languages: codes(&["en"]),
            ..ready()
        };
        let entries = language_entries(&Menu::new(&state));
        assert_eq!(
            entries,
            [
                ("language:auto".into(), "Auto-detect".into(), false),
                ("language:en".into(), "English".into(), false),
                (
                    "language:ja".into(),
                    "Japanese (not supported by the model)".into(),
                    true
                ),
                ("separator-languages".into(), String::new(), false),
                (MORE_LANGUAGES.into(), "More Languages…".into(), false),
            ]
        );
        // With few languages, all of them, the common ones first.
        let state = MenuState {
            languages: codes(&["sv", "de", "nl"]),
            ..ready()
        };
        let ids: Vec<String> = language_entries(&Menu::new(&state))
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        assert_eq!(
            ids,
            [
                "language:auto",
                "language:de",
                "language:nl",
                "language:sv",
                "separator-languages",
                MORE_LANGUAGES
            ]
        );
    }

    #[test]
    fn copies_only_a_transcription_there_is() {
        let menu = Menu::new(&ready());
        assert!(!item(&menu, COPY_LAST).enabled);
        assert_eq!(menu.action(COPY_LAST), None);
        let menu = Menu::new(&MenuState {
            has_last_transcription: true,
            ..ready()
        });
        assert_eq!(menu.action(COPY_LAST), Some(Action::CopyLastTranscription));
    }

    #[test]
    fn pauses_and_resumes_the_hotkeys() {
        let menu = Menu::new(&ready());
        assert_eq!(item(&menu, PAUSE).label, "Pause Dictation Hotkeys");
        assert_eq!(menu.action(PAUSE), Some(Action::TogglePause));

        let paused = MenuState {
            status: Status::new(false, Activity::Idle, true, &ModelState::Ready),
            hotkeys_paused: true,
            ..ready()
        };
        let menu = Menu::new(&paused);
        assert_eq!(item(&menu, STATUS).label, "Dictation hotkeys paused");
        assert_eq!(item(&menu, PAUSE).label, "Resume Dictation Hotkeys");
        assert_eq!(menu.action(PAUSE), Some(Action::TogglePause));
        // The key still shows, and the menu still dictates.
        assert_eq!(item(&menu, HOTKEY).label, "Dictation Hotkey: Ctrl+Alt+D");
        assert_eq!(menu.action(DICTATION), Some(Action::ToggleDictation));

        // Nothing to pause before the hotkeys are set up.
        let menu = Menu::new(&MenuState {
            can_pause: false,
            hotkey: String::new(),
            ..ready()
        });
        assert!(!item(&menu, PAUSE).enabled);
        assert_eq!(menu.action(PAUSE), None);
    }

    #[test]
    fn info_lines_and_unknown_ids_do_nothing() {
        let menu = Menu::new(&ready());
        assert_eq!(menu.action(STATUS), None);
        assert_eq!(menu.action(HOTKEY), None);
        assert_eq!(menu.action("separator-app"), None);
        assert_eq!(menu.action("engine:com.example.missing"), None);
        assert_eq!(menu.action("nothing"), None);
    }

    #[test]
    fn opens_a_window_from_five_entries() {
        let menu = Menu::new(&ready());
        let windows: Vec<&str> = menu
            .items
            .iter()
            .filter(|i| i.opens_window)
            .map(|i| i.id.as_str())
            .collect();
        // "More Languages…" opens it from the language submenu.
        assert_eq!(
            windows,
            [
                DICTATION_SETTINGS,
                TRANSCRIBE_FILE,
                HISTORY,
                SETTINGS,
                ERROR_LOG,
                ABOUT
            ]
        );
        assert_eq!(
            menu.action(DICTATION_SETTINGS),
            Some(Action::DictationSettings)
        );
        assert_eq!(menu.action(TRANSCRIBE_FILE), Some(Action::TranscribeFile));
        assert_eq!(menu.action(HISTORY), Some(Action::History));
        assert_eq!(menu.action(SETTINGS), Some(Action::Settings));
        assert_eq!(menu.action(ABOUT), Some(Action::About));
        assert_eq!(menu.action(QUIT), Some(Action::Quit));
    }

    #[test]
    fn derives_the_status_like_the_home_card() {
        use Activity::{Idle, Recording, Transcribing};
        assert_eq!(
            Status::new(true, Recording, false, &ModelState::Ready),
            Status::NoConnection
        );
        assert_eq!(
            Status::new(false, Recording, true, &ModelState::Ready),
            Status::Recording
        );
        assert_eq!(
            Status::new(false, Transcribing, true, &ModelState::Ready),
            Status::Transcribing
        );
        assert_eq!(
            Status::new(false, Idle, true, &ModelState::Loading),
            Status::Paused
        );
        for (model, status) in [
            (ModelState::Searching, Status::LoadingModel),
            (ModelState::Loading, Status::LoadingModel),
            (ModelState::Downloading(Some(0.5)), Status::DownloadingModel),
            (ModelState::Downloading(None), Status::DownloadingModel),
            (ModelState::Ready, Status::Ready),
            (ModelState::Unloaded, Status::Ready),
            (ModelState::NotDownloaded, Status::NoModel),
            (ModelState::NeedsKey, Status::NoModel),
            (ModelState::Lost, Status::NoModel),
            (ModelState::Failed("x".into()), Status::NoModel),
            (ModelState::Unavailable("x".into()), Status::NoModel),
        ] {
            assert_eq!(Status::new(false, Idle, false, &model), status, "{model:?}");
        }
        assert_eq!(Status::Recording.label(), "Recording…");
        assert_eq!(Status::NoModel.label(), "No model loaded");
    }

    #[test]
    fn writes_the_format_of_the_extension() {
        let state = MenuState {
            status: Status::Recording,
            activity: Activity::Recording,
            has_last_transcription: true,
            ..ready()
        };
        let menu: Value = serde_json::from_str(&Menu::new(&state).to_json()).unwrap();
        assert_eq!(menu["recording"], json!(true));
        let items = menu["items"].as_array().unwrap();
        assert_eq!(
            items[0],
            json!({"id": "status", "type": "info", "label": "Recording…"})
        );
        assert_eq!(
            items[2],
            json!({"id": "dictation", "type": "action", "label": "Stop Dictation", "enabled": true})
        );
        assert_eq!(
            items[3],
            json!({
                "id": "microphone", "type": "submenu", "label": "Microphone", "enabled": true,
                "items": [
                    {"id": "microphone-default", "type": "choice",
                     "label": "System Default (Built-in Audio)", "enabled": true, "selected": true},
                    {"id": "microphone:builtin", "type": "choice",
                     "label": "Built-in Audio", "enabled": true, "selected": false},
                    {"id": "microphone:usb", "type": "choice",
                     "label": "USB Microphone", "enabled": true, "selected": false},
                    {"id": "separator-microphones", "type": "separator"},
                    {"id": "microphone-settings", "type": "action",
                     "label": "Dictation Settings…", "enabled": true, "window": true},
                ],
            })
        );
        assert_eq!(
            items[4],
            json!({
                "id": "engine", "type": "submenu", "label": "Engine", "enabled": true,
                "items": [
                    {"id": "engine:com.typewhisper.parakeet", "type": "choice",
                     "label": "NVIDIA Parakeet", "enabled": true, "selected": true},
                    {"id": "engine:com.typewhisper.whisper-cpp", "type": "choice",
                     "label": "Whisper", "enabled": true, "selected": false},
                ],
            })
        );
        assert_eq!(
            items[5],
            json!({
                "id": "language", "type": "submenu", "label": "Language", "enabled": true,
                "items": [
                    {"id": "language:auto", "type": "choice", "label": "Auto-detect",
                     "enabled": true, "selected": true},
                    {"id": "language:de", "type": "choice", "label": "German",
                     "enabled": true, "selected": false},
                    {"id": "language:en", "type": "choice", "label": "English",
                     "enabled": true, "selected": false},
                    {"id": "separator-languages", "type": "separator"},
                    {"id": "more-languages", "type": "action", "label": "More Languages…",
                     "enabled": true, "window": true},
                ],
            })
        );
        assert_eq!(
            items[6],
            json!({"id": "dictation-settings", "type": "action",
                   "label": "Dictation Settings…", "enabled": true, "window": true})
        );
        assert_eq!(
            items[7],
            json!({"id": "separator-transcription", "type": "separator"})
        );
        assert_eq!(
            items[8],
            json!({"id": "pause-hotkeys", "type": "action",
                   "label": "Pause Dictation Hotkeys", "enabled": true})
        );
        assert_eq!(items[9]["enabled"], json!(true));
        assert_eq!(items.last().unwrap()["id"], json!(QUIT));
    }
}
