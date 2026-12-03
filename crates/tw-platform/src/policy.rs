//! Settings an administrator manages, from `/etc/typewhisper/policy.json`.
//!
//! The keys, their values and their precedence are those of the managed
//! settings of the macOS app (configuration profiles) and of the Windows app
//! (`HKLM\SOFTWARE\Policies\TypeWhisper`), so one set of decisions applies to
//! every platform. Keys at the top level of the file are enforced: users
//! cannot change them. Keys in the `Recommended` object are defaults that
//! apply until the user makes a choice of their own. Precedence is the
//! enforced value, then the user's choice, then the recommendation, then the
//! app's default. The app never writes the file and never saves an effective
//! value over the user's own, so removing a value brings the user's back.
//!
//! An invalid enforced value blocks its setting until it is corrected; it
//! never relaxes anything. A file that cannot be read, or is not a JSON
//! object, blocks every managed setting. Invalid recommendations are only
//! reported. Findings name keys, never values.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value as Json};

/// Where administrators put the file.
pub const PATH: &str = "/etc/typewhisper/policy.json";
/// The same file inside Flatpak, once the administrator shares the host's
/// `/etc` with the app (`flatpak override --system --filesystem=host-etc:ro`).
/// Flatpak shares no single folder in `/etc`.
pub const FLATPAK_PATH: &str = "/run/host/etc/typewhisper/policy.json";

/// The file this installation reads.
pub fn path() -> PathBuf {
    PathBuf::from(if crate::autostart::sandboxed() {
        FLATPAK_PATH
    } else {
        PATH
    })
}

/// The object that holds recommendations instead of enforced values.
pub const RECOMMENDED: &str = "Recommended";

pub const TRANSCRIPTION_PROVIDER_ID: &str = "TranscriptionProviderId";
pub const TRANSCRIPTION_MODEL_ID: &str = "TranscriptionModelId";
pub const LLM_PROVIDER_ID: &str = "LlmProviderId";
pub const LLM_MODEL_ID: &str = "LlmModelId";
pub const ALLOWED_TRANSCRIPTION_PROVIDERS: &str = "AllowedTranscriptionProviders";
pub const ALLOWED_LLM_PROVIDERS: &str = "AllowedLlmProviders";
pub const ALLOWED_PLUGINS: &str = "AllowedPlugins";
pub const ALLOW_CLOUD_TRANSCRIPTION: &str = "AllowCloudTranscription";
pub const ALLOW_CLOUD_TEXT_PROCESSING: &str = "AllowCloudTextProcessing";
pub const ALLOW_PLUGIN_DOWNLOADS: &str = "AllowPluginDownloads";
pub const ALLOW_MODEL_DOWNLOADS: &str = "AllowModelDownloads";
/// 0 = External, 1 = CheckOnly, 2 = UserInitiated.
pub const UPDATE_MODE: &str = "UpdateMode";
/// 0 = Stable, 1 = Daily, 2 = Release Candidate.
pub const UPDATE_CHANNEL: &str = "UpdateChannel";
pub const ALLOWED_UPDATE_CHANNELS: &str = "AllowedUpdateChannels";
pub const LAUNCH_AT_LOGIN: &str = "LaunchAtLogin";
pub const SKIP_ONBOARDING_WHEN_READY: &str = "SkipOnboardingWhenReady";
pub const SUPPRESS_OPTIONAL_PROMPTS: &str = "SuppressOptionalPrompts";
pub const ALLOW_HISTORY_ASK: &str = "AllowHistoryAsk";
pub const ALLOW_API_KEY_SYNC: &str = "AllowAPIKeySync";
pub const MANAGED_LICENSE_KEY: &str = "ManagedLicenseKey";

/// The longest text value after trimming.
pub const MAX_TEXT: usize = 1024;
/// The most entries a list may hold.
pub const MAX_LIST: usize = 256;

/// The shape of a key's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Boolean,
    /// A whole number from 0 to the maximum.
    Enumeration(i64),
    /// A trimmed, nonempty text without control characters.
    Text,
    /// A list of such texts. An empty list denies everything.
    List,
}

/// What the Linux app does with a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnLinux {
    Applies,
    /// It governs a feature the Linux app does not have yet.
    NotYet,
    /// It governs something that works differently here, such as updates,
    /// which come from the package manager or Flatpak.
    Never,
}

/// One supported key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Definition {
    /// The exact, case-sensitive key.
    pub name: &'static str,
    pub kind: Kind,
    /// Whether it may be recommended. Restrictions may not.
    pub recommendable: bool,
    /// A key that must be set at the same scope.
    pub paired_with: Option<&'static str>,
    /// Never shown, logged or exported.
    pub sensitive: bool,
    pub on_linux: OnLinux,
}

const fn key(name: &'static str, kind: Kind, on_linux: OnLinux) -> Definition {
    Definition {
        name,
        kind,
        recommendable: false,
        paired_with: None,
        sensitive: false,
        on_linux,
    }
}

const fn recommendable(definition: Definition) -> Definition {
    Definition {
        recommendable: true,
        ..definition
    }
}

const fn paired(definition: Definition, partner: &'static str) -> Definition {
    Definition {
        paired_with: Some(partner),
        ..definition
    }
}

/// Every key, in the order of the macOS documentation.
pub const DEFINITIONS: &[Definition] = &[
    paired(
        recommendable(key(TRANSCRIPTION_PROVIDER_ID, Kind::Text, OnLinux::Applies)),
        TRANSCRIPTION_MODEL_ID,
    ),
    paired(
        recommendable(key(TRANSCRIPTION_MODEL_ID, Kind::Text, OnLinux::Applies)),
        TRANSCRIPTION_PROVIDER_ID,
    ),
    paired(
        recommendable(key(LLM_PROVIDER_ID, Kind::Text, OnLinux::NotYet)),
        LLM_MODEL_ID,
    ),
    paired(
        recommendable(key(LLM_MODEL_ID, Kind::Text, OnLinux::NotYet)),
        LLM_PROVIDER_ID,
    ),
    key(
        ALLOWED_TRANSCRIPTION_PROVIDERS,
        Kind::List,
        OnLinux::Applies,
    ),
    key(ALLOWED_LLM_PROVIDERS, Kind::List, OnLinux::NotYet),
    key(ALLOWED_PLUGINS, Kind::List, OnLinux::Applies),
    key(ALLOW_CLOUD_TRANSCRIPTION, Kind::Boolean, OnLinux::Applies),
    // Linux processes no text yet, but a cloud plugin that only does so is refused.
    key(ALLOW_CLOUD_TEXT_PROCESSING, Kind::Boolean, OnLinux::Applies),
    key(ALLOW_PLUGIN_DOWNLOADS, Kind::Boolean, OnLinux::Applies),
    key(ALLOW_MODEL_DOWNLOADS, Kind::Boolean, OnLinux::Applies),
    key(UPDATE_MODE, Kind::Enumeration(2), OnLinux::Never),
    recommendable(key(UPDATE_CHANNEL, Kind::Enumeration(2), OnLinux::Never)),
    key(ALLOWED_UPDATE_CHANNELS, Kind::List, OnLinux::Never),
    recommendable(key(LAUNCH_AT_LOGIN, Kind::Boolean, OnLinux::Applies)),
    key(SKIP_ONBOARDING_WHEN_READY, Kind::Boolean, OnLinux::NotYet),
    recommendable(key(
        SUPPRESS_OPTIONAL_PROMPTS,
        Kind::Boolean,
        OnLinux::NotYet,
    )),
    key(ALLOW_HISTORY_ASK, Kind::Boolean, OnLinux::Never),
    key(ALLOW_API_KEY_SYNC, Kind::Boolean, OnLinux::NotYet),
    Definition {
        sensitive: true,
        ..key(MANAGED_LICENSE_KEY, Kind::Text, OnLinux::Never)
    },
];

/// The definition of a key, by its exact name.
pub fn definition(name: &str) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|d| d.name == name)
}

/// The key that differs from `name` only in letter case, for the findings.
fn case_match(name: &str) -> Option<&'static str> {
    DEFINITIONS
        .iter()
        .map(|d| d.name)
        .chain([RECOMMENDED])
        .find(|known| *known != name && known.eq_ignore_ascii_case(name))
}

/// Keys that carry no setting: `_` starts a comment, as JSON has none, and
/// `Payload` keys come with a macOS profile.
fn is_metadata(name: &str) -> bool {
    name.starts_with('_') || name.starts_with("Payload")
}

/// A validated value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Boolean(bool),
    Enumeration(i64),
    Text(String),
    List(Vec<String>),
}

impl Value {
    pub fn boolean(&self) -> Option<bool> {
        match self {
            Value::Boolean(value) => Some(*value),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn list(&self) -> Option<&[String]> {
        match self {
            Value::List(items) => Some(items),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// No file, or nothing in it that applies.
    Absent,
    /// The file holds at least one key.
    Present,
    /// The file is there but could not be read or is not a JSON object.
    /// Everything managed waits until it can be read.
    Unreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Enforced,
    Recommended,
}

/// A finding about the file, in technical English for administrators, as on
/// macOS. It names keys, never values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub key: Option<String>,
    pub message: String,
}

impl Issue {
    fn new(key: Option<&str>, message: String) -> Self {
        Self {
            key: key.map(str::to_owned),
            message,
        }
    }
}

/// The managed settings at one point in time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub status: Status,
    /// Valid enforced values by key.
    pub enforced: BTreeMap<String, Value>,
    /// Valid recommended values by key.
    pub recommended: BTreeMap<String, Value>,
    /// Keys whose enforced value is there but invalid. Their settings stay
    /// blocked.
    pub invalid_enforced: BTreeSet<String>,
    pub issues: Vec<Issue>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            status: Status::Absent,
            enforced: BTreeMap::new(),
            recommended: BTreeMap::new(),
            invalid_enforced: BTreeSet::new(),
            issues: Vec::new(),
        }
    }
}

impl Snapshot {
    /// Whether anything applies, invalid enforced values included.
    pub fn is_managed(&self) -> bool {
        !self.enforced.is_empty()
            || !self.recommended.is_empty()
            || !self.invalid_enforced.is_empty()
    }

    pub fn enforced(&self, key: &str) -> Option<&Value> {
        self.enforced.get(key)
    }

    pub fn recommended(&self, key: &str) -> Option<&Value> {
        self.recommended.get(key)
    }

    /// Whether the setting behind a key must stay blocked: the file cannot
    /// be read, or its enforced value is invalid.
    pub fn is_blocked(&self, key: &str) -> bool {
        self.status == Status::Unreadable || self.invalid_enforced.contains(key)
    }

    /// An unreadable file keeps the values read before it, as on macOS and
    /// Windows; they stay blocked all the same.
    pub fn retaining(mut self, previous: &Snapshot) -> Self {
        if self.status == Status::Unreadable {
            self.enforced = previous.enforced.clone();
            self.recommended = previous.recommended.clone();
            self.invalid_enforced = previous.invalid_enforced.clone();
        }
        self
    }
}

/// What a read of the file found.
#[derive(Debug, PartialEq)]
pub enum Reading {
    Missing,
    /// Why it could not be read, without its content.
    Unreadable(String),
    /// The user can change the file or its folder, so it is no
    /// administrator's.
    UserWritable,
    Object(Map<String, Json>),
}

/// Reads the file.
pub fn read(path: &Path) -> Reading {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Reading::Missing,
        Err(error) => return Reading::Unreadable(error.kind().to_string()),
    };
    if user_can_change(path) {
        return Reading::UserWritable;
    }
    match serde_json::from_str::<Json>(&text) {
        Ok(Json::Object(object)) => Reading::Object(object),
        Ok(_) => Reading::Unreadable("the file is not a JSON object".to_owned()),
        Err(error) => Reading::Unreadable(format!(
            "invalid JSON at line {}, column {}",
            error.line(),
            error.column()
        )),
    }
}

/// Reads and validates the file this installation uses.
pub fn load() -> Snapshot {
    validate(read(&path()))
}

/// Whether the user who runs the app may write the file or replace it. Only
/// the rights count, not the owner: Flatpak shows the host's files as owned
/// by nobody. root may write anywhere, and an app run as root has no user to
/// keep the settings from.
fn user_can_change(path: &Path) -> bool {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return false;
    }
    let writable = |path: &Path| {
        use std::os::unix::ffi::OsStrExt;
        let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: the path is a valid C string for the call.
        unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
    };
    writable(path) || path.parent().is_some_and(writable)
}

/// Turns a read into a snapshot.
pub fn validate(reading: Reading) -> Snapshot {
    let object = match reading {
        Reading::Missing => return Snapshot::default(),
        Reading::Unreadable(error) => {
            return Snapshot {
                status: Status::Unreadable,
                issues: vec![Issue::new(
                    None,
                    format!("The managed settings could not be read ({error})."),
                )],
                ..Snapshot::default()
            };
        }
        Reading::UserWritable => {
            return Snapshot {
                issues: vec![Issue::new(
                    None,
                    "The policy file can be changed by this user, so its settings are ignored."
                        .to_owned(),
                )],
                ..Snapshot::default()
            };
        }
        Reading::Object(object) => object,
    };
    let mut issues = Vec::new();
    let mut root: Map<String, Json> = object
        .into_iter()
        .filter(|(name, _)| !is_metadata(name))
        .collect();
    let recommended_raw = root.remove(RECOMMENDED);
    let present = !root.is_empty() || recommended_raw.is_some();

    let mut enforced = BTreeMap::new();
    let mut invalid_enforced = BTreeSet::new();
    validate_scope(
        &root,
        Scope::Enforced,
        &mut enforced,
        &mut invalid_enforced,
        &mut issues,
    );

    let mut recommended = BTreeMap::new();
    match recommended_raw {
        None => {}
        Some(Json::Object(entries)) => {
            let entries = entries
                .into_iter()
                .filter(|(name, _)| !is_metadata(name))
                .collect();
            let mut invalid = BTreeSet::new();
            validate_scope(
                &entries,
                Scope::Recommended,
                &mut recommended,
                &mut invalid,
                &mut issues,
            );
        }
        Some(_) => issues.push(Issue::new(
            Some(RECOMMENDED),
            format!("{RECOMMENDED} must be an object; the recommendations are ignored."),
        )),
    }

    Snapshot {
        status: if present {
            Status::Present
        } else {
            Status::Absent
        },
        enforced,
        recommended,
        invalid_enforced,
        issues,
    }
}

fn validate_scope(
    section: &Map<String, Json>,
    scope: Scope,
    values: &mut BTreeMap<String, Value>,
    invalid: &mut BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    for definition in DEFINITIONS {
        let name = definition.name;
        let Some(raw) = section.get(name) else {
            continue;
        };
        if scope == Scope::Recommended && !definition.recommendable {
            issues.push(Issue::new(
                Some(name),
                format!("{name} can only be enforced, not recommended; it is ignored."),
            ));
            continue;
        }
        match validate_value(raw, definition.kind) {
            Ok(value) => {
                values.insert(name.to_owned(), value);
            }
            Err(problem) => {
                invalid.insert(name.to_owned());
                issues.push(Issue::new(Some(name), format!("{name} {problem}.")));
            }
        }
    }
    validate_pairs(values, invalid, issues);
    let mut unknown: Vec<&String> = section.keys().collect();
    unknown.sort();
    for name in unknown {
        if definition(name).is_some() {
            continue;
        }
        let message = match case_match(name) {
            Some(known) => format!(
                "{name} is not a TypeWhisper managed setting; keys are case-sensitive (did you mean {known}?)."
            ),
            None => {
                format!("{name} is not a TypeWhisper managed setting and is not applied as one.")
            }
        };
        issues.push(Issue::new(Some(name), message));
    }
}

/// Both keys of a pair must be valid at the same scope; otherwise neither
/// applies there, and an enforced pair blocks its setting.
fn validate_pairs(
    values: &mut BTreeMap<String, Value>,
    invalid: &mut BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    for definition in DEFINITIONS {
        let Some(partner) = definition.paired_with else {
            continue;
        };
        let first = definition.name;
        // Each pair once.
        if first > partner {
            continue;
        }
        let first_valid = values.contains_key(first);
        let partner_valid = values.contains_key(partner);
        if first_valid && partner_valid {
            continue;
        }
        let any_invalid = invalid.contains(first) || invalid.contains(partner);
        if !first_valid && !partner_valid && !any_invalid {
            continue;
        }
        // An invalid key has its own finding; only a missing one is reported.
        if !any_invalid {
            let missing = if first_valid { partner } else { first };
            issues.push(Issue::new(
                Some(missing),
                format!(
                    "{first} and {partner} must both be set at the same scope; the pair is ignored."
                ),
            ));
        }
        values.remove(first);
        values.remove(partner);
        invalid.insert(first.to_owned());
        invalid.insert(partner.to_owned());
    }
}

fn validate_value(raw: &Json, kind: Kind) -> Result<Value, String> {
    match kind {
        Kind::Boolean => raw
            .as_bool()
            .map(Value::Boolean)
            .ok_or_else(|| "must be a Boolean (true or false)".to_owned()),
        Kind::Enumeration(max) => raw
            .as_i64()
            .filter(|value| (0..=max).contains(value))
            .map(Value::Enumeration)
            .ok_or_else(|| format!("must be a whole number from 0 to {max}")),
        Kind::Text => {
            let text = raw.as_str().ok_or_else(|| "must be a string".to_owned())?;
            validate_text(text).map(Value::Text)
        }
        Kind::List => {
            let entries = raw
                .as_array()
                .ok_or_else(|| "must be an array of strings".to_owned())?;
            let mut items: Vec<String> = Vec::new();
            for entry in entries {
                let text = entry
                    .as_str()
                    .ok_or_else(|| "must contain only strings".to_owned())?;
                let item = validate_text(text).map_err(|_| {
                    "contains an entry that is empty, too long or has control characters".to_owned()
                })?;
                if !items.contains(&item) {
                    items.push(item);
                }
            }
            if items.len() > MAX_LIST {
                return Err(format!("must not exceed {MAX_LIST} entries"));
            }
            Ok(Value::List(items))
        }
    }
}

fn validate_text(raw: &str) -> Result<String, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("must not be empty".to_owned());
    }
    if text.chars().count() > MAX_TEXT {
        return Err(format!("must not exceed {MAX_TEXT} characters"));
    }
    if text.chars().any(char::is_control) {
        return Err("must not contain control characters".to_owned());
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot(value: Json) -> Snapshot {
        let Json::Object(object) = value else {
            panic!("not an object");
        };
        validate(Reading::Object(object))
    }

    fn messages(snapshot: &Snapshot) -> Vec<&str> {
        snapshot.issues.iter().map(|i| i.message.as_str()).collect()
    }

    #[test]
    fn top_level_keys_are_enforced_and_recommended_ones_are_defaults() {
        let s = snapshot(json!({
            "AllowCloudTranscription": false,
            "AllowedPlugins": ["com.typewhisper.parakeet", "com.typewhisper.parakeet"],
            "Recommended": {"LaunchAtLogin": true},
        }));
        assert_eq!(s.status, Status::Present);
        assert_eq!(
            s.enforced(ALLOW_CLOUD_TRANSCRIPTION),
            Some(&Value::Boolean(false))
        );
        // Duplicates count once.
        assert_eq!(
            s.enforced(ALLOWED_PLUGINS),
            Some(&Value::List(vec!["com.typewhisper.parakeet".to_owned()]))
        );
        assert_eq!(s.recommended(LAUNCH_AT_LOGIN), Some(&Value::Boolean(true)));
        assert!(s.enforced(LAUNCH_AT_LOGIN).is_none());
        assert!(s.issues.is_empty());
        assert!(s.is_managed());
        assert!(!s.is_blocked(ALLOW_CLOUD_TRANSCRIPTION));
    }

    #[test]
    fn an_invalid_enforced_value_blocks_its_setting() {
        let s = snapshot(json!({"AllowModelDownloads": 0, "UpdateMode": 1.0}));
        assert!(s.is_blocked(ALLOW_MODEL_DOWNLOADS));
        assert!(s.is_blocked(UPDATE_MODE));
        assert!(!s.is_blocked(ALLOW_PLUGIN_DOWNLOADS));
        assert!(s.enforced.is_empty());
        assert!(s.is_managed());
        assert_eq!(
            messages(&s),
            [
                "AllowModelDownloads must be a Boolean (true or false).",
                "UpdateMode must be a whole number from 0 to 2."
            ]
        );
    }

    #[test]
    fn checks_ranges_texts_and_lists() {
        let s = snapshot(json!({
            "UpdateChannel": 3,
            "TranscriptionProviderId": "  ",
            "TranscriptionModelId": "x",
            "AllowedLlmProviders": ["a", 1],
            "AllowedTranscriptionProviders": [],
            "UpdateMode": 2,
        }));
        assert!(s.is_blocked(UPDATE_CHANNEL));
        assert!(s.is_blocked(ALLOWED_LLM_PROVIDERS));
        // An empty list is valid and denies everything.
        assert_eq!(
            s.enforced(ALLOWED_TRANSCRIPTION_PROVIDERS),
            Some(&Value::List(Vec::new()))
        );
        assert_eq!(s.enforced(UPDATE_MODE), Some(&Value::Enumeration(2)));
        // The empty provider blocks the pair, and its partner with it.
        assert!(s.is_blocked(TRANSCRIPTION_PROVIDER_ID));
        assert!(s.is_blocked(TRANSCRIPTION_MODEL_ID));
        assert!(s.enforced(TRANSCRIPTION_MODEL_ID).is_none());
        let long = "a".repeat(MAX_TEXT + 1);
        let s = snapshot(json!({"ManagedLicenseKey": long, "LlmProviderId": "a\u{7}"}));
        assert!(s.is_blocked(MANAGED_LICENSE_KEY));
        assert!(s.is_blocked(LLM_PROVIDER_ID));
        // Text is trimmed.
        let s = snapshot(json!({"TranscriptionProviderId": " p ", "TranscriptionModelId": "m"}));
        assert_eq!(
            s.enforced(TRANSCRIPTION_PROVIDER_ID),
            Some(&Value::Text("p".to_owned()))
        );
    }

    #[test]
    fn a_pair_needs_both_keys_at_the_same_scope() {
        let s = snapshot(json!({
            "TranscriptionProviderId": "com.typewhisper.parakeet",
            "Recommended": {"TranscriptionModelId": "parakeet-tdt-0.6b-v3"},
        }));
        assert!(s.enforced.is_empty());
        assert!(s.recommended.is_empty());
        assert!(s.is_blocked(TRANSCRIPTION_PROVIDER_ID));
        assert!(s.is_blocked(TRANSCRIPTION_MODEL_ID));
        assert_eq!(
            messages(&s),
            [
                "TranscriptionModelId and TranscriptionProviderId must both be set at the same scope; the pair is ignored.",
                "TranscriptionModelId and TranscriptionProviderId must both be set at the same scope; the pair is ignored."
            ]
        );
    }

    #[test]
    fn restrictions_cannot_be_recommended() {
        let s =
            snapshot(json!({"Recommended": {"AllowPluginDownloads": false, "UpdateChannel": 1}}));
        assert!(s.recommended(ALLOW_PLUGIN_DOWNLOADS).is_none());
        assert_eq!(s.recommended(UPDATE_CHANNEL), Some(&Value::Enumeration(1)));
        assert!(!s.is_blocked(ALLOW_PLUGIN_DOWNLOADS));
        assert_eq!(
            messages(&s),
            ["AllowPluginDownloads can only be enforced, not recommended; it is ignored."]
        );
    }

    #[test]
    fn an_invalid_recommendation_is_only_reported() {
        let s = snapshot(json!({"Recommended": {"LaunchAtLogin": "yes"}}));
        assert!(s.recommended.is_empty());
        assert!(!s.is_blocked(LAUNCH_AT_LOGIN));
        assert!(!s.is_managed());
        assert_eq!(s.issues.len(), 1);
        let s = snapshot(json!({"Recommended": ["LaunchAtLogin"]}));
        assert_eq!(
            messages(&s),
            ["Recommended must be an object; the recommendations are ignored."]
        );
    }

    #[test]
    fn reports_unknown_keys_and_wrong_letter_case() {
        let s = snapshot(json!({
            "allowCloudTranscription": false,
            "Colour": "blue",
            "_comment": "Managed by IT",
            "PayloadUUID": "x",
            "Recommended": {"launchAtLogin": true, "_note": 1},
        }));
        assert!(!s.is_managed());
        assert_eq!(
            messages(&s),
            [
                "Colour is not a TypeWhisper managed setting and is not applied as one.",
                "allowCloudTranscription is not a TypeWhisper managed setting; keys are case-sensitive (did you mean AllowCloudTranscription?).",
                "launchAtLogin is not a TypeWhisper managed setting; keys are case-sensitive (did you mean LaunchAtLogin?)."
            ]
        );
    }

    #[test]
    fn missing_unreadable_and_user_writable_files() {
        assert_eq!(validate(Reading::Missing), Snapshot::default());
        let s = validate(Reading::Unreadable("permission denied".to_owned()));
        assert_eq!(s.status, Status::Unreadable);
        assert!(s.is_blocked(ALLOW_CLOUD_TRANSCRIPTION));
        assert_eq!(
            messages(&s),
            ["The managed settings could not be read (permission denied)."]
        );
        let s = validate(Reading::UserWritable);
        assert_eq!(s.status, Status::Absent);
        assert!(!s.is_blocked(ALLOW_CLOUD_TRANSCRIPTION));
        assert_eq!(s.issues.len(), 1);
        // An empty object is no policy.
        assert_eq!(snapshot(json!({})).status, Status::Absent);
    }

    #[test]
    fn an_unreadable_file_keeps_the_values_read_before() {
        let before = snapshot(json!({"AllowPluginDownloads": false}));
        let now = validate(Reading::Unreadable("x".to_owned())).retaining(&before);
        assert_eq!(now.enforced, before.enforced);
        assert!(now.is_blocked(ALLOW_PLUGIN_DOWNLOADS));
        let readable = snapshot(json!({})).retaining(&before);
        assert!(readable.enforced.is_empty());
    }

    #[test]
    fn reads_the_file() {
        let dir = std::env::temp_dir().join(format!("tw-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("policy.json");
        assert_eq!(read(&path), Reading::Missing);
        std::fs::write(&path, "{\"AllowModelDownloads\": false,}").unwrap();
        // The user owns the file in the test, unless the tests run as root.
        let reading = read(&path);
        if unsafe { libc::geteuid() } == 0 {
            assert!(matches!(reading, Reading::Unreadable(_)), "{reading:?}");
        } else {
            assert_eq!(reading, Reading::UserWritable);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_key_is_known_once_and_pairs_point_at_each_other() {
        for known in DEFINITIONS {
            assert_eq!(
                DEFINITIONS.iter().filter(|d| d.name == known.name).count(),
                1
            );
            if let Some(partner) = known.paired_with {
                assert_eq!(definition(partner).unwrap().paired_with, Some(known.name));
            }
        }
    }
}
