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
use std::ffi::OsString;
use std::fmt;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value as Json};

/// Where administrators put the file.
pub const PATH: &str = "/etc/typewhisper/policy.json";
/// The same file inside Flatpak, once the administrator shares the host's
/// `/etc` with the app (`flatpak override --system --filesystem=host-etc:ro`).
/// Flatpak shares no single folder in `/etc`.
pub const FLATPAK_PATH: &str = "/run/host/etc/typewhisper/policy.json";
/// The host's `/etc` inside Flatpak.
const FLATPAK_HOST_ETC: &str = "/run/host/etc";
/// The file that exists only inside a Flatpak sandbox. Unlike `FLATPAK_ID`,
/// which anyone may set, a user cannot make it outside one.
const FLATPAK_INFO: &str = "/.flatpak-info";

/// The file this installation reads.
pub fn path() -> PathBuf {
    Location::current().path
}

/// Where an installation reads the file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Location {
    path: PathBuf,
    /// Inside Flatpak, the host's `/etc` as the sandbox shows it. The
    /// folders above it are the sandbox's own, which belong to the user, so
    /// only the folders from it down count. A link that leads out of it
    /// leads into the sandbox, not to a file of the host.
    host_etc: Option<PathBuf>,
}

impl Location {
    fn current() -> Self {
        Self::detect(Path::new(FLATPAK_INFO))
    }

    /// Flatpak's location where `info`, the file only a sandbox has, exists.
    fn detect(info: &Path) -> Self {
        if info.exists() {
            Self::flatpak()
        } else {
            Self::native(PATH)
        }
    }

    fn native(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            host_etc: None,
        }
    }

    fn flatpak() -> Self {
        Self {
            path: PathBuf::from(FLATPAK_PATH),
            host_etc: Some(PathBuf::from(FLATPAK_HOST_ETC)),
        }
    }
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

/// The largest file that is read, far above what the keys can hold in
/// practice.
const MAX_FILE: u64 = 1024 * 1024;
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
    // The language model of every workflow, or of a user who has not
    // chosen one.
    paired(
        recommendable(key(LLM_PROVIDER_ID, Kind::Text, OnLinux::Applies)),
        LLM_MODEL_ID,
    ),
    paired(
        recommendable(key(LLM_MODEL_ID, Kind::Text, OnLinux::Applies)),
        LLM_PROVIDER_ID,
    ),
    key(
        ALLOWED_TRANSCRIPTION_PROVIDERS,
        Kind::List,
        OnLinux::Applies,
    ),
    key(ALLOWED_LLM_PROVIDERS, Kind::List, OnLinux::Applies),
    key(ALLOWED_PLUGINS, Kind::List, OnLinux::Applies),
    key(ALLOW_CLOUD_TRANSCRIPTION, Kind::Boolean, OnLinux::Applies),
    // Keeps dictations from the language models of workflows that do not
    // run on the computer, and refuses a cloud plugin that only processes text.
    key(ALLOW_CLOUD_TEXT_PROCESSING, Kind::Boolean, OnLinux::Applies),
    key(ALLOW_PLUGIN_DOWNLOADS, Kind::Boolean, OnLinux::Applies),
    key(ALLOW_MODEL_DOWNLOADS, Kind::Boolean, OnLinux::Applies),
    key(UPDATE_MODE, Kind::Enumeration(2), OnLinux::Never),
    recommendable(key(UPDATE_CHANNEL, Kind::Enumeration(2), OnLinux::Never)),
    key(ALLOWED_UPDATE_CHANNELS, Kind::List, OnLinux::Never),
    recommendable(key(LAUNCH_AT_LOGIN, Kind::Boolean, OnLinux::Applies)),
    key(SKIP_ONBOARDING_WHEN_READY, Kind::Boolean, OnLinux::Applies),
    recommendable(key(
        SUPPRESS_OPTIONAL_PROMPTS,
        Kind::Boolean,
        OnLinux::Applies,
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
    /// The key it is about; `None` for the file as a whole.
    pub key: Option<String>,
    /// Where the key is set; `None` for the file as a whole.
    pub scope: Option<Scope>,
    /// The key lies inside a value, below the keys that name settings: a
    /// name an administrator chose, which macOS and Windows never report.
    pub nested: bool,
    pub message: String,
    /// The text of the message before and after the key, for a finding
    /// about one.
    around: Option<(String, String)>,
}

impl Issue {
    /// A finding about the file as a whole.
    fn general(message: String) -> Self {
        Self {
            key: None,
            scope: None,
            nested: false,
            message,
            around: None,
        }
    }

    /// A finding about `key` at `scope`, whose message is `before`, the key
    /// and `after`.
    fn about(key: &str, scope: Scope, before: &str, after: &str) -> Self {
        Self {
            key: Some(key.to_owned()),
            scope: Some(scope),
            nested: false,
            message: format!("{before}{key}{after}"),
            around: Some((before.to_owned(), after.to_owned())),
        }
    }

    /// The finding for a key set more than once, from the names that lead
    /// to it. `Recommended` itself and the keys in it are recommendations;
    /// a key below those, or below an enforced key, is nested.
    fn repeated(path: &[String]) -> Self {
        let name = path.join(".");
        let recommended = path.first().is_some_and(|first| first == RECOMMENDED);
        let scope = if recommended {
            Scope::Recommended
        } else {
            Scope::Enforced
        };
        let mut issue = Issue::about(
            &name,
            scope,
            "",
            " is set more than once; only its last value is read.",
        );
        issue.nested = path.len() > if recommended { 2 } else { 1 };
        issue
    }

    /// The message with `key` where the key it is about stands, for a report
    /// that must not name that key as it is. The message is put together
    /// anew rather than searched for the key, which may be empty or a word
    /// of the message.
    pub fn message_naming(&self, key: &str) -> String {
        match &self.around {
            Some((before, after)) => format!("{before}{key}{after}"),
            None => self.message.clone(),
        }
    }
}

/// The managed settings at one point in time. Its `Debug` hides the values
/// of sensitive keys, see [`Definition::sensitive`].
#[derive(Clone, PartialEq, Eq)]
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

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("status", &self.status)
            .field("enforced", &Redacted(&self.enforced))
            .field("recommended", &Redacted(&self.recommended))
            .field("invalid_enforced", &self.invalid_enforced)
            .field("issues", &self.issues)
            .finish()
    }
}

/// Values by key, with those of sensitive keys left out.
struct Redacted<'a>(&'a BTreeMap<String, Value>);

impl fmt::Debug for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hidden: &dyn fmt::Debug = &"<redacted>";
        f.debug_map()
            .entries(self.0.iter().map(|(name, value)| {
                let sensitive = definition(name).is_some_and(|d| d.sensitive);
                (name, if sensitive { hidden } else { value as _ })
            }))
            .finish()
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

/// What a read of the file found. Its `Debug` names the keys of an object,
/// not their values.
#[derive(PartialEq)]
pub enum Reading {
    Missing,
    /// Why it could not be read, without its content.
    Unreadable(String),
    /// The user can change the file or a folder on its path, or it lies on
    /// FUSE, so it is no administrator's.
    UserWritable,
    /// The object, and the keys set in it more than once, each as the names
    /// that lead to it: `[Key]`, `[Recommended, Key]`, or deeper inside a
    /// value. JSON keeps the last value of each.
    Object(Map<String, Json>, Vec<Vec<String>>),
}

impl fmt::Debug for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reading::Missing => f.write_str("Missing"),
            Reading::Unreadable(error) => f.debug_tuple("Unreadable").field(error).finish(),
            Reading::UserWritable => f.write_str("UserWritable"),
            Reading::Object(object, repeated) => f
                .debug_struct("Object")
                .field("keys", &object.keys().collect::<Vec<_>>())
                .field("repeated", repeated)
                .finish(),
        }
    }
}

/// The finding for a link on the path that leads nowhere.
const DANGLING: &str = "a link on its path leads to a missing file or folder";

/// How often the file is opened when the path leads to another file once it
/// was opened, as when an administrator replaces it with `rename`, before it
/// counts as unreadable.
const ATTEMPTS: usize = 3;

/// Reads the file. Its rights and its content both come from what was
/// opened, so a file put in its place meanwhile is not read; the file is
/// then opened again.
fn read<F: FileSystem>(files: &F, location: &Location, user: &User) -> Reading {
    let path = location.path.as_path();
    let host_etc = location.host_etc.as_deref();
    let mut attempts = 0;
    loop {
        attempts += 1;
        let (file, opened) = match files.open(path) {
            Ok(opened) => opened,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // The path is followed name by name: `lstat` of the whole
                // of it follows a link to a folder, so a folder that is gone
                // looks like a file that is. Who may change the folders
                // does not matter here; a user who may could remove the
                // file all the same.
                match walk(files, path, None, host_etc) {
                    Ok(Walked::Missing { dangling: false }) => return Reading::Missing,
                    // A link whose file or folder is gone is a policy that
                    // went missing, not one that was removed, so its
                    // settings stay blocked.
                    Ok(Walked::Missing { dangling: true }) => {
                        return Reading::Unreadable(DANGLING.to_owned());
                    }
                    // The file was put in place meanwhile.
                    Ok(_) if attempts < ATTEMPTS => continue,
                    Ok(_) => return Reading::Unreadable(Problem::Changed.to_string()),
                    // In Flatpak, a link that leaves the host's `/etc` leads
                    // nowhere, or into the sandbox; an administrator learns
                    // why.
                    Err(problem) => return Reading::Unreadable(problem.to_string()),
                }
            }
            Err(error) => return Reading::Unreadable(error.kind().to_string()),
        };
        if opened.kind != EntryKind::File {
            return Reading::Unreadable("the policy is not a regular file".to_owned());
        }
        match user_can_change(files, path, &opened, user, host_etc) {
            Ok(false) => {}
            Ok(true) => return Reading::UserWritable,
            Err(Problem::Changed) if attempts < ATTEMPTS => continue,
            Err(problem) => return Reading::Unreadable(problem.to_string()),
        }
        let mut bytes = Vec::new();
        if let Err(error) = file.take(MAX_FILE + 1).read_to_end(&mut bytes) {
            return Reading::Unreadable(error.kind().to_string());
        }
        if bytes.len() as u64 > MAX_FILE {
            return Reading::Unreadable("the file is larger than 1 MiB".to_owned());
        }
        return parse(&bytes);
    }
}

/// The object in the file. A UTF-8 byte order mark, which some editors
/// write, is skipped.
fn parse(bytes: &[u8]) -> Reading {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match serde_json::from_slice::<Checked>(bytes) {
        Ok(Checked {
            value: Json::Object(object),
            repeated,
        }) => Reading::Object(object, repeated),
        Ok(_) => Reading::Unreadable("the file is not a JSON object".to_owned()),
        Err(error) => Reading::Unreadable(format!(
            "invalid JSON at line {}, column {}",
            error.line(),
            error.column()
        )),
    }
}

/// A JSON value, with the keys set more than once in its objects, each as
/// the names that lead to it.
struct Checked {
    value: Json,
    repeated: Vec<Vec<String>>,
}

impl Checked {
    fn plain<E>(value: Json) -> Result<Self, E> {
        Ok(Self {
            value,
            repeated: Vec::new(),
        })
    }
}

impl<'de> Deserialize<'de> for Checked {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(CheckedVisitor)
    }
}

struct CheckedVisitor;

impl<'de> Visitor<'de> for CheckedVisitor {
    type Value = Checked;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Checked, E> {
        Checked::plain(Json::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Checked, E> {
        Checked::plain(Json::from(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Checked, E> {
        Checked::plain(Json::from(value))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Checked, E> {
        Checked::plain(Json::from(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Checked, E> {
        Checked::plain(Json::from(value))
    }

    fn visit_string<E>(self, value: String) -> Result<Checked, E> {
        Checked::plain(Json::String(value))
    }

    fn visit_unit<E>(self) -> Result<Checked, E> {
        Checked::plain(Json::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Checked, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element::<Checked>()? {
            items.push(item.value);
        }
        Checked::plain(Json::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Checked, A::Error> {
        let mut object = Map::new();
        let mut repeated = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            let inner: Checked = map.next_value()?;
            let mut found: Vec<Vec<String>> = inner
                .repeated
                .into_iter()
                .map(|mut path| {
                    path.insert(0, key.clone());
                    path
                })
                .collect();
            if object.insert(key.clone(), inner.value).is_some() {
                found.push(vec![key]);
            }
            for path in found {
                if !repeated.contains(&path) {
                    repeated.push(path);
                }
            }
        }
        Ok(Checked {
            value: Json::Object(object),
            repeated,
        })
    }
}

/// Reads and validates the file this installation uses.
pub fn load() -> Snapshot {
    let location = Location::current();
    let user = User::current(location.host_etc.is_some());
    validate(read(&System, &location, &user))
}

/// Who runs the app, for the rights on the file.
struct User {
    uid: u32,
    /// The effective group and the supplementary ones.
    groups: Vec<u32>,
    /// Inside Flatpak, the user and the group that the host's users and
    /// groups show as when the sandbox does not map them, root's included.
    /// Only the user's own are mapped.
    unmapped: Option<(u32, u32)>,
}

impl User {
    fn current(sandboxed: bool) -> Self {
        // SAFETY: geteuid and getegid have no preconditions.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let mut groups = vec![gid];
        // SAFETY: a size of 0 asks only for the number of groups.
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if let Ok(size) = usize::try_from(count)
            && size > 0
        {
            let mut list: Vec<libc::gid_t> = vec![0; size];
            // SAFETY: the list has room for `count` groups.
            let count = unsafe { libc::getgroups(count, list.as_mut_ptr()) };
            list.truncate(usize::try_from(count).unwrap_or(0));
            groups.extend(list);
        }
        let overflow = |kind: &str| {
            std::fs::read_to_string(format!("/proc/sys/kernel/overflow{kind}"))
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .unwrap_or(65534)
        };
        let unmapped = sandboxed.then(|| (overflow("uid"), overflow("gid")));
        // The user's own groups that the sandbox does not map say nothing.
        if let Some((_, group)) = unmapped {
            groups.retain(|&known| known != group);
        }
        Self {
            uid,
            groups,
            unmapped,
        }
    }

    /// root may write anywhere, and an app run as root has no user to keep
    /// the settings from.
    fn is_root(&self) -> bool {
        self.uid == 0
    }

    /// Whether the user may change this file, folder or link, or what it
    /// holds. On FUSE, which any user may mount, owners and rights say
    /// nothing.
    fn may_change(&self, entry: &Entry) -> bool {
        !self.is_root()
            && (entry.user_mounted
                || self.may_change_rights(
                    entry.owner,
                    entry.group,
                    entry.mode,
                    entry.kind == EntryKind::Folder,
                ))
    }

    /// Whether the user may change a file or folder with these rights: its
    /// owner may change the rights, and others may write as the rights let
    /// them. Writing to a folder lets them replace its entries, except where
    /// the sticky bit is set, as on `/tmp`, which keeps others' entries.
    /// Inside Flatpak, a group the sandbox does not map may be one of the
    /// user's, and access control lists show only as the group's right to
    /// write, so that right counts as the user's.
    fn may_change_rights(&self, owner: u32, group: u32, mode: u32, folder: bool) -> bool {
        if owner == self.uid {
            return true;
        }
        let ours = self.groups.contains(&group) || self.unmapped.is_some_and(|(_, g)| g == group);
        let writable = mode & 0o002 != 0 || (mode & 0o020 != 0 && ours);
        writable && !(folder && mode & 0o1000 != 0)
    }

    /// Whether the kernel lets the user write here.
    fn may_write<F: FileSystem>(&self, files: &F, path: &Path) -> bool {
        !self.is_root() && files.writable(path)
    }

    /// Whether root owns a link. Inside Flatpak, root shows as the user
    /// that is not mapped.
    fn is_roots(&self, owner: u32) -> bool {
        owner == 0 || self.unmapped.is_some_and(|(user, _)| user == owner)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    File,
    Folder,
    Link,
    Other,
}

/// What the check of the rights needs to know about a file, folder or link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    kind: EntryKind,
    owner: u32,
    group: u32,
    mode: u32,
    dev: u64,
    ino: u64,
    /// It lies on FUSE, which any user may mount, with files that claim any
    /// owner. Not known for a link, which its folder tells.
    user_mounted: bool,
}

impl Entry {
    fn new(metadata: &Metadata, user_mounted: bool) -> Self {
        let kind = metadata.file_type();
        Self {
            kind: if kind.is_symlink() {
                EntryKind::Link
            } else if kind.is_dir() {
                EntryKind::Folder
            } else if kind.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            },
            owner: metadata.uid(),
            group: metadata.gid(),
            mode: metadata.permissions().mode(),
            dev: metadata.dev(),
            ino: metadata.ino(),
            user_mounted,
        }
    }

    fn is_same(&self, other: &Entry) -> bool {
        self.dev == other.dev && self.ino == other.ino
    }
}

/// The calls the check of the rights makes, so the tests can give it the
/// folders of a Flatpak sandbox.
trait FileSystem {
    type File: Read;
    /// Opens a file, with what `fstat` and `fstatfs` say about it.
    fn open(&self, path: &Path) -> io::Result<(Self::File, Entry)>;
    /// What `lstat` says about a file, folder or link, without following a
    /// link.
    fn entry(&self, path: &Path) -> io::Result<Entry>;
    fn link_target(&self, path: &Path) -> io::Result<PathBuf>;
    /// Whether the kernel lets the user write here, access control lists
    /// included. Flatpak shows the host's files read-only, so inside it this
    /// is never so, and the rights decide.
    fn writable(&self, path: &Path) -> bool;
}

/// The file system itself.
struct System;

impl FileSystem for System {
    type File = File;

    fn open(&self, path: &Path) -> io::Result<(File, Entry)> {
        // Without a writer, opening a FIFO would wait for one; this way it
        // opens at once, and `read` refuses it as no regular file. Reading
        // a regular file does not change.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let metadata = file.metadata()?;
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: the descriptor is open, and the buffer has room for the
        // answer.
        if unsafe { libc::fstatfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fstatfs filled it.
        let fuse = is_fuse(&unsafe { stats.assume_init() });
        Ok((file, Entry::new(&metadata, fuse)))
    }

    fn entry(&self, path: &Path) -> io::Result<Entry> {
        let metadata = std::fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() {
            return Ok(Entry::new(&metadata, false));
        }
        let c_path = c_path(path)?;
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: the path is a valid C string, and the buffer has room for
        // the answer.
        if unsafe { libc::statfs(c_path.as_ptr(), stats.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: statfs filled it.
        let fuse = is_fuse(&unsafe { stats.assume_init() });
        Ok(Entry::new(&metadata, fuse))
    }

    fn link_target(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::read_link(path)
    }

    fn writable(&self, path: &Path) -> bool {
        let Ok(path) = c_path(path) else {
            return false;
        };
        // SAFETY: the path is a valid C string for the call.
        unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
    }
}

fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(ErrorKind::InvalidInput))
}

/// `FUSE_SUPER_MAGIC` from `linux/magic.h`.
const FUSE_MAGIC: i64 = 0x6573_5546;

// The type of `f_type` differs between platforms.
#[allow(clippy::unnecessary_cast)]
fn is_fuse(stats: &libc::statfs) -> bool {
    stats.f_type as i64 == FUSE_MAGIC
}

/// Why the rights on the file cannot be told.
#[derive(Debug, PartialEq, Eq)]
enum Problem {
    /// The path no longer leads to the file that was opened.
    Changed,
    /// In Flatpak, a link on the path leads out of the host's `/etc`.
    LeavesHost,
    /// A link on the path is not root's.
    ForeignLink,
    Failed(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::Changed => f.write_str("the file changed while it was read"),
            Problem::LeavesHost => f.write_str(
                "a link on its path leads out of the host's /etc, which Flatpak cannot follow",
            ),
            Problem::ForeignLink => f.write_str("a link on its path does not belong to root"),
            Problem::Failed(error) => f.write_str(error),
        }
    }
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        Problem::Failed(error.kind().to_string())
    }
}

/// Whether the user who runs the app may change the file that was opened
/// or put another in its place: the file or a folder on its path is the
/// user's, the user may write to it, or it lies on FUSE. See [`walk`] for
/// the path.
fn user_can_change<F: FileSystem>(
    files: &F,
    path: &Path,
    opened: &Entry,
    user: &User,
    host_etc: Option<&Path>,
) -> Result<bool, Problem> {
    if user.may_change(opened) || user.may_write(files, path) {
        return Ok(true);
    }
    match walk(files, path, Some(user), host_etc)? {
        Walked::Changeable => Ok(true),
        Walked::To(found) if found.is_same(opened) => Ok(false),
        Walked::To(_) | Walked::Missing { .. } | Walked::Elsewhere => Err(Problem::Changed),
    }
}

/// Where a path leads.
#[derive(Debug, PartialEq, Eq)]
enum Walked {
    /// To this file, and the user may change no folder on the way.
    To(Entry),
    /// Through a folder the user may change.
    Changeable,
    /// Nowhere: a name on it is missing. It is `dangling` when a link's
    /// target holds that name, so the link leads nowhere, rather than a
    /// folder the path reached simply has no such entry.
    Missing { dangling: bool },
    /// To a folder, or past a file: the path changed meanwhile.
    Elsewhere,
}

/// A name on a path still to follow.
enum Name {
    Parent,
    Child(OsString),
}

/// The names of a path, the first one last.
fn names(path: &Path) -> Vec<Name> {
    path.components()
        .rev()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(Name::Child(name.to_owned())),
            Component::ParentDir => Some(Name::Parent),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => None,
        })
        .collect()
}

/// The links the kernel follows on one path at most.
const MAX_LINKS: usize = 40;

/// Follows the path one name at a time, as the kernel does. With a `user`,
/// every folder it passes counts, also those a link leads through, and
/// every link on it must be root's; without one, it only follows the path.
/// Inside Flatpak (`host_etc`), the folders above the host's `/etc` are the
/// sandbox's and do not count, and the path must not leave that folder.
fn walk<F: FileSystem>(
    files: &F,
    path: &Path,
    user: Option<&User>,
    host_etc: Option<&Path>,
) -> Result<Walked, Problem> {
    if !path.is_absolute() {
        return Err(Problem::Failed("the path is not absolute".to_owned()));
    }
    let counts = |at: &Path| host_etc.is_none_or(|root| at.starts_with(root));
    let changeable = |at: &Path, folder: &Entry| {
        let sticky = folder.mode & 0o1000 != 0;
        user.is_some_and(|user| user.may_change(folder) || (!sticky && user.may_write(files, at)))
    };
    let mut at = PathBuf::from("/");
    if user.is_some() && counts(&at) && changeable(&at, &files.entry(&at)?) {
        return Ok(Walked::Changeable);
    }
    // Each name, and whether a link's target holds it.
    let mut pending: Vec<(Name, bool)> = names(path).into_iter().map(|n| (n, false)).collect();
    let mut links = 0;
    while let Some((name, linked)) = pending.pop() {
        let name = match name {
            Name::Parent => {
                at.pop();
                continue;
            }
            Name::Child(name) => name,
        };
        let next = at.join(name);
        // Above the host's `/etc` the path may only lead down to it.
        if !counts(&next) && !host_etc.is_some_and(|root| root.starts_with(&next)) {
            return Err(Problem::LeavesHost);
        }
        let entry = match files.entry(&next) {
            Ok(entry) => entry,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Walked::Missing { dangling: linked });
            }
            Err(error) => return Err(error.into()),
        };
        match entry.kind {
            EntryKind::Link => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(Problem::Failed("too many levels of links".to_owned()));
                }
                if counts(&next) && user.is_some_and(|user| !user.is_roots(entry.owner)) {
                    return Err(Problem::ForeignLink);
                }
                let target = files.link_target(&next)?;
                if target.is_absolute() {
                    at = PathBuf::from("/");
                }
                pending.extend(names(&target).into_iter().map(|n| (n, true)));
            }
            EntryKind::Folder => {
                if counts(&next) && changeable(&next, &entry) {
                    return Ok(Walked::Changeable);
                }
                at = next;
            }
            EntryKind::File | EntryKind::Other if pending.is_empty() => {
                return Ok(Walked::To(entry));
            }
            // A name follows a file: the path changed meanwhile.
            EntryKind::File | EntryKind::Other => return Ok(Walked::Elsewhere),
        }
    }
    // The path ends at a folder: it changed meanwhile.
    Ok(Walked::Elsewhere)
}

/// Turns a read into a snapshot.
pub fn validate(reading: Reading) -> Snapshot {
    let (object, repeated) = match reading {
        Reading::Missing => return Snapshot::default(),
        Reading::Unreadable(error) => {
            return Snapshot {
                status: Status::Unreadable,
                issues: vec![Issue::general(format!(
                    "The managed settings could not be read ({error})."
                ))],
                ..Snapshot::default()
            };
        }
        Reading::UserWritable => {
            return Snapshot {
                issues: vec![Issue::general(
                    "The policy file can be changed by this user, so its settings are ignored."
                        .to_owned(),
                )],
                ..Snapshot::default()
            };
        }
        Reading::Object(object, repeated) => (object, repeated),
    };
    // JSON keeps the last of the values; the administrator may have meant
    // another.
    let mut issues: Vec<Issue> = repeated
        .iter()
        .filter(|path| !path.iter().any(|name| is_metadata(name)))
        .map(|path| Issue::repeated(path))
        .collect();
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
        Some(_) => issues.push(Issue::about(
            RECOMMENDED,
            Scope::Recommended,
            "",
            " must be an object; the recommendations are ignored.",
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
            issues.push(Issue::about(
                name,
                scope,
                "",
                " can only be enforced, not recommended; it is ignored.",
            ));
            continue;
        }
        match validate_value(raw, definition.kind) {
            Ok(value) => {
                values.insert(name.to_owned(), value);
            }
            Err(problem) => {
                invalid.insert(name.to_owned());
                issues.push(Issue::about(name, scope, "", &format!(" {problem}.")));
            }
        }
    }
    validate_pairs(scope, values, invalid, issues);
    let mut unknown: Vec<&String> = section.keys().collect();
    unknown.sort();
    for name in unknown {
        if definition(name).is_some() {
            continue;
        }
        let after = match case_match(name) {
            Some(known) => format!(
                " is not a TypeWhisper managed setting; keys are case-sensitive (did you mean {known}?)."
            ),
            None => " is not a TypeWhisper managed setting and is not applied as one.".to_owned(),
        };
        issues.push(Issue::about(name, scope, "", &after));
    }
}

/// Both keys of a pair must be valid at the same scope; otherwise neither
/// applies there, and an enforced pair blocks its setting.
fn validate_pairs(
    scope: Scope,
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
            let rest = " must both be set at the same scope; the pair is ignored.";
            issues.push(if first_valid {
                Issue::about(partner, scope, &format!("{first} and "), rest)
            } else {
                Issue::about(first, scope, "", &format!(" and {partner}{rest}"))
            });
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
                if items.len() > MAX_LIST {
                    return Err(format!("must not exceed {MAX_LIST} entries"));
                }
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
        validate(Reading::Object(object, Vec::new()))
    }

    fn messages(snapshot: &Snapshot) -> Vec<&str> {
        snapshot.issues.iter().map(|i| i.message.as_str()).collect()
    }

    #[test]
    fn findings_name_the_scope_of_their_key() {
        let s = snapshot(json!({
            "AllowCloudTranscription": "no",
            "TranscriptionProviderId": "com.typewhisper.parakeet",
            "Recommended": {"AllowPluginDownloads": false, "Unknown": 1, "UpdateChannel": 7},
        }));
        let scopes: Vec<(Option<&str>, Option<Scope>)> = s
            .issues
            .iter()
            .map(|i| (i.key.as_deref(), i.scope))
            .collect();
        assert_eq!(
            scopes,
            [
                (Some(ALLOW_CLOUD_TRANSCRIPTION), Some(Scope::Enforced)),
                (Some(TRANSCRIPTION_MODEL_ID), Some(Scope::Enforced)),
                (Some(ALLOW_PLUGIN_DOWNLOADS), Some(Scope::Recommended)),
                (Some(UPDATE_CHANNEL), Some(Scope::Recommended)),
                (Some("Unknown"), Some(Scope::Recommended)),
            ]
        );
        let not_an_object = snapshot(json!({"Recommended": 1}));
        assert_eq!(not_an_object.issues[0].scope, Some(Scope::Recommended));
        let unreadable = validate(Reading::Unreadable("denied".to_owned()));
        assert_eq!(unreadable.issues[0].key, None);
        assert_eq!(unreadable.issues[0].scope, None);
        let twice = validate(parse(br#"{"Recommended": {}, "Recommended": {}}"#));
        assert_eq!(twice.issues[0].key.as_deref(), Some(RECOMMENDED));
        assert_eq!(twice.issues[0].scope, Some(Scope::Recommended));
    }

    #[test]
    fn a_message_can_name_its_key_otherwise() {
        let first_missing =
            snapshot(json!({"TranscriptionProviderId": "com.typewhisper.parakeet"}));
        let partner_missing = snapshot(json!({"TranscriptionModelId": "parakeet-tdt-0.6b-v3"}));
        let unknown =
            snapshot(json!({"": 1, "a ": 2, "Recommended": {"allowplugindownloads": true}}));
        let named: Vec<String> = [&first_missing, &partner_missing, &unknown]
            .iter()
            .flat_map(|s| s.issues.iter())
            .map(|i| i.message_naming("[omitted]"))
            .collect();
        assert_eq!(
            named,
            [
                "[omitted] and TranscriptionProviderId must both be set at the same scope; the pair is ignored.",
                "TranscriptionModelId and [omitted] must both be set at the same scope; the pair is ignored.",
                "[omitted] is not a TypeWhisper managed setting and is not applied as one.",
                "[omitted] is not a TypeWhisper managed setting and is not applied as one.",
                "[omitted] is not a TypeWhisper managed setting; keys are case-sensitive (did you mean AllowPluginDownloads?).",
            ]
        );
        // The messages themselves still name the keys as they are.
        assert_eq!(
            messages(&unknown)[1],
            "a  is not a TypeWhisper managed setting and is not applied as one."
        );
        for issue in first_missing.issues.iter().chain(&unknown.issues) {
            assert_eq!(
                issue.message_naming(issue.key.as_deref().unwrap()),
                issue.message
            );
        }
        let unreadable = validate(Reading::Unreadable("denied".to_owned()));
        assert_eq!(
            unreadable.issues[0].message_naming("[omitted]"),
            unreadable.issues[0].message
        );
    }

    #[test]
    fn keys_set_twice_inside_a_value_are_nested() {
        let text = r#"{
            "Contacts": {"jane.doe": "x", "jane.doe": "y"},
            "Contacts": {"jane.doe": "x", "jane.doe": "y"},
            "a.b": 1,
            "a.b": 2,
            "Recommended": {"X": {"a": 1, "a": 2}, "LaunchAtLogin": true, "LaunchAtLogin": false}
        }"#;
        let reading = parse(text.as_bytes());
        let Reading::Object(_, repeated) = &reading else {
            panic!("{reading:?}");
        };
        // Each path once, although the second `Contacts` repeats the first.
        assert_eq!(
            repeated,
            &[
                vec!["Contacts", "jane.doe"],
                vec!["Contacts"],
                vec!["a.b"],
                vec!["Recommended", "X", "a"],
                vec!["Recommended", "LaunchAtLogin"],
            ]
        );
        let s = validate(reading);
        let found: Vec<(&str, Scope, bool)> = s
            .issues
            .iter()
            .filter(|i| i.message.contains("more than once"))
            .map(|i| (i.key.as_deref().unwrap(), i.scope.unwrap(), i.nested))
            .collect();
        assert_eq!(
            found,
            [
                ("Contacts.jane.doe", Scope::Enforced, true),
                ("Contacts", Scope::Enforced, false),
                ("a.b", Scope::Enforced, false),
                ("Recommended.X.a", Scope::Recommended, true),
                ("Recommended.LaunchAtLogin", Scope::Recommended, false),
            ]
        );
        // Advanced › Managed Settings still names the nested key.
        assert_eq!(
            s.issues[0].message,
            "Contacts.jane.doe is set more than once; only its last value is read."
        );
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
        // Repeated entries count once; the check stops at the entry after
        // the most.
        let mut entries: Vec<Json> = vec![json!("a"); MAX_LIST * 2];
        entries.extend((0..MAX_LIST).map(|n| json!(n.to_string())));
        entries.push(json!(1));
        assert_eq!(
            validate_value(&Json::Array(entries), Kind::List),
            Err(format!("must not exceed {MAX_LIST} entries"))
        );
        let most: Vec<Json> = (0..MAX_LIST).map(|n| json!(n.to_string())).collect();
        assert!(validate_value(&Json::Array(most), Kind::List).is_ok());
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

    /// A folder of its own for a test.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-policy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn as_root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    /// Reads a file as the native app does.
    fn read_here(path: &Path) -> Reading {
        read(&System, &Location::native(path), &User::current(false))
    }

    #[test]
    fn reads_the_file() {
        let dir = folder("read");
        let path = dir.join("policy.json");
        assert_eq!(read_here(&path), Reading::Missing);
        std::fs::write(&path, "{\"AllowModelDownloads\": false,}").unwrap();
        // The user owns the file in the test, unless the tests run as root.
        let reading = read_here(&path);
        if as_root() {
            assert!(matches!(reading, Reading::Unreadable(_)), "{reading:?}");
        } else {
            assert_eq!(reading, Reading::UserWritable);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_of_roots_passes_the_check_through_roots_link() {
        // Usually a link to /usr/lib/os-release. It is no JSON, so a
        // reading that gets as far as its content passed the check.
        let path = Path::new("/etc/os-release");
        if !path.exists() {
            return;
        }
        let reading = read_here(path);
        assert!(
            matches!(&reading, Reading::Unreadable(error) if error.starts_with("invalid JSON")),
            "{reading:?}"
        );
    }

    #[test]
    fn a_file_the_user_owns_counts_as_changeable_even_when_read_only() {
        if as_root() {
            return;
        }
        let dir = folder("owned");
        let path = dir.join("policy.json");
        std::fs::write(&path, "{\"AllowModelDownloads\": false}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        // The owner may make it writable again, also in a read-only folder.
        let read_only = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        read_only(&dir, 0o555);
        assert_eq!(read_here(&path), Reading::UserWritable);
        // A link leads to the same file.
        let link = folder("link").join("policy.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(read_here(&link), Reading::UserWritable);
        read_only(&dir, 0o755);
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(link.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_rights_that_let_a_user_change_a_file_or_folder() {
        let user = User {
            uid: ME,
            groups: vec![ME, 10],
            unmapped: None,
        };
        let changes =
            |owner, group, mode, folder| user.may_change_rights(owner, group, mode, folder);
        // root's file, readable by all: no.
        assert!(!changes(0, 0, 0o644, false));
        assert!(!changes(0, 0, 0o755, true));
        // The user's own, whatever its rights.
        assert!(changes(ME, 0, 0o444, false));
        assert!(changes(ME, 0, 0o555, true));
        // Writable by everyone, or by a group of the user's.
        assert!(changes(0, 0, 0o646, false));
        assert!(changes(0, 10, 0o664, false));
        assert!(!changes(0, 20, 0o664, false));
        assert!(changes(0, 10, 0o775, true));
        // A folder with the sticky bit keeps root's entries.
        assert!(!changes(0, 0, 0o1777, true));
        assert!(changes(0, 0, 0o1777, false));
        // Outside Flatpak, the group that Flatpak does not map is a group
        // like any other, such as Debian's nogroup.
        assert!(!changes(NOBODY, NOBODY, 0o664, false));
    }

    #[test]
    fn in_flatpak_a_group_the_sandbox_does_not_map_may_be_the_users() {
        // `root:admins 0775` on the host shows as `nobody:nobody 0775`, and
        // a user who is in admins may write.
        let user = flatpak_user();
        assert!(user.may_change_rights(NOBODY, NOBODY, 0o775, true));
        assert!(user.may_change_rights(NOBODY, NOBODY, 0o664, false));
        assert!(!user.may_change_rights(NOBODY, NOBODY, 0o755, true));
        assert!(!user.may_change_rights(NOBODY, NOBODY, 0o644, false));
        // An access control list that lets someone write shows only as the
        // group's right.
        let file = "/run/host/etc/typewhisper/policy.json";
        let acl = sandbox().with_file(file, entry(EntryKind::File, NOBODY, 0o664), POLICY);
        assert_eq!(
            read(&acl, &Location::flatpak(), &user),
            Reading::UserWritable
        );
        let folder = sandbox().with(
            "/run/host/etc/typewhisper",
            entry(EntryKind::Folder, NOBODY, 0o775),
        );
        assert_eq!(
            read(&folder, &Location::flatpak(), &user),
            Reading::UserWritable
        );
    }

    #[test]
    fn the_flatpak_reads_its_path_only_inside_the_sandbox() {
        let dir = folder("info");
        let info = dir.join(".flatpak-info");
        assert_eq!(Location::detect(&info), Location::native(PATH));
        std::fs::write(&info, "[Application]\n").unwrap();
        assert_eq!(Location::detect(&info), Location::flatpak());
        assert!(Path::new(FLATPAK_PATH).starts_with(FLATPAK_HOST_ETC));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn in_flatpak_only_the_hosts_etc_counts() {
        // The sandbox's `/`, `/run` and `/run/host` belong to the user.
        let reading = read(&sandbox(), &Location::flatpak(), &flatpak_user());
        assert!(matches!(reading, Reading::Object(..)), "{reading:?}");
        // Judged like the native app, as before, the folders above the
        // host's /etc made the user's settings ignored.
        let native = Location::native(FLATPAK_PATH);
        assert_eq!(
            read(&sandbox(), &native, &flatpak_user()),
            Reading::UserWritable
        );
        // The host's /etc itself counts.
        let open_etc = sandbox().with("/run/host/etc", entry(EntryKind::Folder, NOBODY, 0o777));
        assert_eq!(
            read(&open_etc, &Location::flatpak(), &flatpak_user()),
            Reading::UserWritable
        );
    }

    #[test]
    fn in_flatpak_a_link_must_stay_in_the_hosts_etc() {
        let user = flatpak_user();
        let file = "/run/host/etc/typewhisper/policy.json";
        let leaves = Reading::Unreadable(Problem::LeavesHost.to_string());
        // An absolute link of the host leads into the sandbox, where the
        // file is missing or another one.
        let absolute = sandbox().with_link(file, NOBODY, "/opt/typewhisper/policy.json");
        assert_eq!(read(&absolute, &Location::flatpak(), &user), leaves);
        let runtime = absolute
            .with("/opt", entry(EntryKind::Folder, NOBODY, 0o755))
            .with("/opt/typewhisper", entry(EntryKind::Folder, NOBODY, 0o755))
            .with_file(
                "/opt/typewhisper/policy.json",
                entry(EntryKind::File, NOBODY, 0o644),
                POLICY,
            );
        assert_eq!(read(&runtime, &Location::flatpak(), &user), leaves);
        let up = sandbox().with_link(file, NOBODY, "../../../usr/policy.json");
        assert_eq!(read(&up, &Location::flatpak(), &user), leaves);
        // A relative link that stays in it is followed.
        let inside = sandbox()
            .with("/run/host/etc/tw", entry(EntryKind::Folder, NOBODY, 0o755))
            .with_file(
                "/run/host/etc/tw/policy.json",
                entry(EntryKind::File, NOBODY, 0o644),
                POLICY,
            )
            .with_link(file, NOBODY, "../tw/./policy.json");
        let reading = read(&inside, &Location::flatpak(), &user);
        assert!(matches!(reading, Reading::Object(..)), "{reading:?}");
        // A missing file is no policy.
        let missing = Fake::default()
            .with("/", entry(EntryKind::Folder, ME, 0o755))
            .with("/run", entry(EntryKind::Folder, ME, 0o700));
        assert_eq!(
            read(&missing, &Location::flatpak(), &user),
            Reading::Missing
        );
    }

    #[test]
    fn follows_every_link_and_the_folders_it_leads_through() {
        let user = native_user();
        let file = "/etc/typewhisper/policy.json";
        // root's link, through a folder the user owns, to root's file: the
        // user could point the link in that folder elsewhere.
        let through = host()
            .with("/srv", entry(EntryKind::Folder, 0, 0o755))
            .with("/srv/mine", entry(EntryKind::Folder, ME, 0o755))
            .with_link("/srv/mine/policy.json", 0, "/etc/real/policy.json")
            .with("/etc/real", entry(EntryKind::Folder, 0, 0o755))
            .with_file(
                "/etc/real/policy.json",
                entry(EntryKind::File, 0, 0o644),
                POLICY,
            )
            .with_link(file, 0, "/srv/mine/policy.json");
        assert_eq!(
            read(&through, &Location::native(file), &user),
            Reading::UserWritable
        );
        // The same through root's folder is fine.
        let roots = through.with("/srv/mine", entry(EntryKind::Folder, 0, 0o755));
        let reading = read(&roots, &Location::native(file), &user);
        assert!(matches!(reading, Reading::Object(..)), "{reading:?}");
        // A link that is not root's is refused, the user's or another's.
        for owner in [ME, 2000] {
            let foreign = roots
                .clone()
                .with_link(file, owner, "/srv/mine/policy.json");
            assert_eq!(
                read(&foreign, &Location::native(file), &user),
                Reading::Unreadable(Problem::ForeignLink.to_string())
            );
        }
        // A loop ends.
        let looped = host().with_link(file, 0, "policy.json");
        assert!(matches!(
            read(&looped, &Location::native(file), &user),
            Reading::Unreadable(_) | Reading::Missing
        ));
    }

    #[test]
    fn a_file_on_fuse_counts_as_the_users() {
        let user = native_user();
        let file = "/etc/typewhisper/policy.json";
        let fuse = |entry: Entry| Entry {
            user_mounted: true,
            ..entry
        };
        let on_fuse = host().with_file(file, fuse(entry(EntryKind::File, 0, 0o644)), POLICY);
        assert_eq!(
            read(&on_fuse, &Location::native(file), &user),
            Reading::UserWritable
        );
        let folder = host().with("/etc/typewhisper", fuse(entry(EntryKind::Folder, 0, 0o755)));
        assert_eq!(
            read(&folder, &Location::native(file), &user),
            Reading::UserWritable
        );
        // root keeps no settings from itself.
        let root = User {
            uid: 0,
            groups: vec![0],
            unmapped: None,
        };
        let reading = read(&on_fuse, &Location::native(file), &root);
        assert!(matches!(reading, Reading::Object(..)), "{reading:?}");
    }

    #[test]
    fn a_link_to_a_missing_file_keeps_the_settings_blocked() {
        let user = native_user();
        let file = "/etc/typewhisper/policy.json";
        let dangling = host().with_link(file, 0, "/srv/policy.json");
        assert_eq!(
            read(&dangling, &Location::native(file), &user),
            Reading::Unreadable(DANGLING.to_owned())
        );
        // Without the link, there is no policy.
        let mut removed = host();
        removed.entries.remove(Path::new(file));
        removed.contents.remove(Path::new(file));
        assert_eq!(
            read(&removed, &Location::native(file), &user),
            Reading::Missing
        );
        // On the disk as well.
        let dir = folder("dangling");
        let path = dir.join("policy.json");
        std::os::unix::fs::symlink(dir.join("gone.json"), &path).unwrap();
        assert_eq!(read_here(&path), Reading::Unreadable(DANGLING.to_owned()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_link_to_a_missing_folder_keeps_the_settings_blocked() {
        let user = native_user();
        let file = Location::native("/etc/typewhisper/policy.json");
        let dangling = Reading::Unreadable(DANGLING.to_owned());
        let company = host().with("/etc/company", entry(EntryKind::Folder, 0, 0o755));
        for target in ["/etc/company/typewhisper", "company/typewhisper"] {
            let gone = company.clone().with_link("/etc/typewhisper", 0, target);
            assert_eq!(read(&gone, &file, &user), dangling, "{target}");
            // The folder is there, the file in it is not: no policy.
            let empty = gone.with(
                "/etc/company/typewhisper",
                entry(EntryKind::Folder, 0, 0o755),
            );
            assert_eq!(read(&empty, &file, &user), Reading::Missing, "{target}");
        }
        // On the disk, where `lstat` of the whole path follows the link.
        let dir = folder("gone-folder");
        let sub = dir.join("sub");
        std::os::unix::fs::symlink(dir.join("gone"), &sub).unwrap();
        let path = sub.join("policy.json");
        assert_eq!(read_here(&path), dangling);
        std::fs::create_dir(dir.join("gone")).unwrap();
        assert_eq!(read_here(&path), Reading::Missing);
        // A missing file with no link on its path is no policy either.
        assert_eq!(read_here(&dir.join("policy.json")), Reading::Missing);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn in_flatpak_a_link_to_a_missing_folder_keeps_the_settings_blocked() {
        let user = flatpak_user();
        let link = "/run/host/etc/typewhisper";
        let host_etc = || {
            Fake::default()
                .with("/", entry(EntryKind::Folder, ME, 0o755))
                .with("/run", entry(EntryKind::Folder, ME, 0o700))
                .with("/run/host", entry(EntryKind::Folder, ME, 0o755))
                .with("/run/host/etc", entry(EntryKind::Folder, NOBODY, 0o755))
                .with(
                    "/run/host/etc/company",
                    entry(EntryKind::Folder, NOBODY, 0o755),
                )
        };
        // A relative link, which Flatpak follows, and an absolute one, which
        // it cannot: either way the settings stay blocked.
        let relative = host_etc().with_link(link, NOBODY, "company/typewhisper");
        assert_eq!(
            read(&relative, &Location::flatpak(), &user),
            Reading::Unreadable(DANGLING.to_owned())
        );
        let absolute = host_etc().with_link(link, NOBODY, "/etc/company/typewhisper");
        assert_eq!(
            read(&absolute, &Location::flatpak(), &user),
            Reading::Unreadable(Problem::LeavesHost.to_string())
        );
        // The folder is there, the file in it is not: no policy.
        let empty = relative.with(
            "/run/host/etc/company/typewhisper",
            entry(EntryKind::Folder, NOBODY, 0o755),
        );
        assert_eq!(read(&empty, &Location::flatpak(), &user), Reading::Missing);
    }

    #[test]
    fn a_file_above_the_limit_is_unreadable() {
        let user = native_user();
        let file = "/etc/typewhisper/policy.json";
        let mut content = POLICY.to_vec();
        content.resize(MAX_FILE as usize, b' ');
        let largest = host().with_file(file, entry(EntryKind::File, 0, 0o644), &content);
        let reading = read(&largest, &Location::native(file), &user);
        assert!(matches!(reading, Reading::Object(..)), "{reading:?}");
        content.push(b' ');
        let larger = host().with_file(file, entry(EntryKind::File, 0, 0o644), &content);
        assert_eq!(
            read(&larger, &Location::native(file), &user),
            Reading::Unreadable("the file is larger than 1 MiB".to_owned())
        );
    }

    #[test]
    fn a_fifo_without_a_writer_does_not_block_the_read() {
        let dir = folder("fifo");
        let path = dir.join("policy.json");
        let c_path = c_path(&path).unwrap();
        // SAFETY: the path is a valid C string for the call.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o644) }, 0);
        let (sender, receiver) = std::sync::mpsc::channel();
        let fifo = path.clone();
        std::thread::spawn(move || sender.send(read_here(&fifo)));
        let reading = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("opening the FIFO blocked");
        assert_eq!(
            reading,
            Reading::Unreadable("the policy is not a regular file".to_owned())
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_replaced_while_it_is_read_is_read_again() {
        let user = native_user();
        let file = Location::native("/etc/typewhisper/policy.json");
        // Replaced twice, as by an editor that saves twice: read the third
        // time.
        let twice = host();
        twice.replaced.set(2);
        let reading = read(&twice, &file, &user);
        assert!(matches!(reading, Reading::Object(..)), "{reading:?}");
        assert_eq!(twice.opened.get(), 3);
        let always = host();
        always.replaced.set(3);
        assert_eq!(
            read(&always, &file, &user),
            Reading::Unreadable(Problem::Changed.to_string())
        );
    }

    const ME: u32 = 1000;
    const NOBODY: u32 = 65534;
    const POLICY: &[u8] = br#"{"AllowModelDownloads": false}"#;

    fn native_user() -> User {
        User {
            uid: ME,
            groups: vec![ME],
            unmapped: None,
        }
    }

    fn flatpak_user() -> User {
        User {
            uid: ME,
            groups: vec![ME],
            unmapped: Some((NOBODY, NOBODY)),
        }
    }

    /// A file, folder or link of `owner` and the owner's group.
    fn entry(kind: EntryKind, owner: u32, mode: u32) -> Entry {
        Entry {
            kind,
            owner,
            group: owner,
            mode,
            dev: 1,
            ino: 0,
            user_mounted: false,
        }
    }

    /// Files, folders and links for a test.
    #[derive(Clone, Default)]
    struct Fake {
        entries: BTreeMap<PathBuf, Entry>,
        links: BTreeMap<PathBuf, PathBuf>,
        contents: BTreeMap<PathBuf, Vec<u8>>,
        /// How many more times the path leads to another file than the
        /// one opened, as when it is replaced meanwhile.
        replaced: std::cell::Cell<usize>,
        opened: std::cell::Cell<usize>,
    }

    impl Fake {
        fn with(mut self, path: &str, mut entry: Entry) -> Self {
            let path = PathBuf::from(path);
            entry.ino = self
                .entries
                .get(&path)
                .map_or(self.entries.len() as u64 + 1, |e| e.ino);
            self.links.remove(&path);
            self.entries.insert(path, entry);
            self
        }

        fn with_file(mut self, path: &str, entry: Entry, content: &[u8]) -> Self {
            self.contents.insert(PathBuf::from(path), content.to_vec());
            self.with(path, entry)
        }

        fn with_link(self, path: &str, owner: u32, target: &str) -> Self {
            let mut fake = self.with(path, entry(EntryKind::Link, owner, 0o777));
            fake.links
                .insert(PathBuf::from(path), PathBuf::from(target));
            fake
        }

        /// Where a path leads, as the kernel follows it.
        fn resolve(&self, path: &Path) -> io::Result<PathBuf> {
            let mut at = PathBuf::from("/");
            let mut pending = names(path);
            let mut links = 0;
            while let Some(name) = pending.pop() {
                match name {
                    Name::Parent => {
                        at.pop();
                    }
                    Name::Child(name) => {
                        let next = at.join(name);
                        let Some(target) = self.links.get(&next) else {
                            at = next;
                            continue;
                        };
                        links += 1;
                        if links > MAX_LINKS {
                            return Err(io::Error::other("loop"));
                        }
                        if target.is_absolute() {
                            at = PathBuf::from("/");
                        }
                        pending.extend(names(target));
                    }
                }
            }
            Ok(at)
        }
    }

    impl FileSystem for Fake {
        type File = io::Cursor<Vec<u8>>;

        fn open(&self, path: &Path) -> io::Result<(Self::File, Entry)> {
            let real = self.resolve(path)?;
            let content = self.contents.get(&real).ok_or(ErrorKind::NotFound)?;
            self.opened.set(self.opened.get() + 1);
            Ok((io::Cursor::new(content.clone()), self.entries[&real]))
        }

        fn entry(&self, path: &Path) -> io::Result<Entry> {
            let mut entry = *self.entries.get(path).ok_or(ErrorKind::NotFound)?;
            if entry.kind == EntryKind::File && self.replaced.get() > 0 {
                self.replaced.set(self.replaced.get() - 1);
                entry.ino += 1000;
            }
            Ok(entry)
        }

        fn link_target(&self, path: &Path) -> io::Result<PathBuf> {
            self.links
                .get(path)
                .cloned()
                .ok_or_else(|| ErrorKind::InvalidInput.into())
        }

        fn writable(&self, _: &Path) -> bool {
            false
        }
    }

    /// A Flatpak sandbox with the host's /etc and a policy of root's.
    fn sandbox() -> Fake {
        Fake::default()
            .with("/", entry(EntryKind::Folder, ME, 0o755))
            .with("/run", entry(EntryKind::Folder, ME, 0o700))
            .with("/run/host", entry(EntryKind::Folder, ME, 0o755))
            .with("/run/host/etc", entry(EntryKind::Folder, NOBODY, 0o755))
            .with(
                "/run/host/etc/typewhisper",
                entry(EntryKind::Folder, NOBODY, 0o755),
            )
            .with_file(
                "/run/host/etc/typewhisper/policy.json",
                entry(EntryKind::File, NOBODY, 0o644),
                POLICY,
            )
    }

    /// A computer with a policy of root's.
    fn host() -> Fake {
        Fake::default()
            .with("/", entry(EntryKind::Folder, 0, 0o755))
            .with("/etc", entry(EntryKind::Folder, 0, 0o755))
            .with("/etc/typewhisper", entry(EntryKind::Folder, 0, 0o755))
            .with_file(
                "/etc/typewhisper/policy.json",
                entry(EntryKind::File, 0, 0o644),
                POLICY,
            )
    }

    #[test]
    fn skips_a_byte_order_mark_and_reports_keys_set_twice() {
        let text = "\u{feff}{\"AllowPluginDownloads\": true, \"_c\": 1, \"_c\": 2, \"AllowPluginDownloads\": false, \"Recommended\": {\"LaunchAtLogin\": true, \"LaunchAtLogin\": false}}";
        let reading = parse(text.as_bytes());
        let Reading::Object(_, repeated) = &reading else {
            panic!("{reading:?}");
        };
        assert_eq!(
            repeated,
            &[
                vec!["_c"],
                vec!["AllowPluginDownloads"],
                vec!["Recommended", "LaunchAtLogin"]
            ]
        );
        let s = validate(reading);
        // The last value counts.
        assert_eq!(
            s.enforced(ALLOW_PLUGIN_DOWNLOADS),
            Some(&Value::Boolean(false))
        );
        assert_eq!(s.recommended(LAUNCH_AT_LOGIN), Some(&Value::Boolean(false)));
        assert_eq!(
            messages(&s),
            [
                "AllowPluginDownloads is set more than once; only its last value is read.",
                "Recommended.LaunchAtLogin is set more than once; only its last value is read."
            ]
        );
        assert_eq!(
            parse(b"[1]"),
            Reading::Unreadable("the file is not a JSON object".to_owned())
        );
        assert!(matches!(parse(b"\xEF\xBB"), Reading::Unreadable(_)));
    }

    #[test]
    fn debug_output_hides_the_license_key() {
        let s =
            snapshot(json!({"ManagedLicenseKey": "TW-SECRET-1234", "AllowPluginDownloads": false}));
        assert_eq!(
            s.enforced(MANAGED_LICENSE_KEY),
            Some(&Value::Text("TW-SECRET-1234".to_owned()))
        );
        let shown = format!("{s:?}");
        assert!(!shown.contains("TW-SECRET-1234"), "{shown}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(shown.contains("Boolean(false)"), "{shown}");
        let reading = parse(br#"{"ManagedLicenseKey": "TW-SECRET-1234"}"#);
        let shown = format!("{reading:?}");
        assert!(!shown.contains("TW-SECRET-1234"), "{shown}");
        assert!(shown.contains("ManagedLicenseKey"), "{shown}");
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
