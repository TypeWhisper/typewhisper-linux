//! The user's settings in `$XDG_CONFIG_HOME/typewhisper/settings.json`.
//!
//! Keys use the names of the macOS app's settings, so a later sync can map them
//! one to one. Keys this version does not know are kept when the file is written.

use std::path::PathBuf;

use serde_json::{Map, Value};

/// Restore the clipboard after inserting text. Off by default, as on macOS.
pub const PRESERVE_CLIPBOARD: &str = "preserveClipboard";
/// Fit dictations to the text around the cursor. On by default, as on macOS.
pub const APP_FORMATTING: &str = "appFormattingEnabled";
/// Drop a model-added period after a value dictated into an empty field. On by
/// default, as on macOS.
pub const STRIP_STANDALONE_VALUE_PERIOD: &str = "stripFinalPeriodFromStandaloneValuesEnabled";
/// Write spoken numbers as digits. On by default, as on macOS.
pub const NUMBER_NORMALIZATION: &str = "transcriptionNumberNormalizationEnabled";
/// The smallest number written as digits: 0, 10 (the default) or 100. The
/// macOS key and values.
pub const NUMBER_NORMALIZATION_MINIMUM: &str = "transcriptionNumberNormalizationMinimumValue";
/// Keep the engine's punctuation in one- or two-word dictations. On by
/// default. A Windows setting, in its key.
pub const SHORT_PHRASE_PUNCTUATION: &str = "shortUtterancePunctuationEnabled";
/// How spoken punctuation is handled per engine, model and language: a list
/// in the format of the macOS key.
pub const PUNCTUATION_PROFILES: &str = "dictationPunctuationProfiles";
/// App IDs of terminals the user added to the built-in ones. The key is the
/// macOS one, where the list holds bundle identifiers.
pub const TERMINAL_APPS: &str = "terminalAppBundleIdentifiers";
/// Plugin ID of the engine that transcribes dictations, such as
/// `com.typewhisper.whisper-cpp`. Missing means NVIDIA Parakeet. The macOS key,
/// where it holds the engine's provider ID.
pub const SELECTED_ENGINE: &str = "selectedEngine";
/// The model picked for an engine with a choice of models, such as `base` for
/// Whisper. It stays while an engine with a single model is in use, so
/// switching back finds the same model. The macOS key.
pub const SELECTED_MODEL: &str = "selectedModelId";

/// The spoken language of dictations, in the macOS key and format: `auto`, one
/// code such as `de`, or a JSON list such as `["de","en"]` for detection
/// among several.
pub const SELECTED_LANGUAGE: &str = "selectedLanguage";
/// What dictations do with the speech: `transcribe`, or `translate` into
/// English. The macOS key.
pub const SELECTED_TASK: &str = "selectedTask";
/// The dictation hotkeys are paused from the status menu, until the user
/// resumes them. The macOS key.
pub const DICTATION_HOTKEYS_PAUSED: &str = "dictationHotkeysPaused";
/// What Esc does while a dictation runs: `doubleEscape` (the default),
/// `singleEscape`, `instant` or `disabled`. The macOS key and values.
pub const CANCELLATION_BEHAVIOR: &str = "cancellationBehavior";

/// What happens with a dictation's text, in the Windows app's keys. With
/// `autoPaste` on (the default), it is pasted into the focused field. With it
/// off, it goes on the clipboard if `copyInsteadOfReview` is on, and otherwise
/// (the default) into a window for review.
pub const AUTO_PASTE: &str = "autoPaste";
pub const COPY_INSTEAD_OF_REVIEW: &str = "copyInsteadOfReview";
/// Paste only into the field or window that had the focus when the recording
/// began. Off by default, as on Windows.
pub const LOCK_PASTE_TO_FOCUSED_FIELD: &str = "lockPasteToFocusedField";

/// End a toggle dictation after silence, once the user has spoken. Off by
/// default, as on macOS.
pub const TOGGLE_SILENCE_STOP_ENABLED: &str = "toggleDictationSilenceStopEnabled";
/// The seconds of silence that end it, a number from 1 to 10. The macOS key.
pub const TOGGLE_SILENCE_STOP_DURATION: &str = "toggleDictationSilenceStopDuration";
/// How many days recovery recordings stay: 1, 7, 30 (the default), 60, 90 or
/// 180, 0 for ever, or -1 to write none. The macOS key and values.
pub const DICTATION_RECOVERY_RETENTION_DAYS: &str = "dictationRecoveryRetentionDays";
/// Save each file transcribed on File Transcription when it is done. Off by
/// default. The macOS key.
pub const FILE_TRANSCRIPTION_AUTO_SAVE: &str = "fileTranscriptionAutoSave";
/// The format Auto-Save writes: `txt`, `md` (the default), `srt` or `vtt`.
/// The macOS key and values.
pub const FILE_TRANSCRIPTION_AUTO_SAVE_FORMAT: &str = "fileTranscriptionAutoSaveFormat";
/// The folder Auto-Save writes to; missing means next to the original file.
/// macOS keeps a security-scoped bookmark under
/// `fileTranscriptionAutoSaveFolderBookmark` instead, which only a Mac can
/// read.
pub const FILE_TRANSCRIPTION_AUTO_SAVE_FOLDER: &str = "fileTranscriptionAutoSaveFolder";
/// The ID of the engine File Transcription and Watch Folder use; missing
/// means the engine of Dictation, with its model. The macOS key.
pub const FILE_TRANSCRIPTION_ENGINE: &str = "fileTranscriptionEngine";
/// The ID of the model of [`FILE_TRANSCRIPTION_ENGINE`]; missing means that
/// engine's default. The macOS key.
pub const FILE_TRANSCRIPTION_MODEL: &str = "fileTranscriptionModel";
/// The spoken language of files, stored as [`SELECTED_LANGUAGE`] is;
/// missing means the language and the task of Dictation. The macOS key.
pub const FILE_TRANSCRIPTION_LANGUAGE: &str = "fileTranscriptionLanguage";
/// The folder Watch Folder watches. macOS keeps a security-scoped bookmark
/// under `watchFolderBookmark` instead, which only a Mac can read.
pub const WATCH_FOLDER: &str = "watchFolderPath";
/// The folder Watch Folder writes the transcripts to; missing means the
/// watched folder. macOS keeps a bookmark under `watchFolderOutputBookmark`.
pub const WATCH_FOLDER_OUTPUT: &str = "watchFolderOutputPath";
/// The format Watch Folder writes, with the values of
/// [`FILE_TRANSCRIPTION_AUTO_SAVE_FORMAT`]; `md` by default. The macOS key.
pub const WATCH_FOLDER_OUTPUT_FORMAT: &str = "watchFolderOutputFormat";
/// Delete a watched file once its transcript is written. Off by default. The
/// macOS key.
pub const WATCH_FOLDER_DELETE_SOURCE: &str = "watchFolderDeleteSource";
/// Start watching when the app starts. Off by default. The macOS key.
pub const WATCH_FOLDER_AUTO_START: &str = "watchFolderAutoStart";
/// The Recorder records the microphone. On by default. The macOS key.
pub const RECORDER_MIC_ENABLED: &str = "recorderMicEnabled";
/// The Recorder records the system audio. Off by default. The macOS key.
pub const RECORDER_SYSTEM_AUDIO_ENABLED: &str = "recorderSystemAudioEnabled";
/// How the Recorder's sources share the file: `mixed` (the default) or
/// `separate`, the microphone left and the system audio right. The macOS
/// key and values.
pub const RECORDER_TRACK_MODE: &str = "recorderTrackMode";
/// How a mixed recording turns the microphone down while the system audio
/// plays: `aggressive` (the default), `medium` or `off`. The macOS key and
/// values.
pub const RECORDER_MIC_DUCKING_MODE: &str = "recorderMicDuckingMode";
/// A recording goes to File Transcription once it is saved. On by default.
/// The macOS key; macOS transcribes it in the Recorder.
pub const RECORDER_TRANSCRIPTION_ENABLED: &str = "recorderTranscriptionEnabled";
/// The folder for new recordings; missing means `TypeWhisper Recordings` in
/// Documents. The macOS key; macOS also keeps a security-scoped bookmark
/// under `recorderFolderBookmark`, which only a Mac can read.
pub const RECORDER_FOLDER_PATH: &str = "recorderFolderPath";
/// When a local engine's model is unloaded after its last use, in seconds: 0
/// for never, -1 right after each use, or 120, 300, 600 (the default), 1800
/// or 3600. The macOS key and values.
pub const MODEL_AUTO_UNLOAD_SECONDS: &str = "modelAutoUnloadSeconds";
/// Transcribe very short or quiet recordings instead of discarding them as
/// no speech. On by default, as on macOS.
pub const TRANSCRIBE_SHORT_QUIET_CLIPS_AGGRESSIVELY: &str = "transcribeShortQuietClipsAggressively";

/// Keep the microphone open between dictations and begin each with the last
/// half second, "Start speaking right away". Off by default, as on macOS.
pub const MICROPHONE_PREROLL_ENABLED: &str = "microphonePrerollEnabled";
/// Keep a Bluetooth microphone open between dictations, without that half
/// second, "Faster Bluetooth start". Off by default; the macOS key.
pub const BLUETOOTH_INSTANT_START_ENABLED: &str = "airPodsInstantStartEnabled";
/// The microphone gain: `off` (the default), `automatic` for Whisper Mode, or
/// `manual`. The macOS key and values.
pub const MICROPHONE_GAIN_MODE: &str = "microphoneGainMode";
/// The former Whisper Mode switch, which the macOS app still writes as true
/// for `automatic`, and reads while no mode is saved.
pub const MICROPHONE_BOOST_ENABLED: &str = "microphoneBoostEnabled";
/// The manual gain in decibels, from 0 to 20; 6 by default. The macOS key.
pub const MICROPHONE_MANUAL_GAIN_DB: &str = "microphoneManualGainDB";

/// Play a sound when a recording starts, when its text is in and at an
/// error. On by default, as on macOS.
pub const SOUND_FEEDBACK_ENABLED: &str = "soundFeedbackEnabled";
/// The sound of each, in the macOS format: `bundled:<name>` for one of the
/// app's own, `system:<name>` for one of the desktop's, `custom:<file name>`
/// for one the user added, or `none`. Missing means the app's own sound for
/// it. The macOS keys.
pub const SOUND_RECORDING_STARTED: &str = "soundRecordingStarted";
pub const SOUND_TRANSCRIPTION_SUCCESS: &str = "soundTranscriptionSuccess";
pub const SOUND_ERROR: &str = "soundError";
/// Lower the other apps' volume while a dictation records. Off by default,
/// as on macOS.
pub const AUDIO_DUCKING_ENABLED: &str = "audioDuckingEnabled";
/// What is left of their volume meanwhile, from 0 to 0.5 as the macOS
/// slider sets it; 0.2 by default. The macOS key.
pub const AUDIO_DUCKING_LEVEL: &str = "audioDuckingLevel";
/// Pause the media players that play while a dictation records. Off by
/// default, as on macOS.
pub const MEDIA_PAUSE_ENABLED: &str = "mediaPauseEnabled";

/// The microphones in the order the user prefers them. Dictations record from
/// the first that is connected, and from the system's default input when none
/// is. The macOS key and format, a list of objects with the device's `uid`,
/// here the PulseAudio source name, and its `name` as it was last seen, so
/// that a microphone that is not connected still has one. macOS keeps the
/// same JSON as data.
pub const INPUT_DEVICE_PRIORITY_LIST: &str = "inputDevicePriorityList";
/// The source name of the first connected microphone of that list, missing
/// while dictations use the default input. The macOS key, where it holds a
/// Core Audio device UID.
pub const SELECTED_INPUT_DEVICE_UID: &str = "selectedInputDeviceUID";

/// The language of the app's texts, in the macOS key and codes: `en`, `de`,
/// `ja`, `zh-Hans` or `es`. Missing means the system's language. It applies
/// from the next start.
pub const PREFERRED_APP_LANGUAGE: &str = "preferredAppLanguage";
/// The user's own choice for Launch at Login, from the switch on General.
/// The macOS key. Earlier versions of the Flatpak kept the portal's last
/// answer here, see [`LAUNCH_AT_LOGIN_PORTAL_STATE`].
pub const LAUNCH_AT_LOGIN_USER_CHOICE: &str = "launchAtLoginUserChoice";
/// Whether the Background portal starts the Flatpak at login, as it last
/// answered, also to a change the managed settings made. A Flatpak cannot
/// see the autostart file on the host, so this is what General shows;
/// outside Flatpak, the file itself tells. Linux only.
pub const LAUNCH_AT_LOGIN_PORTAL_STATE: &str = "launchAtLoginPortalState";
/// Whether TypeWhisper started at login before the managed settings
/// enforced Launch at Login, to restore once they no longer do. The macOS key.
pub const MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE: &str = "managedLaunchAtLoginRetainedState";
/// The managed settings' recommendation for Launch at Login was applied, which
/// happens once. The macOS key.
pub const MANAGED_LAUNCH_AT_LOGIN_RECOMMENDATION_APPLIED: &str =
    "managedLaunchAtLoginRecommendationApplied";
/// The managed settings' recommended engine and model were applied and
/// saved as the user's choice, which happens once. The macOS key.
pub const MANAGED_TRANSCRIPTION_RECOMMENDATION_APPLIED: &str =
    "managedTranscriptionRecommendationApplied";
/// The managed settings' recommended language model was saved as the
/// default language model of workflows, which happens once. The macOS key.
pub const MANAGED_LLM_RECOMMENDATION_APPLIED: &str = "managedLlmRecommendationApplied";
/// The look of the dictation indicator: `overlay` (the default, a pill),
/// `compact` (a slimmer pill) or `minimal` (a small capsule). The macOS key,
/// where `notch` is a fourth style; it shows as `overlay` here.
pub const INDICATOR_STYLE: &str = "indicatorStyle";
/// The screen edge of the indicator, `top` or `bottom` (the default). The
/// macOS key and values.
pub const OVERLAY_POSITION: &str = "overlayPosition";
/// Where along that edge the indicator sits: `left`, `center` (the default)
/// or `right`, the six positions of the Windows app's overlay.
pub const OVERLAY_ALIGNMENT: &str = "overlayAlignment";
/// The screen the indicator shows on, `activeScreen` (the default) or
/// `primaryScreen`. The macOS key and values; its `builtInScreen` counts as
/// the active one.
pub const INDICATOR_DISPLAY: &str = "notchIndicatorDisplay";
/// What the indicator shows on its left and right while recording:
/// `indicator`, `timer`, `waveform`, `profile` (the workflow), `model`, `app`
/// or `none`. Timer and waveform by default. The macOS keys and values, apart
/// from `app`.
pub const INDICATOR_LEFT_CONTENT: &str = "notchIndicatorLeftContent";
pub const INDICATOR_RIGHT_CONTENT: &str = "notchIndicatorRightContent";
/// When the indicator shows: `always`, `duringActivity` (the default) or
/// `never`. The macOS key and values.
pub const INDICATOR_VISIBILITY: &str = "notchIndicatorVisibility";
/// How long the indicator shows that a dictation was inserted, in
/// milliseconds from 0 to 5000; 1500 by default. The Windows app's setting.
pub const RESULT_PREVIEW_MILLISECONDS: &str = "previewBubbleAutoHideMilliseconds";
/// Whether screen recordings and screen shares show the indicator, where the
/// desktop lets the app hide it from them. On by default, as on macOS.
pub const INDICATOR_VISIBLE_IN_SCREEN_CAPTURES: &str = "indicatorVisibleInScreenCaptures";
/// Whether the indicator shows the text of a dictation while the user still
/// speaks, for an engine whose model streams. On by default, as on macOS;
/// off, the audio goes to the engine only after the recording. The macOS key.
pub const INDICATOR_TRANSCRIPT_PREVIEW_ENABLED: &str = "indicatorTranscriptPreviewEnabled";
/// The engine that previews the text of a dictation whose model does not
/// stream: empty to follow the dictation's engine, or a local engine's
/// plugin ID. The macOS key.
pub const LIVE_PREVIEW_ENGINE_ID: &str = "livePreviewEngineId";
/// Points added to the size of the text of a dictation while the user
/// speaks, from 0 to 8, as on macOS.
pub const INDICATOR_TRANSCRIPT_PREVIEW_FONT_SIZE_OFFSET: &str =
    "indicatorTranscriptPreviewFontSizeOffset";
/// Where that text shows: `attached` beside the indicator, or `floating` in
/// a window of its own, as on Windows.
pub const LIVE_TEXT_PLACEMENT: &str = "liveTextPlacement";
/// Where that window of its own shows: `topLeft`, `topCenter`, `topRight`,
/// `bottomLeft`, `bottomCenter` or `bottomRight`.
pub const LIVE_TEXT_FLOATING_POSITION: &str = "liveTextFloatingPosition";
/// Save each dictation in History. On by default, as on macOS.
pub const HISTORY_ENABLED: &str = "historyEnabled";
/// Keep each dictation's recording with its History entry. Off by default,
/// as on macOS.
pub const SAVE_AUDIO_WITH_HISTORY: &str = "saveAudioWithHistory";
/// How many days History entries stay: 0 (the default) for ever, or 30, 60,
/// 90 or 180. The macOS key and values.
pub const HISTORY_RETENTION_DAYS: &str = "historyRetentionDays";

/// Whether the setup wizard was completed, as on macOS. False while it was
/// shown and closed before the app was ready to dictate, so it shows again
/// at the next start; missing until it was first shown.
pub const SETUP_WIZARD_COMPLETED: &str = "setupWizardCompleted";
/// The wizard's step, from 0, where it opens again after it was closed
/// unfinished, as on macOS.
pub const SETUP_WIZARD_CURRENT_STEP: &str = "setupWizardCurrentStep";
/// Whether the local diagnostic log is kept. On by default, as on Windows.
pub const DIAGNOSTIC_LOG_ENABLED: &str = "diagnosticLogEnabled";
/// How many days the diagnostic log keeps its entries: 1, 3, 7, 14 or 30,
/// as on Windows. 7 by default.
pub const DIAGNOSTIC_LOG_RETENTION_DAYS: &str = "diagnosticLogRetentionDays";

/// The local HTTP API on 127.0.0.1, for the command line tool and other
/// local tools. Off by default, as on macOS. The macOS key.
pub const API_SERVER_ENABLED: &str = "apiServerEnabled";
/// The port it listens on, 8978 when missing. The macOS key; as on macOS,
/// no setting shows it.
pub const API_SERVER_PORT: &str = "apiServerPort";
/// Clients must send the API token. On by default. The macOS key.
pub const API_SERVER_REQUIRES_AUTHENTICATION: &str = "apiServerRequiresAuthentication";

/// The key of a plugin's setting, `plugin.<plugin ID>.<name>`, as the macOS
/// app saves the settings of its plugins.
pub fn plugin_key(plugin_id: &str, name: &str) -> String {
    format!("plugin.{plugin_id}.{name}")
}

/// Whether a plugin runs, `plugin.<plugin ID>.enabled`, as on macOS. Missing
/// means on: plugins were always on before there was a switch, and add-ons
/// and packages were installed on purpose.
pub const PLUGIN_ENABLED: &str = "enabled";

/// The plugin settings the app keeps about a plugin rather than the plugin
/// itself, in the macOS app's names. They are not handed to the plugin.
pub const HOST_PLUGIN_SETTINGS: &[&str] = &[
    PLUGIN_ENABLED,
    "disabledTranscriptionEngineIds",
    "knownProviderIds",
    "knownTranscriptionModelIds",
];

pub struct Settings {
    path: PathBuf,
    values: Map<String, Value>,
}

impl Settings {
    /// Reads the settings file. A missing or unreadable file gives the defaults.
    pub fn load() -> Self {
        let path = crate::config_dir()
            .map(|dir| dir.join("settings.json"))
            .unwrap_or_else(|_| PathBuf::from("settings.json"));
        Self::load_from(path)
    }

    pub fn load_from(path: PathBuf) -> Self {
        let values = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
            .unwrap_or_default();
        Self { path, values }
    }

    pub fn bool(&self, key: &str, default: bool) -> bool {
        self.values
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    pub fn string(&self, key: &str) -> Option<String> {
        self.values
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    pub fn number(&self, key: &str) -> Option<f64> {
        self.values.get(key).and_then(Value::as_f64)
    }

    /// A whole number; a number with a fraction gives `None`.
    pub fn integer(&self, key: &str) -> Option<i64> {
        self.values.get(key).and_then(Value::as_i64)
    }

    /// A value as it is stored, for settings with a structure of their own.
    pub fn value(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    /// A list of strings. Entries that are not strings are skipped.
    pub fn strings(&self, key: &str) -> Vec<String> {
        self.values
            .get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The settings of one plugin by name, as the plugin gets them. Names with
    /// a dot are left out: they belong to a plugin whose ID starts with this one.
    /// So are those the app keeps, [`HOST_PLUGIN_SETTINGS`].
    pub fn plugin_values(&self, plugin_id: &str) -> Map<String, Value> {
        let prefix = plugin_key(plugin_id, "");
        self.values
            .iter()
            .filter_map(|(key, value)| {
                let name = key.strip_prefix(&prefix)?;
                let own = !name.is_empty()
                    && !name.contains('.')
                    && !HOST_PLUGIN_SETTINGS.contains(&name);
                own.then(|| (name.to_owned(), value.clone()))
            })
            .collect()
    }

    /// Whether the plugin with this ID is switched on, see [`PLUGIN_ENABLED`].
    pub fn plugin_enabled(&self, plugin_id: &str) -> bool {
        self.bool(&plugin_key(plugin_id, PLUGIN_ENABLED), true)
    }

    /// Changes one setting of a plugin and writes the file right away. `Null`
    /// removes it. If the file cannot be written, the setting keeps its value,
    /// so that a later write does not save the change after all.
    pub fn set_plugin_value(
        &mut self,
        plugin_id: &str,
        name: &str,
        value: Value,
    ) -> std::io::Result<()> {
        let key = plugin_key(plugin_id, name);
        let previous = if value.is_null() {
            self.values.remove(&key)
        } else {
            self.values.insert(key.clone(), value)
        };
        let saved = self.save();
        if saved.is_err() {
            match previous {
                Some(previous) => self.values.insert(key, previous),
                None => self.values.remove(&key),
            };
        }
        saved
    }

    /// Removes a plugin's settings and writes the file once: all of them,
    /// or with `all` false only what the app keeps about it, such as
    /// [`PLUGIN_ENABLED`]. As in [`Self::plugin_values`], names with a dot
    /// belong to another plugin. If the file cannot be written, nothing is
    /// removed.
    pub fn remove_plugin_values(&mut self, plugin_id: &str, all: bool) -> std::io::Result<()> {
        let prefix = plugin_key(plugin_id, "");
        let removed: Vec<(String, Value)> = self
            .values
            .iter()
            .filter(|(key, _)| {
                key.strip_prefix(&prefix).is_some_and(|name| {
                    !name.is_empty()
                        && !name.contains('.')
                        && (all || HOST_PLUGIN_SETTINGS.contains(&name))
                })
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if removed.is_empty() {
            return Ok(());
        }
        for (key, _) in &removed {
            self.values.remove(key);
        }
        let saved = self.save();
        if saved.is_err() {
            self.values.extend(removed);
        }
        saved
    }

    /// Changes one value and writes the file right away.
    pub fn set_bool(&mut self, key: &str, value: bool) -> std::io::Result<()> {
        self.values.insert(key.to_owned(), Value::Bool(value));
        self.save()
    }

    /// Changes several values and writes the file once, so they change together.
    pub fn set_bools(&mut self, values: &[(&str, bool)]) -> std::io::Result<()> {
        for (key, value) in values {
            self.values.insert((*key).to_owned(), Value::Bool(*value));
        }
        self.save()
    }

    /// Changes one text and writes the file right away.
    pub fn set_string(&mut self, key: &str, value: &str) -> std::io::Result<()> {
        self.values
            .insert(key.to_owned(), Value::String(value.to_owned()));
        self.save()
    }

    /// Changes one number and writes the file right away. A number that is
    /// not finite is not saved.
    pub fn set_number(&mut self, key: &str, value: f64) -> std::io::Result<()> {
        let number = serde_json::Number::from_f64(value)
            .ok_or_else(|| std::io::Error::other("not a finite number"))?;
        self.values.insert(key.to_owned(), Value::Number(number));
        self.save()
    }

    pub fn set_integer(&mut self, key: &str, value: i64) -> std::io::Result<()> {
        self.values.insert(key.to_owned(), Value::from(value));
        self.save()
    }

    /// Changes several values and writes the file once, so they change
    /// together. `Null` removes a value.
    pub fn set_values(&mut self, values: Vec<(&str, Value)>) -> std::io::Result<()> {
        for (key, value) in values {
            if value.is_null() {
                self.values.remove(key);
            } else {
                self.values.insert(key.to_owned(), value);
            }
        }
        self.save()
    }

    /// Changes several values as [`Self::set_values`] does, but only if the
    /// file can be written. If it cannot, every value keeps what it had,
    /// also in memory, so that nothing counts as changed that was not saved.
    pub fn set_values_if_saved(&mut self, values: Vec<(&str, Value)>) -> std::io::Result<()> {
        let before: Vec<(String, Option<Value>)> = values
            .iter()
            .map(|(key, _)| ((*key).to_owned(), self.values.get(*key).cloned()))
            .collect();
        let saved = self.set_values(values);
        if saved.is_err() {
            for (key, value) in before {
                match value {
                    Some(value) => self.values.insert(key, value),
                    None => self.values.remove(&key),
                };
            }
        }
        saved
    }

    /// Changes a list of strings and writes the file right away.
    pub fn set_strings(&mut self, key: &str, values: &[String]) -> std::io::Result<()> {
        let list = values.iter().cloned().map(Value::String).collect();
        self.values.insert(key.to_owned(), Value::Array(list));
        self.save()
    }

    /// Writes to a temporary file first, so a crash cannot leave half a file.
    /// Only the user can read it, as it names the user's servers.
    fn save(&self) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(&self.values)?;
        crate::files::write_private(&self.path, text.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_unknown_keys_and_defaults_missing_ones() {
        let dir = std::env::temp_dir().join(format!("tw-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"someMacKey": 3}"#).unwrap();

        let mut settings = Settings::load_from(path.clone());
        assert!(!settings.bool(PRESERVE_CLIPBOARD, false));
        settings.set_bool(PRESERVE_CLIPBOARD, true).unwrap();

        let again = Settings::load_from(path.clone());
        assert!(again.bool(PRESERVE_CLIPBOARD, false));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("someMacKey"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_a_list_of_strings() {
        let dir = std::env::temp_dir().join(format!("tw-settings-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"terminalAppBundleIdentifiers": ["a", 3, "b"]}"#).unwrap();

        let mut settings = Settings::load_from(path.clone());
        assert_eq!(settings.strings(TERMINAL_APPS), ["a", "b"]);
        assert!(settings.strings("missing").is_empty());
        settings
            .set_strings(TERMINAL_APPS, &["org.example.Term".to_owned()])
            .unwrap();
        let again = Settings::load_from(path);
        assert_eq!(again.strings(TERMINAL_APPS), ["org.example.Term"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_a_string() {
        let dir = std::env::temp_dir().join(format!("tw-settings-string-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"selectedEngine": 3}"#).unwrap();

        let mut settings = Settings::load_from(path.clone());
        assert_eq!(settings.string(SELECTED_ENGINE), None);
        settings
            .set_string(SELECTED_ENGINE, "com.typewhisper.whisper-cpp")
            .unwrap();
        settings.set_string(SELECTED_MODEL, "base").unwrap();
        let again = Settings::load_from(path);
        assert_eq!(
            again.string(SELECTED_ENGINE).as_deref(),
            Some("com.typewhisper.whisper-cpp")
        );
        assert_eq!(again.string(SELECTED_MODEL).as_deref(), Some("base"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_the_settings_of_each_plugin_apart() {
        let dir = std::env::temp_dir().join(format!("tw-settings-plugin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"plugin.com.typewhisper.groq.beta.selectedModel": "x", "plugin.com.typewhisper.groqx.a": 1}"#,
        )
        .unwrap();

        let mut settings = Settings::load_from(path.clone());
        assert!(settings.plugin_values("com.typewhisper.groq").is_empty());
        settings
            .set_plugin_value(
                "com.typewhisper.groq",
                "selectedModel",
                "whisper-large-v3".into(),
            )
            .unwrap();
        let again = Settings::load_from(path.clone());
        let values = again.plugin_values("com.typewhisper.groq");
        assert_eq!(values.len(), 1);
        assert_eq!(values["selectedModel"], "whisper-large-v3");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"plugin.com.typewhisper.groq.selectedModel\""));

        let mut again = again;
        again
            .set_plugin_value("com.typewhisper.groq", "selectedModel", Value::Null)
            .unwrap();
        assert!(
            Settings::load_from(path)
                .plugin_values("com.typewhisper.groq")
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_the_apps_own_plugin_settings_from_the_plugin() {
        let dir = std::env::temp_dir().join(format!("tw-settings-enabled-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"plugin.com.typewhisper.groq.knownProviderIds": ["groq"], "plugin.com.typewhisper.groq.selectedModel": "x"}"#,
        )
        .unwrap();

        let mut settings = Settings::load_from(path.clone());
        assert!(settings.plugin_enabled("com.typewhisper.groq"));
        settings
            .set_plugin_value("com.typewhisper.groq", PLUGIN_ENABLED, false.into())
            .unwrap();
        let again = Settings::load_from(path.clone());
        assert!(!again.plugin_enabled("com.typewhisper.groq"));
        assert!(again.plugin_enabled("com.typewhisper.parakeet"));
        let values = again.plugin_values("com.typewhisper.groq");
        assert_eq!(values.keys().collect::<Vec<_>>(), ["selectedModel"]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"plugin.com.typewhisper.groq.enabled\": false"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn removes_a_plugins_settings_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("tw-settings-remove-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{
                "plugin.com.typewhisper.openai.enabled": false,
                "plugin.com.typewhisper.openai.selectedModel": "gpt",
                "plugin.com.typewhisper.openai.knownProviderIds": ["openai"],
                "plugin.com.typewhisper.openai-compatible.profiles": [],
                "plugin.com.typewhisper.openai.memory.enabled": true,
                "selectedEngine": "com.typewhisper.openai"
            }"#,
        )
        .unwrap();
        let mut settings = Settings::load_from(path.clone());
        // Without its data, only what the app keeps about the plugin goes.
        settings
            .remove_plugin_values("com.typewhisper.openai", false)
            .unwrap();
        let kept = Settings::load_from(path.clone());
        assert!(kept.plugin_enabled("com.typewhisper.openai"));
        assert_eq!(
            kept.plugin_values("com.typewhisper.openai")
                .keys()
                .collect::<Vec<_>>(),
            ["selectedModel"]
        );
        settings
            .remove_plugin_values("com.typewhisper.openai", true)
            .unwrap();
        let removed = Settings::load_from(path.clone());
        assert!(removed.plugin_values("com.typewhisper.openai").is_empty());
        // Another plugin whose ID starts the same keeps its settings, and so
        // does the app.
        for key in [
            "plugin.com.typewhisper.openai-compatible.profiles",
            "plugin.com.typewhisper.openai.memory.enabled",
            "selectedEngine",
        ] {
            assert!(removed.value(key).is_some(), "{key}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_a_plugin_setting_that_could_not_be_written() {
        let dir = std::env::temp_dir().join(format!("tw-settings-unsaved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A file where the settings' folder should be, which fails even for root.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let mut settings = Settings::load_from(blocker.join("settings.json"));
        settings.values.insert(
            plugin_key("com.typewhisper.groq", "selectedModel"),
            "a".into(),
        );

        let off = settings.set_plugin_value("com.typewhisper.groq", PLUGIN_ENABLED, false.into());
        assert!(off.is_err());
        assert!(settings.plugin_enabled("com.typewhisper.groq"));
        let removed =
            settings.set_plugin_value("com.typewhisper.groq", "selectedModel", Value::Null);
        assert!(removed.is_err());
        assert_eq!(
            settings.plugin_values("com.typewhisper.groq")["selectedModel"],
            "a"
        );
        assert!(
            settings
                .remove_plugin_values("com.typewhisper.groq", true)
                .is_err()
        );
        assert_eq!(
            settings.plugin_values("com.typewhisper.groq")["selectedModel"],
            "a"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_numbers() {
        let dir = std::env::temp_dir().join(format!("tw-settings-number-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"toggleDictationSilenceStopDuration": "3", "dictationRecoveryRetentionDays": 7.5}"#,
        )
        .unwrap();

        let mut settings = Settings::load_from(path.clone());
        assert_eq!(settings.number(TOGGLE_SILENCE_STOP_DURATION), None);
        assert_eq!(settings.integer(DICTATION_RECOVERY_RETENTION_DAYS), None);
        settings
            .set_number(TOGGLE_SILENCE_STOP_DURATION, 2.5)
            .unwrap();
        settings
            .set_integer(DICTATION_RECOVERY_RETENTION_DAYS, -1)
            .unwrap();
        assert!(settings.set_number("nan", f64::NAN).is_err());
        let again = Settings::load_from(path);
        assert_eq!(again.number(TOGGLE_SILENCE_STOP_DURATION), Some(2.5));
        assert_eq!(again.integer(DICTATION_RECOVERY_RETENTION_DAYS), Some(-1));
        // A whole number reads as a number too, as macOS writes 3 for 3.0.
        assert_eq!(again.number(DICTATION_RECOVERY_RETENTION_DAYS), Some(-1.0));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn changes_and_removes_values_together() {
        let dir = std::env::temp_dir().join(format!("tw-settings-values-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"selectedInputDeviceUID": "a"}"#).unwrap();

        let mut settings = Settings::load_from(path.clone());
        let list = serde_json::json!([{"name": "Mic", "uid": "b"}]);
        settings
            .set_values(vec![
                (INPUT_DEVICE_PRIORITY_LIST, list.clone()),
                (SELECTED_INPUT_DEVICE_UID, Value::Null),
            ])
            .unwrap();
        let again = Settings::load_from(path);
        assert_eq!(again.value(INPUT_DEVICE_PRIORITY_LIST), Some(&list));
        assert_eq!(again.value(SELECTED_INPUT_DEVICE_UID), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_values_that_could_not_be_written_together() {
        let dir =
            std::env::temp_dir().join(format!("tw-settings-values-unsaved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A file where the settings' folder should be, which fails even for root.
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let mut settings = Settings::load_from(blocker.join("settings.json"));
        settings
            .values
            .insert(SELECTED_INPUT_DEVICE_UID.to_owned(), "a".into());

        let changed = settings.set_values_if_saved(vec![
            (INPUT_DEVICE_PRIORITY_LIST, serde_json::json!(["b"])),
            (SELECTED_INPUT_DEVICE_UID, Value::Null),
            (PRESERVE_CLIPBOARD, Value::Bool(true)),
            (PRESERVE_CLIPBOARD, Value::Bool(false)),
        ]);
        assert!(changed.is_err());
        assert_eq!(settings.value(INPUT_DEVICE_PRIORITY_LIST), None);
        assert_eq!(
            settings.string(SELECTED_INPUT_DEVICE_UID).as_deref(),
            Some("a")
        );
        assert_eq!(settings.value(PRESERVE_CLIPBOARD), None);
        // `set_values` keeps what it changed in memory, as its callers expect.
        assert!(
            settings
                .set_values(vec![(PRESERVE_CLIPBOARD, Value::Bool(true))])
                .is_err()
        );
        assert!(settings.bool(PRESERVE_CLIPBOARD, false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn broken_file_gives_defaults() {
        let dir = std::env::temp_dir().join(format!("tw-settings-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(Settings::load_from(path).bool(PRESERVE_CLIPBOARD, true));
        let _ = std::fs::remove_dir_all(dir);
    }
}
