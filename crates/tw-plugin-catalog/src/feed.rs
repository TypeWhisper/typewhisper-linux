//! The types of `plugins-v1.json` and the checks every entry has to pass.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::system::Runtime;
use crate::version::Version;
use crate::{
    ADDON_PREFIX, MAX_FEED_BYTES, MAX_PACKAGE_BYTES, PACKAGE_PREFIX, RELEASE_DOWNLOAD_PREFIX,
    SCHEMA_VERSION,
};

/// The catalog as the app reads it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    /// The entries that passed every check, in the order of the feed.
    pub plugins: Vec<Entry>,
    /// The entries that failed a check. The app leaves them out; publishing
    /// refuses a feed with any.
    pub rejected: Vec<EntryError>,
}

impl Catalog {
    /// Reads a feed. A broken feed fails as a whole; a broken entry only
    /// lands in [`Catalog::rejected`].
    pub fn parse(json: &[u8]) -> Result<Self, FeedError> {
        Self::parse_with(json, None)
    }

    /// Reads a feed from a file in `folder`, for tests. Its downloads may
    /// also be `file://` addresses of files right in that folder, see
    /// [`is_local_download`]; every other rule stays.
    pub fn parse_local(json: &[u8], folder: &Path) -> Result<Self, FeedError> {
        Self::parse_with(json, Some(folder))
    }

    fn parse_with(json: &[u8], folder: Option<&Path>) -> Result<Self, FeedError> {
        if json.len() > MAX_FEED_BYTES {
            return Err(FeedError::TooLarge(json.len()));
        }
        let root: Value = serde_json::from_slice(json).map_err(FeedError::Json)?;
        let Value::Object(root) = root else {
            return Err(FeedError::NotAFeed("the feed is not a JSON object"));
        };
        match root.get("schemaVersion") {
            Some(version) if version.as_u64() == Some(SCHEMA_VERSION) => {}
            Some(other) => return Err(FeedError::SchemaVersion(other.to_string())),
            None => return Err(FeedError::SchemaVersion("nothing".into())),
        }
        let Some(Value::Array(items)) = root.get("plugins") else {
            return Err(FeedError::NotAFeed("`plugins` is missing or not a list"));
        };

        // Two entries for one ID make it unclear which one counts, valid or not.
        let mut ids = HashSet::new();
        for id in items.iter().filter_map(|item| item.get("id")?.as_str()) {
            if !ids.insert(id) {
                return Err(FeedError::Duplicate {
                    field: "id",
                    value: id.to_owned(),
                });
            }
        }

        let mut catalog = Catalog::default();
        for (index, item) in items.iter().enumerate() {
            let checked = Entry::deserialize(item)
                .map_err(|e| e.to_string())
                .and_then(|entry| entry.check(folder).map(|()| entry));
            match checked {
                Ok(entry) => catalog.plugins.push(entry),
                Err(message) => catalog.rejected.push(EntryError {
                    index,
                    id: item.get("id").and_then(Value::as_str).map(str::to_owned),
                    message,
                }),
            }
        }

        // One package or add-on for two plugins is a mistake in the feed, and
        // installing it would not give the user what the second row promised.
        let mut packages = HashSet::new();
        let mut addons = HashSet::new();
        for entry in &catalog.plugins {
            if let Some(package) = &entry.package
                && !packages.insert(package.name.as_str())
            {
                return Err(FeedError::Duplicate {
                    field: "package.name",
                    value: package.name.clone(),
                });
            }
            if let Some(extension) = entry.flatpak.as_ref().and_then(|f| f.extension.as_ref())
                && !addons.insert(extension.as_str())
            {
                return Err(FeedError::Duplicate {
                    field: "flatpak.extension",
                    value: extension.clone(),
                });
            }
        }
        Ok(catalog)
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.plugins.iter().find(|entry| entry.id == id)
    }
}

/// Why a feed cannot be used at all.
#[derive(Debug)]
pub enum FeedError {
    /// More than [`MAX_FEED_BYTES`]; holds the length.
    TooLarge(usize),
    Json(serde_json::Error),
    NotAFeed(&'static str),
    /// `schemaVersion` is not 1; holds what the feed has instead.
    SchemaVersion(String),
    /// Two entries share a plugin ID, or two valid entries a package or add-on.
    Duplicate {
        field: &'static str,
        value: String,
    },
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeedError::TooLarge(len) => {
                write!(
                    f,
                    "the feed has {len} bytes, more than the {MAX_FEED_BYTES} allowed"
                )
            }
            FeedError::Json(e) => write!(f, "the feed is not valid JSON: {e}"),
            FeedError::NotAFeed(why) => f.write_str(why),
            FeedError::SchemaVersion(found) => {
                write!(
                    f,
                    "schemaVersion must be {SCHEMA_VERSION}, the feed has {found}"
                )
            }
            FeedError::Duplicate { field, value } => {
                write!(f, "two plugins have the {field} {value:?}")
            }
        }
    }
}

impl std::error::Error for FeedError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FeedError::Json(e) => Some(e),
            _ => None,
        }
    }
}

/// An entry that failed a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryError {
    /// Position in the feed's `plugins` list, from 0.
    pub index: usize,
    /// The entry's `id`, if it has one that is a string.
    pub id: Option<String>,
    pub message: String,
}

impl fmt::Display for EntryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.id {
            Some(id) => write!(f, "plugin {} ({id}): {}", self.index, self.message),
            None => write!(f, "plugin {}: {}", self.index, self.message),
        }
    }
}

impl std::error::Error for EntryError {}

/// One plugin in the catalog. Fields the app does not know are ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// Same ID as in the plugin's `manifest.json`, for example `com.typewhisper.whisper-cpp`.
    pub id: String,
    pub name: String,
    pub version: Version,
    /// The oldest TypeWhisper that can run this version of the plugin.
    pub min_host_version: Version,
    /// The plugin protocol it speaks; the app runs only its own.
    pub protocol_version: u32,
    pub author: String,
    #[serde(default, skip_serializing_if = "Source::is_official")]
    pub source: Source,
    /// In English.
    pub description: String,
    /// Translations of `description` by language tag, such as `de` or `zh-Hans`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub descriptions: BTreeMap<String, String>,
    /// `transcription`, `llm`, `tts`, `post-processor`, `file-automation`,
    /// `action`, `memory`, `utility`, as on macOS.
    pub categories: Vec<String>,
    pub locality: Locality,
    #[serde(rename = "iconURL", default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(
        rename = "detailsURL",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub details_url: Option<String>,
    /// Contains `linux`.
    pub platforms: Vec<String>,
    /// `x64` and `arm64`, as in the plugin manifests.
    pub supported_architectures: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flatpak: Option<Flatpak>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<Package>,
}

/// How the plugin reaches a Flatpak install of the app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Flatpak {
    /// The add-on's ID, such as `com.typewhisper.TypeWhisper.Plugin.Whisper`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    /// The runtime the downloads were built against, such as `org.gnome.Platform//51`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Runtime>,
    /// The plugin folder as a ZIP, by architecture.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub downloads: BTreeMap<String, Download>,
}

/// A ZIP of the plugin folder in a GitHub release of this repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    pub url: String,
    /// 64 lowercase hexadecimal characters.
    pub sha256: String,
    /// Exact length in bytes.
    pub size: u64,
}

/// The system package of the plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    /// `typewhisper-plugin-<name>`, the same in every format.
    pub name: String,
    /// `deb`, `rpm` and `aur`.
    pub formats: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Locality {
    Local,
    Cloud,
    /// The user chooses a local or a cloud server.
    Configurable,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    Official,
    Community,
}

impl Source {
    fn is_official(&self) -> bool {
        *self == Source::Official
    }
}

impl Entry {
    /// The description in the language the app shows its texts in, otherwise
    /// in English. `languages` is what gettext goes by: a locale
    /// (`de_AT.UTF-8`), a catalog name (`zh_CN`), the list of `LANGUAGE`
    /// (`de_AT:de:en`), or a language tag (`zh-Hans-CN`). The first language
    /// with a description wins; English, `C` and `POSIX` stop the search.
    pub fn description_for(&self, languages: &str) -> &str {
        for language in languages.split(':') {
            let tags = lookup_tags(language);
            // The last tag is the bare language.
            let Some(bare) = tags.last() else {
                continue;
            };
            if ["en", "C", "POSIX"]
                .iter()
                .any(|e| bare.eq_ignore_ascii_case(e))
            {
                break;
            }
            let found = tags.iter().find_map(|tag| {
                self.descriptions
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(tag))
            });
            if let Some((_, text)) = found {
                return text;
            }
        }
        &self.description
    }

    /// Every rule of `docs/plugin-catalog.md` that the types alone do not
    /// enforce. `folder` holds a local feed, whose downloads may lie next to it.
    fn check(&self, folder: Option<&Path>) -> Result<(), String> {
        fn fail(field: &str, problem: &str) -> Result<(), String> {
            Err(format!("{field} {problem}"))
        }
        if !is_plugin_id(&self.id) {
            return fail(
                "id",
                "must be lowercase words separated by dots or hyphens, such as com.typewhisper.groq",
            );
        }
        for (field, text) in [
            ("name", &self.name),
            ("author", &self.author),
            ("description", &self.description),
        ] {
            if text.trim().is_empty() {
                return fail(field, "must not be empty");
            }
        }
        if self.protocol_version == 0 {
            return fail("protocolVersion", "must be 1 or higher");
        }
        for (language, text) in &self.descriptions {
            if !is_language_tag(language) {
                return fail(
                    &format!("descriptions.{language}"),
                    "is not a language tag such as de or zh-Hans",
                );
            }
            if text.trim().is_empty() {
                return fail(&format!("descriptions.{language}"), "must not be empty");
            }
        }
        check_names("categories", &self.categories, is_word)?;
        for (field, url) in [
            ("iconURL", &self.icon_url),
            ("detailsURL", &self.details_url),
        ] {
            if let Some(url) = url
                && !is_https_url(url)
            {
                return fail(field, "must be an https:// address");
            }
        }
        check_names("platforms", &self.platforms, is_word)?;
        if !self.platforms.iter().any(|p| p == "linux") {
            return fail("platforms", "must contain linux");
        }
        check_names(
            "supportedArchitectures",
            &self.supported_architectures,
            is_architecture,
        )?;
        if self.flatpak.is_none() && self.package.is_none() {
            return fail("the entry", "needs flatpak, package or both");
        }
        if let Some(flatpak) = &self.flatpak {
            self.check_flatpak(flatpak, folder)?;
        }
        if let Some(package) = &self.package {
            if !package
                .name
                .strip_prefix(PACKAGE_PREFIX)
                .is_some_and(is_word)
            {
                return fail(
                    "package.name",
                    &format!("must be {PACKAGE_PREFIX}<name> in lowercase"),
                );
            }
            check_names("package.formats", &package.formats, is_word)?;
        }
        Ok(())
    }

    fn check_flatpak(&self, flatpak: &Flatpak, folder: Option<&Path>) -> Result<(), String> {
        if flatpak.extension.is_none() && flatpak.downloads.is_empty() {
            return Err("flatpak needs extension, downloads or both".into());
        }
        if let Some(extension) = &flatpak.extension
            && !extension
                .strip_prefix(ADDON_PREFIX)
                .is_some_and(is_flatpak_id_part)
        {
            return Err(format!(
                "flatpak.extension must be {ADDON_PREFIX}<Name>, with letters, digits and _ in the name"
            ));
        }
        if !flatpak.downloads.is_empty() && flatpak.runtime.is_none() {
            return Err("flatpak.runtime is needed for the downloads".into());
        }
        for (architecture, download) in &flatpak.downloads {
            let field = format!("flatpak.downloads.{architecture}");
            if !self.supported_architectures.contains(architecture) {
                return Err(format!(
                    "{field} is for an architecture that supportedArchitectures leaves out"
                ));
            }
            let local = folder.is_some_and(|folder| is_local_download(&download.url, folder));
            if !is_release_download(&download.url) && !local {
                return Err(format!(
                    "{field}.url must be {RELEASE_DOWNLOAD_PREFIX}<tag>/<file>"
                ));
            }
            if !is_sha256(&download.sha256) {
                return Err(format!(
                    "{field}.sha256 must be 64 lowercase hexadecimal characters"
                ));
            }
            if !(1..=MAX_PACKAGE_BYTES).contains(&download.size) {
                return Err(format!(
                    "{field}.size must be between 1 and {MAX_PACKAGE_BYTES} bytes"
                ));
            }
        }
        Ok(())
    }
}

/// The `descriptions` keys to try for one language, most specific first:
/// `de_AT.UTF-8` gives `de-AT`, `de`, and `zh-Hans-CN` gives `zh-Hans-CN`,
/// `zh-Hans`, `zh`. macOS keys Chinese by script, while Linux locales name the
/// region, so Chinese without a script gets one from its region as in CLDR:
/// `zh_TW` gives `zh-TW`, `zh-Hant`, `zh`. A malformed language gives none.
fn lookup_tags(language: &str) -> Vec<String> {
    let base = language.split(['.', '@']).next().unwrap_or_default();
    let subtags: Vec<&str> = base.split(['_', '-']).collect();
    if subtags.iter().any(|subtag| subtag.is_empty()) {
        return Vec::new();
    }
    let mut tags: Vec<String> = (1..=subtags.len())
        .rev()
        .map(|len| subtags[..len].join("-"))
        .collect();
    let has_script = subtags[1..].iter().any(|subtag| subtag.len() == 4);
    if subtags[0].eq_ignore_ascii_case("zh") && !has_script {
        let traditional = subtags[1..].iter().any(|region| {
            ["TW", "HK", "MO"]
                .iter()
                .any(|r| region.eq_ignore_ascii_case(r))
        });
        let script = if traditional { "zh-Hant" } else { "zh-Hans" };
        // After the region, before the bare language; a bare `zh` tries
        // itself first.
        let bare = tags.len() - 1;
        if bare == 0 {
            tags.push(script.to_owned());
        } else {
            tags.insert(bare, script.to_owned());
        }
    }
    tags
}

/// A list of names: not empty, each well formed and only once. Names the app
/// does not know are allowed, so a newer feed can add some.
fn check_names(field: &str, names: &[String], valid: fn(&str) -> bool) -> Result<(), String> {
    if names.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if let Some(bad) = names.iter().find(|name| !valid(name)) {
        return Err(format!("{field} has the malformed name {bad:?}"));
    }
    let mut seen = HashSet::new();
    if let Some(twice) = names.iter().find(|name| !seen.insert(name.as_str())) {
        return Err(format!("{field} has {twice:?} twice"));
    }
    Ok(())
}

fn is_lower_alnum(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// Lowercase letters and digits in groups joined by single hyphens.
fn is_word(text: &str) -> bool {
    text.split('-').all(is_lower_alnum)
}

/// At least two groups of lowercase letters and digits joined by dots or
/// hyphens, as the Windows catalog requires.
fn is_plugin_id(text: &str) -> bool {
    text.split(['.', '-']).count() >= 2 && text.split(['.', '-']).all(is_lower_alnum)
}

/// `x64`, `arm64`, or a name a later feed adds, such as `riscv64`.
fn is_architecture(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// One part of a Flatpak ID: letters, digits and `_`, not starting with a digit.
pub(crate) fn is_flatpak_id_part(text: &str) -> bool {
    text.bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// A SHA-256 digest as `sha256sum` prints it.
fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `de`, `pt-BR`, `zh-Hans`.
fn is_language_tag(text: &str) -> bool {
    let mut parts = text.split('-');
    let language = parts.next().unwrap_or_default();
    (2..=3).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_lowercase())
        && parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// An `https://` address with a plain host name and nothing that needs escaping.
fn is_https_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && url
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>' | b'\\'))
}

/// An asset of a release of this repository, as `<prefix><tag>/<file>`. GitHub
/// answers with a redirect to its asset storage; the downloader follows it and
/// only has to stay on HTTPS.
pub fn is_release_download(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(RELEASE_DOWNLOAD_PREFIX) else {
        return false;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    segments.len() == 2 && segments.iter().all(|segment| is_file_name(segment))
}

/// A `file://` address of a file right in `folder`, named as a release
/// asset may be. Only a feed that is a file itself, as in tests, may name
/// such downloads; see [`Catalog::parse_local`].
pub fn is_local_download(url: &str, folder: &Path) -> bool {
    let Some(folder) = folder.to_str() else {
        return false;
    };
    url.strip_prefix("file://")
        .and_then(|path| path.strip_prefix(folder.trim_end_matches('/')))
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(is_file_name)
}

/// Letters, digits, `_`, `+`, `-` and dots, never two dots in a row, not
/// starting with a dot: a name that cannot leave its folder.
fn is_file_name(segment: &str) -> bool {
    let mut bytes = segment.bytes();
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-');
    bytes.next().is_some_and(allowed)
        && bytes.all(|b| allowed(b) || b == b'.')
        && !segment.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A valid entry with every field, to break one at a time.
    fn whisper() -> Value {
        json!({
            "id": "com.typewhisper.whisper-cpp",
            "name": "Whisper",
            "version": "0.2.0",
            "minHostVersion": "0.1.0",
            "protocolVersion": 1,
            "author": "TypeWhisper",
            "description": "Local speech recognition for 99 languages.",
            "descriptions": {"de": "Lokale Spracherkennung für 99 Sprachen.", "zh-Hans": "本地语音识别。"},
            "categories": ["transcription"],
            "locality": "local",
            "iconURL": "https://www.typewhisper.com/brand-logos/whisper/logo.svg",
            "detailsURL": "https://www.typewhisper.com/addons/whisper/",
            "platforms": ["linux"],
            "supportedArchitectures": ["x64", "arm64"],
            "flatpak": {
                "extension": "com.typewhisper.TypeWhisper.Plugin.Whisper",
                "runtime": "org.gnome.Platform//51",
                "downloads": {
                    "x64": {
                        "url": "https://github.com/TypeWhisper/typewhisper-linux/releases/download/plugin-whisper-cpp-v0.2.0/com.typewhisper.whisper-cpp-0.2.0-flatpak-gnome51-x64.zip",
                        "sha256": "a".repeat(64),
                        "size": 4_200_000
                    },
                    "arm64": {
                        "url": "https://github.com/TypeWhisper/typewhisper-linux/releases/download/plugin-whisper-cpp-v0.2.0/com.typewhisper.whisper-cpp-0.2.0-flatpak-gnome51-arm64.zip",
                        "sha256": "0123456789abcdef".repeat(4),
                        "size": 3_900_000
                    }
                }
            },
            "package": {"name": "typewhisper-plugin-whisper", "formats": ["deb", "rpm", "aur"]}
        })
    }

    fn feed(plugins: Vec<Value>) -> Vec<u8> {
        serde_json::to_vec(&json!({"schemaVersion": 1, "plugins": plugins})).unwrap()
    }

    /// Changes one field of the valid entry and returns why the catalog rejects it.
    fn rejection(change: impl FnOnce(&mut Value)) -> String {
        let mut entry = whisper();
        change(&mut entry);
        let catalog = Catalog::parse(&feed(vec![entry])).unwrap();
        assert!(catalog.plugins.is_empty(), "the changed entry was accepted");
        catalog.rejected[0].message.clone()
    }

    #[test]
    fn reads_a_complete_entry() {
        let catalog = Catalog::parse(&feed(vec![whisper()])).unwrap();
        assert!(catalog.rejected.is_empty(), "{:?}", catalog.rejected);
        let entry = catalog.get("com.typewhisper.whisper-cpp").unwrap();
        assert_eq!(entry.version, Version::parse("0.2").unwrap());
        assert_eq!(entry.source, Source::Official);
        assert_eq!(entry.locality, Locality::Local);
        let flatpak = entry.flatpak.as_ref().unwrap();
        assert_eq!(
            flatpak.runtime.as_ref().unwrap().to_string(),
            "org.gnome.Platform//51"
        );
        assert_eq!(flatpak.downloads["arm64"].size, 3_900_000);
        assert_eq!(
            entry.package.as_ref().unwrap().formats,
            ["deb", "rpm", "aur"]
        );
    }

    #[test]
    fn writes_what_it_reads() {
        let mut community = whisper();
        community["id"] = json!("com.example.thing");
        community["source"] = json!("community");
        community["flatpak"] = json!({"extension": "com.typewhisper.TypeWhisper.Plugin.Thing"});
        community["package"] = Value::Null;
        let catalog = Catalog::parse(&feed(vec![whisper(), community])).unwrap();
        assert!(catalog.rejected.is_empty(), "{:?}", catalog.rejected);
        let written =
            serde_json::to_vec(&json!({"schemaVersion": 1, "plugins": catalog.plugins})).unwrap();
        assert_eq!(Catalog::parse(&written).unwrap(), catalog);
        // Defaults stay out of the written feed.
        let text = String::from_utf8(written).unwrap();
        assert_eq!(text.matches("\"source\"").count(), 1);
        assert!(!text.contains("null"));
    }

    #[test]
    fn ignores_fields_it_does_not_know() {
        let mut entry = whisper();
        entry["downloadCount"] = json!(1234);
        entry["flatpak"]["signature"] = json!("…");
        let mut root = json!({"schemaVersion": 1, "plugins": [entry], "generated": "2026-12-01"});
        root["signedBy"] = json!("someone");
        let catalog = Catalog::parse(&serde_json::to_vec(&root).unwrap()).unwrap();
        assert_eq!(catalog.plugins.len(), 1);
    }

    #[test]
    fn allows_names_a_later_feed_may_add() {
        let mut entry = whisper();
        entry["categories"] = json!(["transcription", "translation"]);
        entry["platforms"] = json!(["linux", "freebsd"]);
        entry["supportedArchitectures"] = json!(["x64", "arm64", "riscv64"]);
        entry["package"]["formats"] = json!(["deb", "rpm", "aur", "nix"]);
        let catalog = Catalog::parse(&feed(vec![entry])).unwrap();
        assert!(catalog.rejected.is_empty(), "{:?}", catalog.rejected);
    }

    #[test]
    fn requires_every_mandatory_field() {
        for field in [
            "id",
            "name",
            "version",
            "minHostVersion",
            "protocolVersion",
            "author",
            "description",
            "categories",
            "locality",
            "platforms",
            "supportedArchitectures",
        ] {
            let message = rejection(|e| {
                e.as_object_mut().unwrap().remove(field);
            });
            assert!(message.contains(field), "{field}: {message}");
        }
        for (path, field) in [
            ("flatpak", "runtime"),
            ("package", "name"),
            ("package", "formats"),
        ] {
            let message = rejection(|e| {
                e[path].as_object_mut().unwrap().remove(field);
            });
            assert!(message.contains(field), "{path}.{field}: {message}");
        }
        for field in ["url", "sha256", "size"] {
            let message = rejection(|e| {
                e["flatpak"]["downloads"]["x64"]
                    .as_object_mut()
                    .unwrap()
                    .remove(field);
            });
            assert!(message.contains(field), "{field}: {message}");
        }
    }

    #[test]
    fn treats_the_optional_fields_as_optional() {
        let mut entry = whisper();
        let object = entry.as_object_mut().unwrap();
        for field in ["descriptions", "iconURL", "detailsURL", "package"] {
            object.remove(field);
        }
        entry["flatpak"] = json!({"extension": "com.typewhisper.TypeWhisper.Plugin.Whisper"});
        let catalog = Catalog::parse(&feed(vec![entry])).unwrap();
        assert!(catalog.rejected.is_empty(), "{:?}", catalog.rejected);
        let entry = &catalog.plugins[0];
        assert!(entry.descriptions.is_empty() && entry.icon_url.is_none());
        assert_eq!(entry.source, Source::Official);
    }

    #[test]
    fn checks_ids_names_and_texts() {
        for id in [
            "whisper",
            "Com.TypeWhisper.X",
            "com..x",
            "com.x.",
            "-com.x",
            "com.x y",
            "com/x",
            "",
        ] {
            let message = rejection(|e| e["id"] = json!(id));
            assert!(message.starts_with("id "), "{id:?}: {message}");
        }
        assert!(rejection(|e| e["name"] = json!("  ")).starts_with("name "));
        assert!(rejection(|e| e["author"] = json!("")).starts_with("author "));
        assert!(rejection(|e| e["description"] = json!("")).starts_with("description "));
        assert!(rejection(|e| e["descriptions"]["de"] = json!(" ")).contains("descriptions.de"));
        assert!(
            rejection(|e| e["descriptions"]["German"] = json!("Deutsch"))
                .contains("descriptions.German")
        );
        assert!(rejection(|e| e["protocolVersion"] = json!(0)).starts_with("protocolVersion "));
        assert!(rejection(|e| e["protocolVersion"] = json!(-1)).contains("invalid value"));
    }

    #[test]
    fn checks_versions() {
        for bad in ["0.2.0-beta", "v0.2", "0.2.", "", "1.2.3.4.5"] {
            let message = rejection(|e| e["version"] = json!(bad));
            assert!(message.contains("not a version"), "{bad:?}: {message}");
            let message = rejection(|e| e["minHostVersion"] = json!(bad));
            assert!(message.contains("not a version"), "{bad:?}: {message}");
        }
        assert!(rejection(|e| e["version"] = json!(2)).contains("invalid type"));
    }

    #[test]
    fn checks_the_name_lists() {
        assert!(rejection(|e| e["categories"] = json!([])).starts_with("categories "));
        assert!(rejection(|e| e["categories"] = json!(["Transcription"])).contains("malformed"));
        assert!(rejection(|e| e["categories"] = json!(["llm", "llm"])).contains("twice"));
        assert!(rejection(|e| e["platforms"] = json!(["windows"])).contains("must contain linux"));
        assert!(rejection(|e| e["supportedArchitectures"] = json!([])).contains("empty"));
        assert!(
            rejection(|e| e["supportedArchitectures"] = json!(["x86-64"])).contains("malformed")
        );
        assert!(rejection(|e| e["package"]["formats"] = json!([])).contains("package.formats"));
        assert!(rejection(|e| e["locality"] = json!("hybrid")).contains("unknown variant"));
        assert!(rejection(|e| e["source"] = json!("partner")).contains("unknown variant"));
    }

    #[test]
    fn accepts_only_https_addresses_for_icons_and_details() {
        for url in [
            "http://www.typewhisper.com/x.svg",
            "https://",
            "https:///x",
            "https://user@host/x",
            "https://host:443/x",
            "https://host/a b",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            let message = rejection(|e| e["iconURL"] = json!(url));
            assert!(message.starts_with("iconURL "), "{url:?}: {message}");
            let message = rejection(|e| e["detailsURL"] = json!(url));
            assert!(message.starts_with("detailsURL "), "{url:?}: {message}");
        }
    }

    #[test]
    fn accepts_downloads_only_from_this_repositorys_releases() {
        let base = RELEASE_DOWNLOAD_PREFIX;
        assert!(is_release_download(&format!(
            "{base}plugin-groq-v0.1.0/groq+1_x-64.zip"
        )));
        for url in [
            "http://github.com/TypeWhisper/typewhisper-linux/releases/download/t/f.zip".to_string(),
            "https://github.com/TypeWhisper/typewhisper-mac/releases/download/t/f.zip".to_string(),
            "https://github.com/TypeWhisper/typewhisper-linux/releases/latest/f.zip".to_string(),
            "https://github.com.evil.example/TypeWhisper/typewhisper-linux/releases/download/t/f.zip".to_string(),
            "https://github.com:443/TypeWhisper/typewhisper-linux/releases/download/t/f.zip".to_string(),
            format!("{base}f.zip"),
            format!("{base}t/sub/f.zip"),
            format!("{base}t/"),
            format!("{base}/f.zip"),
            format!("{base}t/../f.zip"),
            format!("{base}t/f..zip"),
            format!("{base}t/.hidden"),
            format!("{base}t/f.zip?x=1"),
            format!("{base}t/f.zip#x"),
            format!("{base}t/f%2F.zip"),
            format!("{base}t/f.zip "),
        ] {
            assert!(!is_release_download(&url), "{url}");
            let message = rejection(|e| e["flatpak"]["downloads"]["x64"]["url"] = json!(url));
            assert!(message.contains("downloads.x64.url"), "{url}: {message}");
        }
    }

    #[test]
    fn a_local_feed_may_name_files_next_to_it() {
        let folder = Path::new("/home/me/feed");
        let local = |url: &str| {
            let mut entry = whisper();
            entry["flatpak"]["downloads"]["x64"]["url"] = json!(url);
            (
                Catalog::parse(&feed(vec![entry.clone()])).unwrap(),
                Catalog::parse_local(&feed(vec![entry]), folder).unwrap(),
            )
        };
        let (online, offline) = local("file:///home/me/feed/groq-0.1.0-x64.zip");
        // Only a feed read from a file takes them.
        assert!(online.plugins.is_empty());
        assert_eq!(offline.plugins.len(), 1);
        assert!(is_local_download(
            "file:///home/me/feed/f.zip",
            Path::new("/home/me/feed/")
        ));
        for url in [
            "file:///home/me/feed/sub/f.zip",
            "file:///home/me/feed/../f.zip",
            "file:///home/me/feed/.hidden.zip",
            "file:///home/me/feedx/f.zip",
            "file:///home/me/f.zip",
            "file:///etc/passwd",
            "file://home/me/feed/f.zip",
            "http:///home/me/feed/f.zip",
        ] {
            assert!(!is_local_download(url, folder), "{url}");
            let (_, offline) = local(url);
            assert!(offline.plugins.is_empty(), "{url}");
        }
        // Release downloads stay fine in a local feed.
        assert_eq!(
            Catalog::parse_local(&feed(vec![whisper()]), folder)
                .unwrap()
                .plugins
                .len(),
            1
        );
    }

    #[test]
    fn checks_checksums_and_sizes() {
        for sha in [
            "A".repeat(64),
            "a".repeat(63),
            "a".repeat(65),
            "g".repeat(64),
            String::new(),
        ] {
            let message = rejection(|e| e["flatpak"]["downloads"]["arm64"]["sha256"] = json!(sha));
            assert!(
                message.contains("downloads.arm64.sha256"),
                "{sha}: {message}"
            );
        }
        for size in [json!(0), json!(MAX_PACKAGE_BYTES + 1)] {
            let message = rejection(|e| e["flatpak"]["downloads"]["x64"]["size"] = size.clone());
            assert!(message.contains("downloads.x64.size"), "{size}: {message}");
        }
        for size in [json!(-1), json!(1.5), json!("12")] {
            let message = rejection(|e| e["flatpak"]["downloads"]["x64"]["size"] = size.clone());
            assert!(message.contains("invalid"), "{size}: {message}");
        }
        let biggest = Catalog::parse(&feed(vec![{
            let mut e = whisper();
            e["flatpak"]["downloads"]["x64"]["size"] = json!(MAX_PACKAGE_BYTES);
            e
        }]))
        .unwrap();
        assert_eq!(biggest.plugins.len(), 1);
    }

    #[test]
    fn checks_the_flatpak_and_package_parts() {
        assert!(
            rejection(|e| {
                e.as_object_mut().unwrap().remove("flatpak");
                e.as_object_mut().unwrap().remove("package");
            })
            .contains("needs flatpak, package or both")
        );
        assert!(
            rejection(|e| e["flatpak"] = json!({"runtime": "org.gnome.Platform//51"}))
                .contains("needs extension, downloads or both")
        );
        for extension in [
            "org.example.Plugin",
            "com.typewhisper.TypeWhisper.Plugin.",
            "com.typewhisper.TypeWhisper.Plugin.1Up",
            "com.typewhisper.TypeWhisper.Plugin.Open-AI",
            "com.typewhisper.TypeWhisper.Plugin.A.B",
        ] {
            let message = rejection(|e| e["flatpak"]["extension"] = json!(extension));
            assert!(
                message.starts_with("flatpak.extension"),
                "{extension}: {message}"
            );
        }
        for runtime in [
            "org.gnome.Platform",
            "org.gnome.Platform//",
            "//51",
            "org.gnome.Platform/51",
        ] {
            let message = rejection(|e| e["flatpak"]["runtime"] = json!(runtime));
            assert!(message.contains("runtime"), "{runtime}: {message}");
        }
        assert!(
            rejection(|e| e["supportedArchitectures"] = json!(["x64"]))
                .contains("flatpak.downloads.arm64 is for an architecture")
        );
        for name in [
            "whisper",
            "openssh-server",
            "typewhisper-plugin-",
            "typewhisper-plugin-Whisper",
            "typewhisper-plugin-a_b",
        ] {
            let message = rejection(|e| e["package"]["name"] = json!(name));
            assert!(message.starts_with("package.name"), "{name}: {message}");
        }
    }

    #[test]
    fn keeps_good_entries_next_to_bad_ones() {
        let mut groq = whisper();
        groq["id"] = json!("com.typewhisper.groq");
        groq["flatpak"]["extension"] = json!("com.typewhisper.TypeWhisper.Plugin.Groq");
        groq["package"]["name"] = json!("typewhisper-plugin-groq");
        let broken = json!({"id": "com.typewhisper.broken", "name": "Broken"});
        let catalog = Catalog::parse(&feed(vec![whisper(), broken, json!("text"), groq])).unwrap();
        let ids: Vec<&str> = catalog.plugins.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["com.typewhisper.whisper-cpp", "com.typewhisper.groq"]);
        assert_eq!(catalog.rejected.len(), 2);
        assert_eq!(catalog.rejected[0].index, 1);
        assert_eq!(
            catalog.rejected[0].id.as_deref(),
            Some("com.typewhisper.broken")
        );
        assert_eq!(catalog.rejected[1].index, 2);
        assert_eq!(catalog.rejected[1].id, None);
        assert!(
            catalog.rejected[0]
                .to_string()
                .starts_with("plugin 1 (com.typewhisper.broken): ")
        );
    }

    #[test]
    fn rejects_broken_feeds() {
        let parse = |value: Value| Catalog::parse(&serde_json::to_vec(&value).unwrap());
        assert!(matches!(Catalog::parse(b"{"), Err(FeedError::Json(_))));
        assert!(matches!(
            parse(json!([whisper()])),
            Err(FeedError::NotAFeed(_))
        ));
        assert!(matches!(
            parse(json!({"schemaVersion": 1})),
            Err(FeedError::NotAFeed(_))
        ));
        assert!(matches!(
            parse(json!({"schemaVersion": 1, "plugins": {}})),
            Err(FeedError::NotAFeed(_))
        ));
        for version in [json!(2), json!("1"), json!(1.5), json!(0)] {
            assert!(
                matches!(
                    parse(json!({"schemaVersion": version, "plugins": []})),
                    Err(FeedError::SchemaVersion(_))
                ),
                "{version}"
            );
        }
        let error = parse(json!({"plugins": []})).unwrap_err();
        assert_eq!(
            error.to_string(),
            "schemaVersion must be 1, the feed has nothing"
        );
        // An empty catalog is fine.
        assert_eq!(
            parse(json!({"schemaVersion": 1, "plugins": []})).unwrap(),
            Catalog::default()
        );
    }

    #[test]
    fn rejects_feeds_over_four_mebibytes() {
        let mut big = feed(vec![whisper()]);
        let padding = MAX_FEED_BYTES - big.len();
        big.splice(1..1, std::iter::repeat_n(b' ', padding));
        assert_eq!(big.len(), MAX_FEED_BYTES);
        assert!(Catalog::parse(&big).is_ok());
        big.insert(1, b' ');
        assert!(matches!(Catalog::parse(&big), Err(FeedError::TooLarge(_))));
    }

    #[test]
    fn rejects_duplicates() {
        let mut broken_copy = whisper();
        broken_copy["name"] = json!("");
        let error = Catalog::parse(&feed(vec![whisper(), broken_copy])).unwrap_err();
        assert_eq!(
            error.to_string(),
            "two plugins have the id \"com.typewhisper.whisper-cpp\""
        );

        let mut same_package = whisper();
        same_package["id"] = json!("com.typewhisper.whisper-two");
        same_package["flatpak"]["extension"] = json!("com.typewhisper.TypeWhisper.Plugin.Two");
        assert!(matches!(
            Catalog::parse(&feed(vec![whisper(), same_package.clone()])),
            Err(FeedError::Duplicate {
                field: "package.name",
                ..
            })
        ));

        let mut same_addon = same_package;
        same_addon["flatpak"]["extension"] = json!("com.typewhisper.TypeWhisper.Plugin.Whisper");
        same_addon["package"]["name"] = json!("typewhisper-plugin-two");
        assert!(matches!(
            Catalog::parse(&feed(vec![whisper(), same_addon])),
            Err(FeedError::Duplicate {
                field: "flatpak.extension",
                ..
            })
        ));
    }

    /// An entry with these translations, keyed as on macOS.
    fn translated(descriptions: Value) -> Entry {
        let mut entry = whisper();
        entry["description"] = json!("English");
        entry["descriptions"] = descriptions;
        let catalog = Catalog::parse(&feed(vec![entry])).unwrap();
        catalog.plugins.into_iter().next().unwrap()
    }

    #[test]
    fn picks_the_description_in_the_apps_language() {
        let entry = translated(json!({
            "de": "Deutsch", "es": "Español", "ja": "日本語",
            "zh-Hans": "简体中文", "zh-Hant": "繁體中文", "pt-BR": "Português (Brasil)"
        }));
        let cases = [
            // The app language's catalog name, which `LANGUAGE` then holds.
            ("de", "Deutsch"),
            ("zh_CN", "简体中文"),
            // System locales and `LANGUAGE` values.
            ("de_DE.UTF-8", "Deutsch"),
            ("de_AT", "Deutsch"),
            ("de_AT.UTF-8@euro", "Deutsch"),
            ("ja_JP.UTF-8", "日本語"),
            ("zh_CN.UTF-8", "简体中文"),
            ("zh_SG", "简体中文"),
            ("zh", "简体中文"),
            ("zh_TW", "繁體中文"),
            ("zh_HK.UTF-8", "繁體中文"),
            ("pt_BR", "Português (Brasil)"),
            ("pt_BR.UTF-8", "Português (Brasil)"),
            // Language tags, the script one taking the shorter key.
            ("zh-Hans", "简体中文"),
            ("zh-Hans-CN", "简体中文"),
            ("zh-Hant-TW", "繁體中文"),
            ("de-CH", "Deutsch"),
            // The list of `LANGUAGE`: the first language with a text wins,
            // English stops the search.
            ("de_AT:de:en", "Deutsch"),
            ("fr_FR:es", "Español"),
            ("en_GB:de", "English"),
            ("fr:en:de", "English"),
            (":zh_TW:", "繁體中文"),
            // No text, or English on purpose.
            ("pt_PT", "English"),
            ("fr_FR.UTF-8", "English"),
            ("en_US.UTF-8", "English"),
            ("C.UTF-8", "English"),
            ("POSIX", "English"),
            ("", "English"),
            ("de__AT", "English"),
        ];
        for (languages, expected) in cases {
            assert_eq!(entry.description_for(languages), expected, "{languages:?}");
        }
    }

    #[test]
    fn prefers_the_exact_key_over_a_shorter_or_script_one() {
        let entry = translated(json!({
            "pt": "Português", "pt-BR": "Português (Brasil)",
            "zh": "中文", "zh-CN": "中文（中国）", "zh-Hans": "简体中文"
        }));
        assert_eq!(entry.description_for("pt_BR"), "Português (Brasil)");
        assert_eq!(entry.description_for("pt_PT"), "Português");
        assert_eq!(entry.description_for("zh_CN"), "中文（中国）");
        assert_eq!(entry.description_for("zh_SG"), "简体中文");
        assert_eq!(entry.description_for("zh"), "中文");
        // Traditional Chinese does not fall back to Simplified.
        assert_eq!(entry.description_for("zh_TW"), "中文");
        let simplified_only = translated(json!({"zh-Hans": "简体中文"}));
        assert_eq!(simplified_only.description_for("zh_TW"), "English");
    }
}
