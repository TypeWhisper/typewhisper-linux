//! Wire protocol between TypeWhisper and its plugins.
//!
//! A plugin is its own executable. The app starts it and talks to it over the
//! plugin's stdin and stdout, one frame per message:
//!
//! ```text
//! u32 big-endian length of (kind + payload) | u8 kind | payload
//! ```
//!
//! Kind 1 carries a JSON-RPC 2.0 message in UTF-8. Kind 2 carries PCM audio,
//! 16 kHz mono f32 little-endian, for the transcription request opened last.
//!
//! # Settings
//!
//! A plugin that takes settings, such as the API key of a cloud service, lists
//! [`CAPABILITY_SETTINGS`] among the `capabilities` it returns from
//! `initialize`. The host then sends [`SETTINGS_UPDATE`] with a
//! [`PluginSettings`] after `initialize` and again whenever the user changes
//! one. Each update replaces all earlier ones. The host keeps the values in its
//! settings and the secrets in the desktop's keyring; the plugin keeps neither.
//! Plugins without the capability never get the request.
//!
//! A plugin whose models depend on its settings, such as the server profiles of
//! the OpenAI-compatible plugin, answers with a `models` list in the format of
//! `initialize`, and the host uses it instead of the earlier one.
//!
//! A plugin's other options, such as the context OpenAI's GPT Transcribe
//! takes, are listed in the `settings` of its manifest, each a [`Setting`].
//! The host shows them on the plugin's page, in the user's language where its
//! translations have the English text, and sends what the user entered among
//! the `values` under the setting's `key`. A host that does not know a
//! setting's `type` leaves it out.
//!
//! # Spoken languages
//!
//! A transcription plugin says in `initialize` which spoken languages it knows
//! and what it does with them, in the members of [`SpokenLanguages`]:
//!
//! ```json
//! "supportedLanguages": ["de", "en"], "acceptsLanguageHints": true, "supportsTranslation": true
//! ```
//!
//! A model in `models` may bring its own `supportedLanguages`,
//! `acceptsLanguageHints` and `supportsTranslation`, which take the place of
//! the plugin's, as for Whisper's English-only models or a server profile
//! that uses Live Transcribe. `transcription.begin` then carries the
//! user's choice in the members of [`TranscriptionOptions`]: a `language` for
//! a plugin that lists its languages, unless its `acceptsLanguage` is false,
//! `languageHints` for one that accepts them, and `translate` for one that
//! translates. A plugin without these members gets `"language": null` and
//! nothing else, as before they existed.
//!
//! # Dictionary terms
//!
//! A transcription plugin whose engine can be told which names and terms to
//! expect says so in its `manifest.json`, so that the host can show it before
//! the plugin runs:
//!
//! ```json
//! "dictionaryTerms": {"support": "supported", "maxChars": 500}
//! ```
//!
//! With `supported`, `transcription.begin` carries the user's dictionary terms
//! in `prompt`, separated by `, ` and at most `maxChars` characters long. With
//! `setting`, the host sends them only while the plugin value named in
//! `setting` is `true`, because the terms can make that engine worse; the user
//! turns it on. A plugin without the member gets no terms.
//!
//! # Segments
//!
//! The answer to `transcription.end` carries the `text`, and may carry its
//! `segments`, each a [`Segment`] with its time in the audio:
//!
//! ```json
//! "text": "Hello there. How are you?",
//! "segments": [{"text": "Hello there.", "start": 0.0, "end": 1.4},
//!              {"text": "How are you?", "start": 1.9, "end": 3.1}]
//! ```
//!
//! The host builds subtitles from them, as for a file transcription. A
//! plugin whose engine gives no times leaves them out; the host then has
//! only the text.
//!
//! # Streaming
//!
//! A model in `models` with `"streaming": true` takes audio while the user
//! still speaks. The host then sends `transcription.begin` when the recording
//! starts, with a `requestId` of the stream's own and `"live": true`, and the
//! PCM frames as they come, and `transcription.end` after the last one, whose
//! answer is the result as above. Every other request leaves `live` out, also
//! for a streaming model: a file, a dictation without the live preview, or the
//! recording the host transcribes again after a stream broke off, whose audio
//! comes all at once. A plugin opens its service's live session only for a
//! stream with `live`. Hosts from before the member never send it, so their
//! dictations go to the service after the recording. The exception is a
//! model that reaches its service only through a live session, as a realtime
//! profile of OpenAI Compatible does: its plugin opens one for every request,
//! with or without `live`, and a request without it sends all of its audio
//! at once. Until the end the plugin may send the text it has so far, with
//! the stream's `requestId`:
//!
//! ```json
//! {"jsonrpc": "2.0", "method": "transcription.partial",
//!  "params": {"requestId": "dictation-7", "text": "Hello there, how"}}
//! ```
//!
//! Each carries the whole text so far, so a host may skip some. A plugin
//! whose service drops the stream says so with `transcription.interrupted`
//! and the same `requestId` and a `message`; the host then transcribes the
//! recording again in one piece. `transcription.cancel` with the `requestId`
//! drops an open stream without a result; a plugin without streaming models
//! answers it with an error, which the host ignores. A model without the
//! member gets its audio after the recording, as before.
//!
//! # Language models
//!
//! A plugin that processes text with a language model lists [`CAPABILITY_LLM`]
//! among its `capabilities`. Its answers to `initialize` and
//! [`SETTINGS_UPDATE`] carry `llmProviders`, the [`LlmProvider`]s it offers
//! with its settings of the moment, such as one for each server profile.
//! Their IDs are those of the macOS plugins, so that workflows name the same
//! provider on every platform.
//!
//! [`LLM_PROCESS`] takes an [`LlmRequest`] and answers `{"text": "…"}`. A
//! request without `temperature` or `effort` uses the provider's own setting.
//! A model may list its own efforts, for services that take one only for some
//! models; a host that does not know them offers the provider's. A request
//! for a model the provider does not list may carry any effort, which the
//! plugin leaves out if the model does not take it.
//! Plugins from before these members took a `profileId` and a `model`, which
//! still work.
//!
//! # Errors
//!
//! A plugin may put [`ErrorData`] in the `data` member of a JSON-RPC error, so
//! that the host can show its own, translated text for the failure.
//!
//! # Versions
//!
//! Host and plugin compare [`PROTOCOL_VERSION`] in `initialize`. An addition
//! that the other side may ignore, such as an optional field or a request a
//! plugin opts into through a capability, keeps the version. Any other change
//! raises it.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Version of this protocol. Host and plugin compare it in `initialize`.
pub const PROTOCOL_VERSION: u32 = 1;

/// Notification from plugin to host with the text of a stream so far.
pub const TRANSCRIPTION_PARTIAL: &str = "transcription.partial";
/// Notification from plugin to host that a stream broke off.
pub const TRANSCRIPTION_INTERRUPTED: &str = "transcription.interrupted";
/// Request from host to plugin that drops an open stream.
pub const TRANSCRIPTION_CANCEL: &str = "transcription.cancel";

/// The capability of a plugin that takes [`SETTINGS_UPDATE`].
pub const CAPABILITY_SETTINGS: &str = "settings";

/// Request from host to plugin; its params are a [`PluginSettings`].
pub const SETTINGS_UPDATE: &str = "settings.update";

/// Params of [`SETTINGS_UPDATE`]: everything the plugin is configured with.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginSettings {
    /// Plain options by name, for example `{"selectedModel": "whisper-large-v3"}`.
    #[serde(default)]
    pub values: Map<String, Value>,
    /// Secrets by entry name, for example `{"api-key": "…"}`. A plugin with
    /// several accounts or servers names one entry for each.
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

impl PluginSettings {
    /// A secret that is set and not blank.
    pub fn secret(&self, entry: &str) -> Option<&str> {
        self.secrets
            .get(entry)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
    }
}

/// Keeps the secrets out of logs and panic messages.
impl std::fmt::Debug for PluginSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginSettings")
            .field("values", &self.values)
            .field("secrets", &self.secrets.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// The capability of a plugin that offers language models, see [`LlmProvider`].
pub const CAPABILITY_LLM: &str = "llm";

/// Request from host to plugin; its params are an [`LlmRequest`].
pub const LLM_PROCESS: &str = "llm.process";

/// A language model service a plugin offers, from `llmProviders` in its
/// answers. Members of the wrong type count as missing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmProvider {
    /// Stable across versions and platforms, such as `openai-compatible`.
    pub id: String,
    /// The name the user knows it by, such as a server profile's name.
    pub name: String,
    /// The models to choose from; may be empty when the provider picks one.
    #[serde(default)]
    pub models: Vec<LlmModel>,
    /// The model a request without one uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// The efforts the provider takes, such as `low` and `high`; empty when
    /// it takes none. A model can name its own, see [`LlmModel::efforts`].
    #[serde(default)]
    pub efforts: Vec<LlmChoice>,
    /// The effort a request without one uses, if the provider sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Takes a `temperature`.
    #[serde(default)]
    pub temperature: bool,
    /// Set up for requests that name no model, such as a profile with a
    /// server URL and a language model.
    #[serde(default)]
    pub ready: bool,
    /// How long a request may take, which the host waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
}

/// An effort of an [`LlmProvider`] or an [`LlmModel`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmChoice {
    pub id: String,
    pub name: String,
}

/// A model of an [`LlmProvider`]. Most services offer an effort only for some
/// of their models, as the macOS SDK's `supportedEfforts(for:)` says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmModel {
    pub id: String,
    pub name: String,
    /// The efforts this model takes, empty for none; `None` takes the
    /// provider's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub efforts: Option<Vec<LlmChoice>>,
    /// The effort this model uses without one, if the service sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

impl LlmModel {
    /// A model with the provider's efforts.
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            efforts: None,
            default_effort: None,
        }
    }
}

impl LlmProvider {
    /// The efforts a request with `model` can take: the model's own, else
    /// the provider's. Without a model, those of the provider's default
    /// model. `None` for a model the provider does not list, such as one
    /// chosen on another computer, whose efforts only the plugin knows.
    pub fn efforts_for(&self, model: Option<&str>) -> Option<&[LlmChoice]> {
        let Some(model) = model.or(self.default_model.as_deref()) else {
            return Some(&self.efforts);
        };
        let listed = self.models.iter().find(|m| m.id == model)?;
        Some(listed.efforts.as_deref().unwrap_or(&self.efforts))
    }

    /// The `llmProviders` of a plugin's answer. Entries without an ID are
    /// left out, so that one mistake does not hide the others.
    pub fn list(answer: &Value) -> Vec<LlmProvider> {
        answer["llmProviders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Self::from_json)
            .collect()
    }

    fn from_json(entry: &Value) -> Option<Self> {
        let text = |name: &str| {
            entry[name]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let id = text("id")?;
        let models = entry["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|model| {
                let choice = choice(model)?;
                Some(LlmModel {
                    id: choice.id,
                    name: choice.name,
                    efforts: model["efforts"]
                        .is_array()
                        .then(|| choices(model, "efforts")),
                    default_effort: model["defaultEffort"]
                        .as_str()
                        .map(str::trim)
                        .filter(|e| !e.is_empty())
                        .map(str::to_owned),
                })
            })
            .collect();
        Some(Self {
            name: text("name").unwrap_or_else(|| id.clone()),
            models,
            default_model: text("defaultModel"),
            efforts: choices(entry, "efforts"),
            default_effort: text("defaultEffort"),
            temperature: entry["temperature"].as_bool().unwrap_or(false),
            ready: entry["ready"].as_bool().unwrap_or(false),
            timeout_seconds: entry["timeoutSeconds"]
                .as_u64()
                .and_then(|s| u32::try_from(s).ok()),
            id,
        })
    }
}

/// An entry with an `id` and a `name`, which is the ID when missing.
fn choice(entry: &Value) -> Option<LlmChoice> {
    let id = entry["id"].as_str()?.trim();
    if id.is_empty() {
        return None;
    }
    let name = entry["name"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or(id);
    Some(LlmChoice {
        id: id.to_owned(),
        name: name.to_owned(),
    })
}

fn choices(entry: &Value, name: &str) -> Vec<LlmChoice> {
    entry[name]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(choice)
        .collect()
}

/// The temperature of a language model request, as the macOS SDK's
/// `PluginLLMTemperatureDirective` without its "inherit", which is a request
/// without one.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum Temperature {
    /// The service's own temperature.
    ProviderDefault,
    Custom {
        value: f64,
    },
}

/// Params of [`LLM_PROCESS`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmRequest {
    /// An [`LlmProvider`]'s ID.
    pub provider_id: String,
    /// The model, or `None` for the provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub system_prompt: String,
    pub user_text: String,
    /// `None` keeps the provider's setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Temperature>,
    /// `None` keeps the provider's effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// What a transcription plugin, or one of its models, does with spoken
/// languages, from the members of its `initialize` answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpokenLanguages {
    /// The codes of the languages it transcribes, such as `de` or `yue`, as
    /// Whisper writes them. `None` for a plugin that does not say, which gets
    /// no language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_languages: Option<Vec<String>>,
    /// False for an engine that always detects the spoken language itself and
    /// takes none, such as Parakeet. It still lists its languages, so that the
    /// user can see them.
    #[serde(default = "accepts_language")]
    pub accepts_language: bool,
    /// Takes several languages in `languageHints` and finds the one spoken
    /// among them. Other plugins get the first of them as `language`.
    #[serde(default)]
    pub accepts_language_hints: bool,
    /// Translates into English when `translate` is true.
    #[serde(default)]
    pub supports_translation: bool,
}

fn accepts_language() -> bool {
    true
}

impl Default for SpokenLanguages {
    /// A plugin that says nothing about spoken languages.
    fn default() -> Self {
        Self {
            supported_languages: None,
            accepts_language: true,
            accepts_language_hints: false,
            supports_translation: false,
        }
    }
}

impl SpokenLanguages {
    /// The plugin's members in its `initialize` answer. A member of the wrong
    /// type counts as missing, so that one mistake does not hide the others.
    pub fn from_json(info: &Value) -> Self {
        let flag = |name: &str, default: bool| info[name].as_bool().unwrap_or(default);
        Self {
            supported_languages: codes(&info["supportedLanguages"]),
            accepts_language: flag("acceptsLanguage", true),
            accepts_language_hints: flag("acceptsLanguageHints", false),
            supports_translation: flag("supportsTranslation", false),
        }
    }

    /// What a model of the plugin does: its own languages, hints and
    /// translation, where it lists them, in place of the plugin's.
    pub fn for_model(&self, model: &Value) -> Self {
        let flag = |name: &str, plugin: bool| model[name].as_bool().unwrap_or(plugin);
        Self {
            supported_languages: codes(&model["supportedLanguages"])
                .or_else(|| self.supported_languages.clone()),
            accepts_language_hints: flag("acceptsLanguageHints", self.accepts_language_hints),
            supports_translation: flag("supportsTranslation", self.supports_translation),
            ..self.clone()
        }
    }
}

fn codes(value: &Value) -> Option<Vec<String>> {
    let codes = value.as_array()?;
    Some(
        codes
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

/// The params of `transcription.begin` besides its `requestId`. The new
/// members are left out when they are empty, so that a plugin that does not
/// know them gets what it got before.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionOptions {
    /// The spoken language, or `None` to let the engine detect it.
    #[serde(default)]
    pub language: Option<String>,
    /// Two or more languages to detect the spoken one among, in the user's
    /// order, for a plugin that accepts language hints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub language_hints: Vec<String>,
    /// Translate into English, for a plugin that supports translation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub translate: bool,
    /// Words that help the model spell names and terms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The audio comes while the user speaks, for a stream the host begins
    /// with a streaming model; see the section Streaming. The host sets it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
}

/// A stretch of a transcript with its time in the audio, in the `segments`
/// of the answer to `transcription.end`. The segments follow the order of
/// the text, as the macOS plugins' `TranscriptionSegment`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub text: String,
    /// Seconds from the start of the audio.
    pub start: f64,
    pub end: f64,
}

impl Segment {
    /// The segments of a `transcription.end` answer. Those with blank text
    /// or times that are not numbers, or that end before they start, are
    /// left out, so one mistake does not cost the others.
    pub fn list_from(answer: &Value) -> Vec<Segment> {
        answer["segments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|segment| {
                let text = segment["text"].as_str()?.trim();
                let start = segment["start"].as_f64()?;
                let end = segment["end"].as_f64()?;
                let valid = !text.is_empty()
                    && start.is_finite()
                    && end.is_finite()
                    && start >= 0.0
                    && end >= start;
                valid.then(|| Segment {
                    text: text.to_owned(),
                    start,
                    end,
                })
            })
            .collect()
    }
}

/// The `data` member of a JSON-RPC error from a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorData {
    /// One of the names in [`error_kind`]; the host treats others as unknown.
    pub kind: String,
    /// The service's own words, such as the message of an HTTP error, for the
    /// host to show after its text. Never holds a secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What went wrong, for errors the host explains in its own words.
pub mod error_kind {
    /// The plugin lacks a setting it needs, such as an API key.
    pub const NOT_CONFIGURED: &str = "notConfigured";
    /// The service rejected the credentials (HTTP 401).
    pub const AUTHENTICATION: &str = "authentication";
    /// The credentials do not allow the request (HTTP 403).
    pub const PERMISSION: &str = "permission";
    /// Too many requests (HTTP 429).
    pub const RATE_LIMIT: &str = "rateLimit";
    /// The service could not be reached.
    pub const NETWORK: &str = "network";
    /// The service did not answer in time.
    pub const TIMEOUT: &str = "timeout";
    /// The recording is larger than the service accepts.
    pub const REQUEST_TOO_LARGE: &str = "requestTooLarge";
    /// The service refused the request for another reason, such as an unknown model.
    pub const INVALID_REQUEST: &str = "invalidRequest";
    /// The service failed (HTTP 5xx) or answered with something unreadable.
    pub const SERVER: &str = "server";
    /// The service wants the API key, but the key goes only over HTTPS or to
    /// this computer, so a plain-HTTP server on another computer got none.
    pub const KEY_WITHHELD: &str = "keyWithheld";
    /// A language model stopped its answer at its token limit.
    pub const OUTPUT_TRUNCATED: &str = "outputTruncated";
    /// A language model answered without any text.
    pub const EMPTY_RESPONSE: &str = "emptyResponse";
    /// The API key belongs to no workspace, which the service needs, as with
    /// a key that the Claude Console made for a whole organization.
    pub const KEY_WITHOUT_WORKSPACE: &str = "keyWithoutWorkspace";
}

/// Largest frame either side accepts. 16 MiB holds about 4 minutes of audio,
/// far more than one 100 ms chunk, and stops a broken peer from exhausting memory.
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

const KIND_JSON: u8 = 1;
const KIND_PCM: u8 = 2;

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Json(Value),
    Pcm(Vec<f32>),
}

/// Reads one frame. Returns `Ok(None)` when the peer closed the stream between frames.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<Frame>> {
    let mut len = [0u8; 4];
    match input.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame length {len} out of range"),
        ));
    }
    let mut body = vec![0u8; len];
    input.read_exact(&mut body)?;
    let payload = &body[1..];
    match body[0] {
        KIND_JSON => serde_json::from_slice(payload)
            .map(|v| Some(Frame::Json(v)))
            .map_err(io::Error::from),
        KIND_PCM if payload.len().is_multiple_of(4) => {
            let (samples, _) = payload.as_chunks::<4>();
            Ok(Some(Frame::Pcm(
                samples.iter().map(|b| f32::from_le_bytes(*b)).collect(),
            )))
        }
        KIND_PCM => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PCM payload is not whole f32 samples",
        )),
        kind => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown frame kind {kind}"),
        )),
    }
}

/// Writes one frame and flushes it.
pub fn write_frame(output: &mut impl Write, frame: &Frame) -> io::Result<()> {
    let (kind, payload) = match frame {
        Frame::Json(value) => (KIND_JSON, serde_json::to_vec(value)?),
        Frame::Pcm(samples) => (
            KIND_PCM,
            samples.iter().flat_map(|s| s.to_le_bytes()).collect(),
        ),
    };
    if payload.len() + 1 > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame too large",
        ));
    }
    output.write_all(&((payload.len() + 1) as u32).to_be_bytes())?;
    output.write_all(&[kind])?;
    output.write_all(&payload)?;
    output.flush()
}

/// The owner of the app's license keys in the keyring. The keyring keeps
/// secrets by plugin ID, and removing a plugin with its data removes every
/// secret of its ID, so no plugin may take this one, see [`reserved_id`].
pub const LICENSE_OWNER: &str = "com.typewhisper.license";

/// Whether the app keeps `id` for itself, so that no plugin may have it: the
/// owner of the license keys and every ID below it, in any case.
pub fn reserved_id(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    id.strip_prefix(LICENSE_OWNER)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// `manifest.json` at the root of every plugin package.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// Same ID as on macOS and Windows, for example `com.typewhisper.parakeet`.
    pub id: String,
    pub name: String,
    pub version: String,
    pub protocol_version: u32,
    pub min_host_version: String,
    /// Path of the executable inside the package, for example `bin/tw-plugin-parakeet`.
    pub executable: String,
    pub categories: Vec<String>,
    /// `local` or `cloud`.
    pub locality: String,
    /// `x64` and `arm64`, as in the Windows plugin catalog.
    pub architectures: Vec<String>,
    /// Whether the plugin passes dictionary terms on to its engine. A value
    /// this host cannot read counts as missing, so that the plugin stays
    /// usable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient"
    )]
    pub dictionary_terms: Option<DictionaryTerms>,
    /// The options the host shows on the plugin's page, as written; see
    /// [`Manifest::settings`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<Value>,
}

/// The `dictionaryTerms` member of a [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DictionaryTerms {
    pub support: TermsSupport,
    /// For [`TermsSupport::Setting`]: the boolean plugin value that turns
    /// the terms on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
    /// The longest `prompt` the engine takes, in characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TermsSupport {
    /// The terms always go to the engine.
    Supported,
    /// The terms go to the engine while the user's setting allows it.
    Setting,
    /// A kind of support this host does not know; it sends no terms.
    #[serde(other)]
    Unknown,
}

impl Manifest {
    /// The most characters of terms to send, or `None` for no terms. `values`
    /// are the plugin's settings.
    pub fn terms_limit(&self, values: &Map<String, Value>, host_limit: usize) -> Option<usize> {
        let terms = self.dictionary_terms.as_ref()?;
        let allowed = match terms.support {
            TermsSupport::Supported => true,
            TermsSupport::Setting => self.terms_on(values),
            TermsSupport::Unknown => false,
        };
        allowed.then(|| {
            terms
                .max_chars
                .map_or(host_limit, |max| max.min(host_limit))
        })
    }

    /// The value of [`DictionaryTerms::setting`], the switch that sends the
    /// terms: as the user set it, else the `default` of a switch of that
    /// key in [`Manifest::settings`], as the plugin's page shows it; off
    /// without either. `values` are the plugin's settings.
    pub fn terms_on(&self, values: &Map<String, Value>) -> bool {
        let Some(name) = self
            .dictionary_terms
            .as_ref()
            .and_then(|terms| terms.setting.as_ref())
        else {
            return false;
        };
        values
            .get(name)
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                self.settings().iter().any(|setting| {
                    setting.key == *name && setting.kind == SettingKind::Switch { default: true }
                })
            })
    }

    /// The settings the host can show, in their order. Settings of a type
    /// this host does not know, without a key or title, and choices without
    /// options are left out, so that a newer plugin still runs. So are keys
    /// with a dot: the host keeps a value as `plugin.<id>.<key>` and gives a
    /// plugin only the names without one, which would otherwise include
    /// those of a plugin whose ID starts with its own.
    pub fn settings(&self) -> Vec<Setting> {
        self.settings
            .iter()
            .filter_map(|s| serde_json::from_value::<Setting>(s.clone()).ok())
            .filter(|s| {
                !s.key.trim().is_empty() && !s.key.contains('.') && !s.title.trim().is_empty()
            })
            .filter(
                |s| !matches!(&s.kind, SettingKind::Choice { options, .. } if options.is_empty()),
            )
            .collect()
    }
}

/// Reads an optional member, and treats one it cannot read as missing.
fn lenient<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// An option of a plugin, from the `settings` of its manifest:
///
/// ```json
/// {"key": "transcriptionContext", "type": "text", "multiline": true, "maxLength": 8000,
///  "title": "Transcription Context", "description": "Optional background for GPT Transcribe."}
/// {"key": "noVerbatim", "type": "switch", "default": true, "title": "Clean transcript"}
/// {"key": "mode", "type": "choice", "default": "verbatim", "title": "Mode",
///  "options": [{"value": "verbatim", "title": "Verbatim"}, {"value": "smart", "title": "Smart"}]}
/// ```
///
/// The texts are English; the host translates them when its catalog has them.
/// The host saves only what the user changes; until then the plugin uses its
/// own default, which should be the `default` of the manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Setting {
    /// The name of the value in [`PluginSettings::values`].
    pub key: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub kind: SettingKind,
}

/// What a [`Setting`] holds, by its `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SettingKind {
    /// A text, sent as a string. Blank when the user entered nothing.
    #[serde(rename_all = "camelCase")]
    Text {
        /// Several lines, such as a description of the recordings.
        #[serde(default)]
        multiline: bool,
        /// The most characters the plugin takes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_length: Option<usize>,
    },
    /// On or off, sent as a boolean.
    Switch {
        /// The state the host shows before the user changes it.
        #[serde(default)]
        default: bool,
    },
    /// One of several values, sent as the chosen option's `value`.
    Choice {
        options: Vec<SettingOption>,
        /// The value the host shows before the user picks one; the first
        /// option when it names none or one that is not there.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
}

/// One option of a [`SettingKind::Choice`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingOption {
    pub value: String,
    /// The English name to show; the value itself, untranslated, when there
    /// is none, as for numbers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_round_trip() {
        let frames = [
            Frame::Json(
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}),
            ),
            Frame::Pcm(vec![0.0, 0.5, -0.25, 1.0]),
        ];
        let mut buffer = Vec::new();
        for frame in &frames {
            write_frame(&mut buffer, frame).unwrap();
        }
        let mut reader = buffer.as_slice();
        for frame in &frames {
            assert_eq!(read_frame(&mut reader).unwrap().as_ref(), Some(frame));
        }
        assert_eq!(read_frame(&mut reader).unwrap(), None);
    }

    #[test]
    fn rejects_oversized_and_unknown_frames() {
        let mut huge = Vec::from(((MAX_FRAME_LEN + 1) as u32).to_be_bytes());
        huge.push(KIND_JSON);
        assert!(read_frame(&mut huge.as_slice()).is_err());
        let unknown = [0, 0, 0, 2, 9, 0];
        assert!(read_frame(&mut unknown.as_slice()).is_err());
        let torn_pcm = [0, 0, 0, 4, KIND_PCM, 1, 2, 3];
        assert!(read_frame(&mut torn_pcm.as_slice()).is_err());
    }

    #[test]
    fn manifests_say_whether_they_take_dictionary_terms() {
        let manifest = |terms: Value| -> Manifest {
            serde_json::from_value(json!({
                "id": "com.typewhisper.groq", "name": "Groq", "version": "0.2.0",
                "protocolVersion": 1, "minHostVersion": "0.1.0", "executable": "bin/x",
                "categories": ["transcription"], "locality": "cloud", "architectures": ["x64"],
                "dictionaryTerms": terms
            }))
            .unwrap()
        };
        let on = Map::from_iter([("sendDictionaryTerms".to_owned(), json!(true))]);
        let off = Map::new();
        let supported = manifest(json!({"support": "supported", "maxChars": 500}));
        assert_eq!(supported.terms_limit(&off, 600), Some(500));
        assert_eq!(supported.terms_limit(&off, 300), Some(300));
        let setting = manifest(json!({"support": "setting", "setting": "sendDictionaryTerms"}));
        assert_eq!(setting.terms_limit(&off, 600), None);
        assert_eq!(setting.terms_limit(&on, 600), Some(600));
        assert_eq!(
            manifest(json!({"support": "boosting"})).terms_limit(&on, 600),
            None
        );
        // A switch in the settings gives the value until the user sets one.
        let mut listed = setting.clone();
        listed.settings = vec![json!({
            "key": "sendDictionaryTerms", "type": "switch", "default": true, "title": "Terms"
        })];
        assert!(listed.terms_on(&off));
        assert_eq!(listed.terms_limit(&off, 600), Some(600));
        let set_off = Map::from_iter([("sendDictionaryTerms".to_owned(), json!(false))]);
        assert_eq!(listed.terms_limit(&set_off, 600), None);
        assert!(!setting.terms_on(&off));
        assert!(!supported.terms_on(&on));
        let broken = manifest(json!("yes"));
        assert_eq!(broken.dictionary_terms, None);
        assert_eq!(broken.terms_limit(&on, 600), None);
        let text = serde_json::to_value(&broken).unwrap();
        assert!(text.get("dictionaryTerms").is_none());
        let text = serde_json::to_value(&setting).unwrap();
        assert_eq!(
            text["dictionaryTerms"],
            json!({"support": "setting", "setting": "sendDictionaryTerms"})
        );
    }

    #[test]
    fn settings_hide_their_secrets_from_debug_output() {
        let settings: PluginSettings = serde_json::from_value(json!({
            "values": {"selectedModel": "whisper-large-v3"},
            "secrets": {"api-key": "gsk_secret", "blank": "  "}
        }))
        .unwrap();
        assert_eq!(settings.secret("api-key"), Some("gsk_secret"));
        assert_eq!(settings.secret("blank"), None);
        assert_eq!(settings.secret("missing"), None);
        let printed = format!("{settings:?}");
        assert!(printed.contains("api-key") && printed.contains("whisper-large-v3"));
        assert!(!printed.contains("gsk_secret"));
        // Both members may be left out.
        let empty: PluginSettings = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty, PluginSettings::default());
    }

    #[test]
    fn reads_spoken_languages_and_lets_a_model_narrow_them() {
        let info = json!({
            "supportedLanguages": ["de", "en", 3], "acceptsLanguageHints": true,
            "supportsTranslation": true
        });
        let plugin = SpokenLanguages::from_json(&info);
        assert_eq!(
            plugin,
            SpokenLanguages {
                supported_languages: Some(vec!["de".into(), "en".into()]),
                accepts_language: true,
                accepts_language_hints: true,
                supports_translation: true,
            }
        );
        let english = plugin.for_model(&json!({
            "id": "base.en", "supportedLanguages": ["en"], "supportsTranslation": false
        }));
        assert_eq!(english.supported_languages, Some(vec!["en".into()]));
        assert!(!english.supports_translation && english.accepts_language_hints);
        assert_eq!(plugin.for_model(&json!({"id": "base"})), plugin);
        let one_language = plugin.for_model(&json!({"id": "batch", "acceptsLanguageHints": false}));
        assert!(!one_language.accepts_language_hints && one_language.supports_translation);

        // A plugin that says nothing, and one with members of the wrong type.
        assert_eq!(
            SpokenLanguages::from_json(&json!({})),
            SpokenLanguages::default()
        );
        let wrong = SpokenLanguages::from_json(
            &json!({"supportedLanguages": "25 European languages", "acceptsLanguage": "no"}),
        );
        assert_eq!(wrong, SpokenLanguages::default());
        // The members a plugin writes read back the same.
        let parakeet = SpokenLanguages {
            supported_languages: Some(vec!["de".into()]),
            accepts_language: false,
            ..SpokenLanguages::default()
        };
        let written = serde_json::to_value(&parakeet).unwrap();
        assert_eq!(written["acceptsLanguage"], json!(false));
        assert_eq!(SpokenLanguages::from_json(&written), parakeet);
    }

    #[test]
    fn leaves_new_transcription_options_out_when_empty() {
        let plain = serde_json::to_value(TranscriptionOptions::default()).unwrap();
        assert_eq!(plain, json!({"language": null}));
        let all = TranscriptionOptions {
            language: None,
            language_hints: vec!["de".into(), "en".into()],
            translate: true,
            prompt: Some("TypeWhisper".into()),
            live: true,
        };
        let written = serde_json::to_value(&all).unwrap();
        assert_eq!(
            written,
            json!({"language": null, "languageHints": ["de", "en"], "translate": true,
                   "prompt": "TypeWhisper", "live": true})
        );
        let read: TranscriptionOptions = serde_json::from_value(written).unwrap();
        assert_eq!(read, all);
        // A host from before `live` begins every request without it.
        let old: TranscriptionOptions =
            serde_json::from_value(json!({"requestId": "dictation", "language": "de"})).unwrap();
        assert_eq!(old.language.as_deref(), Some("de"));
        assert!(old.language_hints.is_empty() && !old.translate && !old.live);
    }

    #[test]
    fn reads_language_model_providers_and_skips_broken_ones() {
        let answer = json!({"llmProviders": [
            {"id": "openai-compatible", "name": "LM Studio",
             "models": [{"id": "gemma", "name": "Gemma"}, {"id": "qwen"}, {"name": "no id"}],
             "defaultModel": "gemma", "efforts": [{"id": "low", "name": "Low"}],
             "defaultEffort": "low", "temperature": true, "ready": true, "timeoutSeconds": 300},
            {"name": "without ID"},
            {"id": "bare", "models": "none", "ready": "yes"}
        ]});
        let providers = LlmProvider::list(&answer);
        assert_eq!(providers.len(), 2);
        let first = &providers[0];
        assert_eq!(first.name, "LM Studio");
        assert_eq!(
            first.models,
            [
                LlmModel::new("gemma", "Gemma"),
                LlmModel::new("qwen", "qwen")
            ]
        );
        assert_eq!(first.default_effort.as_deref(), Some("low"));
        assert!(first.temperature && first.ready);
        assert_eq!(first.timeout_seconds, Some(300));
        let bare = &providers[1];
        assert_eq!(bare.name, "bare");
        assert!(bare.models.is_empty() && !bare.ready && !bare.temperature);
        // What a plugin writes reads back the same.
        let written = json!({"llmProviders": [serde_json::to_value(first).unwrap()]});
        assert_eq!(LlmProvider::list(&written), std::slice::from_ref(first));
        assert!(LlmProvider::list(&json!({})).is_empty());
    }

    #[test]
    fn reads_the_efforts_of_each_model() {
        let answer = json!({"llmProviders": [{
            "id": "Groq", "name": "Groq", "defaultModel": "gpt-oss",
            "efforts": [{"id": "low"}],
            "models": [
                {"id": "llama", "name": "Llama", "efforts": []},
                {"id": "gpt-oss", "efforts": [{"id": "low", "name": "Low"}, {"id": "high"}],
                 "defaultEffort": "low"},
                {"id": "other", "efforts": "none"}
            ]
        }]});
        let provider = &LlmProvider::list(&answer)[0];
        let ids = |efforts: Option<&[LlmChoice]>| -> Vec<String> {
            efforts.unwrap().iter().map(|e| e.id.clone()).collect()
        };
        assert_eq!(provider.models[0].efforts, Some(Vec::new()));
        assert_eq!(provider.models[1].default_effort.as_deref(), Some("low"));
        assert_eq!(provider.models[2].efforts, None);
        assert!(ids(provider.efforts_for(Some("llama"))).is_empty());
        assert_eq!(ids(provider.efforts_for(Some("gpt-oss"))), ["low", "high"]);
        // A model without its own takes the provider's.
        assert_eq!(ids(provider.efforts_for(Some("other"))), ["low"]);
        // Only the plugin knows those of a model it does not list.
        assert_eq!(provider.efforts_for(Some("unknown")), None);
        // No model: the default model's, or the provider's without one.
        assert_eq!(ids(provider.efforts_for(None)), ["low", "high"]);
        let unlisted = LlmProvider {
            default_model: Some("unknown".into()),
            ..provider.clone()
        };
        assert_eq!(unlisted.efforts_for(None), None);
        let plain = LlmProvider {
            default_model: None,
            ..provider.clone()
        };
        assert_eq!(ids(plain.efforts_for(None)), ["low"]);
        // Written and read back the same; a model without its own efforts
        // writes none.
        let written = serde_json::to_value(provider).unwrap();
        assert!(written["models"][2].get("efforts").is_none());
        assert_eq!(
            LlmProvider::list(&json!({"llmProviders": [written]})),
            std::slice::from_ref(provider)
        );
    }

    #[test]
    fn writes_language_model_requests_without_unset_members() {
        let plain = LlmRequest {
            provider_id: "openai-compatible".into(),
            system_prompt: "Fix it.".into(),
            user_text: "hello".into(),
            ..LlmRequest::default()
        };
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            json!({"providerId": "openai-compatible", "systemPrompt": "Fix it.", "userText": "hello"})
        );
        let all = LlmRequest {
            model: Some("gemma".into()),
            temperature: Some(Temperature::Custom { value: 0.7 }),
            effort: Some("high".into()),
            ..plain.clone()
        };
        let written = serde_json::to_value(&all).unwrap();
        assert_eq!(
            written["temperature"],
            json!({"mode": "custom", "value": 0.7})
        );
        assert_eq!(written["effort"], "high");
        assert_eq!(serde_json::from_value::<LlmRequest>(written).unwrap(), all);
        assert_eq!(
            serde_json::to_value(Temperature::ProviderDefault).unwrap(),
            json!({"mode": "providerDefault"})
        );
    }

    #[test]
    fn reads_the_segments_and_leaves_out_broken_ones() {
        let answer = json!({"text": "Hi. Bye.", "segments": [
            {"text": " Hi. ", "start": 0.0, "end": 0.8},
            {"text": "   ", "start": 0.8, "end": 1.0},
            {"text": "late", "start": 2.0, "end": 1.0},
            {"text": "odd", "start": "1.0", "end": 2.0},
            {"text": "Bye.", "start": 1.2, "end": 2.0}
        ]});
        assert_eq!(
            Segment::list_from(&answer),
            vec![
                Segment {
                    text: "Hi.".into(),
                    start: 0.0,
                    end: 0.8
                },
                Segment {
                    text: "Bye.".into(),
                    start: 1.2,
                    end: 2.0
                },
            ]
        );
        assert!(Segment::list_from(&json!({"text": "Hi."})).is_empty());
        assert!(Segment::list_from(&json!({"segments": "none"})).is_empty());
    }

    #[test]
    fn parses_manifest() {
        let manifest: Manifest = serde_json::from_value(json!({
            "id": "com.typewhisper.parakeet", "name": "NVIDIA Parakeet", "version": "0.1.0",
            "protocolVersion": 1, "minHostVersion": "0.1.0", "executable": "bin/tw-plugin-parakeet",
            "categories": ["transcription"], "locality": "local", "architectures": ["x64", "arm64"]
        }))
        .unwrap();
        assert_eq!(manifest.protocol_version, PROTOCOL_VERSION);
        assert!(manifest.settings().is_empty());
    }

    #[test]
    fn reads_the_settings_it_knows_and_skips_the_others() {
        let manifest: Manifest = serde_json::from_value(json!({
            "id": "com.typewhisper.openai", "name": "OpenAI", "version": "0.1.0",
            "protocolVersion": 1, "minHostVersion": "0.1.0", "executable": "bin/tw-plugin-openai",
            "categories": ["transcription"], "locality": "cloud", "architectures": ["arm64"],
            "settings": [
                {"key": "transcriptionContext", "type": "text", "multiline": true,
                 "maxLength": 8000, "title": "Transcription Context",
                 "description": "Background for GPT Transcribe."},
                {"key": "region", "type": "region-picker", "title": "Region"},
                {"key": "name", "type": "text", "title": " "},
                {"key": "decoder.context", "type": "text", "title": "Context"},
                {"key": "nickname", "type": "text", "title": "Nickname"},
                {"key": "clean", "type": "switch", "default": true, "title": "Clean"},
                {"key": "speakers", "type": "choice", "default": "1", "title": "Speakers",
                 "options": [{"value": "0", "title": "Automatic"}, {"value": "1"}]},
                {"key": "empty", "type": "choice", "title": "Nothing to choose", "options": []},
                "not a setting"
            ]
        }))
        .unwrap();
        let settings = manifest.settings();
        assert_eq!(
            settings,
            [
                Setting {
                    key: "transcriptionContext".into(),
                    title: "Transcription Context".into(),
                    description: Some("Background for GPT Transcribe.".into()),
                    kind: SettingKind::Text {
                        multiline: true,
                        max_length: Some(8000)
                    },
                },
                Setting {
                    key: "nickname".into(),
                    title: "Nickname".into(),
                    description: None,
                    kind: SettingKind::Text {
                        multiline: false,
                        max_length: None
                    },
                },
                Setting {
                    key: "clean".into(),
                    title: "Clean".into(),
                    description: None,
                    kind: SettingKind::Switch { default: true },
                },
                Setting {
                    key: "speakers".into(),
                    title: "Speakers".into(),
                    description: None,
                    kind: SettingKind::Choice {
                        options: vec![
                            SettingOption {
                                value: "0".into(),
                                title: Some("Automatic".into())
                            },
                            SettingOption {
                                value: "1".into(),
                                title: None
                            },
                        ],
                        default: Some("1".into())
                    },
                },
            ]
        );
        // The manifest keeps what it does not know, as it was written.
        assert_eq!(manifest.settings.len(), 9);
    }

    #[test]
    fn keeps_the_owner_of_the_license_keys_from_plugins() {
        assert!(reserved_id(LICENSE_OWNER));
        assert!(reserved_id(" Com.TypeWhisper.License "));
        assert!(reserved_id("com.typewhisper.license.keys"));
        assert!(!reserved_id("com.typewhisper.licenses"));
        assert!(!reserved_id("com.typewhisper.groq"));
        assert!(!reserved_id("com.typewhisper"));
    }
}
