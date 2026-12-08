//! Settings backups in the macOS app's format, `SettingsBackupExporter`
//! (schema 1), so that a backup from a Mac imports here and one from here
//! imports on a Mac.
//!
//! A file is read as strictly as the Mac reads it: each list must be there
//! and each entry must have the fields the Mac requires, or the whole file
//! is refused. A file this app accepts is one the Mac accepts too. What the
//! Mac ignores, such as fields it does not know, this app ignores as well.
//! Times are written in whole seconds, the only form the Mac reads; times
//! with fractions are read too.
//!
//! What this app has no counterpart for (profiles, prompt actions, the
//! Mac's hotkeys) is counted and skipped on import, and empty in an export.
//! Preferences this app does not use are kept in its settings, so that they
//! go back into an export.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use tw_platform::recorder::{EchoHandling, Tracks};
use tw_platform::settings::{self, Settings};
use tw_workflows::Workflow;

use crate::dictionary;
use crate::history::{self, Record, Timestamp};
use crate::snippets::Snippet;

/// The only schema the macOS app writes.
pub const SCHEMA_VERSION: i64 = 1;
/// The largest file read, the HTTP API's limit for a request body.
pub const MAX_BYTES: usize = 256 * 1024 * 1024;

/// Reads a missing value and `null` as the default, as Swift's
/// `decodeIfPresent(…) ?? default` does.
fn nullable<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A time as the Mac's `JSONEncoder` with `.iso8601` writes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(pub Timestamp);

impl Serialize for Time {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.iso_seconds())
    }
}

impl<'de> Deserialize<'de> for Time {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Timestamp::deserialize(deserializer).map(Time)
    }
}

/// The Mac's `UnifiedHotkey`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hotkey {
    key_code: u16,
    modifier_flags: u64,
    is_fn: bool,
    #[serde(default, deserialize_with = "nullable")]
    is_double_tap: bool,
    #[serde(default, deserialize_with = "nullable")]
    modifier_key_codes: BTreeSet<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mouse_button: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TriggerKind {
    App,
    Website,
    Hotkey,
    Global,
    Manual,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HotkeyBehavior {
    #[default]
    StartDictation,
    ProcessSelectedText,
}

/// The Mac's `WorkflowTrigger`, which writes the exclusions only when there
/// are some.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Trigger {
    kind: TriggerKind,
    #[serde(default, deserialize_with = "nullable")]
    app_bundle_identifiers: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    website_patterns: Vec<String>,
    #[serde(default, deserialize_with = "nullable")]
    hotkeys: Vec<Hotkey>,
    #[serde(default, deserialize_with = "nullable")]
    hotkey_behavior: HotkeyBehavior,
    /// Linux only, as in the app's workflows: the workflow has a shortcut
    /// of its own, whose keys the desktop keeps. Written only when it has
    /// one; the Mac reads past fields it does not know.
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "is_false"
    )]
    linux_shortcut: bool,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Vec::is_empty"
    )]
    excluded_app_bundle_identifiers: Vec<String>,
    #[serde(
        default,
        deserialize_with = "nullable",
        skip_serializing_if = "Vec::is_empty"
    )]
    excluded_website_patterns: Vec<String>,
}

/// The Mac's `WorkflowBehavior`. Fields a newer Mac adds are kept in
/// `extra` and written back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Behavior {
    settings: BTreeMap<String, String>,
    fine_tuning: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcription_engine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transcription_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    microphone_boost_override: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    microphone_gain_mode_raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inline_commands_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature_mode_raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    segmented_post_processing_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    screen_context_enabled: Option<bool>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Behavior {
    /// What the Mac compares: the microphone gain as its current setting
    /// writes it, whether the file has it as the gain mode or as the older
    /// Whisper Mode flag; fields it does not know are left out.
    fn normalized(&self) -> Self {
        let mode = match self.microphone_gain_mode_raw.as_deref() {
            Some(raw @ ("off" | "automatic" | "manual")) => Some(raw),
            _ => self
                .microphone_boost_override
                .map(|boost| if boost { "automatic" } else { "off" }),
        };
        Self {
            microphone_gain_mode_raw: mode.map(str::to_owned),
            microphone_boost_override: match mode {
                Some("automatic") => Some(true),
                Some("off") => Some(false),
                _ => None,
            },
            extra: Map::new(),
            ..self.clone()
        }
    }
}

/// The Mac's `WorkflowOutput`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Output {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    auto_enter: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_enter_mode_raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_action_plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    number_normalization_mode_raw: Option<String>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Output {
    /// The Mac's `autoEnterMode`: the mode, or else the older flag.
    fn auto_enter_mode(&self) -> &str {
        match self.auto_enter_mode_raw.as_deref() {
            Some(raw @ ("never" | "spokenCommand" | "always" | "duringDictation")) => raw,
            _ if self.auto_enter => "always",
            _ => "never",
        }
    }

    fn number_normalization_mode(&self) -> &str {
        match self.number_normalization_mode_raw.as_deref() {
            Some(raw @ ("enabled" | "disabled")) => raw,
            _ => "inherit",
        }
    }
}

/// The Mac's `WorkflowDTO`: a workflow without its ID and dates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEntry {
    pub name: String,
    pub is_enabled: bool,
    sort_order: i64,
    template: Template,
    trigger: Trigger,
    behavior: Behavior,
    output: Output,
}

impl WorkflowEntry {
    /// A workflow of this app as the Mac exports it. `None` for one the Mac
    /// could not read, such as one with a template from a newer version,
    /// which would make it refuse the whole file.
    pub fn from_workflow(workflow: &Workflow) -> Option<Self> {
        let mut value = serde_json::to_value(workflow).ok()?;
        let fields = value.as_object_mut()?;
        for key in ["id", "createdAt", "updatedAt"] {
            fields.remove(key);
        }
        serde_json::from_value(value).ok()
    }

    /// The Mac's `hasSameContent`: the enabled state and the place do not
    /// count, nor the order of apps, websites, hotkeys and exclusions. A
    /// shortcut set up on Linux counts as the Mac's hotkeys do.
    pub fn has_same_content(&self, other: &Self) -> bool {
        fn set<T: Ord>(items: &[T]) -> BTreeSet<&T> {
            items.iter().collect()
        }
        let (a, b) = (&self.trigger, &other.trigger);
        let same_trigger = a.kind == b.kind
            && a.hotkey_behavior == b.hotkey_behavior
            && set(&a.app_bundle_identifiers) == set(&b.app_bundle_identifiers)
            && set(&a.website_patterns) == set(&b.website_patterns)
            && set(&a.hotkeys) == set(&b.hotkeys)
            && a.linux_shortcut == b.linux_shortcut
            && set(&a.excluded_app_bundle_identifiers) == set(&b.excluded_app_bundle_identifiers)
            && set(&a.excluded_website_patterns) == set(&b.excluded_website_patterns);
        let (a, b) = (&self.output, &other.output);
        let same_output = a.format == b.format
            && a.auto_enter_mode() == b.auto_enter_mode()
            && a.auto_enter == b.auto_enter
            && a.target_action_plugin_id == b.target_action_plugin_id
            && a.number_normalization_mode() == b.number_normalization_mode();
        self.name == other.name
            && self.template == other.template
            && same_trigger
            && self.behavior.normalized() == other.behavior.normalized()
            && same_output
    }

    /// `workflow` with this entry's name, state, template, trigger, behavior
    /// and output, as the Mac updates a workflow on import. Its ID, place
    /// and creation stay.
    pub fn applied_to(&self, workflow: &Workflow, now: &str) -> Option<Workflow> {
        let mut value = serde_json::to_value(workflow).ok()?;
        let fields = value.as_object_mut()?;
        for (key, entry) in self.stored_fields()? {
            fields.insert(key, entry);
        }
        fields.insert("updatedAt".into(), Value::from(now));
        serde_json::from_value(value).ok()
    }

    /// A new workflow of this entry, with the ID `id`. Where it goes in the
    /// list is up to [`tw_workflows::Workflows::add`].
    pub fn to_new_workflow(&self, id: String, now: &str) -> Option<Workflow> {
        let mut fields: Map<String, Value> = self.stored_fields()?.into_iter().collect();
        fields.insert("id".into(), Value::from(id));
        fields.insert("sortOrder".into(), Value::from(self.sort_order));
        fields.insert("createdAt".into(), Value::from(now));
        fields.insert("updatedAt".into(), Value::from(now));
        serde_json::from_value(Value::Object(fields)).ok()
    }

    fn stored_fields(&self) -> Option<Vec<(String, Value)>> {
        Some(vec![
            ("name".into(), Value::from(self.name.clone())),
            ("isEnabled".into(), Value::from(self.is_enabled)),
            ("template".into(), serde_json::to_value(self.template).ok()?),
            ("trigger".into(), serde_json::to_value(&self.trigger).ok()?),
            (
                "behavior".into(),
                serde_json::to_value(&self.behavior).ok()?,
            ),
            ("output".into(), serde_json::to_value(&self.output).ok()?),
        ])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DictionaryType {
    Term,
    Correction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DictionarySource {
    Manual,
    AutoLearned,
}

/// The Mac's `DictionaryEntryDTO`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DictionaryEntry {
    #[serde(rename = "type")]
    entry_type: DictionaryType,
    original: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replacement: Option<String>,
    case_sensitive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    is_regex: Option<bool>,
    is_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ctc_min_similarity: Option<f64>,
    source: DictionarySource,
}

impl DictionaryEntry {
    pub fn from_entry(entry: &dictionary::Entry) -> Self {
        let term = entry.kind() == dictionary::Kind::Term;
        Self {
            entry_type: if term {
                DictionaryType::Term
            } else {
                DictionaryType::Correction
            },
            original: entry.original().to_owned(),
            replacement: entry.replacement().map(str::to_owned),
            case_sensitive: entry.case_sensitive(),
            is_regex: Some(entry.is_regex()),
            is_enabled: entry.enabled(),
            ctc_min_similarity: entry
                .synced
                .extra
                .get("ctcMinSimilarity")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && term),
            source: if entry.auto_learned() {
                DictionarySource::AutoLearned
            } else {
                DictionarySource::Manual
            },
        }
    }

    /// As [`dictionary::Dictionary::import_values`] reads it.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// The Mac's `SnippetDTO`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetEntry {
    trigger: String,
    replacement: String,
    case_sensitive: bool,
    is_enabled: bool,
}

impl SnippetEntry {
    pub fn from_snippet(snippet: &Snippet) -> Self {
        Self {
            trigger: snippet.trigger().to_owned(),
            replacement: snippet.replacement().to_owned(),
            case_sensitive: snippet.case_sensitive(),
            is_enabled: snippet.enabled(),
        }
    }

    /// As [`crate::snippets::Snippets::import_values`] reads it.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

/// The Mac's `PromptActionDTO`, read only to check it and count it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptAction {
    local_id: String,
    name: String,
    prompt: String,
    icon: String,
    is_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_model: Option<String>,
    temperature_mode_raw: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    temperature_value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_action_plugin_id: Option<String>,
}

/// The Mac's `ProfileDTO`, read only to check it and count it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    name: String,
    is_enabled: bool,
    priority: i64,
    bundle_identifiers: Vec<String>,
    url_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    translation_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    translation_target_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engine_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cloud_model_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_action_id: Option<String>,
    memory_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hotkey: Option<Hotkey>,
    inline_commands_enabled: bool,
    auto_enter_enabled: bool,
}

/// The Mac's `PluginDTO`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub was_enabled: bool,
}

/// The Mac's `HistoryLLMUsage`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmUsage {
    entries: Vec<LlmUsageEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LlmUsageEntry {
    provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    request_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_tokens: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_tokens: Option<i64>,
}

/// A usage the Mac cannot read is dropped, not the file, as on the Mac.
fn lenient_usage<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<LlmUsage>, D::Error> {
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

/// The Mac's `HistoryEntryDTO`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    timestamp: Time,
    raw_text: String,
    final_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app_bundle_identifier: Option<String>,
    #[serde(rename = "appURL", default, skip_serializing_if = "Option::is_none")]
    app_url: Option<String>,
    duration_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    language: Option<String>,
    engine_used: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_used: Option<String>,
    pipeline_steps: Vec<String>,
    #[serde(
        default,
        deserialize_with = "lenient_usage",
        skip_serializing_if = "Option::is_none"
    )]
    llm_usage: Option<LlmUsage>,
}

/// Fields of a History entry the Mac has and this app only keeps.
const HISTORY_APP_URL: &str = "appURL";
const HISTORY_PIPELINE_STEPS: &str = "pipelineSteps";
const HISTORY_LLM_USAGE: &str = "llmUsage";

impl HistoryEntry {
    pub fn from_record(record: &Record) -> Self {
        let extra = &record.extra;
        Self {
            timestamp: Time(record.timestamp),
            raw_text: record.raw_text.clone(),
            final_text: record.final_text.clone(),
            app_name: record.app_name.clone(),
            app_bundle_identifier: record.app_bundle_identifier.clone(),
            app_url: extra
                .get(HISTORY_APP_URL)
                .and_then(Value::as_str)
                .map(str::to_owned),
            // JSON has no NaN; the Mac needs a number.
            duration_seconds: if record.duration_seconds.is_finite() {
                record.duration_seconds
            } else {
                0.0
            },
            language: record.language.clone(),
            engine_used: record.engine_used.clone(),
            model_used: record.model_used.clone(),
            pipeline_steps: extra
                .get(HISTORY_PIPELINE_STEPS)
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default(),
            llm_usage: extra
                .get(HISTORY_LLM_USAGE)
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
        }
    }

    /// The entry for History, or `None` for one the Mac's History refuses
    /// too: one whose texts are empty without NUL characters, or whose
    /// duration is negative.
    fn to_record(&self) -> Option<Record> {
        let clean = |text: &str| text.replace('\0', "");
        let (raw, final_text) = (clean(&self.raw_text), clean(&self.final_text));
        if raw.is_empty()
            || final_text.is_empty()
            || !self.duration_seconds.is_finite()
            || self.duration_seconds < 0.0
        {
            return None;
        }
        let mut record = Record::new(self.timestamp.0, &raw, &final_text, &self.engine_used);
        record.app_name = self.app_name.clone();
        record.app_bundle_identifier = self.app_bundle_identifier.clone();
        record.duration_seconds = self.duration_seconds;
        record.language = self.language.clone();
        record.model_used = self.model_used.clone();
        if let Some(url) = &self.app_url {
            record
                .extra
                .insert(HISTORY_APP_URL.into(), Value::from(url.clone()));
        }
        if !self.pipeline_steps.is_empty() {
            record.extra.insert(
                HISTORY_PIPELINE_STEPS.into(),
                Value::from(self.pipeline_steps.clone()),
            );
        }
        if let Some(usage) = &self.llm_usage
            && let Ok(value) = serde_json::to_value(usage)
        {
            record.extra.insert(HISTORY_LLM_USAGE.into(), value);
        }
        Some(record)
    }
}

/// What a preference holds, as the Mac's `PreferencesDTO` types it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    Flag,
    Number,
    Integer,
    Texts,
}

/// Whether this app uses a preference; those it does not use are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Applied,
    Kept,
}

/// The Mac's `PreferencesDTO`, in its order.
const PREFERENCES: [(&str, Kind, Use); 43] = [
    (settings::SELECTED_LANGUAGE, Kind::Text, Use::Applied),
    (settings::SELECTED_TASK, Kind::Text, Use::Applied),
    ("translationEnabled", Kind::Flag, Use::Kept),
    ("translationTargetLanguage", Kind::Text, Use::Kept),
    ("showMenuBarIcon", Kind::Flag, Use::Kept),
    ("dockIconBehaviorWhenMenuBarHidden", Kind::Text, Use::Kept),
    (settings::AUDIO_DUCKING_ENABLED, Kind::Flag, Use::Applied),
    (settings::AUDIO_DUCKING_LEVEL, Kind::Number, Use::Applied),
    (settings::SOUND_FEEDBACK_ENABLED, Kind::Flag, Use::Applied),
    ("soundFeedbackVolume", Kind::Number, Use::Kept),
    (settings::SOUND_RECORDING_STARTED, Kind::Text, Use::Applied),
    (
        settings::SOUND_TRANSCRIPTION_SUCCESS,
        Kind::Text,
        Use::Applied,
    ),
    (settings::SOUND_ERROR, Kind::Text, Use::Applied),
    (settings::INDICATOR_STYLE, Kind::Text, Use::Applied),
    ("indicatorTheme", Kind::Text, Use::Kept),
    (
        settings::INDICATOR_VISIBLE_IN_SCREEN_CAPTURES,
        Kind::Flag,
        Use::Applied,
    ),
    (
        settings::INDICATOR_TRANSCRIPT_PREVIEW_ENABLED,
        Kind::Flag,
        Use::Applied,
    ),
    ("liveFieldTranscriptEnabled", Kind::Flag, Use::Kept),
    (
        settings::INDICATOR_TRANSCRIPT_PREVIEW_FONT_SIZE_OFFSET,
        Kind::Integer,
        Use::Applied,
    ),
    (settings::PRESERVE_CLIPBOARD, Kind::Flag, Use::Applied),
    (settings::TERMINAL_APPS, Kind::Texts, Use::Applied),
    (settings::NUMBER_NORMALIZATION, Kind::Flag, Use::Applied),
    (
        settings::NUMBER_NORMALIZATION_MINIMUM,
        Kind::Integer,
        Use::Applied,
    ),
    (settings::MEDIA_PAUSE_ENABLED, Kind::Flag, Use::Applied),
    (
        settings::TRANSCRIBE_SHORT_QUIET_CLIPS_AGGRESSIVELY,
        Kind::Flag,
        Use::Applied,
    ),
    (settings::MICROPHONE_BOOST_ENABLED, Kind::Flag, Use::Applied),
    (settings::MICROPHONE_GAIN_MODE, Kind::Text, Use::Applied),
    (
        settings::MICROPHONE_MANUAL_GAIN_DB,
        Kind::Number,
        Use::Applied,
    ),
    (settings::CANCELLATION_BEHAVIOR, Kind::Text, Use::Applied),
    (SECOND_ESCAPE, Kind::Flag, Use::Applied),
    ("dictationRecoveryLanguage", Kind::Text, Use::Kept),
    (
        "dictationRecoveryAutomaticFallbackEnabled",
        Kind::Flag,
        Use::Kept,
    ),
    ("dictationRecoveryHedgeEnabled", Kind::Flag, Use::Kept),
    (HEDGE_THRESHOLD, Kind::Number, Use::Kept),
    (
        settings::DICTATION_RECOVERY_RETENTION_DAYS,
        Kind::Integer,
        Use::Applied,
    ),
    ("fileTranscriptionLanguage", Kind::Text, Use::Kept),
    (settings::RECORDER_MIC_ENABLED, Kind::Flag, Use::Applied),
    (
        settings::RECORDER_SYSTEM_AUDIO_ENABLED,
        Kind::Flag,
        Use::Applied,
    ),
    // Always WAV here.
    ("recorderOutputFormat", Kind::Text, Use::Kept),
    (
        settings::RECORDER_TRANSCRIPTION_ENABLED,
        Kind::Flag,
        Use::Applied,
    ),
    ("recorderLivePreviewEnabled", Kind::Flag, Use::Kept),
    (
        settings::RECORDER_MIC_DUCKING_MODE,
        Kind::Text,
        Use::Applied,
    ),
    (settings::RECORDER_TRACK_MODE, Kind::Text, Use::Applied),
];

/// The Mac's older form of the cancellation behavior, read on import only.
const SECOND_ESCAPE: &str = "requireSecondEscapeToCancelRecording";
const HEDGE_THRESHOLD: &str = "dictationRecoveryHedgeThresholdSeconds";
/// The Mac's update channel, kept here for an export.
pub const UPDATE_CHANNEL: &str = "updateChannel";
const UPDATE_CHANNELS: [&str; 3] = ["stable", "release-candidate", "daily"];
const INDICATOR_THEMES: [&str; 3] = ["classic", "glass", "light"];
const CANCELLATION_BEHAVIORS: [&str; 4] = ["doubleEscape", "singleEscape", "instant", "disabled"];

/// A whole number, also one written as `7.0`.
fn integer(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let n = value.as_f64()?;
        (n.is_finite() && n.fract() == 0.0 && n.abs() < 9.0e15).then_some(n as i64)
    })
}

/// `value` as a preference of `kind`, in the form the Mac reads, or `None`
/// for one of another type.
fn fitted(kind: Kind, value: &Value) -> Option<Value> {
    match kind {
        Kind::Text => value.as_str().map(Value::from),
        Kind::Flag => value.as_bool().map(Value::from),
        Kind::Number => value
            .as_f64()
            .filter(|n| n.is_finite())
            .map(|_| value.clone()),
        Kind::Integer => integer(value).map(Value::from),
        Kind::Texts => {
            let items = value.as_array()?;
            items
                .iter()
                .map(|item| item.as_str().map(Value::from))
                .collect::<Option<Vec<_>>>()
                .map(Value::Array)
        }
    }
}

/// The Mac's `PreferencesDTO`: each preference is optional, and one of the
/// wrong type makes the Mac refuse the whole file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Preferences(Map<String, Value>);

impl Preferences {
    /// How many there are, the Mac's `nonNilCount`.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    /// Those of `settings` the Mac's list has. The older cancellation flag
    /// is never written; the Mac writes the behavior instead, always.
    fn from_settings(settings: &Settings) -> Self {
        let mut map = Map::new();
        for (key, kind, _) in PREFERENCES {
            if key == SECOND_ESCAPE {
                continue;
            }
            if let Some(value) = settings.value(key).and_then(|v| fitted(kind, v)) {
                map.insert(key.to_owned(), value);
            }
        }
        if !map.contains_key(settings::CANCELLATION_BEHAVIOR) {
            map.insert(
                settings::CANCELLATION_BEHAVIOR.to_owned(),
                Value::from(cancellation_behavior(settings)),
            );
        }
        Self(map)
    }
}

/// The cancellation behavior in effect, as the Mac loads it: the setting,
/// or else the older flag, which defaults to asking for a second Escape.
fn cancellation_behavior(settings: &Settings) -> &'static str {
    let stored = settings.string(settings::CANCELLATION_BEHAVIOR);
    if let Some(known) = CANCELLATION_BEHAVIORS
        .into_iter()
        .find(|b| stored.as_deref() == Some(*b))
    {
        return known;
    }
    if settings.bool(SECOND_ESCAPE, true) {
        "doubleEscape"
    } else {
        "singleEscape"
    }
}

impl Serialize for Preferences {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Preferences {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut fields = Map::<String, Value>::deserialize(deserializer)?;
        let mut map = Map::new();
        for (key, kind, _) in PREFERENCES {
            match fields.remove(key) {
                None | Some(Value::Null) => {}
                Some(value) => {
                    let fitted = fitted(kind, &value).ok_or_else(|| {
                        serde::de::Error::custom(format!("preferences.{key} has the wrong type"))
                    })?;
                    // A whole number the Mac reads as a whole number.
                    if kind == Kind::Integer && value.as_i64().is_none() && !value.is_u64() {
                        return Err(serde::de::Error::custom(format!(
                            "preferences.{key} is not a whole number"
                        )));
                    }
                    map.insert(key.to_owned(), fitted);
                }
            }
        }
        Ok(Self(map))
    }
}

/// A settings backup, the Mac's `SettingsBackup`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub schema_version: i64,
    pub exported_at: Time,
    pub app_version: String,
    pub workflows: Vec<WorkflowEntry>,
    pub dictionary_entries: Vec<DictionaryEntry>,
    pub snippets: Vec<SnippetEntry>,
    pub prompt_actions: Vec<PromptAction>,
    pub profiles: Vec<Profile>,
    pub hotkeys: BTreeMap<String, Vec<Hotkey>>,
    pub plugins: Vec<Plugin>,
    pub history: Vec<HistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_channel: Option<String>,
    pub preferences: Preferences,
}

/// Why a file is not a backup.
#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    TooLarge,
    /// What is wrong, for the log.
    Format(String),
}

/// Reads a backup as the Mac reads it.
pub fn parse(bytes: &[u8]) -> Result<Backup, Invalid> {
    if bytes.len() > MAX_BYTES {
        return Err(Invalid::TooLarge);
    }
    serde_json::from_slice(bytes).map_err(|error| Invalid::Format(error.to_string()))
}

/// A backup as JSON, with the keys sorted as the Mac writes them.
pub fn to_json(backup: &Backup) -> Vec<u8> {
    let value = serde_json::to_value(backup).unwrap_or_default();
    let mut text = serde_json::to_vec_pretty(&sorted(value)).unwrap_or_default();
    text.push(b'\n');
    text
}

fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// What an export is made of.
pub struct Sources<'a> {
    pub now: Timestamp,
    pub workflows: &'a [Workflow],
    pub dictionary: &'a [dictionary::Entry],
    pub snippets: &'a [Snippet],
    pub plugins: Vec<Plugin>,
    pub history: Vec<HistoryEntry>,
    pub settings: &'a Settings,
}

/// The backup of everything, before the user picks categories.
pub fn build(sources: Sources<'_>) -> Backup {
    let workflows = sources
        .workflows
        .iter()
        .filter_map(|workflow| {
            let entry = WorkflowEntry::from_workflow(workflow);
            if entry.is_none() {
                eprintln!(
                    "typewhisper: the workflow {} is left out of the backup, as the macOS app could not read it",
                    workflow.id
                );
            }
            entry
        })
        .collect();
    let update_channel = sources
        .settings
        .string(UPDATE_CHANNEL)
        .filter(|channel| UPDATE_CHANNELS.contains(&channel.as_str()));
    Backup {
        schema_version: SCHEMA_VERSION,
        exported_at: Time(sources.now),
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        workflows,
        dictionary_entries: sources
            .dictionary
            .iter()
            .map(DictionaryEntry::from_entry)
            .collect(),
        snippets: sources
            .snippets
            .iter()
            .map(SnippetEntry::from_snippet)
            .collect(),
        prompt_actions: Vec::new(),
        profiles: Vec::new(),
        hotkeys: BTreeMap::new(),
        plugins: sources.plugins,
        history: sources.history,
        update_channel,
        preferences: Preferences::from_settings(sources.settings),
    }
}

/// The file name the Mac suggests, `typewhisper-backup-2026-12-06.json`.
pub fn file_name(today: &str) -> String {
    format!("typewhisper-backup-{today}.json")
}

/// The categories of the Mac's dialogs, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    Workflows,
    Dictionary,
    Snippets,
    Profiles,
    PromptActions,
    Hotkeys,
    Plugins,
    History,
    Preferences,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Workflows,
        Category::Dictionary,
        Category::Snippets,
        Category::Profiles,
        Category::PromptActions,
        Category::Hotkeys,
        Category::Plugins,
        Category::History,
        Category::Preferences,
    ];

    /// Whether this app has it. Profiles and prompt actions became
    /// workflows, and the desktop assigns the keys of shortcuts here.
    pub fn on_linux(self) -> bool {
        !matches!(
            self,
            Category::Profiles | Category::PromptActions | Category::Hotkeys
        )
    }

    /// How many items the category holds, as the Mac counts them.
    pub fn count(self, backup: &Backup) -> usize {
        match self {
            Category::Workflows => backup.workflows.len(),
            Category::Dictionary => backup.dictionary_entries.len(),
            Category::Snippets => backup.snippets.len(),
            Category::Profiles => backup.profiles.len(),
            Category::PromptActions => backup.prompt_actions.len(),
            Category::Hotkeys => backup.hotkeys.values().map(Vec::len).sum(),
            Category::Plugins => backup.plugins.len(),
            Category::History => backup.history.len(),
            Category::Preferences => {
                backup.preferences.len() + usize::from(backup.update_channel.is_some())
            }
        }
    }
}

/// `backup` with only the categories in `chosen`, as the Mac's `filtered`.
/// A profile's prompt action and a prompt action's plugin come along even
/// when their own category is not chosen.
pub fn filtered(backup: &Backup, chosen: &HashSet<Category>) -> Backup {
    let has = |category| chosen.contains(&category);
    let profiles = if has(Category::Profiles) {
        backup.profiles.clone()
    } else {
        Vec::new()
    };
    let action_ids: HashSet<&str> = if has(Category::PromptActions) {
        backup
            .prompt_actions
            .iter()
            .map(|a| a.local_id.as_str())
            .collect()
    } else {
        profiles
            .iter()
            .filter_map(|p| p.prompt_action_id.as_deref())
            .collect()
    };
    let prompt_actions: Vec<PromptAction> = backup
        .prompt_actions
        .iter()
        .filter(|a| action_ids.contains(a.local_id.as_str()))
        .cloned()
        .collect();
    let plugin_ids: HashSet<&str> = if has(Category::Plugins) {
        backup.plugins.iter().map(|p| p.id.as_str()).collect()
    } else {
        prompt_actions
            .iter()
            .filter_map(|a| a.target_action_plugin_id.as_deref())
            .collect()
    };
    let plugins = backup
        .plugins
        .iter()
        .filter(|p| plugin_ids.contains(p.id.as_str()))
        .cloned()
        .collect();
    Backup {
        schema_version: backup.schema_version,
        exported_at: backup.exported_at,
        app_version: backup.app_version.clone(),
        workflows: if has(Category::Workflows) {
            backup.workflows.clone()
        } else {
            Vec::new()
        },
        dictionary_entries: if has(Category::Dictionary) {
            backup.dictionary_entries.clone()
        } else {
            Vec::new()
        },
        snippets: if has(Category::Snippets) {
            backup.snippets.clone()
        } else {
            Vec::new()
        },
        prompt_actions,
        profiles,
        hotkeys: if has(Category::Hotkeys) {
            backup.hotkeys.clone()
        } else {
            BTreeMap::new()
        },
        plugins,
        history: if has(Category::History) {
            backup.history.clone()
        } else {
            Vec::new()
        },
        update_channel: backup
            .update_channel
            .clone()
            .filter(|_| has(Category::Preferences)),
        preferences: if has(Category::Preferences) {
            backup.preferences.clone()
        } else {
            Preferences::default()
        },
    }
}

/// How an import treats what is there already, the Mac's `ImportMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Skips items there already and adds the rest.
    Merge,
    /// Also overwrites workflows with the same name.
    Replace,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "merge" => Some(Mode::Merge),
            "replace" => Some(Mode::Replace),
            _ => None,
        }
    }
}

/// What an import did. The JSON is the Mac's `ImportResult`; the fields
/// after it are this app's own and stay out of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub workflows_imported: usize,
    pub workflows_updated: usize,
    pub workflows_skipped: usize,
    pub dictionary_imported: usize,
    pub dictionary_skipped: usize,
    pub snippets_imported: usize,
    pub snippets_skipped: usize,
    pub prompt_actions_imported: usize,
    pub prompt_actions_updated: usize,
    pub prompt_actions_skipped: usize,
    pub profiles_imported: usize,
    pub profiles_updated: usize,
    pub profiles_skipped: usize,
    pub hotkeys_applied: usize,
    pub hotkeys_skipped: usize,
    pub plugins_installed: usize,
    pub plugins_skipped: usize,
    pub plugins_registry_fetch_failed: bool,
    pub history_imported: usize,
    pub history_skipped_by_retention: usize,
    pub history_skipped_as_duplicate: usize,
    pub history_skipped_unreadable_destination: usize,
    pub update_channel_applied: bool,
    pub preferences_applied: usize,
    /// Preferences this app does not use, kept for an export.
    #[serde(skip)]
    pub preferences_kept: usize,
    /// The names of the plugins in the file that are not installed.
    #[serde(skip)]
    pub plugins_missing: Vec<String>,
    /// What failed to save, for the user.
    #[serde(skip)]
    pub failures: Vec<String>,
}

/// What an import does to the workflows.
#[derive(Debug, Default)]
pub struct WorkflowChanges {
    /// Existing workflows with their new content.
    pub updated: Vec<Workflow>,
    pub added: Vec<Workflow>,
    pub skipped: usize,
}

/// Matches the workflows of a backup with `existing`, as the Mac does: a
/// workflow with the same content is there already; with `Mode::Replace`,
/// one with the same name is overwritten. Each existing workflow matches
/// at most one of the backup.
pub fn workflow_changes(
    existing: &[Workflow],
    incoming: &[WorkflowEntry],
    mode: Mode,
    now: &str,
    mut new_id: impl FnMut() -> String,
) -> WorkflowChanges {
    let mut changes = WorkflowChanges::default();
    let current: Vec<(&Workflow, Option<WorkflowEntry>)> = existing
        .iter()
        .map(|w| (w, WorkflowEntry::from_workflow(w)))
        .collect();
    let mut matched: HashSet<&str> = HashSet::new();
    for entry in incoming {
        let candidates = || {
            current
                .iter()
                .filter(|(w, _)| !matched.contains(w.id.as_str()))
        };
        let found = candidates()
            .find(|(_, e)| e.as_ref().is_some_and(|e| e.has_same_content(entry)))
            .map(|(w, _)| (*w, true))
            .or_else(|| {
                (mode == Mode::Replace)
                    .then(|| {
                        candidates()
                            .find(|(w, _)| w.name == entry.name)
                            .map(|(w, _)| (*w, false))
                    })
                    .flatten()
            });
        if let Some((workflow, same)) = found {
            matched.insert(workflow.id.as_str());
            let unchanged = same && workflow.is_enabled == entry.is_enabled;
            match entry.applied_to(workflow, now) {
                Some(updated) if mode == Mode::Replace && !unchanged => {
                    changes.updated.push(updated);
                }
                _ => changes.skipped += 1,
            }
            continue;
        }
        match entry.to_new_workflow(new_id(), now) {
            Some(workflow) => changes.added.push(workflow),
            None => changes.skipped += 1,
        }
    }
    changes
}

/// What an import adds to History.
#[derive(Debug, Default)]
pub struct HistoryChanges {
    pub added: Vec<Record>,
    pub skipped_by_retention: usize,
    pub skipped_as_duplicate: usize,
}

/// The entries of a backup History does not have, as the Mac finds them:
/// none older than History keeps them (`cutoff`), and none whose texts and
/// app are there already in the same second. Each existing entry covers
/// one of the backup.
pub fn history_changes(
    existing: &[Record],
    incoming: &[HistoryEntry],
    cutoff: Option<Timestamp>,
) -> HistoryChanges {
    type Key<'a> = (&'a str, &'a str, Option<&'a str>, i64);
    let mut unmatched: HashMap<Key<'_>, usize> = HashMap::new();
    for record in existing {
        let key = (
            record.raw_text.as_str(),
            record.final_text.as_str(),
            record.app_bundle_identifier.as_deref(),
            record.timestamp.seconds(),
        );
        *unmatched.entry(key).or_default() += 1;
    }
    let mut changes = HistoryChanges::default();
    for entry in incoming {
        if cutoff.is_some_and(|cutoff| entry.timestamp.0 < cutoff) {
            changes.skipped_by_retention += 1;
            continue;
        }
        let key = (
            entry.raw_text.as_str(),
            entry.final_text.as_str(),
            entry.app_bundle_identifier.as_deref(),
            entry.timestamp.0.seconds(),
        );
        if let Some(count) = unmatched.get_mut(&key)
            && *count > 0
        {
            *count -= 1;
            changes.skipped_as_duplicate += 1;
            continue;
        }
        if let Some(record) = entry.to_record() {
            changes.added.push(record);
        }
    }
    changes
}

/// The start of what History keeps, for `history_changes`.
pub fn retention_cutoff(retention: history::Retention, now: Timestamp) -> Option<Timestamp> {
    match retention {
        history::Retention::Unlimited => None,
        history::Retention::Days(days) => {
            Some(Timestamp(now.0 - i64::from(days) * 24 * 60 * 60 * 1000))
        }
    }
}

/// What an import changes in the settings.
#[derive(Debug, Default, PartialEq)]
pub struct PreferenceChanges {
    pub values: Vec<(&'static str, Value)>,
    /// Preferences this app uses.
    pub applied: usize,
    /// Preferences it does not use, kept for an export.
    pub kept: usize,
}

/// The settings to write for the preferences of a backup, checked as the
/// Mac checks them. `sound_available` says whether a sound exists here.
/// The terminals of the backup are added to those of `settings`, as a
/// Mac's bundle identifiers do nothing here and the user's own terminals
/// would otherwise be gone.
pub fn preference_changes(
    backup: &Backup,
    settings: &Settings,
    sound_available: impl Fn(&str) -> bool,
) -> PreferenceChanges {
    let preferences = &backup.preferences;
    let mut changes = PreferenceChanges::default();
    let mut set = |key: &'static str, value: Value, used: Use| {
        changes.values.push((key, value));
        match used {
            Use::Applied => changes.applied += 1,
            Use::Kept => changes.kept += 1,
        }
    };
    for (key, _, used) in PREFERENCES {
        let Some(value) = preferences.get(key) else {
            continue;
        };
        let value = match key {
            settings::SOUND_RECORDING_STARTED
            | settings::SOUND_TRANSCRIPTION_SUCCESS
            | settings::SOUND_ERROR => value
                .as_str()
                .filter(|stored| sound_available(stored))
                .map(Value::from),
            "soundFeedbackVolume" => clamped(value, 0.0, 1.0),
            "indicatorTheme" => value
                .as_str()
                .filter(|theme| INDICATOR_THEMES.contains(theme))
                .map(Value::from),
            settings::NUMBER_NORMALIZATION_MINIMUM => integer(value)
                .filter(|minimum| [0, 10, 100].contains(minimum))
                .map(Value::from),
            settings::RECORDER_TRACK_MODE => value
                .as_str()
                .filter(|raw| Tracks::from_raw(raw).is_some())
                .map(Value::from),
            settings::RECORDER_MIC_DUCKING_MODE => value
                .as_str()
                .filter(|raw| EchoHandling::from_raw(raw).is_some())
                .map(Value::from),
            HEDGE_THRESHOLD => value
                .as_f64()
                .filter(|v| (1.0..=15.0).contains(v))
                .map(|_| value.clone()),
            settings::TERMINAL_APPS => {
                let mut apps = settings.strings(settings::TERMINAL_APPS);
                for app in value.as_array().into_iter().flatten() {
                    if let Some(app) = app.as_str()
                        && !apps.iter().any(|a| a == app)
                    {
                        apps.push(app.to_owned());
                    }
                }
                Some(Value::from(apps))
            }
            // Below, from the newer setting or the older flag.
            settings::MICROPHONE_GAIN_MODE
            | settings::MICROPHONE_BOOST_ENABLED
            | settings::MICROPHONE_MANUAL_GAIN_DB
            | settings::CANCELLATION_BEHAVIOR
            | SECOND_ESCAPE => continue,
            _ => Some(value.clone()),
        };
        if let Some(value) = value {
            set(key, value, used);
        }
    }
    let gain_mode = preferences
        .get(settings::MICROPHONE_GAIN_MODE)
        .and_then(Value::as_str)
        .filter(|mode| ["off", "automatic", "manual"].contains(mode))
        .or_else(|| {
            preferences
                .get(settings::MICROPHONE_BOOST_ENABLED)
                .and_then(Value::as_bool)
                .map(|boost| if boost { "automatic" } else { "off" })
        });
    if let Some(mode) = gain_mode {
        changes
            .values
            .push((settings::MICROPHONE_GAIN_MODE, Value::from(mode)));
        changes.values.push((
            settings::MICROPHONE_BOOST_ENABLED,
            Value::from(mode == "automatic"),
        ));
        changes.applied += 1;
    }
    if let Some(gain) = preferences
        .get(settings::MICROPHONE_MANUAL_GAIN_DB)
        .and_then(|gain| clamped(gain, 0.0, 20.0))
    {
        changes
            .values
            .push((settings::MICROPHONE_MANUAL_GAIN_DB, gain));
        changes.applied += 1;
    }
    let cancellation = preferences
        .get(settings::CANCELLATION_BEHAVIOR)
        .and_then(Value::as_str)
        .filter(|b| CANCELLATION_BEHAVIORS.contains(b))
        .or_else(|| {
            preferences
                .get(SECOND_ESCAPE)
                .and_then(Value::as_bool)
                .map(|second| {
                    if second {
                        "doubleEscape"
                    } else {
                        "singleEscape"
                    }
                })
        });
    if let Some(behavior) = cancellation {
        changes
            .values
            .push((settings::CANCELLATION_BEHAVIOR, Value::from(behavior)));
        changes.applied += 1;
    }
    if let Some(channel) = backup
        .update_channel
        .as_deref()
        .filter(|channel| UPDATE_CHANNELS.contains(channel))
    {
        changes.values.push((UPDATE_CHANNEL, Value::from(channel)));
        changes.kept += 1;
    }
    changes
}

/// A number within `low` and `high` as it is written, so that it goes back
/// out the same, and one outside them at the nearer end.
fn clamped(value: &Value, low: f64, high: f64) -> Option<Value> {
    let number = value.as_f64()?;
    Some(if (low..=high).contains(&number) {
        value.clone()
    } else {
        Value::from(number.clamp(low, high))
    })
}

/// Splits the plugins of a backup into those installed here and the names
/// of the others.
pub fn missing_plugins(backup: &Backup, installed: &HashSet<String>) -> (usize, Vec<String>) {
    let mut there = 0;
    let mut missing = Vec::new();
    for plugin in &backup.plugins {
        if installed.contains(&plugin.id) {
            there += 1;
        } else {
            missing.push(if plugin.name.trim().is_empty() {
                plugin.id.clone()
            } else {
                plugin.name.clone()
            });
        }
    }
    (there, missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = include_str!("../tests/fixtures/mac-backup.json");

    fn mac() -> Backup {
        parse(MAC.as_bytes()).expect("the Mac's backup reads")
    }

    fn settings_with(values: Value) -> (Settings, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tw-backup-{}-{}",
            std::process::id(),
            glib_random()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, serde_json::to_vec(&values).unwrap()).unwrap();
        (Settings::load_from(path), dir)
    }

    fn glib_random() -> u32 {
        gtk::glib::random_int()
    }

    /// Swift writes 1.0 as `1`.
    fn as_floats(value: Value) -> Value {
        match value {
            Value::Number(n) => Value::from(n.as_f64().unwrap()),
            Value::Array(items) => Value::Array(items.into_iter().map(as_floats).collect()),
            Value::Object(map) => {
                Value::Object(map.into_iter().map(|(k, v)| (k, as_floats(v))).collect())
            }
            other => other,
        }
    }

    fn workflow(value: Value) -> Workflow {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn reads_the_macs_backup() {
        let backup = mac();
        assert_eq!(backup.schema_version, 1);
        assert_eq!(backup.exported_at.0.iso_seconds(), "2026-12-05T09:30:00Z");
        assert_eq!(backup.workflows.len(), 3);
        assert_eq!(backup.dictionary_entries.len(), 3);
        assert_eq!(backup.snippets.len(), 2);
        assert_eq!(backup.prompt_actions.len(), 1);
        assert_eq!(backup.profiles.len(), 1);
        assert_eq!(Category::Hotkeys.count(&backup), 2);
        assert_eq!(backup.plugins.len(), 2);
        assert_eq!(backup.history.len(), 3);
        assert_eq!(backup.update_channel.as_deref(), Some("release-candidate"));
        // 25 preferences and the update channel.
        assert_eq!(Category::Preferences.count(&backup), 26);
        let usage = backup.history[0].llm_usage.as_ref().unwrap();
        assert_eq!(usage.entries[0].input_tokens, Some(120));
    }

    #[test]
    fn writes_what_it_reads() {
        let backup = mac();
        let again = parse(&to_json(&backup)).unwrap();
        assert_eq!(again, backup);
        // The same keys and values as the Mac wrote, but for the order of
        // the hotkeys' sets and how numbers are written.
        let ours: Value = serde_json::from_slice(&to_json(&backup)).unwrap();
        let theirs: Value = serde_json::from_str(MAC).unwrap();
        assert_eq!(as_floats(ours), as_floats(theirs));
    }

    #[test]
    fn writes_sorted_keys_and_whole_seconds() {
        let text = String::from_utf8(to_json(&mac())).unwrap();
        let top: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("  \"") && !l.starts_with("   "))
            .map(|l| l.trim().split('"').nth(1).unwrap())
            .collect();
        let mut sorted_top = top.clone();
        sorted_top.sort();
        assert_eq!(top, sorted_top);
        assert!(text.contains("\"exportedAt\": \"2026-12-05T09:30:00Z\""));
    }

    #[test]
    fn refuses_what_the_mac_refuses() {
        let mut value: Value = serde_json::from_str(MAC).unwrap();
        let without = |key: &str| {
            let mut v = value.clone();
            v.as_object_mut().unwrap().remove(key);
            serde_json::to_vec(&v).unwrap()
        };
        for key in [
            "schemaVersion",
            "exportedAt",
            "appVersion",
            "workflows",
            "dictionaryEntries",
            "snippets",
            "promptActions",
            "profiles",
            "hotkeys",
            "plugins",
            "history",
            "preferences",
        ] {
            assert!(parse(&without(key)).is_err(), "{key} is required");
        }
        assert!(parse(&without("updateChannel")).is_ok());

        // A dictionary entry without its source, a workflow without the
        // fine-tuning, an unknown template, a preference of the wrong type.
        let broken = |path: &[&str], change: &dyn Fn(&mut Value)| {
            let mut v = value.clone();
            let mut at = &mut v;
            for part in path {
                at = match part.parse::<usize>() {
                    Ok(i) => &mut at[i],
                    Err(_) => &mut at[*part],
                };
            }
            change(at);
            parse(&serde_json::to_vec(&v).unwrap())
        };
        let remove = |key: &'static str| {
            move |v: &mut Value| {
                v.as_object_mut().unwrap().remove(key);
            }
        };
        assert!(broken(&["dictionaryEntries", "0"], &remove("source")).is_err());
        assert!(broken(&["workflows", "0", "behavior"], &remove("fineTuning")).is_err());
        assert!(broken(&["workflows", "0", "output"], &remove("autoEnter")).is_err());
        assert!(broken(&["history", "0"], &remove("pipelineSteps")).is_err());
        assert!(broken(&["workflows", "0"], &|v| v["template"] = "poem".into()).is_err());
        assert!(broken(&["preferences"], &|v| v["preserveClipboard"] = "yes".into()).is_err());
        assert!(
            broken(&["preferences"], &|v| {
                v["dictationRecoveryRetentionDays"] = 7.5.into()
            })
            .is_err()
        );
        // What the Mac reads leniently.
        assert!(broken(&["history", "0"], &|v| v["llmUsage"] = "?".into()).is_ok());
        assert!(broken(&["preferences"], &|v| v["selectedTask"] = Value::Null).is_ok());
        assert!(broken(&["workflows", "0", "trigger"], &remove("hotkeyBehavior")).is_ok());
        assert!(broken(&[], &|v| v["somethingNew"] = 1.into()).is_ok());
        // Fractions of a second.
        value["exportedAt"] = "2026-12-05T09:30:00.250Z".into();
        let backup = parse(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(
            String::from_utf8(to_json(&backup))
                .unwrap()
                .contains("09:30:00Z")
        );
        assert!(matches!(parse(b"[]"), Err(Invalid::Format(_))));
    }

    #[test]
    fn an_export_holds_this_apps_data() {
        let (settings, dir) = settings_with(serde_json::json!({
            "selectedLanguage": "fr",
            "preserveClipboard": false,
            "dictationRecoveryRetentionDays": 30.0,
            "recorderTrackMode": "separate",
            "updateChannel": "daily",
            "autoPaste": true,
        }));
        let workflows = [workflow(serde_json::json!({
            "id": "A", "name": "Mail", "isEnabled": true, "sortOrder": 0,
            "template": "emailReply",
            "trigger": {"kind": "app", "appBundleIdentifiers": ["org.gnome.Evolution"]},
            "behavior": {"settings": {"writingTone": "formal"}, "fineTuning": "",
                         "microphoneBoostOverride": true},
            "output": {"autoEnter": false},
            "createdAt": "2026-12-01T10:00:00.000Z", "updatedAt": "2026-12-01T10:00:00.000Z"
        }))];
        let mut record = Record::new(
            Timestamp(1_764_000_000_123),
            "hi",
            "Hi.",
            "com.typewhisper.parakeet",
        );
        record.duration_seconds = 1.5;
        let backup = build(Sources {
            now: Timestamp(1_765_000_000_999),
            workflows: &workflows,
            dictionary: &[],
            snippets: &[],
            plugins: vec![Plugin {
                id: "com.typewhisper.groq".into(),
                name: "Groq".into(),
                version: "1.0.0".into(),
                was_enabled: true,
            }],
            history: vec![HistoryEntry::from_record(&record)],
            settings: &settings,
        });
        let json: Value = serde_json::from_slice(&to_json(&backup)).unwrap();
        assert_eq!(json["exportedAt"], "2025-12-06T05:46:40Z");
        assert_eq!(
            json["workflows"][0]["behavior"]["microphoneBoostOverride"],
            true
        );
        assert!(json["workflows"][0].get("id").is_none());
        assert_eq!(
            json["workflows"][0]["trigger"]["hotkeyBehavior"],
            "startDictation"
        );
        assert_eq!(json["history"][0]["timestamp"], "2025-11-24T16:00:00Z");
        assert_eq!(json["history"][0]["pipelineSteps"], serde_json::json!([]));
        let preferences = &json["preferences"];
        assert_eq!(preferences["selectedLanguage"], "fr");
        assert_eq!(preferences["dictationRecoveryRetentionDays"], 30);
        assert_eq!(preferences["recorderTrackMode"], "separate");
        // The Mac always writes it; the default asks for a second Escape.
        assert_eq!(preferences["cancellationBehavior"], "doubleEscape");
        assert!(preferences.get("autoPaste").is_none());
        assert_eq!(json["updateChannel"], "daily");
        assert_eq!(json["profiles"], serde_json::json!([]));
        assert_eq!(json["hotkeys"], serde_json::json!({}));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_workflow_the_mac_cannot_read_stays_out() {
        let odd = workflow(serde_json::json!({
            "id": "B", "name": "New", "isEnabled": true, "sortOrder": 0,
            "template": "fromTheFuture", "trigger": {"kind": "global"},
            "behavior": {"settings": {}, "fineTuning": ""}, "output": {"autoEnter": false}
        }));
        assert!(WorkflowEntry::from_workflow(&odd).is_none());
    }

    #[test]
    fn filters_like_the_mac() {
        let backup = mac();
        let only =
            |categories: &[Category]| filtered(&backup, &categories.iter().copied().collect());
        let profiles = only(&[Category::Profiles]);
        // The profile's prompt action comes along.
        assert_eq!(profiles.prompt_actions.len(), 1);
        assert!(profiles.plugins.is_empty());
        let history = only(&[Category::History]);
        assert_eq!(history.history.len(), 3);
        assert!(history.workflows.is_empty());
        assert!(history.update_channel.is_none());
        assert!(history.preferences.is_empty());
        let preferences = only(&[Category::Preferences]);
        assert_eq!(Category::Preferences.count(&preferences), 26);
    }

    fn existing() -> Vec<Workflow> {
        mac()
            .workflows
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                entry
                    .to_new_workflow(format!("W{i}"), "2026-12-01T00:00:00.000Z")
                    .unwrap()
            })
            .collect()
    }

    #[test]
    fn importing_the_same_workflows_adds_nothing() {
        let backup = mac();
        let mut ids = 0;
        let mut new_id = || {
            ids += 1;
            format!("N{ids}")
        };
        let changes = workflow_changes(
            &existing(),
            &backup.workflows,
            Mode::Merge,
            "now",
            &mut new_id,
        );
        assert_eq!(
            (changes.added.len(), changes.updated.len(), changes.skipped),
            (0, 0, 3)
        );
        let changes = workflow_changes(&[], &backup.workflows, Mode::Merge, "now", &mut new_id);
        assert_eq!(changes.added.len(), 3);
        assert_eq!(changes.added[0].id, "N1");
        assert_eq!(
            changes.added[0].behavior.extra["microphoneBoostOverride"],
            true
        );
    }

    #[test]
    fn matches_workflows_by_content_and_in_replace_by_name() {
        let backup = mac();
        let mut there = existing();
        // In another order, with the older Whisper Mode flag written as the
        // gain mode, and disabled.
        there[0].trigger.app_bundle_identifiers.reverse();
        there[0]
            .behavior
            .extra
            .insert("microphoneGainModeRaw".into(), "automatic".into());
        there[0].is_enabled = false;
        // Another template under the same name.
        there[2].template = "summary".into();
        let new_id = || "N".to_owned();
        let merge = workflow_changes(&there, &backup.workflows, Mode::Merge, "now", new_id);
        // The first is the same, the third is new.
        assert_eq!(merge.skipped, 2);
        assert_eq!(merge.added.len(), 1);
        assert_eq!(merge.added[0].name, "Clean Everything");
        let replace = workflow_changes(&there, &backup.workflows, Mode::Replace, "now", new_id);
        // The first is enabled again, the third gets its template back.
        assert_eq!(replace.updated.len(), 2);
        assert_eq!(replace.skipped, 1);
        assert!(replace.added.is_empty());
        assert_eq!(replace.updated[0].id, "W0");
        assert!(replace.updated[0].is_enabled);
        assert_eq!(replace.updated[0].updated_at, "now");
        assert_eq!(replace.updated[1].id, "W2");
        assert_eq!(replace.updated[1].template, "cleanedText");
        assert_eq!(replace.updated[1].created_at, "2026-12-01T00:00:00.000Z");
    }

    #[test]
    fn the_older_auto_enter_flag_is_the_same_as_its_mode() {
        let backup = mac();
        let mut entry = backup.workflows[1].clone();
        assert!(entry.has_same_content(&backup.workflows[1]));
        entry.output.auto_enter_mode_raw = Some("always".into());
        assert!(entry.has_same_content(&backup.workflows[1]));
        entry.output.auto_enter_mode_raw = Some("never".into());
        assert!(!entry.has_same_content(&backup.workflows[1]));
    }

    #[test]
    fn a_workflows_own_shortcut_and_enter_mode_go_through_a_backup() {
        let (settings, dir) = settings_with(serde_json::json!({}));
        let with_shortcut = |id: &str, shortcut: bool| {
            workflow(serde_json::json!({
                "id": id, "name": "Chat", "isEnabled": true, "sortOrder": 0,
                "template": "cleanedText",
                "trigger": {"kind": "hotkey", "linuxShortcut": shortcut},
                "behavior": {"settings": {}, "fineTuning": ""},
                "output": {"autoEnter": false, "autoEnterModeRaw": "spokenCommand"},
                "createdAt": "2026-12-01T10:00:00.000Z", "updatedAt": "2026-12-01T10:00:00.000Z"
            }))
        };
        let workflows = [with_shortcut("A", true), with_shortcut("B", false)];
        let exported = build(Sources {
            now: Timestamp(1_765_000_000_000),
            workflows: &workflows,
            dictionary: &[],
            snippets: &[],
            plugins: Vec::new(),
            history: Vec::new(),
            settings: &settings,
        });
        let bytes = to_json(&exported);
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["workflows"][0]["trigger"]["linuxShortcut"], true);
        // Without a shortcut the trigger is the Mac's, field for field.
        assert!(
            json["workflows"][1]["trigger"]
                .get("linuxShortcut")
                .is_none()
        );
        let output = &json["workflows"][0]["output"];
        assert_eq!(output["autoEnterModeRaw"], "spokenCommand");
        assert_eq!(output["autoEnter"], false);

        let backup = parse(&bytes).unwrap();
        let only_first = &backup.workflows[..1];
        let added = workflow_changes(&[], only_first, Mode::Merge, "now", || "N".into()).added;
        assert!(added[0].trigger.linux_shortcut);
        assert!(added[0].trigger.starts_dictation_by_shortcut());
        assert_eq!(
            added[0].output.auto_enter_mode(),
            tw_workflows::AutoEnter::SpokenCommand
        );
        // The shortcut counts as content, as the Mac's hotkeys do: Replace
        // turns it on again, Merge adds the workflow that has it.
        let without = [with_shortcut("W", false)];
        let replace = workflow_changes(&without, only_first, Mode::Replace, "now", || "N".into());
        assert_eq!(replace.updated.len(), 1);
        assert!(replace.updated[0].trigger.linux_shortcut);
        let merge = workflow_changes(&without, only_first, Mode::Merge, "now", || "N".into());
        assert_eq!(merge.added.len(), 1);
        let same = workflow_changes(&workflows, only_first, Mode::Replace, "now", || "N".into());
        assert_eq!((same.updated.len(), same.skipped), (0, 1));
        // A Mac's file has none.
        assert!(mac().workflows.iter().all(|w| !w.trigger.linux_shortcut));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_recovered_dictation_goes_to_a_backup_as_the_mac_writes_it() {
        let mut record = Record::new(
            Timestamp::parse("2026-12-08T09:30:00Z").unwrap(),
            "five dollars",
            "$5",
            "com.typewhisper.parakeet",
        );
        record.app_name = Some("Dictation Recovery".into());
        record.app_bundle_identifier = Some("com.typewhisper.TypeWhisper".into());
        record.duration_seconds = 3.0;
        record.extra.insert(
            "pipelineSteps".into(),
            serde_json::json!(["Recovered recording"]),
        );
        let entry = HistoryEntry::from_record(&record);
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["rawText"], "five dollars");
        assert_eq!(json["finalText"], "$5");
        assert_eq!(json["appBundleIdentifier"], "com.typewhisper.TypeWhisper");
        assert_eq!(
            json["pipelineSteps"],
            serde_json::json!(["Recovered recording"])
        );
        let back = entry.to_record().unwrap();
        assert_eq!(back.extra, record.extra);
        assert!(back.was_post_processed());
    }

    #[test]
    fn skips_history_that_is_there_or_too_old() {
        let backup = mac();
        let mut there = backup.history[0].to_record().unwrap();
        // The same second, a different millisecond.
        there.timestamp = Timestamp(there.timestamp.0 + 400);
        let cutoff = Timestamp::parse("2025-01-01T00:00:00Z");
        let changes = history_changes(&[there], &backup.history, cutoff);
        assert_eq!(changes.skipped_as_duplicate, 1);
        assert_eq!(changes.skipped_by_retention, 1);
        assert_eq!(changes.added.len(), 1);
        let added = &changes.added[0];
        assert_eq!(added.app_name.as_deref(), Some("Safari"));
        assert_eq!(added.extra["appURL"], "https://docs.example.com/page");
        assert!(added.extra.get("pipelineSteps").is_none());
        // Kept fields go back into an export.
        let entry = HistoryEntry::from_record(added);
        assert_eq!(entry, backup.history[1]);
        let first = HistoryEntry::from_record(&backup.history[0].to_record().unwrap());
        assert_eq!(first, backup.history[0]);
        // An empty text is refused, as on the Mac.
        let mut empty = backup.history[1].clone();
        empty.final_text = "\0".into();
        assert!(history_changes(&[], &[empty], None).added.is_empty());
    }

    #[test]
    fn applies_the_preferences_this_app_uses() {
        let (settings, dir) = settings_with(serde_json::json!({
            "terminalAppBundleIdentifiers": ["org.example.Term"],
        }));
        let backup = mac();
        let changes = preference_changes(&backup, &settings, |s| {
            s == "bundled:recording_start" || s == "none"
        });
        let get = |key: &str| {
            changes
                .values
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
        };
        assert_eq!(get("selectedLanguage"), Some("de".into()));
        assert_eq!(
            get("soundRecordingStarted"),
            Some("bundled:recording_start".into())
        );
        // A Mac's system sound is not here.
        assert_eq!(get("soundError"), None);
        assert_eq!(get("soundTranscriptionSuccess"), Some("none".into()));
        // Not a theme of the Mac.
        assert_eq!(get("indicatorTheme"), None);
        assert_eq!(
            get("terminalAppBundleIdentifiers"),
            Some(serde_json::json!([
                "org.example.Term",
                "com.googlecode.iterm2"
            ]))
        );
        // The gain mode wins over the older flag.
        assert_eq!(get("microphoneGainMode"), Some("manual".into()));
        assert_eq!(get("microphoneBoostEnabled"), Some(false.into()));
        assert_eq!(get("microphoneManualGainDB"), Some(9.into()));
        assert_eq!(get("cancellationBehavior"), Some("singleEscape".into()));
        assert_eq!(
            get("dictationRecoveryHedgeThresholdSeconds"),
            Some(4.into())
        );
        assert_eq!(get("updateChannel"), Some("release-candidate".into()));
        // selectedLanguage, selectedTask, audio ducking (2), sound feedback,
        // two sounds, preserveClipboard, terminals, numbers (2), media pause,
        // quiet clips, gain mode, gain, cancellation, recovery retention,
        // the Recorder's tracks.
        assert_eq!(get("recorderTrackMode"), Some("separate".into()));
        assert_eq!(changes.applied, 18);
        // showMenuBarIcon, volume, hedge threshold, the Recorder's format,
        // the update channel.
        assert_eq!(changes.kept, 5);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_the_older_flags() {
        let (settings, dir) = settings_with(serde_json::json!({}));
        let mut backup = mac();
        let mut map = Map::new();
        map.insert("microphoneBoostEnabled".into(), true.into());
        map.insert("requireSecondEscapeToCancelRecording".into(), true.into());
        map.insert(
            "transcriptionNumberNormalizationMinimumValue".into(),
            5.into(),
        );
        backup.preferences = Preferences(map);
        backup.update_channel = Some("nightly".into());
        let changes = preference_changes(&backup, &settings, |_| true);
        assert_eq!(
            changes.values,
            vec![
                ("microphoneGainMode", "automatic".into()),
                ("microphoneBoostEnabled", true.into()),
                ("cancellationBehavior", "doubleEscape".into()),
            ]
        );
        assert_eq!((changes.applied, changes.kept), (2, 0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn names_missing_plugins() {
        let installed: HashSet<String> = ["com.typewhisper.deepgram".to_owned()].into();
        assert_eq!(
            missing_plugins(&mac(), &installed),
            (1, vec!["Community Plugin".to_owned()])
        );
    }

    #[test]
    fn the_result_is_the_macs() {
        let outcome = Outcome {
            workflows_imported: 2,
            preferences_kept: 3,
            plugins_missing: vec!["X".into()],
            ..Outcome::default()
        };
        let json = serde_json::to_value(&outcome).unwrap();
        assert_eq!(json["workflowsImported"], 2);
        assert_eq!(json["pluginsRegistryFetchFailed"], false);
        assert_eq!(json.as_object().unwrap().len(), 24);
    }
}
