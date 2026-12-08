//! Workflows as the macOS app keeps them: what a workflow does with a
//! dictation, when it runs, and which language model it asks.
//!
//! Each workflow is stored in the format of the macOS backup (`WorkflowDTO`
//! in `SettingsBackupExporter.swift`), with its ID and times, so that a
//! backup carries it between the apps. Fields this version does not use, such
//! as websites or an action target, stay as they are.

mod prompt;

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use unicode_segmentation::UnicodeSegmentation;

pub use prompt::{
    PromptContext, english_language_name, mentions_subject_line, output_formats,
    removing_leading_subject_line, resolved_output_format,
};

/// The file in the app's data folder.
pub const FILE: &str = "workflows.json";
const SCHEMA_VERSION: u32 = 1;

/// Keys of a workflow's `behavior.settings`, as on macOS.
pub const TARGET_LANGUAGE: &str = "targetLanguage";
pub const WRITING_TONE: &str = "writingTone";
pub const INSTRUCTION: &str = "instruction";
pub const INPUT_LANGUAGE: &str = "inputLanguage";
/// The keys a custom workflow's instruction can have, in the order macOS
/// reads them.
const INSTRUCTION_KEYS: [&str; 3] = [INSTRUCTION, "goal", "prompt"];

/// The settings key of the language models workflows use when they choose
/// none, in order. Linux uses the first one, see [`default_model`].
pub const DEFAULT_MODELS: &str = "llmFallbackPriorityList";
/// The settings key, Linux only, that is true while workflows that choose no
/// language model use the first provider that is set up ("Automatic"). The
/// entries of [`DEFAULT_MODELS`] stay as macOS wrote them meanwhile, so
/// that none of them becomes the default.
pub const DEFAULT_MODEL_AUTOMATIC: &str = "workflowDefaultModelAutomatic";
/// The settings key of the word count below which a dictation skips the
/// language model, as on macOS. 0 never skips it.
pub const SHORT_DICTATION_WORDS: &str = "workflowShortTranscriptionMinimumWords";
/// The macOS range of [`SHORT_DICTATION_WORDS`].
pub const SHORT_DICTATION_MAX_WORDS: u32 = 50;

/// What a workflow makes of a dictation, in the macOS catalog's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Template {
    CleanedText,
    Translation,
    EmailReply,
    MeetingNotes,
    Checklist,
    Json,
    Summary,
    Dictation,
    Custom,
}

impl Template {
    pub const ALL: [Template; 9] = [
        Template::CleanedText,
        Template::Translation,
        Template::EmailReply,
        Template::MeetingNotes,
        Template::Checklist,
        Template::Json,
        Template::Summary,
        Template::Dictation,
        Template::Custom,
    ];

    pub fn raw(self) -> &'static str {
        match self {
            Template::CleanedText => "cleanedText",
            Template::Translation => "translation",
            Template::EmailReply => "emailReply",
            Template::MeetingNotes => "meetingNotes",
            Template::Checklist => "checklist",
            Template::Json => "json",
            Template::Summary => "summary",
            Template::Dictation => "dictation",
            Template::Custom => "custom",
        }
    }

    /// The template for a stored value; unknown ones count as custom, as on macOS.
    pub fn parse(raw: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|t| t.raw() == raw)
            .unwrap_or(Template::Custom)
    }

    /// Dictation Only sends nothing to a language model.
    pub fn uses_language_model(self) -> bool {
        self != Template::Dictation
    }

    /// Whether the editor offers a writing tone.
    pub fn takes_tone(self) -> bool {
        self == Template::EmailReply
    }
}

/// How a workflow starts, `trigger.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKind {
    App,
    Website,
    Hotkey,
    /// "Always": when no app or website workflow matches.
    Global,
    /// Only when the user starts it.
    Manual,
}

impl TriggerKind {
    pub fn raw(self) -> &'static str {
        match self {
            TriggerKind::App => "app",
            TriggerKind::Website => "website",
            TriggerKind::Hotkey => "hotkey",
            TriggerKind::Global => "global",
            TriggerKind::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        [
            TriggerKind::App,
            TriggerKind::Website,
            TriggerKind::Hotkey,
            TriggerKind::Global,
            TriggerKind::Manual,
        ]
        .into_iter()
        .find(|k| k.raw() == raw)
    }
}

/// The writing tone of an Email Reply workflow, as on iOS and macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Automatic,
    Casual,
    Friendly,
    Professional,
}

impl Tone {
    pub const ALL: [Tone; 4] = [
        Tone::Automatic,
        Tone::Casual,
        Tone::Friendly,
        Tone::Professional,
    ];

    pub fn raw(self) -> &'static str {
        match self {
            Tone::Automatic => "automatic",
            Tone::Casual => "casual",
            Tone::Friendly => "friendly",
            Tone::Professional => "professional",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.raw() == raw)
    }
}

/// The `trigger.hotkeyBehavior` of a shortcut that starts a dictation.
pub const START_DICTATION: &str = "startDictation";
/// The `trigger.hotkeyBehavior` of a shortcut that runs the workflow on the
/// selected text, without a recording.
pub const PROCESS_SELECTED_TEXT: &str = "processSelectedText";

fn start_dictation() -> String {
    START_DICTATION.to_owned()
}

/// `trigger`, with the macOS field names. The lists of excluded apps and
/// websites are written only when they have entries, as on macOS.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trigger {
    pub kind: String,
    /// On Linux the IDs of desktop files, such as `org.gnome.TextEditor`.
    #[serde(default)]
    pub app_bundle_identifiers: Vec<String>,
    #[serde(default)]
    pub website_patterns: Vec<String>,
    /// The macOS key combinations, kept as they are.
    #[serde(default)]
    pub hotkeys: Vec<Value>,
    #[serde(default = "start_dictation")]
    pub hotkey_behavior: String,
    /// Linux only: the workflow has a shortcut of its own, whose keys the
    /// desktop keeps. macOS does not read it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub linux_shortcut: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_app_bundle_identifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_website_patterns: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Trigger {
    fn new(kind: TriggerKind) -> Self {
        Self {
            kind: kind.raw().to_owned(),
            app_bundle_identifiers: Vec::new(),
            website_patterns: Vec::new(),
            hotkeys: Vec::new(),
            hotkey_behavior: start_dictation(),
            linux_shortcut: false,
            excluded_app_bundle_identifiers: Vec::new(),
            excluded_website_patterns: Vec::new(),
            extra: Map::new(),
        }
    }

    pub fn apps(app_ids: Vec<String>) -> Self {
        Self {
            app_bundle_identifiers: app_ids,
            ..Self::new(TriggerKind::App)
        }
    }

    pub fn always(excluded_apps: Vec<String>) -> Self {
        Self {
            excluded_app_bundle_identifiers: excluded_apps,
            ..Self::new(TriggerKind::Global)
        }
    }

    pub fn manual() -> Self {
        Self::new(TriggerKind::Manual)
    }

    pub fn kind(&self) -> Option<TriggerKind> {
        TriggerKind::parse(&self.kind)
    }

    /// Whether the trigger can start the workflow at all: an app, website or
    /// hotkey trigger needs one of them, as macOS's `hasValues`, or a
    /// shortcut set up on Linux.
    pub fn has_values(&self) -> bool {
        match self.kind() {
            Some(TriggerKind::Global | TriggerKind::Manual) => true,
            Some(TriggerKind::App | TriggerKind::Website | TriggerKind::Hotkey) => {
                !self.app_bundle_identifiers.is_empty()
                    || !self.website_patterns.is_empty()
                    || !self.hotkeys.is_empty()
                    || self.linux_shortcut
            }
            None => false,
        }
    }

    /// Whether the trigger has a shortcut, set up on Linux or brought from
    /// macOS, in a kind that keeps one, whatever the shortcut does.
    pub fn has_shortcut(&self) -> bool {
        matches!(
            self.kind(),
            Some(TriggerKind::App | TriggerKind::Website | TriggerKind::Hotkey)
        ) && (self.linux_shortcut || !self.hotkeys.is_empty())
    }

    /// Whether a shortcut of the workflow starts a dictation through it: one
    /// set up on Linux, or a macOS hotkey, whose keys the desktop asks for.
    pub fn starts_dictation_by_shortcut(&self) -> bool {
        self.has_shortcut() && self.hotkey_behavior != PROCESS_SELECTED_TEXT
    }

    /// Whether a shortcut of the workflow runs it on the selected text, as
    /// macOS's `processSelectedText`.
    pub fn processes_selected_text(&self) -> bool {
        self.has_shortcut() && self.hotkey_behavior == PROCESS_SELECTED_TEXT
    }

    /// Turns the workflow's own shortcut on or off. Off also removes the
    /// macOS hotkeys, as the macOS editor does when the last one goes; on
    /// keeps them. A shortcut that is turned on starts a dictation, unless
    /// [`Trigger::set_processes_selected_text`] says otherwise.
    pub fn set_shortcut(&mut self, on: bool) {
        self.linux_shortcut = on;
        if on {
            self.hotkey_behavior = start_dictation();
        } else {
            self.hotkeys.clear();
        }
    }

    /// What the workflow's shortcut does: run it on the selected text, or
    /// start a dictation through it. Stored also while the shortcut is off,
    /// as on macOS.
    pub fn set_processes_selected_text(&mut self, selected_text: bool) {
        self.hotkey_behavior = if selected_text {
            PROCESS_SELECTED_TEXT.to_owned()
        } else {
            start_dictation()
        };
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A workflow's temperature: the provider's setting, the service's own, or
/// a value, as macOS's `PluginLLMTemperatureMode`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TemperatureSetting {
    Inherit,
    ProviderDefault,
    Custom(f64),
}

/// The value a custom temperature starts with, as on macOS.
pub const DEFAULT_TEMPERATURE: f64 = 0.3;
pub const MAX_TEMPERATURE: f64 = 2.0;

/// `behavior`, with the macOS field names. `settings` and `fineTuning` are
/// always written: macOS cannot read a behavior without them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Behavior {
    #[serde(default)]
    pub settings: Map<String, Value>,
    #[serde(default)]
    pub fine_tuning: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_mode_raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_value: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Behavior {
    pub fn temperature(&self) -> TemperatureSetting {
        match self.temperature_mode_raw.as_deref() {
            Some("providerDefault") => TemperatureSetting::ProviderDefault,
            Some("custom") => TemperatureSetting::Custom(
                self.temperature_value
                    .filter(|v| v.is_finite())
                    .unwrap_or(DEFAULT_TEMPERATURE)
                    .clamp(0.0, MAX_TEMPERATURE),
            ),
            _ => TemperatureSetting::Inherit,
        }
    }

    pub fn set_temperature(&mut self, temperature: TemperatureSetting) {
        let (mode, value) = match temperature {
            TemperatureSetting::Inherit => (None, None),
            TemperatureSetting::ProviderDefault => (Some("providerDefault"), None),
            TemperatureSetting::Custom(value) => (Some("custom"), Some(value)),
        };
        self.temperature_mode_raw = mode.map(str::to_owned);
        self.temperature_value = value;
    }

    /// A text setting, trimmed, or `None` when it is missing or blank.
    pub fn setting(&self, key: &str) -> Option<&str> {
        self.settings
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Sets a text setting, or removes it when `value` is blank.
    pub fn set_setting(&mut self, key: &str, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            self.settings.remove(key);
        } else {
            self.settings.insert(key.to_owned(), Value::from(value));
        }
    }
}

/// When a workflow presses Enter after inserting its result, as macOS's
/// `WorkflowAutoEnterMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoEnter {
    Never,
    /// When the dictation ends with "press enter" or "press return".
    SpokenCommand,
    Always,
    /// When Enter is pressed during the recording: it stops the recording,
    /// and Enter follows the text.
    DuringDictation,
}

impl AutoEnter {
    pub const ALL: [AutoEnter; 4] = [
        AutoEnter::Never,
        AutoEnter::SpokenCommand,
        AutoEnter::Always,
        AutoEnter::DuringDictation,
    ];

    pub fn raw(self) -> &'static str {
        match self {
            AutoEnter::Never => "never",
            AutoEnter::SpokenCommand => "spokenCommand",
            AutoEnter::Always => "always",
            AutoEnter::DuringDictation => "duringDictation",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.raw() == raw)
    }
}

/// A dictation with its spoken "press enter" taken off, and whether Enter
/// follows it, as macOS's `WorkflowAutoEnterResolution`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnterRequest {
    pub text: String,
    pub press_enter: bool,
}

/// What `mode` makes of a dictation's text, before the workflow processes
/// it, as macOS's `WorkflowAutoEnterResolver`: in [`AutoEnter::SpokenCommand`]
/// a dictation that ends with "press enter" or "press return", in any case
/// and followed by punctuation only, loses those words and asks for Enter.
/// In [`AutoEnter::DuringDictation`] a dictation asks for Enter when it was
/// `submitted` with Enter during the recording and has text.
pub fn resolve_auto_enter(text: &str, mode: AutoEnter, submitted: bool) -> EnterRequest {
    static SPOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?is)^(.+?)\s+press\s+(?:enter|return)[\s\p{P}\p{S}]*$")
            .expect("a valid pattern")
    });
    let unchanged = |press_enter| EnterRequest {
        text: text.to_owned(),
        press_enter,
    };
    match mode {
        AutoEnter::Never => unchanged(false),
        AutoEnter::DuringDictation => unchanged(submitted && !text.trim().is_empty()),
        AutoEnter::Always => unchanged(true),
        AutoEnter::SpokenCommand => {
            let trimmed = text.trim();
            let content = SPOKEN
                .captures(trimmed)
                .and_then(|found| found.get(1))
                .map(|content| content.as_str().trim())
                .filter(|content| !content.is_empty());
            match content {
                Some(content) => EnterRequest {
                    text: content.to_owned(),
                    press_enter: true,
                },
                None => unchanged(false),
            }
        }
    }
}

/// Whether Enter follows the inserted text, as macOS's
/// `shouldPressEnterAfterInsertion`: Always, unless the language model
/// failed and the dictation went in without it; otherwise when the
/// dictation `requested` it, see [`resolve_auto_enter`], and something was
/// inserted.
pub fn presses_enter_after_inserting(
    mode: AutoEnter,
    requested: bool,
    inserted: &str,
    model_failed: bool,
) -> bool {
    if mode == AutoEnter::Always {
        return !model_failed;
    }
    requested && !inserted.trim().is_empty()
}

/// `output`, with the macOS field names. `autoEnter` is always written:
/// macOS cannot read an output without it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Output {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default)]
    pub auto_enter: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_enter_mode_raw: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Output {
    /// The stored mode; without one, `autoEnter` decides between Always
    /// and Never, as on macOS. A mode this version does not know counts
    /// the same way.
    pub fn auto_enter_mode(&self) -> AutoEnter {
        self.auto_enter_mode_raw
            .as_deref()
            .and_then(AutoEnter::parse)
            .unwrap_or(if self.auto_enter {
                AutoEnter::Always
            } else {
                AutoEnter::Never
            })
    }

    /// Stores `mode` and `autoEnter` with it, as macOS does.
    pub fn set_auto_enter_mode(&mut self, mode: AutoEnter) {
        self.auto_enter_mode_raw = Some(mode.raw().to_owned());
        self.auto_enter = mode == AutoEnter::Always;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub is_enabled: bool,
    pub sort_order: i64,
    /// The raw template, kept as it is when this version does not know it.
    pub template: String,
    pub trigger: Trigger,
    pub behavior: Behavior,
    pub output: Output,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Workflow {
    /// A new workflow from `template`, enabled, as the editor starts it.
    pub fn new(id: String, name: String, template: Template, trigger: Trigger, now: &str) -> Self {
        Self {
            id,
            name,
            is_enabled: true,
            sort_order: 0,
            template: template.raw().to_owned(),
            trigger,
            behavior: Behavior::default(),
            output: Output::default(),
            created_at: now.to_owned(),
            updated_at: now.to_owned(),
            extra: Map::new(),
        }
    }

    pub fn template(&self) -> Template {
        Template::parse(&self.template)
    }

    /// The writing tone; automatic for templates without one.
    pub fn tone(&self) -> Tone {
        if !self.template().takes_tone() {
            return Tone::Automatic;
        }
        self.behavior
            .setting(WRITING_TONE)
            .and_then(Tone::parse)
            .unwrap_or(Tone::Automatic)
    }

    /// The language a translation goes to, under either macOS key.
    pub fn target_language(&self) -> Option<&str> {
        self.behavior
            .setting(TARGET_LANGUAGE)
            .or_else(|| self.behavior.setting("target"))
    }

    /// A custom workflow's instruction, under the first of the macOS keys
    /// that is there, also when it is blank, as macOS's prompt and editor
    /// read it.
    pub fn instruction(&self) -> Option<&str> {
        INSTRUCTION_KEYS
            .iter()
            .find_map(|key| self.behavior.settings.get(*key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Whether any of the macOS keys holds an instruction, as macOS's
    /// support report checks.
    pub fn has_instruction(&self) -> bool {
        INSTRUCTION_KEYS.iter().any(|key| {
            self.behavior
                .settings
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        })
    }

    /// The trigger when it can start the workflow, as macOS's `trigger`.
    pub fn active_trigger(&self) -> Option<&Trigger> {
        Some(&self.trigger).filter(|t| t.has_values())
    }

    /// The provider, model and effort the workflow chose; `None` each for
    /// the default.
    pub fn language_model(&self) -> (Option<&str>, Option<&str>, Option<&str>) {
        fn text(value: &Option<String>) -> Option<&str> {
            value.as_deref().map(str::trim).filter(|s| !s.is_empty())
        }
        (
            text(&self.behavior.provider_id),
            text(&self.behavior.cloud_model),
            text(&self.behavior.effort_id),
        )
    }
}

/// A desktop's app ID in the form the lists compare: lower case, without
/// `.desktop`, as GNOME Shell reports it with and KWin without.
pub fn normalized_app_id(app_id: &str) -> String {
    let id = app_id.trim().to_lowercase();
    match id.strip_suffix(".desktop") {
        Some(stripped) => stripped.to_owned(),
        None => id,
    }
}

fn contains_app(list: &[String], app_id: &str) -> bool {
    !app_id.is_empty() && list.iter().any(|id| normalized_app_id(id) == app_id)
}

/// Why a workflow applies to a dictation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchKind {
    App,
    Always,
}

#[derive(Clone, Copy, Debug)]
pub struct Match<'a> {
    pub workflow: &'a Workflow,
    pub kind: MatchKind,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    schema_version: u32,
    #[serde(default)]
    workflows: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// Why a workflow cannot be added: an entry this version cannot read has
/// the highest sort order there is, so no workflow can come after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortOrderFull;

/// The workflows in the order the user gave them.
#[derive(Clone, Debug, Default)]
pub struct Workflows {
    workflows: Vec<Workflow>,
    /// Entries this version cannot read, written back as they are.
    unreadable: Vec<Value>,
    extra: Map<String, Value>,
}

impl<'de> Deserialize<'de> for Workflows {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Stored::deserialize(deserializer).map(Self::from_stored)
    }
}

impl Workflows {
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// A workflow with the ID of one before it, such as from a file edited
    /// by hand, is kept as an entry this version cannot read: the editor
    /// and the list find a workflow by its ID, so a second one could be
    /// neither edited nor removed on its own.
    fn from_stored(stored: Stored) -> Self {
        let mut workflows: Vec<Workflow> = Vec::new();
        let mut unreadable = Vec::new();
        for entry in stored.workflows {
            match serde_json::from_value::<Workflow>(entry.clone()) {
                Ok(workflow) if !workflows.iter().any(|w| w.id == workflow.id) => {
                    workflows.push(workflow);
                }
                _ => unreadable.push(entry),
            }
        }
        let mut this = Self {
            workflows,
            unreadable,
            extra: stored.extra,
        };
        this.sort();
        this
    }

    pub fn to_json(&self) -> String {
        let mut entries: Vec<Value> = self
            .workflows
            .iter()
            .filter_map(|w| serde_json::to_value(w).ok())
            .collect();
        entries.extend(self.unreadable.iter().cloned());
        let stored = Stored {
            schema_version: SCHEMA_VERSION,
            workflows: entries,
            extra: self.extra.clone(),
        };
        serde_json::to_string_pretty(&stored).unwrap_or_default()
    }

    #[cfg(test)]
    fn with(workflows: Vec<Workflow>) -> Self {
        let mut this = Self {
            workflows,
            ..Self::default()
        };
        this.sort();
        this
    }

    /// By sort order, then by name, as macOS lists them.
    fn sort(&mut self) {
        self.workflows.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }

    pub fn all(&self) -> &[Workflow] {
        &self.workflows
    }

    /// Applies `edit` and keeps the result only when `write` stores it, so
    /// that a change that could not be made or saved leaves the workflows
    /// as they were.
    pub fn change<E>(
        &mut self,
        edit: impl FnOnce(&mut Self) -> Result<(), E>,
        write: impl FnOnce(&Self) -> Result<(), E>,
    ) -> Result<(), E> {
        let before = self.clone();
        let written = edit(self).and_then(|()| write(self));
        if written.is_err() {
            *self = before;
        }
        written
    }

    pub fn get(&self, id: &str) -> Option<&Workflow> {
        self.workflows.iter().find(|w| w.id == id)
    }

    /// Adds `workflow` after the others, also those this version cannot
    /// read, as macOS adds one after the highest sort order of all. When
    /// that is the highest there is, the workflows are numbered again first
    /// and the new one comes after them and the unreadable entries. An
    /// unreadable entry at the highest sort order there is keeps it, as it
    /// is written back unchanged, so then nothing is added.
    pub fn add(&mut self, mut workflow: Workflow) -> Result<(), SortOrderFull> {
        let unreadable = self
            .unreadable
            .iter()
            .filter_map(|entry| entry.get("sortOrder").and_then(Value::as_i64))
            .max();
        let last = self
            .workflows
            .iter()
            .map(|w| w.sort_order)
            .chain(unreadable)
            .max();
        workflow.sort_order = match last.map(|max| max.checked_add(1)) {
            None => 0,
            Some(Some(next)) => next,
            Some(None) => {
                let after_unreadable = match unreadable {
                    Some(i64::MAX) => return Err(SortOrderFull),
                    Some(order) => order + 1,
                    None => 0,
                };
                self.renumber(&workflow.updated_at);
                (self.workflows.len() as i64).max(after_unreadable)
            }
        };
        self.workflows.push(workflow);
        self.sort();
        Ok(())
    }

    /// Puts `workflow` in place of the one with its ID, keeping that one's
    /// place. False when there is none.
    pub fn replace(&mut self, mut workflow: Workflow) -> bool {
        let Some(index) = self.workflows.iter().position(|w| w.id == workflow.id) else {
            return false;
        };
        workflow.sort_order = self.workflows[index].sort_order;
        let tied = self
            .workflows
            .iter()
            .enumerate()
            .any(|(i, w)| i != index && w.sort_order == workflow.sort_order);
        let now = workflow.updated_at.clone();
        self.workflows[index] = workflow;
        // Workflows with the same sort order are listed by name, so a new
        // name could move this one past the others. Numbers of their own
        // keep the order, also once the file is read again.
        if tied {
            self.separate_ties(&now);
            self.sort();
        }
        true
    }

    /// Gives workflows that share a sort order numbers of their own, in the
    /// order they are listed: each moves up only as far as the one before
    /// it needs. Entries this version cannot read keep their numbers, as
    /// they are written back unchanged. When a workflow would move past one
    /// of them, the numbers stay as they are, as macOS keeps them on a
    /// rename, so that no workflow runs before or after such an entry in a
    /// version that reads it. Those whose number changes are updated at
    /// `now`.
    fn separate_ties(&mut self, now: &str) {
        // Their place in the list, as `sort` would give it.
        let fixed: Vec<(i64, String)> = self
            .unreadable
            .iter()
            .filter_map(|entry| {
                let order = entry.get("sortOrder").and_then(Value::as_i64)?;
                let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
                Some((order, name.to_lowercase()))
            })
            .collect();
        let mut orders = Vec::with_capacity(self.workflows.len());
        let mut previous: Option<i64> = None;
        for workflow in &self.workflows {
            let order = match previous {
                Some(previous) if previous >= workflow.sort_order => {
                    match previous.checked_add(1) {
                        Some(order) => order,
                        None => return,
                    }
                }
                _ => workflow.sort_order,
            };
            let name = workflow.name.to_lowercase();
            let was = (workflow.sort_order, name.clone());
            let moved = (order, name);
            if fixed.iter().any(|entry| was < *entry && moved >= *entry) {
                return;
            }
            orders.push(order);
            previous = Some(order);
        }
        for (workflow, order) in self.workflows.iter_mut().zip(orders) {
            if workflow.sort_order != order {
                workflow.sort_order = order;
                workflow.updated_at = now.to_owned();
            }
        }
    }

    /// Numbers the workflows from 0 in their order. Those whose number
    /// changes are updated at `now`.
    fn renumber(&mut self, now: &str) {
        for (index, workflow) in self.workflows.iter_mut().enumerate() {
            let order = index as i64;
            if workflow.sort_order != order {
                workflow.sort_order = order;
                workflow.updated_at = now.to_owned();
            }
        }
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.workflows.len();
        self.workflows.retain(|w| w.id != id);
        self.workflows.len() != before
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool, now: &str) -> bool {
        match self.workflows.iter_mut().find(|w| w.id == id) {
            Some(workflow) if workflow.is_enabled != enabled => {
                workflow.is_enabled = enabled;
                workflow.updated_at = now.to_owned();
                true
            }
            _ => false,
        }
    }

    /// Moves a workflow `offset` places up (negative) or down and numbers
    /// them all again from 0, as macOS reorders them.
    pub fn move_by(&mut self, id: &str, offset: isize, now: &str) -> bool {
        let Some(from) = self.workflows.iter().position(|w| w.id == id) else {
            return false;
        };
        let to = from
            .saturating_add_signed(offset)
            .min(self.workflows.len() - 1);
        if to == from {
            return false;
        }
        let workflow = self.workflows.remove(from);
        self.workflows.insert(to, workflow);
        for (index, workflow) in self.workflows.iter_mut().enumerate() {
            workflow.sort_order = index as i64;
            workflow.updated_at = now.to_owned();
        }
        true
    }

    /// The workflow for a dictation into the app `app_id`, as macOS's
    /// `matchWorkflow` without websites: an enabled workflow for the app,
    /// else an enabled Always workflow that does not exclude it. Among
    /// several, the first in the user's order wins. Only an App trigger runs
    /// for its apps. macOS writes apps for no other kind, so that a Hotkey,
    /// Always or Manual workflow from elsewhere neither starts by itself nor
    /// skips its exclusions.
    pub fn matching(&self, app_id: Option<&str>) -> Option<Match<'_>> {
        let app_id = app_id.map(normalized_app_id).unwrap_or_default();
        let enabled = || self.workflows.iter().filter(|w| w.is_enabled);
        let for_app = enabled().find(|w| {
            w.active_trigger().is_some_and(|t| {
                t.kind() == Some(TriggerKind::App)
                    && t.website_patterns.is_empty()
                    && contains_app(&t.app_bundle_identifiers, &app_id)
            })
        });
        if let Some(workflow) = for_app {
            return Some(Match {
                workflow,
                kind: MatchKind::App,
            });
        }
        enabled()
            .find(|w| {
                w.active_trigger().is_some_and(|t| {
                    t.kind() == Some(TriggerKind::Global)
                        && !contains_app(&t.excluded_app_bundle_identifiers, &app_id)
                })
            })
            .map(|workflow| Match {
                workflow,
                kind: MatchKind::Always,
            })
    }
}

/// An entry of [`DEFAULT_MODELS`], as macOS's `LLMFallbackPriorityItem`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelChoice {
    pub id: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_id: Option<String>,
}

/// The entries of [`DEFAULT_MODELS`] that name a provider; others are left out.
pub fn default_models(value: Option<&Value>) -> Vec<ModelChoice> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| serde_json::from_value::<ModelChoice>(entry.clone()).ok())
        .filter(|choice| !choice.provider_id.trim().is_empty())
        .collect()
}

/// The language model workflows use when they choose none: the first entry
/// of [`DEFAULT_MODELS`], the value of that key, unless `automatic`, the
/// value of [`DEFAULT_MODEL_AUTOMATIC`], is set. `None` for Automatic.
pub fn default_model(value: Option<&Value>, automatic: Option<&Value>) -> Option<ModelChoice> {
    if automatic.and_then(Value::as_bool) == Some(true) {
        return None;
    }
    default_models(value).into_iter().next()
}

/// The provider ID of macOS's built-in language model, Apple Intelligence,
/// which its default language models start with.
pub const APPLE_INTELLIGENCE: &str = "appleIntelligence";

/// Whether the default language model is still the app's own, so that a
/// recommended one may take its place, as on macOS: Linux shows Automatic,
/// which the user did not choose (`automatic`, the value of
/// [`DEFAULT_MODEL_AUTOMATIC`]), and [`DEFAULT_MODELS`], its `value`, is
/// empty or holds only macOS's own default, Apple Intelligence without a
/// model.
pub fn keeps_built_in_default(value: Option<&Value>, automatic: Option<&Value>) -> bool {
    if automatic.and_then(Value::as_bool) == Some(true) {
        return false;
    }
    match default_models(value).as_slice() {
        [] => true,
        [only] => only.provider_id == APPLE_INTELLIGENCE && only.model_id.is_none(),
        _ => false,
    }
}

/// [`DEFAULT_MODELS`] with its first entry set to `choice`. Linux shows only
/// the first entry; the others stay as macOS wrote them, and so do fields
/// of the first one that this version does not know. A new entry gets `id`.
/// Automatic is [`DEFAULT_MODEL_AUTOMATIC`] instead, which leaves the
/// entries as they are.
pub fn with_default_model(value: Option<&Value>, choice: ModelChoice) -> Value {
    let mut entries: Vec<Value> = value.and_then(Value::as_array).cloned().unwrap_or_default();
    let first = entries
        .iter()
        .position(|entry| default_models(Some(&Value::Array(vec![entry.clone()]))).len() == 1);
    let mut entry = first
        .map(|i| entries[i].clone())
        .and_then(|e| match e {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    let same_provider =
        entry.get("providerId").and_then(Value::as_str) == Some(&choice.provider_id);
    if !entry.contains_key("id") || !same_provider {
        entry.insert("id".to_owned(), Value::from(choice.id));
    }
    entry.insert("providerId".to_owned(), Value::from(choice.provider_id));
    for (key, value) in [("modelId", choice.model_id), ("effortId", choice.effort_id)] {
        match value {
            Some(value) => entry.insert(key.to_owned(), Value::from(value)),
            None => entry.remove(key),
        };
    }
    match first {
        Some(i) => entries[i] = Value::Object(entry),
        None => entries.insert(0, Value::Object(entry)),
    }
    Value::Array(entries)
}

/// [`SHORT_DICTATION_WORDS`] as macOS reads it, within 0 to 50.
pub fn short_dictation_words(value: Option<i64>) -> u32 {
    value
        .unwrap_or(0)
        .clamp(0, i64::from(SHORT_DICTATION_MAX_WORDS)) as u32
}

/// Whether a dictation is too short for the language model, as macOS's
/// `shouldSkipAIProcessingForShortDictation`: fewer words than `minimum`,
/// counted at word boundaries, so that languages without spaces count per
/// word. Text of only punctuation counts as no words.
pub fn is_short_dictation(text: &str, minimum: u32) -> bool {
    minimum > 0 && !text.trim().is_empty() && text.unicode_words().count() < minimum as usize
}

#[cfg(test)]
mod tests;
