//! The parts of the support report that need neither GTK nor the app's
//! state: the system, how the app is installed, which settings it includes
//! and the managed settings. As on macOS and Windows, the report holds no API
//! keys, no dictated text and no paths other than hints relative to the home
//! folder.

use std::path::Path;

use serde_json::{Map, Value, json};
use tw_platform::files;
use tw_platform::policy::{self, OnLinux, Scope, Snapshot, Status};
use tw_platform::settings::{self, Settings};
use tw_workflows::{ModelChoice, Workflow, Workflows};

use super::log::is_token;

/// The report's format; a change that removes or renames a field counts up.
pub const SCHEMA_VERSION: u32 = 1;

/// The settings the report includes, with their values when they are flags,
/// numbers or identifiers. Lists, texts and folders, such as terminal apps,
/// microphone names or the Watch Folder, are left out.
const SETTINGS: &[&str] = &[
    settings::SELECTED_ENGINE,
    settings::SELECTED_MODEL,
    settings::SELECTED_LANGUAGE,
    settings::SELECTED_TASK,
    settings::DICTATION_HOTKEYS_PAUSED,
    settings::CANCELLATION_BEHAVIOR,
    settings::AUTO_PASTE,
    settings::COPY_INSTEAD_OF_REVIEW,
    settings::LOCK_PASTE_TO_FOCUSED_FIELD,
    settings::PRESERVE_CLIPBOARD,
    settings::APP_FORMATTING,
    settings::STRIP_STANDALONE_VALUE_PERIOD,
    settings::NUMBER_NORMALIZATION,
    settings::NUMBER_NORMALIZATION_MINIMUM,
    settings::SHORT_PHRASE_PUNCTUATION,
    settings::TOGGLE_SILENCE_STOP_ENABLED,
    settings::TOGGLE_SILENCE_STOP_DURATION,
    settings::HISTORY_ENABLED,
    settings::SAVE_AUDIO_WITH_HISTORY,
    settings::HISTORY_RETENTION_DAYS,
    settings::DICTATION_RECOVERY_RETENTION_DAYS,
    settings::FILE_TRANSCRIPTION_AUTO_SAVE,
    settings::FILE_TRANSCRIPTION_AUTO_SAVE_FORMAT,
    settings::FILE_TRANSCRIPTION_ENGINE,
    settings::FILE_TRANSCRIPTION_MODEL,
    settings::FILE_TRANSCRIPTION_LANGUAGE,
    settings::WATCH_FOLDER_OUTPUT_FORMAT,
    settings::WATCH_FOLDER_DELETE_SOURCE,
    settings::WATCH_FOLDER_AUTO_START,
    settings::RECORDER_MIC_ENABLED,
    settings::RECORDER_SYSTEM_AUDIO_ENABLED,
    settings::RECORDER_TRACK_MODE,
    settings::RECORDER_MIC_DUCKING_MODE,
    settings::RECORDER_TRANSCRIPTION_ENABLED,
    settings::MODEL_AUTO_UNLOAD_SECONDS,
    settings::TRANSCRIBE_SHORT_QUIET_CLIPS_AGGRESSIVELY,
    settings::MICROPHONE_PREROLL_ENABLED,
    settings::BLUETOOTH_INSTANT_START_ENABLED,
    settings::MICROPHONE_GAIN_MODE,
    settings::MICROPHONE_BOOST_ENABLED,
    settings::MICROPHONE_MANUAL_GAIN_DB,
    settings::SOUND_FEEDBACK_ENABLED,
    settings::AUDIO_DUCKING_ENABLED,
    settings::AUDIO_DUCKING_LEVEL,
    settings::MEDIA_PAUSE_ENABLED,
    settings::INDICATOR_STYLE,
    settings::INDICATOR_VISIBLE_IN_SCREEN_CAPTURES,
    settings::INDICATOR_TRANSCRIPT_PREVIEW_ENABLED,
    settings::INDICATOR_TRANSCRIPT_PREVIEW_FONT_SIZE_OFFSET,
    settings::LIVE_PREVIEW_ENGINE_ID,
    settings::LIVE_TEXT_PLACEMENT,
    settings::LIVE_TEXT_FLOATING_POSITION,
    settings::INDICATOR_VISIBILITY,
    settings::INDICATOR_DISPLAY,
    settings::OVERLAY_POSITION,
    settings::OVERLAY_ALIGNMENT,
    tw_workflows::DEFAULT_MODEL_AUTOMATIC,
    tw_workflows::SHORT_DICTATION_WORDS,
    settings::PREFERRED_APP_LANGUAGE,
    settings::LAUNCH_AT_LOGIN_USER_CHOICE,
    settings::SETUP_WIZARD_COMPLETED,
    settings::DIAGNOSTIC_LOG_ENABLED,
    settings::DIAGNOSTIC_LOG_RETENTION_DAYS,
    settings::API_SERVER_ENABLED,
    settings::API_SERVER_PORT,
    settings::API_SERVER_REQUIRES_AUTHENTICATION,
];

/// The known settings that are set, by key.
pub fn settings(settings: &Settings) -> Value {
    let mut known = Map::new();
    for key in SETTINGS {
        let value = match settings.value(key) {
            Some(Value::Bool(flag)) => json!(flag),
            Some(Value::Number(number)) => json!(number),
            Some(Value::String(text)) if is_token(text) => json!(text),
            Some(Value::String(_)) => json!("[omitted]"),
            _ => continue,
        };
        known.insert((*key).to_owned(), value);
    }
    Value::Object(known)
}

/// The workflows, as macOS's `DiagnosticWorkflowSnapshot`: how many there
/// are and are on, the language model of those that choose none (`default`,
/// `None` for Automatic), and what each one that is on does. Names are left
/// out, as on Windows, since the user wrote them; identifiers that are not
/// technical are `[omitted]`, see [`identifier`].
pub fn workflows(workflows: &Workflows, default: Option<&ModelChoice>) -> Value {
    let enabled: Vec<Value> = workflows
        .all()
        .iter()
        .filter(|w| w.is_enabled)
        .map(|w| workflow(w, default))
        .collect();
    json!({
        "totalCount": workflows.all().len(),
        "enabledCount": enabled.len(),
        "defaultLLMProviderId": default.and_then(|d| known(Some(&d.provider_id))),
        "defaultLLMCloudModel": default.and_then(|d| known(d.model_id.as_deref())),
        "enabledWorkflows": enabled,
    })
}

/// One workflow that is on, with macOS's field names. The counts are those
/// of a trigger that can start it, as macOS counts. Its shortcut on Linux
/// counts as a hotkey, besides the macOS key combinations it keeps. A
/// workflow without a language model of its own names the default one.
fn workflow(w: &Workflow, default: Option<&ModelChoice>) -> Value {
    let trigger = w.active_trigger();
    let count = |list: fn(&tw_workflows::Trigger) -> usize| trigger.map_or(0, list);
    let (provider, model) = match w.language_model() {
        (Some(provider), model, _) => (Some(provider), model),
        (None, ..) => (
            default.map(|d| d.provider_id.as_str()),
            default.and_then(|d| d.model_id.as_deref()),
        ),
    };
    json!({
        "template": identifier(&w.template),
        "triggerKind": identifier(&w.trigger.kind),
        "triggerAppBundleIdentifierCount": count(|t| t.app_bundle_identifiers.len()),
        "triggerWebsitePatternCount": count(|t| t.website_patterns.len()),
        "triggerHotkeyCount": count(|t| t.hotkeys.len() + usize::from(t.linux_shortcut)),
        "triggerExcludedAppBundleIdentifierCount":
            count(|t| t.excluded_app_bundle_identifiers.len()),
        "triggerExcludedWebsitePatternCount": count(|t| t.excluded_website_patterns.len()),
        "hotkeyBehavior": trigger.map(|t| identifier(&t.hotkey_behavior)),
        "outputFormat": known(w.output.format.as_deref()),
        "outputAutoEnter": w.output.auto_enter,
        "outputAutoEnterMode": w.output.auto_enter_mode().raw(),
        "targetActionPluginId": field(&w.output.extra, "targetActionPluginId"),
        "llmProviderId": known(provider),
        "llmCloudModel": known(model),
        "transcriptionEngineId": field(&w.behavior.extra, "transcriptionEngineId"),
        "transcriptionModelId": field(&w.behavior.extra, "transcriptionModelId"),
        "hasCustomInstruction": w.has_instruction(),
        "hasFineTuning": !w.behavior.fine_tuning.trim().is_empty(),
        // Linux translates with the language model.
        "usesAppleTranslate": false,
    })
}

/// A field macOS keeps that Linux passes on unread, see [`known`].
fn field<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    known(fields.get(key).and_then(Value::as_str))
}

/// A trimmed identifier, or `None` when it is missing or blank, as macOS's
/// `trimmedOrNil`.
fn known(value: Option<&str>) -> Option<&str> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(identifier)
}

/// The managed settings, as macOS's `ManagedPolicyDiagnostics` and the
/// Windows report's `policy` give them: the keys that are set, enforced or
/// recommended, with their values; the enforced keys whose value is invalid;
/// and the findings. Sensitive values, such as `ManagedLicenseKey`, are only
/// `[set]`, and texts other than technical identifiers are `[omitted]`. A
/// key set twice inside a value is left out, as macOS and Windows never
/// report one: its name is the administrator's, not a setting's.
/// `onLinux` says whether a key applies here, has no effect yet, or is
/// ignored, as Advanced › Managed Settings does. `revision` counts the reads
/// that changed the values, from 1 for the first; `readAt` is when the values
/// in use were read; `watching` whether a change of the file is noticed
/// before the next check.
pub fn policy(snapshot: &Snapshot, revision: u64, read_at: Option<&str>, watching: bool) -> Value {
    json!({
        "status": match snapshot.status {
            Status::Absent => "absent",
            Status::Present => "present",
            Status::Unreadable => "unreadable",
        },
        "revision": revision,
        "readAt": read_at,
        "watching": watching,
        "enforced": policy_values(&snapshot.enforced),
        "recommended": policy_values(&snapshot.recommended),
        "invalidEnforced": snapshot.invalid_enforced,
        "issues": snapshot
            .issues
            .iter()
            .filter(|issue| !issue.nested)
            .map(policy_issue)
            .collect::<Vec<_>>(),
    })
}

fn policy_values(values: &std::collections::BTreeMap<String, policy::Value>) -> Vec<Value> {
    values
        .iter()
        .map(|(name, value)| {
            let definition = policy::definition(name);
            let mut entry = Map::new();
            entry.insert("name".to_owned(), json!(name));
            // Only known keys are kept, but a key without a definition would
            // be kept out like a sensitive one, as on Windows.
            match value {
                _ if definition.is_none_or(|d| d.sensitive) => {
                    entry.insert("value".to_owned(), json!("[set]"));
                }
                policy::Value::Boolean(flag) => {
                    entry.insert("value".to_owned(), json!(flag.to_string()));
                }
                policy::Value::Enumeration(number) => {
                    entry.insert("value".to_owned(), json!(number.to_string()));
                }
                policy::Value::Text(text) => {
                    entry.insert("value".to_owned(), json!(identifier(text)));
                }
                policy::Value::List(items) => {
                    let items: Vec<&str> = items.iter().map(|i| identifier(i)).collect();
                    entry.insert("items".to_owned(), json!(items));
                }
            }
            let on_linux = match definition.map(|d| d.on_linux) {
                Some(OnLinux::Applies) => "applies",
                Some(OnLinux::NotYet) => "notYet",
                Some(OnLinux::Never) | None => "ignored",
            };
            entry.insert("onLinux".to_owned(), json!(on_linux));
            Value::Object(entry)
        })
        .collect()
}

/// A finding names keys, never values. A finding about an unknown key
/// carries that key, which comes from outside the known ones and may be
/// private text: only a technical identifier is kept, in the key and the
/// message, as on macOS and Windows. The message is put together with the
/// key that is shown, not patched afterwards.
fn policy_issue(issue: &policy::Issue) -> Value {
    let mut entry = Map::new();
    let mut message = issue.message.clone();
    if let Some(key) = &issue.key {
        let known = policy::definition(key).is_some() || key == policy::RECOMMENDED;
        let safe = if known { key.as_str() } else { identifier(key) };
        message = issue.message_naming(safe);
        entry.insert("key".to_owned(), json!(safe));
    }
    if let Some(scope) = issue.scope {
        let scope = match scope {
            Scope::Enforced => "enforced",
            Scope::Recommended => "recommended",
        };
        entry.insert("scope".to_owned(), json!(scope));
    }
    entry.insert("message".to_owned(), json!(message));
    Value::Object(entry)
}

/// A technical identifier, such as a plugin or model ID, as it is; paths,
/// URLs and free text as `[omitted]`. The rule of macOS's and Windows's
/// `identifier`.
pub fn identifier(value: &str) -> &str {
    let drive = {
        let mut chars = value.chars();
        matches!((chars.next(), chars.next()), (Some(c), Some(':')) if c.is_ascii_alphabetic())
    };
    let kept = (1..=160).contains(&value.chars().count())
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !value.contains("..")
        && !drive
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | ':'));
    if kept { value } else { "[omitted]" }
}

/// How the app was installed: `flatpak`, `package` for a system folder,
/// `development` otherwise.
pub fn packaging(executable: Option<&Path>) -> &'static str {
    if Path::new("/.flatpak-info").exists() {
        return "flatpak";
    }
    match executable {
        Some(path) if path.starts_with("/usr") || path.starts_with("/opt") => "package",
        _ => "development",
    }
}

/// The fields of an os-release file that name the system.
pub fn os_release(text: &str) -> Value {
    let mut fields = Map::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let name = match key.trim() {
            "NAME" => "name",
            "PRETTY_NAME" => "prettyName",
            "ID" => "id",
            "ID_LIKE" => "idLike",
            "VERSION_ID" => "versionId",
            "VARIANT_ID" => "variantId",
            _ => continue,
        };
        let value = value.trim().trim_matches(['"', '\'']);
        fields.insert(name.to_owned(), json!(value));
    }
    Value::Object(fields)
}

/// The host's os-release: inside Flatpak that of the host, which the
/// sandbox shows under `/run/host`, and that of the runtime.
pub fn system_release() -> Value {
    let read = |path: &str| std::fs::read_to_string(path).ok().map(|t| os_release(&t));
    match read("/run/host/os-release") {
        Some(host) => json!({
            "host": host,
            "runtime": read("/etc/os-release"),
        }),
        None => json!({
            "host": read("/etc/os-release").or_else(|| read("/usr/lib/os-release")),
        }),
    }
}

/// The kernel's release, such as `6.18.0-1.fc45.aarch64`.
pub fn kernel() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .ok()
        .map(|t| t.trim().to_owned())
}

/// The memory the app takes, from `/proc/self/status`, in bytes.
pub fn resident_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    resident_memory_in(&status)
}

fn resident_memory_in(status: &str) -> Option<u64> {
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kib: u64 = line
        .trim_start_matches("VmRSS:")
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    Some(kib * 1024)
}

/// A path with the home folder as `~`, as on macOS.
pub fn path_hint(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Environment values that describe the desktop session, without paths.
pub fn session() -> Value {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    json!({
        "currentDesktop": var("XDG_CURRENT_DESKTOP"),
        "sessionDesktop": var("XDG_SESSION_DESKTOP"),
        "sessionType": var("XDG_SESSION_TYPE"),
        "kdeSessionVersion": var("KDE_SESSION_VERSION"),
        "wayland": var("WAYLAND_DISPLAY").is_some(),
        "x11": var("DISPLAY").is_some(),
        "gdkBackend": var("GDK_BACKEND"),
        "gskRenderer": var("GSK_RENDERER"),
    })
}

/// The file name the report is saved as, such as
/// `typewhisper-diagnostics-2026-12-03T14-00-00Z.json`, as on macOS.
pub fn file_name(iso8601: &str) -> String {
    let time = iso8601.split('.').next().unwrap_or(iso8601);
    let time = time.trim_end_matches('Z').replace(':', "-");
    format!("typewhisper-diagnostics-{time}Z.json")
}

/// Saves the report for the user alone, also over an existing file: it
/// names microphones, errors and settings.
pub fn write(path: &Path, report: &Value) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(report).map_err(std::io::Error::other)? + "\n";
    files::write_private(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_os_release() {
        let release = os_release(
            "NAME=\"Fedora Linux\"\nVERSION_ID=45\nID=fedora\nPRETTY_NAME='Fedora Linux 45 (Workstation Edition)'\nHOME_URL=\"https://fedoraproject.org/\"\n# comment\n",
        );
        assert_eq!(
            release,
            json!({
                "name": "Fedora Linux",
                "versionId": "45",
                "id": "fedora",
                "prettyName": "Fedora Linux 45 (Workstation Edition)",
            })
        );
    }

    #[test]
    fn includes_only_known_settings_without_text() {
        let dir =
            std::env::temp_dir().join(format!("tw-report-{}", gtk::glib::uuid_string_random()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{
                "selectedEngine": "com.typewhisper.parakeet",
                "selectedLanguage": "de",
                "modelAutoUnloadSeconds": 300,
                "preserveClipboard": true,
                "apiServerEnabled": true,
                "apiServerPort": 8979,
                "selectedModelId": "my model with spaces",
                "terminalAppBundleIdentifiers": ["org.gnome.Ptyxis"],
                "plugin.com.typewhisper.groq.apiKeyHint": "secret",
                "inputDevicePriorityList": [{"uid": "x", "name": "Marco's mic"}],
                "workflowShortTranscriptionMinimumWords": 3,
                "llmFallbackPriorityList": [{"providerId": "groq", "modelId": "m"}]
            }"#,
        )
        .unwrap();
        let known = settings(&Settings::load_from(path));
        assert_eq!(
            known,
            json!({
                "selectedEngine": "com.typewhisper.parakeet",
                "selectedModelId": "[omitted]",
                "selectedLanguage": "de",
                "preserveClipboard": true,
                "modelAutoUnloadSeconds": 300,
                "workflowShortTranscriptionMinimumWords": 3,
                "apiServerEnabled": true,
                "apiServerPort": 8979,
            })
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn includes_the_formatting_history_indicator_file_and_workflow_settings() {
        let dir =
            std::env::temp_dir().join(format!("tw-report-{}", gtk::glib::uuid_string_random()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{
                "transcriptionNumberNormalizationEnabled": false,
                "transcriptionNumberNormalizationMinimumValue": 100,
                "shortUtterancePunctuationEnabled": false,
                "historyEnabled": true,
                "saveAudioWithHistory": true,
                "historyRetentionDays": 30,
                "fileTranscriptionAutoSave": true,
                "fileTranscriptionAutoSaveFormat": "srt",
                "fileTranscriptionAutoSaveFolder": "/home/someone/Transcripts",
                "indicatorStyle": "minimal",
                "indicatorVisibleInScreenCaptures": false,
                "notchIndicatorVisibility": "always",
                "notchIndicatorDisplay": "primaryScreen",
                "overlayPosition": "top",
                "overlayAlignment": "right",
                "workflowDefaultModelAutomatic": false,
                "workflowShortTranscriptionMinimumWords": 5,
                "dictationPunctuationProfiles": [{"engine": "x"}]
            }"#,
        )
        .unwrap();
        let known = settings(&Settings::load_from(path));
        assert_eq!(
            known,
            json!({
                "transcriptionNumberNormalizationEnabled": false,
                "transcriptionNumberNormalizationMinimumValue": 100,
                "shortUtterancePunctuationEnabled": false,
                "historyEnabled": true,
                "saveAudioWithHistory": true,
                "historyRetentionDays": 30,
                "fileTranscriptionAutoSave": true,
                "fileTranscriptionAutoSaveFormat": "srt",
                "indicatorStyle": "minimal",
                "indicatorVisibleInScreenCaptures": false,
                "notchIndicatorVisibility": "always",
                "notchIndicatorDisplay": "primaryScreen",
                "overlayPosition": "top",
                "overlayAlignment": "right",
                "workflowDefaultModelAutomatic": false,
                "workflowShortTranscriptionMinimumWords": 5,
            })
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn managed(value: Value) -> Snapshot {
        let Value::Object(object) = value else {
            panic!("not an object");
        };
        policy::validate(policy::Reading::Object(object, Vec::new()))
    }

    #[test]
    fn reports_the_policy_without_secrets_or_free_text() {
        let snapshot = managed(json!({
            "ManagedLicenseKey": "SECRET-LICENSE",
            "TranscriptionProviderId": "com.typewhisper.parakeet",
            "TranscriptionModelId": "/home/someone/models/private",
            "AllowedPlugins": ["com.typewhisper.whisper-cpp", "https://example.com/plugin"],
            "AllowCloudTranscription": false,
            "AllowModelDownloads": "no",
            "AllowAPIKeySync": true,
            "UpdateMode": 1,
            "Private Note For Alice": "text",
            "Recommended": {"UpdateChannel": 2, "SuppressOptionalPrompts": true},
        }));
        let report = policy(&snapshot, 4, Some("2026-12-04T10:00:00Z"), true);
        assert_eq!(
            report,
            json!({
                "status": "present",
                "revision": 4,
                "readAt": "2026-12-04T10:00:00Z",
                "watching": true,
                "enforced": [
                    {"name": "AllowAPIKeySync", "value": "true", "onLinux": "notYet"},
                    {"name": "AllowCloudTranscription", "value": "false", "onLinux": "applies"},
                    {
                        "name": "AllowedPlugins",
                        "items": ["com.typewhisper.whisper-cpp", "[omitted]"],
                        "onLinux": "applies",
                    },
                    {"name": "ManagedLicenseKey", "value": "[set]", "onLinux": "ignored"},
                    {"name": "TranscriptionModelId", "value": "[omitted]", "onLinux": "applies"},
                    {
                        "name": "TranscriptionProviderId",
                        "value": "com.typewhisper.parakeet",
                        "onLinux": "applies",
                    },
                    {"name": "UpdateMode", "value": "1", "onLinux": "ignored"},
                ],
                "recommended": [
                    {"name": "SuppressOptionalPrompts", "value": "true", "onLinux": "applies"},
                    {"name": "UpdateChannel", "value": "2", "onLinux": "ignored"},
                ],
                "invalidEnforced": ["AllowModelDownloads"],
                "issues": [
                    {
                        "key": "AllowModelDownloads",
                        "scope": "enforced",
                        "message": "AllowModelDownloads must be a Boolean (true or false).",
                    },
                    {
                        "key": "[omitted]",
                        "scope": "enforced",
                        "message": "[omitted] is not a TypeWhisper managed setting and is not applied as one.",
                    },
                ],
            })
        );
        let text = report.to_string();
        assert!(!text.contains("SECRET-LICENSE"));
        assert!(!text.contains("Alice"));
        assert!(!text.contains("someone"));
    }

    #[test]
    fn leaves_out_keys_set_twice_inside_a_value() {
        let Value::Object(object) = json!({
            "AllowPluginDownloads": false,
            "Contacts": {"jane.doe": "y"},
            "Recommended": {"LaunchAtLogin": false, "Notes": {"call.alice": 2}},
        }) else {
            panic!("not an object");
        };
        let path = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let repeated = vec![
            path(&["AllowPluginDownloads"]),
            path(&["Contacts", "jane.doe"]),
            path(&["Recommended", "LaunchAtLogin"]),
            path(&["Recommended", "Notes", "call.alice"]),
        ];
        let snapshot = policy::validate(policy::Reading::Object(object, repeated));
        let report = policy(&snapshot, 1, None, true);
        assert_eq!(
            report["issues"],
            json!([
                {
                    "key": "AllowPluginDownloads",
                    "scope": "enforced",
                    "message": "AllowPluginDownloads is set more than once; only its last value is read.",
                },
                {
                    "key": "Recommended.LaunchAtLogin",
                    "scope": "recommended",
                    "message": "Recommended.LaunchAtLogin is set more than once; only its last value is read.",
                },
                {
                    "key": "Contacts",
                    "scope": "enforced",
                    "message": "Contacts is not a TypeWhisper managed setting and is not applied as one.",
                },
                {
                    "key": "Notes",
                    "scope": "recommended",
                    "message": "Notes is not a TypeWhisper managed setting and is not applied as one.",
                },
            ])
        );
        let text = report.to_string();
        assert!(!text.contains("jane"));
        assert!(!text.contains("alice"));
    }

    #[test]
    fn omits_an_empty_key_or_one_with_a_space_without_garbling_the_message() {
        let Value::Object(object) = json!({"": 1, "a ": 2}) else {
            panic!("not an object");
        };
        let snapshot = policy::validate(policy::Reading::Object(object, vec![vec![String::new()]]));
        let report = policy(&snapshot, 1, None, false);
        assert_eq!(
            report["issues"],
            json!([
                {
                    "key": "[omitted]",
                    "scope": "enforced",
                    "message": "[omitted] is set more than once; only its last value is read.",
                },
                {
                    "key": "[omitted]",
                    "scope": "enforced",
                    "message": "[omitted] is not a TypeWhisper managed setting and is not applied as one.",
                },
                {
                    "key": "[omitted]",
                    "scope": "enforced",
                    "message": "[omitted] is not a TypeWhisper managed setting and is not applied as one.",
                },
            ])
        );
    }

    #[test]
    fn reports_an_unmanaged_and_an_unreadable_policy() {
        assert_eq!(
            policy(&Snapshot::default(), 1, None, false),
            json!({
                "status": "absent",
                "revision": 1,
                "readAt": null,
                "watching": false,
                "enforced": [],
                "recommended": [],
                "invalidEnforced": [],
                "issues": [],
            })
        );
        let unreadable = policy::validate(policy::Reading::Unreadable("denied".to_owned()));
        let report = policy(&unreadable, 2, None, true);
        assert_eq!(report["status"], "unreadable");
        assert_eq!(
            report["issues"],
            json!([{"message": "The managed settings could not be read (denied)."}])
        );
    }

    #[test]
    fn keeps_technical_identifiers_only() {
        for kept in [
            "com.typewhisper.parakeet",
            "parakeet-tdt-0.6b-v3-int8",
            "openai-compatible:local",
            "gpt-4o+audio",
        ] {
            assert_eq!(identifier(kept), kept);
        }
        let long = "a".repeat(161);
        for omitted in [
            "",
            "/home/a",
            "C:\\models",
            "C:models",
            "two words",
            "../escape",
            "-leading",
            "naïve",
            long.as_str(),
        ] {
            assert_eq!(identifier(omitted), "[omitted]", "{omitted}");
        }
    }

    #[test]
    fn hints_at_paths_from_home() {
        let home = Path::new("/home/someone");
        assert_eq!(
            path_hint(Path::new("/home/someone/.local/share/x"), home),
            "~/.local/share/x"
        );
        assert_eq!(path_hint(home, home), "~");
        assert_eq!(path_hint(Path::new("/usr/lib/x"), home), "/usr/lib/x");
    }

    #[test]
    fn reads_resident_memory() {
        assert_eq!(
            resident_memory_in("Name:\ttypewhisper\nVmRSS:\t  123456 kB\n"),
            Some(123_456 * 1024)
        );
        assert_eq!(resident_memory_in("Name: x\n"), None);
    }

    #[test]
    fn names_the_file_by_its_time() {
        assert_eq!(
            file_name("2026-12-03T14:05:09.123456Z"),
            "typewhisper-diagnostics-2026-12-03T14-05-09Z.json"
        );
        assert_eq!(
            file_name("2026-12-03T14:05:09Z"),
            "typewhisper-diagnostics-2026-12-03T14-05-09Z.json"
        );
    }

    #[test]
    fn tells_a_development_build_from_a_package() {
        if Path::new("/.flatpak-info").exists() {
            return;
        }
        assert_eq!(
            packaging(Some(Path::new("/usr/bin/typewhisper"))),
            "package"
        );
        assert_eq!(
            packaging(Some(Path::new("/home/x/target/debug/typewhisper"))),
            "development"
        );
        assert_eq!(packaging(None), "development");
    }

    #[test]
    fn reports_workflows_without_their_names_or_texts() {
        let file = json!({
            "schemaVersion": 1,
            "workflows": [
                {
                    "id": "6F1C3D3E-0E4B-4D0B-9A51-0D6B1E2A3C4D",
                    "name": "Mail to Anna",
                    "isEnabled": true,
                    "sortOrder": 0,
                    "template": "custom",
                    "trigger": {
                        "kind": "app",
                        "appBundleIdentifiers": ["org.gnome.Evolution", "thunderbird"],
                        "websitePatterns": [],
                        "hotkeys": [],
                        "hotkeyBehavior": "startDictation",
                        "excludedWebsitePatterns": ["mail.example.com"]
                    },
                    "behavior": {
                        "settings": {"instruction": "Answer politely."},
                        "fineTuning": "Sign as Marco.",
                        "providerId": "com.typewhisper.groq",
                        "cloudModel": "/home/marco/model",
                        "transcriptionEngineId": "parakeet"
                    },
                    "output": {
                        "format": "html",
                        "autoEnter": false,
                        "autoEnterModeRaw": "duringDictation",
                        "targetActionPluginId": "com.typewhisper.linear"
                    }
                },
                {
                    "id": "B", "name": "Polish", "isEnabled": true, "sortOrder": 1,
                    "template": "cleanedText",
                    "trigger": {"kind": "hotkey", "hotkeys": [], "hotkeyBehavior": "startDictation"},
                    "behavior": {"settings": {}, "fineTuning": " "},
                    "output": {"autoEnter": true}
                },
                {
                    "id": "C", "name": "Off", "isEnabled": false, "sortOrder": 2,
                    "template": "translation",
                    "trigger": {"kind": "global"},
                    "behavior": {"settings": {}, "fineTuning": ""},
                    "output": {"autoEnter": false}
                }
            ]
        });
        let workflows = Workflows::from_json(file.to_string().as_bytes()).unwrap();
        let default = ModelChoice {
            id: "1".to_owned(),
            provider_id: "com.typewhisper.openai".to_owned(),
            model_id: Some("gpt-4.1".to_owned()),
            effort_id: None,
        };
        let report = super::workflows(&workflows, Some(&default));
        assert_eq!(report["totalCount"], 3);
        assert_eq!(report["enabledCount"], 2);
        assert_eq!(report["defaultLLMProviderId"], "com.typewhisper.openai");
        assert_eq!(report["defaultLLMCloudModel"], "gpt-4.1");
        let all = report["enabledWorkflows"].as_array().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(
            all[0],
            json!({
                "template": "custom",
                "triggerKind": "app",
                "triggerAppBundleIdentifierCount": 2,
                "triggerWebsitePatternCount": 0,
                "triggerHotkeyCount": 0,
                "triggerExcludedAppBundleIdentifierCount": 0,
                "triggerExcludedWebsitePatternCount": 1,
                "hotkeyBehavior": "startDictation",
                "outputFormat": "html",
                "outputAutoEnter": false,
                "outputAutoEnterMode": "duringDictation",
                "targetActionPluginId": "com.typewhisper.linear",
                "llmProviderId": "com.typewhisper.groq",
                "llmCloudModel": "[omitted]",
                "transcriptionEngineId": "parakeet",
                "transcriptionModelId": null,
                "hasCustomInstruction": true,
                "hasFineTuning": true,
                "usesAppleTranslate": false,
            })
        );
        // A hotkey trigger without keys cannot start the workflow: no counts
        // and no behavior, as on macOS. Without a model of its own, the
        // workflow names the default one.
        assert_eq!(all[1]["triggerKind"], "hotkey");
        assert_eq!(all[1]["hotkeyBehavior"], Value::Null);
        assert_eq!(all[1]["outputAutoEnterMode"], "always");
        assert_eq!(all[1]["llmProviderId"], "com.typewhisper.openai");
        assert_eq!(all[1]["llmCloudModel"], "gpt-4.1");
        assert_eq!(all[1]["hasFineTuning"], false);
        assert_eq!(all[1]["outputFormat"], Value::Null);
        assert!(!report.to_string().contains("Anna"));
        assert!(!report.to_string().contains("politely"));
        // Automatic names no default.
        let report = super::workflows(&workflows, None);
        assert_eq!(report["defaultLLMProviderId"], Value::Null);
        assert_eq!(report["enabledWorkflows"][1]["llmProviderId"], Value::Null);
    }

    #[test]
    fn counts_linux_shortcuts_and_instructions_under_any_key() {
        let file = json!({
            "schemaVersion": 1,
            "workflows": [
                {
                    "id": "A", "name": "Linux", "isEnabled": true, "sortOrder": 0,
                    "template": "custom",
                    "trigger": {"kind": "hotkey", "hotkeys": [], "linuxShortcut": true},
                    "behavior": {"settings": {"instruction": "", "goal": "Rhyme."}, "fineTuning": ""},
                    "output": {}
                },
                {
                    "id": "B", "name": "Mac", "isEnabled": true, "sortOrder": 1,
                    "template": "custom",
                    "trigger": {"kind": "hotkey", "hotkeys": [{"keyCode": 1}, {"keyCode": 2}]},
                    "behavior": {"settings": {}, "fineTuning": ""},
                    "output": {}
                },
                {
                    "id": "C", "name": "Both", "isEnabled": true, "sortOrder": 2,
                    "template": "custom",
                    "trigger": {
                        "kind": "app", "appBundleIdentifiers": ["firefox"],
                        "hotkeys": [{"keyCode": 1}], "linuxShortcut": true
                    },
                    "behavior": {"settings": {}, "fineTuning": ""},
                    "output": {}
                }
            ]
        });
        let workflows = Workflows::from_json(file.to_string().as_bytes()).unwrap();
        let report = super::workflows(&workflows, None);
        let all = report["enabledWorkflows"].as_array().unwrap();
        assert_eq!(all[0]["triggerKind"], "hotkey");
        assert_eq!(all[0]["triggerHotkeyCount"], 1);
        assert_eq!(all[0]["hotkeyBehavior"], "startDictation");
        assert_eq!(all[1]["triggerHotkeyCount"], 2);
        assert_eq!(all[2]["triggerHotkeyCount"], 2);
        assert_eq!(all[2]["triggerAppBundleIdentifierCount"], 1);
        // An instruction under any of the macOS keys counts, as on macOS.
        assert_eq!(all[0]["hasCustomInstruction"], true);
        assert_eq!(all[1]["hasCustomInstruction"], false);
    }

    #[test]
    fn saves_the_report_for_the_user_alone() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("tw-report-{}", gtk::glib::uuid_string_random()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file_name("2026-12-03T14:00:00Z"));
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        write(&path, &json!({ "schemaVersion": SCHEMA_VERSION })).unwrap();
        assert_eq!(mode(&path), 0o600);
        // A file that others can read is replaced, not kept as it was.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write(&path, &json!({ "schemaVersion": SCHEMA_VERSION })).unwrap();
        assert_eq!(mode(&path), 0o600);
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["schemaVersion"], SCHEMA_VERSION);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
