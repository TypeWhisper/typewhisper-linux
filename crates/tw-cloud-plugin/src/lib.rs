//! The process side of TypeWhisper's cloud transcription plugins.
//!
//! A cloud plugin names its service's models and languages and turns one
//! recording into text, in an [`Engine`]. This crate does the rest, as the
//! Groq plugin does by hand: the protocol loop, the API key and the model from
//! the host's `settings.update`, the recording between `transcription.begin`
//! and `transcription.end`, the time limit and the reply. [`chunks`] splits
//! long recordings for services with an upload limit.
//!
//! A plugin whose service also has language models for workflows hands them
//! to [`Plugin::with_language_models`]; the loop then answers `llm.process`
//! with them and lists them in `llmProviders`, as the Groq plugin does.
//!
//! The transcription keeps nothing on disk. The host gives the plugin the
//! key, the chosen model and its other settings after `initialize` and
//! whenever they change.
//!
//! With the `live` feature, an engine whose models stream opens a live
//! session for each stream the host begins with `"live": true`, see [`live`]:
//! the text so far goes to the host while the user speaks, and the final text
//! comes from the stream or, where it cannot finish the recording, from
//! [`Engine::transcribe`]. Every other request, such as a file, goes to
//! [`Engine::transcribe`] only.

pub mod chunks;
#[cfg(feature = "live")]
pub mod live;

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
pub use tw_openai_transcription::{Error, ErrorKind, SAMPLE_RATE, Segment, Transcript};
pub use tw_plugin_protocol::TranscriptionOptions;
use tw_plugin_protocol::{
    CAPABILITY_LLM, CAPABILITY_SETTINGS, ErrorData, Frame, LLM_PROCESS, PROTOCOL_VERSION,
    PluginSettings, SETTINGS_UPDATE, error_kind, read_frame, write_frame,
};

/// The secret that holds the API key, as the macOS plugins name it.
pub const API_KEY: &str = "api-key";
/// The setting with the chosen model, as in the macOS and Windows plugins.
pub const SELECTED_MODEL: &str = "selectedModel";
/// JSON-RPC error code of a failed transcription; `data.kind` says why.
pub const TRANSCRIPTION_FAILED: i64 = -32020;
/// Time for the requests besides the length of the audio, so that the plugin
/// gives up before the host's watchdog does: the host allows 30 seconds plus
/// the length of the audio.
pub const REQUEST_TIME: Duration = Duration::from_secs(25);
/// How much longer than the plugin the host waits, so that the plugin's own
/// timeout reaches the user, not the host's.
const HOST_MARGIN: Duration = Duration::from_secs(5);

/// A model of the service.
#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    /// The service's name for it, as the requests send it.
    pub id: &'static str,
    pub name: &'static str,
    /// Translates into English.
    pub translates: bool,
    /// Takes several languages and detects the spoken one among them.
    pub language_hints: bool,
    /// The spoken languages of this model, when they differ from the
    /// plugin's [`Engine::languages`].
    pub languages: Option<&'static [&'static str]>,
}

impl Model {
    /// A model that transcribes one language at a time and does not translate.
    pub const fn new(id: &'static str, name: &'static str) -> Self {
        Self {
            id,
            name,
            translates: false,
            language_hints: false,
            languages: None,
        }
    }

    pub const fn translating(self) -> Self {
        Self {
            translates: true,
            ..self
        }
    }

    pub const fn with_language_hints(self) -> Self {
        Self {
            language_hints: true,
            ..self
        }
    }

    pub const fn with_languages(self, languages: &'static [&'static str]) -> Self {
        Self {
            languages: Some(languages),
            ..self
        }
    }
}

/// One cloud service.
pub trait Engine {
    /// The plugin's ID, the same as on macOS and Windows, such as
    /// `com.typewhisper.openai`.
    fn plugin_id(&self) -> &'static str;

    /// The service's name, for the log.
    fn name(&self) -> &'static str;

    /// The models on offer now, in the order of the macOS and Windows
    /// plugins. The first is their default. Never empty.
    fn models(&self) -> Vec<&'static Model>;

    /// The model to use for a saved or requested ID, or `None` for an ID the
    /// plugin does not know. A plugin maps a retired model to its successor
    /// here.
    fn model(&self, id: &str) -> Option<&'static Model> {
        self.models().into_iter().find(|m| m.id == id)
    }

    /// The codes of the spoken languages it transcribes, as Whisper writes
    /// them, such as `de` or `yue`, or with a region, such as `en-GB`. A model
    /// can name its own, see [`Model::languages`].
    fn languages(&self) -> &'static [&'static str];

    /// The time a recording's requests may take besides the length of its
    /// audio. A plugin that needs more than [`REQUEST_TIME`], such as one that
    /// tries a second API after the first fails, asks the host for the longer
    /// time in `initialize`.
    fn request_time(&self) -> Duration {
        REQUEST_TIME
    }

    /// Turns one recording into text, each request within [`Job::time_left`].
    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error>;

    /// Whether `model` streams with the plugin's `settings`: the host then
    /// begins a stream for each dictation with the live preview and shows
    /// the text so far.
    #[cfg(feature = "live")]
    fn streams(&self, _model: &'static Model, _settings: &Map<String, Value>) -> bool {
        false
    }

    /// The live session for a stream the host begins with a streaming
    /// model, or `None` when it goes to [`Engine::transcribe`] only, as for
    /// languages the stream cannot take. The job has no samples yet.
    #[cfg(feature = "live")]
    fn live(&self, _job: &Job<'_>) -> Option<live::Live> {
        None
    }
}

/// One recording to transcribe.
pub struct Job<'a> {
    pub api_key: &'a str,
    pub model: &'static Model,
    /// 16 kHz mono samples, never empty, except for [`Engine::live`].
    pub samples: &'a [f32],
    pub options: &'a TranscriptionOptions,
    /// The plugin's other settings, by name.
    pub settings: &'a Map<String, Value>,
    /// When the answer has to be there.
    pub deadline: Instant,
}

impl Job<'_> {
    /// The time left for the next request, or a timeout once the recording's
    /// time is up, so that a part after the last one gets no time of its own.
    pub fn time_left(&self) -> Result<Duration, Error> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Error::new(
                ErrorKind::Timeout,
                "The transcription took too long.",
            ));
        }
        Ok(left)
    }

    /// The spoken language, or `None` to let the service detect it.
    pub fn language(&self) -> Option<&str> {
        spoken(self.options.language.as_deref())
    }

    /// The spoken language and the language hints, in the user's order and
    /// each once, as the macOS plugins send them to services that take
    /// several.
    pub fn languages(&self) -> Vec<&str> {
        let mut languages: Vec<&str> = Vec::new();
        let candidates = std::iter::once(self.options.language.as_deref())
            .chain(self.options.language_hints.iter().map(|l| Some(l.as_str())));
        for language in candidates.filter_map(spoken) {
            if !languages.iter().any(|l| l.eq_ignore_ascii_case(language)) {
                languages.push(language);
            }
        }
        languages
    }

    /// The dictionary terms in the host's prompt, see [`dictionary_terms`].
    pub fn terms(&self) -> Vec<&str> {
        dictionary_terms(self.options.prompt.as_deref())
    }

    /// A text setting or the value of a choice, trimmed, or `None` when it
    /// is missing or blank.
    pub fn setting(&self, name: &str) -> Option<&str> {
        self.settings
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// A switch, or `default` while the user has not flipped it.
    pub fn switch(&self, name: &str, default: bool) -> bool {
        self.settings
            .get(name)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }
}

/// A language code without blanks and the `auto` sentinel.
fn spoken(language: Option<&str>) -> Option<&str> {
    language
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("auto"))
}

/// The terms of the host's prompt: the words of the user's dictionary that
/// help the service spell names, joined by commas. Each term comes once, the
/// first spelling wins, as the Windows app reads the prompt.
pub fn dictionary_terms(prompt: Option<&str>) -> Vec<&str> {
    let mut terms: Vec<&str> = Vec::new();
    for term in prompt.unwrap_or_default().split(',').map(str::trim) {
        if !term.is_empty()
            && !terms
                .iter()
                .any(|t| t.to_lowercase() == term.to_lowercase())
        {
            terms.push(term);
        }
    }
    terms
}

/// The length of `samples` samples of the protocol's audio.
pub fn audio_length(samples: usize) -> Duration {
    Duration::from_millis(samples as u64 * 1000 / u64::from(SAMPLE_RATE))
}

type RpcError = (i64, String, Option<&'static str>, Option<String>);
type RpcResult = Result<Value, RpcError>;

/// The plugin's output, shared with the threads of live sessions, which send
/// notifications.
pub type Output = Arc<Mutex<Box<dyn Write + Send>>>;

/// The plugin process: the engine and what the host told it.
pub struct Plugin<E> {
    engine: E,
    api_key: Option<String>,
    model: &'static Model,
    settings: Map<String, Value>,
    /// The request ID, language and prompt of the open request, and its audio.
    pending: Option<Pending>,
    /// The service's language models, with the same key.
    language_models: Option<Box<dyn tw_cloud_llm::Part>>,
    /// Where live sessions send their notifications.
    #[cfg_attr(not(feature = "live"), allow(dead_code))]
    output: Option<Output>,
}

struct Pending {
    request_id: Value,
    options: TranscriptionOptions,
    /// All of the audio, also of a live session, so that the batch API can
    /// take over at the end.
    samples: Vec<f32>,
    #[cfg(feature = "live")]
    live: Option<live::LiveSession>,
    /// What the request began with, and so its live session.
    #[cfg(feature = "live")]
    begun_with: Configuration,
}

/// What a live session's text depends on besides the request: the key, the
/// model and the plugin's other settings, such as a region.
#[cfg(feature = "live")]
#[derive(PartialEq)]
struct Configuration {
    api_key: Option<String>,
    model: &'static str,
    settings: Map<String, Value>,
}

impl<E: Engine> Plugin<E> {
    pub fn new(engine: E) -> Self {
        let model = engine.models()[0];
        Self {
            engine,
            api_key: None,
            model,
            settings: Map::new(),
            pending: None,
            language_models: None,
            output: None,
        }
    }

    /// A plugin that also offers the service's language models to
    /// workflows, such as `tw_cloud_llm::LanguageModels`.
    pub fn with_language_models(engine: E, models: impl tw_cloud_llm::Part + 'static) -> Self {
        Self {
            language_models: Some(Box::new(models)),
            ..Self::new(engine)
        }
    }

    pub fn engine(&self) -> &E {
        &self.engine
    }

    /// The model the next transcription uses.
    pub fn model(&self) -> &'static Model {
        self.model
    }

    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }

    /// Answers a request: a workflow's text through the language models,
    /// with the service's own reason in a failure, or any other request.
    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, Value> {
        if method == LLM_PROCESS
            && let Some(models) = &self.language_models
        {
            return models.answer(params);
        }
        self.handle(method, params).map_err(error_member)
    }

    fn handle(&mut self, method: &str, params: &Value) -> RpcResult {
        match method {
            "initialize" => {
                if params["protocolVersion"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
                    return Err(rpc_error(-32000, "unsupported protocol version"));
                }
                if let Some(models) = &mut self.language_models {
                    models.initialize(params);
                }
                Ok(self.info())
            }
            SETTINGS_UPDATE => {
                let settings: PluginSettings = serde_json::from_value(params.clone())
                    .map_err(|e| rpc_error(-32602, &format!("invalid settings: {e}")))?;
                self.api_key = settings.secret(API_KEY).map(str::to_owned);
                let selected = settings.values.get(SELECTED_MODEL).and_then(Value::as_str);
                if let Some(model) = selected.and_then(|id| self.engine.model(id)) {
                    self.model = model;
                }
                let mut answer = json!({"configured": self.api_key.is_some()});
                if let Some(models) = &mut self.language_models {
                    models.configure(&settings);
                    answer["llmProviders"] = json!([models.provider()]);
                }
                let before = std::mem::replace(&mut self.settings, settings.values);
                #[cfg(feature = "live")]
                self.drop_outdated_live();
                // Whether a model streams can depend on the settings.
                if self.lists_models_on_update(&before) {
                    answer["models"] = self.listed_models();
                }
                Ok(answer)
            }
            // Cloud models are always there.
            "models.download" => Ok(json!({"installed": true})),
            "transcription.loadModel" => {
                if let Some(id) = params["modelId"].as_str() {
                    self.model = self
                        .engine
                        .model(id)
                        .ok_or_else(|| rpc_error(-32001, &format!("unknown model {id}")))?;
                }
                #[cfg(feature = "live")]
                self.drop_outdated_live();
                if self.api_key.is_none() {
                    return Err(not_configured());
                }
                Ok(json!({"loadMs": 0}))
            }
            "transcription.begin" => {
                let options = serde_json::from_value(params.clone())
                    .map_err(|e| rpc_error(-32602, &format!("invalid request: {e}")))?;
                // A new request drops the open one, with its live session.
                self.pending = None;
                let request_id = params["requestId"].clone();
                #[cfg(feature = "live")]
                let live = self.open_live(&options, &request_id);
                self.pending = Some(Pending {
                    request_id,
                    options,
                    samples: Vec::new(),
                    #[cfg(feature = "live")]
                    live,
                    #[cfg(feature = "live")]
                    begun_with: self.configuration(),
                });
                Ok(json!({}))
            }
            tw_plugin_protocol::TRANSCRIPTION_CANCEL => {
                // Dropping a live session closes its connection.
                self.pending = None;
                Ok(json!({}))
            }
            "transcription.end" => {
                let pending = self
                    .pending
                    .take()
                    .ok_or_else(|| rpc_error(-32003, "no open request"))?;
                self.transcribe(pending)
            }
            "shutdown" => Ok(json!({})),
            other => Err(rpc_error(-32601, &format!("unknown method {other}"))),
        }
    }

    /// The models as `initialize` lists them, with what each does with the
    /// spoken languages and whether it streams now.
    fn listed_models(&self) -> Value {
        let listed: Vec<Value> = self
            .engine
            .models()
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let mut model = json!({
                    "id": m.id, "name": m.name, "recommended": i == 0,
                    "supportsTranslation": m.translates,
                    // A cloud model needs no download.
                    "sizeBytes": 0, "installed": true
                });
                if m.language_hints {
                    model["acceptsLanguageHints"] = json!(true);
                }
                if let Some(languages) = m.languages {
                    model["supportedLanguages"] = json!(languages);
                }
                if self.streams(m) {
                    model["streaming"] = json!(true);
                }
                model
            })
            .collect();
        Value::Array(listed)
    }

    #[cfg(feature = "live")]
    fn streams(&self, model: &'static Model) -> bool {
        self.engine.streams(model, &self.settings)
    }

    #[cfg(not(feature = "live"))]
    fn streams(&self, _model: &'static Model) -> bool {
        false
    }

    /// Whether the answer to `settings.update` lists the models again: for
    /// an engine with streaming models, whose settings can switch streaming
    /// on or off, when a model streams by default, with the settings
    /// `before` the update or with the new ones. Other engines keep the list
    /// of `initialize`.
    #[cfg(feature = "live")]
    fn lists_models_on_update(&self, before: &Map<String, Value>) -> bool {
        let defaults = Map::new();
        self.engine.models().into_iter().any(|m| {
            [&defaults, before, &self.settings]
                .into_iter()
                .any(|settings| self.engine.streams(m, settings))
        })
    }

    #[cfg(not(feature = "live"))]
    fn lists_models_on_update(&self, _before: &Map<String, Value>) -> bool {
        false
    }

    /// The answer to `initialize`: the models, and what each does with the
    /// spoken languages.
    fn info(&self) -> Value {
        let models = self.engine.models();
        let mut info = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "pluginId": self.engine.plugin_id(),
            "capabilities": ["transcription", CAPABILITY_SETTINGS],
            "supportedLanguages": self.engine.languages(),
            "supportsTranslation": models.iter().any(|m| m.translates),
            "models": self.listed_models()
        });
        if let Some(language_models) = &self.language_models {
            info["capabilities"] = json!(["transcription", CAPABILITY_LLM, CAPABILITY_SETTINGS]);
            info["llmProviders"] = json!([language_models.provider()]);
        }
        let request_time = self.engine.request_time();
        if request_time > REQUEST_TIME {
            let host = (request_time + HOST_MARGIN).as_secs_f64().ceil() as u64;
            info["transcriptionTimeout"] = json!({"baseSeconds": host});
        }
        info
    }

    #[cfg_attr(not(feature = "live"), allow(unused_mut))]
    fn transcribe(&self, mut pending: Pending) -> RpcResult {
        let started = Instant::now();
        let api_key = self.api_key.as_deref().ok_or_else(not_configured)?;
        let audio = audio_length(pending.samples.len());
        let options = &pending.options;
        if pending.samples.is_empty() {
            return Err(self.failure(Error::new(ErrorKind::InvalidRequest, "No audio captured.")));
        }
        // Asked again, so that a model the service has retired since it was
        // chosen gives way to its successor.
        let model = self.engine.model(self.model.id).unwrap_or(self.model);
        if options.translate && !model.translates {
            let message = format!("{} does not translate.", model.name);
            return Err(self.failure(Error::new(ErrorKind::InvalidRequest, message)));
        }
        let job = Job {
            api_key,
            model,
            samples: &pending.samples,
            options,
            settings: &self.settings,
            deadline: started + self.engine.request_time() + audio,
        };
        #[cfg(feature = "live")]
        let transcript = match pending.live.take() {
            Some(session) => self.finish_live(session, &job),
            None => self.engine.transcribe(&job),
        };
        #[cfg(not(feature = "live"))]
        let transcript = self.engine.transcribe(&job);
        let transcript = transcript.map_err(|e| self.failure(e))?;
        Ok(json!({
            "requestId": pending.request_id,
            "text": transcript.text,
            // Whisper-style services name the language, such as OpenAI's
            // "german"; the app reads codes.
            "language": transcript.language.as_deref().map(tw_openai_transcription::language_code),
            "noSpeechProbability": transcript.no_speech_probability(),
            // The host builds subtitles from them; without them a file's
            // subtitles are one block.
            "segments": transcript.timed_segments(),
            "audioMs": audio.as_millis() as u64,
            "decodeMs": started.elapsed().as_millis() as u64
        }))
    }

    /// The service's error as a JSON-RPC error. The details go to the log;
    /// they never hold the key.
    fn failure(&self, error: Error) -> RpcError {
        eprintln!("{}: {error}", self.engine.name());
        let detail = service_detail(&error);
        (
            TRANSCRIPTION_FAILED,
            error.message,
            Some(error.kind.name()),
            detail,
        )
    }

    /// Takes the audio of the open request.
    fn audio(&mut self, samples: Vec<f32>) {
        if let Some(pending) = self.pending.as_mut() {
            #[cfg(feature = "live")]
            if let Some(session) = pending.live.as_mut() {
                session.send_audio(samples.clone());
            }
            pending.samples.extend(samples);
        }
    }

    /// The open request has a live session whose server took its settings.
    #[cfg(feature = "live")]
    fn live_ready(&self) -> bool {
        self.pending
            .as_ref()
            .and_then(|p| p.live.as_ref())
            .is_some_and(live::LiveSession::is_ready)
    }

    /// Starts the live session of a stream the host begins with a
    /// streaming model, unless the engine leaves the dictation to the batch
    /// API. Requests without `live`, such as files, dictations without the
    /// live preview and the host's second try after a stream broke off,
    /// open none: their audio comes all at once.
    #[cfg(feature = "live")]
    fn open_live(
        &self,
        options: &TranscriptionOptions,
        request_id: &Value,
    ) -> Option<live::LiveSession> {
        if !options.live {
            return None;
        }
        let api_key = self.api_key.as_deref()?;
        let model = self.engine.model(self.model.id).unwrap_or(self.model);
        // The streams transcribe; a translation goes to the batch API.
        if options.translate || !self.engine.streams(model, &self.settings) {
            return None;
        }
        let job = Job {
            api_key,
            model,
            samples: &[],
            options,
            settings: &self.settings,
            deadline: Instant::now() + live::session::OPEN_TIME,
        };
        let session = self.engine.live(&job)?;
        let output = self
            .output
            .clone()
            .unwrap_or_else(|| Arc::new(Mutex::new(Box::new(io::sink()))));
        let partial_output = Arc::clone(&output);
        let partial_id = request_id.clone();
        let on_partial = Box::new(move |text: &str| {
            let params = json!({"requestId": partial_id, "text": text});
            notify(
                &partial_output,
                tw_plugin_protocol::TRANSCRIPTION_PARTIAL,
                params,
            );
        });
        let interrupted_id = request_id.clone();
        let name = self.engine.name();
        let on_interrupted = Box::new(move |error: &live::LiveError| {
            let message = error.message();
            eprintln!("{name}: the live session broke off: {message}");
            let params = json!({"requestId": interrupted_id, "message": message});
            notify(
                &output,
                tw_plugin_protocol::TRANSCRIPTION_INTERRUPTED,
                params,
            );
        });
        Some(live::LiveSession::start(
            session,
            on_partial,
            on_interrupted,
        ))
    }

    #[cfg(feature = "live")]
    fn configuration(&self) -> Configuration {
        Configuration {
            api_key: self.api_key.clone(),
            model: self.model.id,
            settings: self.settings.clone(),
        }
    }

    /// Drops the open request's live session once the key, the model or
    /// the settings it began with change, as when the user picks another
    /// region while speaking: the stream would write the final text with
    /// the old ones. No more audio goes to it, and at the end the batch API
    /// takes the whole recording with the new ones.
    #[cfg(feature = "live")]
    fn drop_outdated_live(&mut self) {
        let name = self.engine.name();
        let now = self.configuration();
        if let Some(pending) = self.pending.as_mut()
            && pending.live.is_some()
            && pending.begun_with != now
        {
            eprintln!(
                "{name}: the settings changed during the live session; the recording goes to the batch API"
            );
            pending.live = None;
        }
    }

    /// The final text of a dictation with a live session: from the stream,
    /// or from the batch API where the stream cannot give it, as when it
    /// never opened, broke off or has much of the audio still to send.
    #[cfg(feature = "live")]
    fn finish_live(
        &self,
        mut session: live::LiveSession,
        job: &Job<'_>,
    ) -> Result<Transcript, Error> {
        let name = self.engine.name();
        if !session.can_finish() {
            drop(session);
            return self.engine.transcribe(job);
        }
        let due = session.commit();
        match session.final_from() {
            live::Final::Stream => match session.transcript(due) {
                Ok(transcript) if !transcript.text.trim().is_empty() => Ok(transcript),
                // A stream that ends without any text may have missed the
                // speech, as macOS assumes: the recording goes to the API.
                Ok(_) => {
                    eprintln!("{name}: the live session ended without text");
                    drop(session);
                    self.engine.transcribe(job)
                }
                Err(error) => {
                    eprintln!(
                        "{name}: the live session did not finish: {}",
                        error.message()
                    );
                    drop(session);
                    self.engine.transcribe(job)
                }
            },
            live::Final::Batch => match self.engine.transcribe(job) {
                Ok(transcript) => Ok(transcript),
                Err(error) => match session.transcript(due) {
                    Ok(transcript) if !transcript.text.is_empty() => {
                        eprintln!("{name}: {error}; the text comes from the live session");
                        Ok(transcript)
                    }
                    _ => Err(error),
                },
            },
        }
    }
}

/// Sends a notification to the host.
#[cfg(feature = "live")]
fn notify(output: &Output, method: &str, params: Value) {
    let notification = json!({"jsonrpc": "2.0", "method": method, "params": params});
    let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = write_frame(&mut *output, &Frame::Json(notification));
}

/// The service's own words in an answer with an error status, which the
/// host shows after its explanation: the message of "API error 400: …".
fn service_detail(error: &Error) -> Option<String> {
    let status = error.status?;
    if !matches!(error.kind, ErrorKind::InvalidRequest | ErrorKind::Server) {
        return None;
    }
    error
        .message
        .strip_prefix(&format!("API error {status}: "))
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
}

fn rpc_error(code: i64, message: &str) -> RpcError {
    (code, message.to_owned(), None, None)
}

fn not_configured() -> RpcError {
    (
        TRANSCRIPTION_FAILED,
        "An API key is required for transcription.".into(),
        Some(error_kind::NOT_CONFIGURED),
        None,
    )
}

/// The JSON-RPC `error` member.
fn error_member((code, message, kind, detail): RpcError) -> Value {
    let mut error = json!({"code": code, "message": message});
    if let Some(kind) = kind {
        error["data"] = json!(ErrorData {
            kind: kind.into(),
            detail,
        });
    }
    error
}

fn reply(id: Value, result: Result<Value, Value>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
}

/// Answers the host's requests until it closes the stream or asks for
/// `shutdown`.
pub fn serve<E: Engine>(
    input: &mut impl io::Read,
    output: Output,
    plugin: &mut Plugin<E>,
) -> io::Result<()> {
    plugin.output = Some(Arc::clone(&output));
    while let Some(frame) = read_frame(input)? {
        let message = match frame {
            Frame::Pcm(samples) => {
                plugin.audio(samples);
                continue;
            }
            Frame::Json(message) => message,
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = plugin.answer(&method, &params);
        let mut out = output.lock().unwrap_or_else(PoisonError::into_inner);
        write_frame(&mut *out, &Frame::Json(reply(id, result)))?;
        drop(out);
        if method == "shutdown" {
            break;
        }
    }
    Ok(())
}

/// The plugin's `main`: serves the host over stdin and stdout.
pub fn run(engine: impl Engine) -> io::Result<()> {
    run_plugin(Plugin::new(engine))
}

/// The `main` of a plugin built with [`Plugin::with_language_models`].
pub fn run_plugin<E: Engine>(mut plugin: Plugin<E>) -> io::Result<()> {
    let output: Output = Arc::new(Mutex::new(Box::new(io::stdout())));
    serve(&mut io::stdin().lock(), output, &mut plugin)
}

/// Helpers for the plugins' tests: a local stand-in for the service and a
/// dictation through the plugin's own loop.
pub mod testing {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex, PoisonError, mpsc};

    use serde_json::{Value, json};
    use tw_plugin_protocol::{Frame, PROTOCOL_VERSION, SETTINGS_UPDATE, read_frame, write_frame};

    use super::{Engine, Output, Plugin, serve};

    /// What the plugin's loop and its live sessions write.
    #[derive(Clone)]
    pub struct Written {
        bytes: Arc<Mutex<Vec<u8>>>,
        /// The output that writes them, whose lock each writer holds for a
        /// whole frame.
        output: Output,
    }

    /// The bytes behind a [`Written`].
    struct Bytes(Arc<Mutex<Vec<u8>>>);

    impl Write for Bytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Default for Written {
        fn default() -> Self {
            let bytes = Arc::new(Mutex::new(Vec::new()));
            let output: Output = Arc::new(Mutex::new(Box::new(Bytes(Arc::clone(&bytes)))));
            Self { bytes, output }
        }
    }

    impl Written {
        pub fn output(&self) -> Output {
            Arc::clone(&self.output)
        }

        /// The messages written so far: replies and notifications.
        pub fn messages(&self) -> Vec<Value> {
            // Under the output's lock, so that the copy ends with a whole
            // frame, also while a live session writes a notification.
            let written = {
                let _frame = self.output.lock().unwrap_or_else(PoisonError::into_inner);
                self.bytes.lock().unwrap().clone()
            };
            let mut reader = written.as_slice();
            let mut messages = Vec::new();
            while let Some(Frame::Json(message)) = read_frame(&mut reader).unwrap() {
                messages.push(message);
            }
            messages
        }

        /// The replies written so far, without the notifications.
        pub fn replies(&self) -> Vec<Value> {
            let mut messages = self.messages();
            messages.retain(|m| m.get("id").is_some());
            messages
        }
    }

    /// What the stand-in received: the request line and headers, and the body.
    pub struct Received {
        pub head: String,
        pub body: Vec<u8>,
    }

    impl Received {
        /// A header's value; names compare without case.
        pub fn header(&self, name: &str) -> Option<&str> {
            self.head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        }

        pub fn text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }

    /// A local server that answers each request with the next of `answers`
    /// (status line and JSON body) and reports what it got. Returns its
    /// address, such as `http://127.0.0.1:4711`.
    pub fn fake_service(
        answers: Vec<(&'static str, String)>,
    ) -> (String, mpsc::Receiver<Received>) {
        fake_service_with(|_| answers)
    }

    /// [`fake_service`] with answers that may name the server's own address,
    /// such as a link to an upload.
    pub fn fake_service_with(
        answers: impl FnOnce(&str) -> Vec<(&'static str, String)>,
    ) -> (String, mpsc::Receiver<Received>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let answers = answers(&url);
        let (sent, received) = mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream);
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    head.push_str(&line);
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                let length: usize = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                let mut content = vec![0; length];
                reader.read_exact(&mut content).unwrap();
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                reader.get_mut().write_all(answer.as_bytes()).unwrap();
                let _ = sent.send(Received {
                    head,
                    body: content,
                });
            }
        });
        (url, received)
    }

    pub fn initialize<E: Engine>(plugin: &mut Plugin<E>) -> Value {
        plugin
            .handle("initialize", &json!({"protocolVersion": PROTOCOL_VERSION}))
            .unwrap()
    }

    pub fn configure<E: Engine>(plugin: &mut Plugin<E>, settings: Value) -> Value {
        plugin.handle(SETTINGS_UPDATE, &settings).unwrap()
    }

    /// Sends `requests` (method and params) through the plugin's own loop,
    /// as the host would, and returns the replies.
    pub fn exchange<E: Engine>(plugin: &mut Plugin<E>, requests: &[(&str, Value)]) -> Vec<Value> {
        let mut input = Vec::new();
        for (id, (method, params)) in requests.iter().enumerate() {
            let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            write_frame(&mut input, &Frame::Json(message)).unwrap();
        }
        let written = Written::default();
        serve(&mut input.as_slice(), written.output(), plugin).unwrap();
        written.replies()
    }

    /// Runs one dictation of `samples` with the params of
    /// `transcription.begin` through the plugin's own loop, as the host
    /// would, and returns the reply to `transcription.end`.
    pub fn dictate<E: Engine>(plugin: &mut Plugin<E>, begin: Value, samples: &[f32]) -> Value {
        let mut input = Vec::new();
        let request = |id: u64, method: &str, params: Value| {
            Frame::Json(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        };
        write_frame(&mut input, &request(1, "transcription.begin", begin)).unwrap();
        for chunk in samples.chunks(1600) {
            write_frame(&mut input, &Frame::Pcm(chunk.to_vec())).unwrap();
        }
        let end = request(2, "transcription.end", json!({"requestId": "dictation"}));
        write_frame(&mut input, &end).unwrap();
        let written = Written::default();
        serve(&mut input.as_slice(), written.output(), plugin).unwrap();
        let replies = written.replies();
        match replies.into_iter().find(|r| r["id"] == 2) {
            Some(reply) => reply,
            None => panic!("no reply to transcription.end"),
        }
    }

    #[cfg(feature = "live")]
    pub use live::*;

    /// Helpers for live sessions: a local stand-in for a service's
    /// WebSocket and a dictation that streams.
    #[cfg(feature = "live")]
    mod live {
        use std::net::{TcpListener, TcpStream};
        use std::thread::JoinHandle;
        use std::time::{Duration, Instant};

        use serde_json::{Value, json};
        use tungstenite::handshake::server::{Request, Response};

        use super::Written;
        use crate::{Engine, Plugin};

        /// The server's side of a live connection.
        pub type ServerSocket = tungstenite::WebSocket<TcpStream>;

        /// The upgrade request a stand-in got: its path with the query, and
        /// its headers.
        pub struct Upgrade {
            pub uri: String,
            pub headers: Vec<(String, String)>,
        }

        impl Upgrade {
            /// A header's value; names compare without case.
            pub fn header(&self, name: &str) -> Option<&str> {
                self.headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name))
                    .map(|(_, value)| value.as_str())
            }

            /// The values of a query parameter, decoded, in their order.
            pub fn query(&self, name: &str) -> Vec<String> {
                let query = self.uri.split_once('?').map_or("", |(_, q)| q);
                query
                    .split('&')
                    .filter_map(|pair| pair.split_once('='))
                    .filter(|(key, _)| *key == name)
                    .map(|(_, value)| percent_decoded(value))
                    .collect()
            }
        }

        fn percent_decoded(value: &str) -> String {
            let bytes = value.as_bytes();
            let mut decoded = Vec::with_capacity(bytes.len());
            let mut i = 0;
            while i < bytes.len() {
                match bytes[i] {
                    b'%' if i + 2 < bytes.len() => {
                        let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                        match u8::from_str_radix(hex, 16) {
                            Ok(byte) => {
                                decoded.push(byte);
                                i += 3;
                                continue;
                            }
                            Err(_) => decoded.push(b'%'),
                        }
                    }
                    b'+' => decoded.push(b' '),
                    byte => decoded.push(byte),
                }
                i += 1;
            }
            String::from_utf8_lossy(&decoded).into_owned()
        }

        /// A local WebSocket server for one connection, which `serve`
        /// answers. Returns its address, such as `ws://127.0.0.1:4711`, and
        /// the thread with what `serve` returns.
        // tungstenite's handshake callback returns its error response.
        #[allow(clippy::result_large_err)]
        pub fn fake_live_service<T: Send + 'static>(
            serve: impl FnOnce(Upgrade, &mut ServerSocket) -> T + Send + 'static,
        ) -> (String, JoinHandle<T>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let thread = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                let mut upgrade = None;
                let mut socket =
                    tungstenite::accept_hdr(stream, |request: &Request, response: Response| {
                        upgrade = Some(Upgrade {
                            uri: request.uri().to_string(),
                            headers: request
                                .headers()
                                .iter()
                                .map(|(k, v)| {
                                    (k.to_string(), v.to_str().unwrap_or_default().to_owned())
                                })
                                .collect(),
                        });
                        Ok(response)
                    })
                    .unwrap();
                serve(upgrade.unwrap(), &mut socket)
            });
            (url, thread)
        }

        /// Begins a stream with the params of `transcription.begin` and
        /// `"live": true`, as the host does, and waits until its live
        /// session is ready, for five seconds at most. Returns what the
        /// plugin writes from then on.
        pub fn begin_stream<E: Engine>(plugin: &mut Plugin<E>, begin: &Value) -> Written {
            let written = Written::default();
            plugin.output = Some(written.output());
            let mut begin = begin.clone();
            begin["live"] = json!(true);
            let begun = plugin.answer("transcription.begin", &begin);
            assert!(begun.is_ok(), "{begun:?}");
            let waited = Instant::now();
            while !plugin.live_ready() && waited.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(10));
            }
            written
        }

        /// Answers one request, as the plugin's loop does.
        pub fn request<E: Engine>(
            plugin: &mut Plugin<E>,
            method: &str,
            params: &Value,
        ) -> Result<Value, Value> {
            plugin.answer(method, params)
        }

        /// A dictation that streams: begins it, waits until its live session
        /// is ready, hands over `samples` in pieces of 100 ms with `between`
        /// after each, and ends it. Returns the reply to `transcription.end`
        /// and the notifications on the way.
        pub fn stream<E: Engine>(
            plugin: &mut Plugin<E>,
            begin: Value,
            samples: &[f32],
            between: Duration,
        ) -> (Value, Vec<Value>) {
            let written = begin_stream(plugin, &begin);
            for piece in samples.chunks(1600) {
                plugin.audio(piece.to_vec());
                std::thread::sleep(between);
            }
            let request_id = &begin["requestId"];
            let ended = plugin.answer("transcription.end", &json!({"requestId": request_id}));
            let reply = match ended {
                Ok(result) => json!({"result": result}),
                Err(error) => json!({"error": error}),
            };
            let notifications = written
                .messages()
                .into_iter()
                .filter(|m| m.get("id").is_none())
                .collect();
            (reply, notifications)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{configure, dictate, initialize};
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    static FAST: Model = Model::new("fast", "Fast");
    static WIDE: Model = Model::new("wide", "Wide")
        .translating()
        .with_language_hints()
        .with_languages(&["de", "de-CH", "en"]);

    /// What the engine got for one job.
    struct Seen {
        key: String,
        model: &'static str,
        samples: usize,
        languages: Vec<String>,
        terms: Vec<String>,
        context: Option<String>,
        clean: bool,
        time_left: Duration,
    }

    /// An engine that answers from a list and remembers each job.
    #[derive(Default)]
    struct Fake {
        answers: Mutex<Vec<Result<Transcript, Error>>>,
        jobs: Mutex<Vec<Seen>>,
        /// The service has retired Fast for Wide.
        fast_retired: AtomicBool,
        /// Needs more time than the host gives a plugin by default.
        slow: bool,
    }

    impl Engine for Fake {
        fn plugin_id(&self) -> &'static str {
            "com.typewhisper.fake"
        }
        fn name(&self) -> &'static str {
            "Fake"
        }
        fn models(&self) -> Vec<&'static Model> {
            vec![&FAST, &WIDE]
        }
        fn model(&self, id: &str) -> Option<&'static Model> {
            // A retired model stands for its successor.
            match id {
                "old" => Some(&WIDE),
                "fast" if self.fast_retired.load(Ordering::Relaxed) => Some(&WIDE),
                _ => self.models().into_iter().find(|m| m.id == id),
            }
        }
        fn languages(&self) -> &'static [&'static str] {
            &["de", "en"]
        }
        fn request_time(&self) -> Duration {
            if self.slow {
                Duration::from_secs(75)
            } else {
                REQUEST_TIME
            }
        }
        fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
            self.jobs.lock().unwrap().push(Seen {
                key: job.api_key.to_owned(),
                model: job.model.id,
                samples: job.samples.len(),
                languages: job.languages().iter().map(|l| l.to_string()).collect(),
                terms: job.terms().iter().map(|t| t.to_string()).collect(),
                context: job.setting("context").map(str::to_owned),
                clean: job.switch("clean", true),
                time_left: job.time_left().unwrap(),
            });
            assert!(job.time_left().unwrap() > Duration::from_secs(20));
            self.answers.lock().unwrap().remove(0)
        }
    }

    fn said(text: &str) -> Result<Transcript, Error> {
        Ok(Transcript {
            text: text.into(),
            language: Some("de".into()),
            segments: vec![Segment {
                no_speech_probability: Some(0.2),
                ..Segment::default()
            }],
            ..Transcript::default()
        })
    }

    #[test]
    fn lists_the_models_and_what_they_do_with_languages() {
        let mut plugin = Plugin::new(Fake::default());
        let info = initialize(&mut plugin);
        assert_eq!(info["pluginId"], "com.typewhisper.fake");
        assert_eq!(info["capabilities"], json!(["transcription", "settings"]));
        assert_eq!(info["supportedLanguages"], json!(["de", "en"]));
        assert_eq!(info["supportsTranslation"], true);
        assert_eq!(info["models"][0]["id"], "fast");
        assert_eq!(info["models"][0]["recommended"], true);
        assert_eq!(info["models"][0]["supportsTranslation"], false);
        assert!(info["models"][0].get("acceptsLanguageHints").is_none());
        assert!(info["models"][0].get("supportedLanguages").is_none());
        assert_eq!(info["models"][1]["recommended"], false);
        assert_eq!(info["models"][1]["acceptsLanguageHints"], true);
        assert_eq!(info["models"][1]["installed"], true);
        let languages = tw_plugin_protocol::SpokenLanguages::from_json(&info);
        let wide = languages.for_model(&info["models"][1]);
        assert!(wide.accepts_language_hints && wide.supports_translation);
        let codes = ["de", "de-CH", "en"].map(String::from).to_vec();
        assert_eq!(wide.supported_languages, Some(codes));

        let error = plugin
            .handle("initialize", &json!({"protocolVersion": 99}))
            .unwrap_err();
        assert_eq!(error.0, -32000);
    }

    #[test]
    fn takes_the_key_the_model_and_other_settings() {
        let mut plugin = Plugin::new(Fake::default());
        assert_eq!(plugin.model().id, "fast");
        let answer = configure(
            &mut plugin,
            json!({"values": {"selectedModel": "wide", "context": " Notes "}, "secrets": {"api-key": " sk_x "}}),
        );
        assert_eq!(answer, json!({"configured": true}));
        assert_eq!(plugin.api_key(), Some("sk_x"));
        assert_eq!(plugin.model().id, "wide");
        // An unknown model keeps the current one; a retired one maps to its
        // successor; an update without a key removes it.
        configure(&mut plugin, json!({"values": {"selectedModel": "nope"}}));
        assert_eq!(plugin.model().id, "wide");
        configure(&mut plugin, json!({"values": {"selectedModel": "fast"}}));
        let answer = configure(&mut plugin, json!({"values": {"selectedModel": "old"}}));
        assert_eq!(answer, json!({"configured": false}));
        assert_eq!(plugin.model().id, "wide");
        assert_eq!(plugin.api_key(), None);
    }

    #[test]
    fn needs_a_key_and_a_known_model_before_it_loads() {
        let mut plugin = Plugin::new(Fake::default());
        let load = |plugin: &mut Plugin<Fake>, id: &str| {
            plugin.handle("transcription.loadModel", &json!({"modelId": id}))
        };
        assert_eq!(
            load(&mut plugin, "fast").unwrap_err().2,
            Some(error_kind::NOT_CONFIGURED)
        );
        assert_eq!(load(&mut plugin, "slow").unwrap_err().0, -32001);
        configure(&mut plugin, json!({"secrets": {"api-key": "k"}}));
        load(&mut plugin, "wide").unwrap();
        assert_eq!(plugin.model().id, "wide");
    }

    #[test]
    fn hands_the_recording_and_the_options_to_the_engine() {
        let fake = Fake::default();
        fake.answers.lock().unwrap().push(said("Hallo Welt."));
        let mut plugin = Plugin::new(fake);
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "wide", "context": " Notes ", "clean": false},
                   "secrets": {"api-key": "k"}}),
        );
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "languageHints": ["de", "EN", "auto"],
                   "prompt": "TypeWhisper, Groq, typewhisper,  "}),
            &[0.1; 4000],
        );
        let result = &reply["result"];
        assert_eq!(result["requestId"], "dictation");
        assert_eq!(result["text"], "Hallo Welt.");
        assert_eq!(result["language"], "de");
        assert_eq!(result["noSpeechProbability"], 0.2);
        assert_eq!(result["audioMs"], 250);
        let jobs = plugin.engine().jobs.lock().unwrap();
        let seen = &jobs[0];
        assert_eq!(
            (seen.key.as_str(), seen.model, seen.samples),
            ("k", "wide", 4000)
        );
        assert_eq!(seen.languages, ["de", "EN"]);
        assert_eq!(seen.terms, ["TypeWhisper", "Groq"]);
        assert_eq!(seen.context.as_deref(), Some("Notes"));
        assert!(!seen.clean);
    }

    #[test]
    fn hands_the_timed_segments_to_the_host() {
        let segment = |text: &str, start, end| Segment {
            text: text.into(),
            start,
            end,
            no_speech_probability: Some(0.1),
        };
        let fake = Fake::default();
        fake.answers.lock().unwrap().push(Ok(Transcript {
            text: "Hallo Welt. Wie geht's?".into(),
            segments: vec![
                segment(" Hallo Welt.", 0.0, 1.2),
                // Blank, so no subtitle.
                segment(" ", 1.2, 1.5),
                segment(" Wie geht's?", 1.5, 2.75),
            ],
            ..Transcript::default()
        }));
        fake.answers.lock().unwrap().push(said("Hallo."));
        let mut plugin = Plugin::new(fake);
        configure(&mut plugin, json!({"secrets": {"api-key": "k"}}));
        let reply = dictate(&mut plugin, json!({"requestId": "a"}), &[0.1; 48000]);
        let timed = |text: &str, start, end| tw_plugin_protocol::Segment {
            text: text.into(),
            start,
            end,
        };
        assert_eq!(
            tw_plugin_protocol::Segment::list_from(&reply["result"]),
            [
                timed("Hallo Welt.", 0.0, 1.2),
                timed("Wie geht's?", 1.5, 2.75)
            ]
        );

        // A service without times gives none.
        let reply = dictate(&mut plugin, json!({"requestId": "a"}), &[0.1; 16000]);
        assert_eq!(reply["result"]["segments"], json!([]));
    }

    #[test]
    fn reports_failures_by_their_kind_with_the_service_words() {
        let fake = Fake::default();
        let refused = tw_openai_transcription::status_error(
            400,
            r#"{"error":{"message":"Audio file is too short."}}"#,
        );
        fake.answers.lock().unwrap().push(Err(refused));
        let mut plugin = Plugin::new(fake);
        configure(&mut plugin, json!({"secrets": {"api-key": "k"}}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.0; 10]);
        let error = &reply["error"];
        assert_eq!(error["code"], TRANSCRIPTION_FAILED);
        assert_eq!(error["message"], "API error 400: Audio file is too short.");
        assert_eq!(error["data"]["kind"], "invalidRequest");
        assert_eq!(error["data"]["detail"], "Audio file is too short.");

        // A refused key has no detail; the host explains it.
        let unauthorized = tw_openai_transcription::status_error(401, "{}");
        assert_eq!(service_detail(&unauthorized), None);
    }

    #[test]
    fn refuses_what_the_model_cannot_do_before_sending() {
        let mut plugin = Plugin::new(Fake::default());
        let reply = dictate(&mut plugin, json!({"requestId": "a"}), &[0.0; 10]);
        assert_eq!(reply["error"]["data"]["kind"], error_kind::NOT_CONFIGURED);
        configure(&mut plugin, json!({"secrets": {"api-key": "k"}}));
        let reply = dictate(&mut plugin, json!({"requestId": "a"}), &[]);
        assert_eq!(reply["error"]["message"], "No audio captured.");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "a", "translate": true}),
            &[0.0; 10],
        );
        assert_eq!(reply["error"]["message"], "Fast does not translate.");
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert!(plugin.engine().jobs.lock().unwrap().is_empty());
    }

    #[test]
    fn asks_for_the_model_again_before_each_transcription() {
        let fake = Fake::default();
        fake.answers.lock().unwrap().push(said("Hello."));
        let mut plugin = Plugin::new(fake);
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "fast"}, "secrets": {"api-key": "k"}}),
        );
        // The service retires Fast while the plugin runs, and Wide translates.
        plugin.engine().fast_retired.store(true, Ordering::Relaxed);
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "a", "translate": true}),
            &[0.0; 10],
        );
        assert_eq!(reply["result"]["text"], "Hello.");
        assert_eq!(plugin.engine().jobs.lock().unwrap()[0].model, "wide");
    }

    #[test]
    fn asks_the_host_for_the_time_a_slow_service_needs() {
        let mut plugin = Plugin::new(Fake::default());
        let info = initialize(&mut plugin);
        assert!(info.get("transcriptionTimeout").is_none());

        let slow = Fake {
            slow: true,
            ..Fake::default()
        };
        slow.answers.lock().unwrap().push(said("Hallo."));
        let mut plugin = Plugin::new(slow);
        let info = initialize(&mut plugin);
        assert_eq!(info["transcriptionTimeout"], json!({"baseSeconds": 80}));
        configure(&mut plugin, json!({"secrets": {"api-key": "k"}}));
        dictate(&mut plugin, json!({"requestId": "a"}), &[0.0; 16000]);
        // 75 seconds plus the second of audio.
        let left = plugin.engine().jobs.lock().unwrap()[0].time_left;
        assert!(left > Duration::from_secs(70) && left <= Duration::from_secs(76));
    }

    #[test]
    fn gives_no_request_time_after_the_deadline() {
        let options = TranscriptionOptions::default();
        let settings = Map::new();
        let job = |deadline| Job {
            api_key: "k",
            model: &FAST,
            samples: &[0.0],
            options: &options,
            settings: &settings,
            deadline,
        };
        let soon = job(Instant::now() + Duration::from_secs(60));
        assert!(soon.time_left().unwrap() > Duration::from_secs(59));
        let over = job(Instant::now()).time_left().unwrap_err();
        assert_eq!(over.kind, ErrorKind::Timeout);
    }

    #[test]
    fn reports_the_detected_language_as_a_code() {
        let fake = Fake::default();
        for language in [Some("german"), Some("Haitian Creole"), Some("de-CH"), None] {
            fake.answers.lock().unwrap().push(Ok(Transcript {
                text: "Hallo.".into(),
                language: language.map(str::to_owned),
                ..Transcript::default()
            }));
        }
        let mut plugin = Plugin::new(fake);
        configure(&mut plugin, json!({"secrets": {"api-key": "k"}}));
        let mut detected = || {
            let reply = dictate(&mut plugin, json!({"requestId": "a"}), &[0.1; 10]);
            reply["result"]["language"].clone()
        };
        assert_eq!(detected(), "de");
        assert_eq!(detected(), "ht");
        assert_eq!(detected(), "de-CH");
        assert_eq!(detected(), Value::Null);
    }

    /// Language models that echo the request.
    #[derive(Clone)]
    struct Echo;

    impl tw_cloud_llm::Service for Echo {
        fn plugin_id(&self) -> &'static str {
            "com.typewhisper.fake"
        }
        fn provider_id(&self) -> &'static str {
            "Fake"
        }
        fn name(&self) -> &'static str {
            "Fake AI"
        }
        fn models(&self) -> &'static [tw_cloud_llm::Model] {
            &[tw_cloud_llm::Model {
                id: "echo",
                name: "Echo",
            }]
        }
        fn default_model(&self) -> &'static str {
            "echo"
        }
        fn send(&self, request: &tw_cloud_llm::Request<'_>) -> Result<String, tw_cloud_llm::Error> {
            if request.user_text == "fail" {
                return Err(tw_cloud_llm::Error::from_status(401, "{}"));
            }
            Ok(format!(
                "{} {}: {}",
                request.api_key, request.model, request.user_text
            ))
        }
    }

    #[test]
    fn offers_the_language_models_next_to_the_transcription() {
        use super::testing::exchange;
        use tw_plugin_protocol::{LLM_PROCESS, LlmProvider};

        let fake = Fake::default();
        fake.answers.lock().unwrap().push(said("Hallo."));
        let mut plugin =
            Plugin::with_language_models(fake, tw_cloud_llm::LanguageModels::new(Echo));
        let process = |text: &str| {
            (
                LLM_PROCESS,
                json!({"providerId": "Fake", "systemPrompt": "", "userText": text}),
            )
        };
        let replies = exchange(
            &mut plugin,
            &[
                ("initialize", json!({"protocolVersion": PROTOCOL_VERSION})),
                (
                    SETTINGS_UPDATE,
                    json!({"values": {"selectedModel": "wide"}, "secrets": {"api-key": "k"}}),
                ),
                process("hello"),
                process("fail"),
            ],
        );
        let info = &replies[0]["result"];
        assert_eq!(
            info["capabilities"],
            json!(["transcription", "llm", "settings"])
        );
        assert_eq!(info["models"][0]["id"], "fast");
        let providers = LlmProvider::list(info);
        assert_eq!(
            (providers[0].id.as_str(), providers[0].ready),
            ("Fake", false)
        );
        let configured = &replies[1]["result"];
        assert_eq!(configured["configured"], true);
        assert!(LlmProvider::list(configured)[0].ready);
        assert_eq!(replies[2]["result"], json!({"text": "k echo: hello"}));
        assert_eq!(replies[3]["error"]["code"], TRANSCRIPTION_FAILED);
        assert_eq!(replies[3]["error"]["data"]["kind"], "authentication");
        // The transcription goes on as before.
        assert_eq!(plugin.model().id, "wide");
        let reply = dictate(&mut plugin, json!({"requestId": "a"}), &[0.1; 10]);
        assert_eq!(reply["result"]["text"], "Hallo.");

        // Without language models, there are none to list or ask.
        let mut plain = Plugin::new(Fake::default());
        let replies = exchange(
            &mut plain,
            &[
                ("initialize", json!({"protocolVersion": PROTOCOL_VERSION})),
                (SETTINGS_UPDATE, json!({"secrets": {"api-key": "k"}})),
                process("hello"),
            ],
        );
        assert!(replies[0]["result"].get("llmProviders").is_none());
        assert_eq!(replies[1]["result"], json!({"configured": true}));
        assert_eq!(replies[2]["error"]["code"], -32601);
    }

    #[test]
    fn the_messages_written_so_far_end_at_a_whole_frame() {
        use super::testing::Written;

        let written = Written::default();
        let output = written.output();
        let message = json!({"jsonrpc": "2.0", "method": "transcription.partial",
                             "params": {"requestId": "a", "text": "Hallo"}});
        let mut frame = Vec::new();
        write_frame(&mut frame, &Frame::Json(message.clone())).unwrap();
        // A live session's notification, written in pieces under the lock
        // that keeps each frame whole, while the test reads.
        let (begun, wait) = std::sync::mpsc::channel();
        let session = std::thread::spawn(move || {
            let mut output = output.lock().unwrap();
            output.write_all(&frame[..5]).unwrap();
            begun.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(100));
            output.write_all(&frame[5..]).unwrap();
        });
        wait.recv().unwrap();
        assert_eq!(written.messages(), [message]);
        session.join().unwrap();
    }

    #[test]
    fn reads_dictionary_terms_once_each() {
        assert!(dictionary_terms(None).is_empty());
        assert!(dictionary_terms(Some(" , ,")).is_empty());
        assert_eq!(
            dictionary_terms(Some("Ärger, ärger, Groq ,ÄRGER,Llama 4")),
            ["Ärger", "Groq", "Llama 4"]
        );
    }
}

/// How the plugin uses an engine's live sessions, with a stand-in service.
#[cfg(all(test, feature = "live"))]
mod live_tests {
    use super::live::{Final, Live, Message, Protocol, pcm16_bytes};
    use super::testing::{begin_stream, configure, dictate, fake_live_service, initialize, stream};
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static STREAMING: Model = Model::new("streaming", "Streaming");
    static UPLOAD: Model = Model::new("upload", "Upload");

    /// An engine whose first model streams unless the `mode` setting says
    /// `batch`, and whose batch requests answer from the upload.
    struct Streamer {
        url: String,
        final_from: Final,
        /// The samples of each batch request.
        uploads: Mutex<Vec<usize>>,
        /// The live sessions the plugin asked for.
        sessions: AtomicUsize,
        /// Streams only with the mode `live`, not by default.
        opt_in: bool,
        bulk: Bulk,
    }

    impl Streamer {
        fn at(url: String, final_from: Final) -> Self {
            Self {
                url,
                final_from,
                uploads: Mutex::default(),
                sessions: AtomicUsize::new(0),
                opt_in: false,
                bulk: Bulk::Nowhere,
            }
        }
    }

    /// Where a stand-in's session sends a message larger than what the
    /// connection holds, so that the connection takes it only while the
    /// service reads, as on a network that stalls.
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
    enum Bulk {
        #[default]
        Nowhere,
        /// Instead of the first chunk of audio.
        FirstAudio,
        /// Before the end.
        End,
    }

    /// More than the 10 MB a local connection holds at most, and as much
    /// as the stand-in's WebSocket takes in one frame.
    const BULK: usize = 16 << 20;

    impl Engine for Streamer {
        fn plugin_id(&self) -> &'static str {
            "com.typewhisper.streamer"
        }
        fn name(&self) -> &'static str {
            "Streamer"
        }
        fn models(&self) -> Vec<&'static Model> {
            vec![&STREAMING, &UPLOAD]
        }
        fn languages(&self) -> &'static [&'static str] {
            &["de"]
        }
        fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
            self.uploads.lock().unwrap().push(job.samples.len());
            Ok(Transcript {
                text: "Aus dem Upload.".into(),
                ..Transcript::default()
            })
        }
        fn streams(&self, model: &'static Model, settings: &Map<String, Value>) -> bool {
            let streams = match settings.get("mode").and_then(Value::as_str) {
                Some("batch") => false,
                Some("live") => true,
                _ => !self.opt_in,
            };
            model.id == STREAMING.id && streams
        }
        fn live(&self, _job: &Job<'_>) -> Option<Live> {
            self.sessions.fetch_add(1, Ordering::SeqCst);
            Some(Live {
                url: self.url.clone(),
                headers: Vec::new(),
                protocol: Box::new(Lines {
                    bulk: self.bulk,
                    ..Lines::default()
                }),
                final_from: self.final_from,
            })
        }
    }

    /// A service that says `ready`, sends text lines and ends with `done`.
    #[derive(Default)]
    struct Lines {
        ready: bool,
        text: String,
        done: bool,
        bulk: Bulk,
    }

    impl Protocol for Lines {
        fn ready(&self) -> bool {
            self.ready
        }
        fn chunk(&self) -> usize {
            1600
        }
        fn audio(&mut self, samples: &[f32]) -> Message {
            if self.bulk == Bulk::FirstAudio {
                self.bulk = Bulk::Nowhere;
                return Message::Binary(vec![0; BULK].into());
            }
            Message::Binary(pcm16_bytes(samples).into())
        }
        fn rest(&mut self, samples: &[f32]) -> Option<Message> {
            (!samples.is_empty()).then(|| self.audio(samples))
        }
        fn end(&mut self) -> Vec<Message> {
            let end = Message::Text("end".into());
            if self.bulk == Bulk::End {
                return vec![Message::Binary(vec![0; BULK].into()), end];
            }
            vec![end]
        }
        fn heard(&mut self, event: &str) {
            match event {
                "ready" => self.ready = true,
                "done" => self.done = true,
                text => text.clone_into(&mut self.text),
            }
        }
        fn error(&mut self) -> Option<String> {
            None
        }
        fn text(&self) -> String {
            self.text.clone()
        }
        fn is_final(&self) -> bool {
            self.done
        }
    }

    /// A stand-in that answers the end with `text`. Returns the bytes of
    /// audio it got.
    fn service(text: &'static str) -> (String, std::thread::JoinHandle<usize>) {
        deaf_service(text, Duration::ZERO)
    }

    /// [`service`] that reads nothing for `deaf` once it said `ready`.
    fn deaf_service(
        text: &'static str,
        deaf: Duration,
    ) -> (String, std::thread::JoinHandle<usize>) {
        fake_live_service(move |_, socket| {
            socket.send(Message::Text("ready".into())).unwrap();
            std::thread::sleep(deaf);
            let mut audio = 0;
            loop {
                match socket.read() {
                    Ok(Message::Binary(bytes)) => audio += bytes.len(),
                    Ok(Message::Text(end)) if end.as_str() == "end" => break,
                    Ok(_) => {}
                    Err(_) => return audio,
                }
            }
            for line in [text, "done"] {
                let _ = socket.send(Message::Text(line.into()));
            }
            while socket.read().is_ok() {}
            audio
        })
    }

    fn configured(engine: Streamer, values: Value) -> Plugin<Streamer> {
        let mut plugin = Plugin::new(engine);
        configure(
            &mut plugin,
            json!({"values": values, "secrets": {"api-key": "test"}}),
        );
        plugin
    }

    #[test]
    fn lists_the_models_again_when_the_settings_switch_streaming() {
        let engine = Streamer::at("ws://127.0.0.1:9".into(), Final::Stream);
        let mut plugin = Plugin::new(engine);
        let info = initialize(&mut plugin);
        assert_eq!(info["models"][0]["streaming"], true);
        assert!(info["models"][1].get("streaming").is_none());
        let batch = configure(&mut plugin, json!({"values": {"mode": "batch"}}));
        assert!(batch["models"][0].get("streaming").is_none(), "{batch}");
        let live = configure(&mut plugin, json!({"values": {}}));
        assert_eq!(live["models"][0]["streaming"], true, "{live}");
    }

    #[test]
    fn lists_the_models_again_when_a_stream_by_choice_is_switched_off() {
        let engine = Streamer {
            opt_in: true,
            ..Streamer::at("ws://127.0.0.1:9".into(), Final::Stream)
        };
        let mut plugin = Plugin::new(engine);
        let info = initialize(&mut plugin);
        assert!(info["models"][0].get("streaming").is_none(), "{info}");
        let live = configure(&mut plugin, json!({"values": {"mode": "live"}}));
        assert_eq!(live["models"][0]["streaming"], true, "{live}");
        // Neither the defaults nor the new settings stream, but the host
        // still has the model as streaming.
        let off = configure(&mut plugin, json!({"values": {}}));
        assert_eq!(off["models"][0]["id"], "streaming", "{off}");
        assert!(off["models"][0].get("streaming").is_none(), "{off}");
    }

    #[test]
    fn the_stream_gives_the_text_once_it_had_all_the_audio() {
        let (url, server) = service("Aus dem Stream.");
        let mut plugin = configured(Streamer::at(url, Final::Stream), json!({}));
        let begin = json!({"requestId": "dictation-1", "language": "de"});
        let (reply, _) = stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(10));
        assert_eq!(reply["result"]["text"], "Aus dem Stream.", "{reply}");
        assert_eq!(server.join().unwrap(), 16000);
        assert!(plugin.engine().uploads.lock().unwrap().is_empty());
        assert_eq!(plugin.engine().sessions.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_request_the_host_does_not_stream_opens_no_live_session() {
        // A file, a dictation without the live preview, or the host's second
        // try after a stream broke off: `transcription.begin` without `live`.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let mut plugin = configured(Streamer::at(url, Final::Stream), json!({}));
        let file = json!({"requestId": "dictation", "language": "de"});
        let reply = dictate(&mut plugin, file, &[0.1; 8000]);
        assert_eq!(reply["result"]["text"], "Aus dem Upload.", "{reply}");
        let older = json!({"requestId": "dictation", "live": false});
        let reply = dictate(&mut plugin, older, &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "Aus dem Upload.", "{reply}");
        assert_eq!(*plugin.engine().uploads.lock().unwrap(), [8000, 1600]);
        assert_eq!(plugin.engine().sessions.load(Ordering::SeqCst), 0);
        // A session thread would have connected by now.
        std::thread::sleep(Duration::from_millis(200));
        let connected = listener.accept().map(drop).map_err(|e| e.kind());
        assert_eq!(connected, Err(std::io::ErrorKind::WouldBlock));
    }

    #[test]
    fn a_recording_handed_over_at_once_goes_to_the_batch_api() {
        let (url, _server) = service("Aus dem Stream.");
        let mut plugin = configured(Streamer::at(url, Final::Stream), json!({}));
        let begin = json!({"requestId": "dictation-2", "language": "de"});
        let _written = begin_stream(&mut plugin, &begin);
        assert!(plugin.live_ready());
        // Eight seconds at once, as after a model that took long to load,
        // leave more than five to send at three times real time.
        plugin.audio(vec![0.1; 8 * 16_000]);
        let ended = plugin.answer("transcription.end", &json!({"requestId": "dictation-2"}));
        assert_eq!(ended.unwrap()["text"], "Aus dem Upload.");
        assert_eq!(*plugin.engine().uploads.lock().unwrap(), [8 * 16_000]);
    }

    #[test]
    fn the_batch_api_writes_the_final_text_of_a_live_dictation_where_the_engine_says_so() {
        let (url, server) = service("Aus dem Stream.");
        let mut plugin = configured(Streamer::at(url, Final::Batch), json!({}));
        let begin = json!({"requestId": "dictation-3", "language": "de"});
        let (reply, notifications) =
            stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(10));
        assert_eq!(reply["result"]["text"], "Aus dem Upload.", "{reply}");
        assert_eq!(*plugin.engine().uploads.lock().unwrap(), [8000]);
        assert!(
            notifications
                .iter()
                .all(|n| n["method"] != "transcription.interrupted")
        );
        // The session ends with the commit.
        let _ = server.join();
    }

    /// A stream of half a second whose settings change to `update` after
    /// the first quarter. Returns the final text, the batch requests and
    /// the bytes of audio the service got.
    fn changed_while_streaming(update: Value) -> (Value, Vec<usize>, usize) {
        let (url, server) = service("Aus dem Stream.");
        let mut plugin = configured(Streamer::at(url, Final::Stream), json!({"region": "eu"}));
        let begin = json!({"requestId": "dictation-4", "language": "de"});
        let _written = begin_stream(&mut plugin, &begin);
        assert!(plugin.live_ready());
        plugin.audio(vec![0.1; 4000]);
        configure(&mut plugin, update);
        plugin.audio(vec![0.1; 4000]);
        let ended = plugin.answer("transcription.end", &json!({"requestId": "dictation-4"}));
        let text = ended.unwrap()["text"].clone();
        let uploads = plugin.engine().uploads.lock().unwrap().clone();
        drop(plugin);
        (text, uploads, server.join().unwrap())
    }

    #[test]
    fn a_stream_whose_settings_change_leaves_the_text_to_the_batch_api() {
        let with =
            |values: Value, key: &str| json!({"values": values, "secrets": {"api-key": key}});
        for update in [
            // Another region, as for Speechmatics.
            with(json!({"region": "us"}), "test"),
            with(json!({"region": "eu"}), "other"),
            with(json!({"region": "eu", "selectedModel": "upload"}), "test"),
        ] {
            let (text, uploads, heard) = changed_while_streaming(update.clone());
            assert_eq!(text, "Aus dem Upload.", "{update}");
            assert_eq!(uploads, [8000], "{update}");
            // No audio went to the old session after the change.
            assert!(heard <= 8000, "{update}: {heard}");
        }
        // The same settings again keep the stream's text.
        let (text, uploads, heard) = changed_while_streaming(with(json!({"region": "eu"}), "test"));
        assert_eq!(text, "Aus dem Stream.");
        assert!(uploads.is_empty());
        assert_eq!(heard, 16000);
    }

    #[test]
    fn audio_the_connection_has_not_taken_yet_counts_as_unsent() {
        // The service reads nothing for a while, so the connection cannot
        // take the first chunk yet.
        let (url, _server) = deaf_service("Aus dem Stream.", Duration::from_millis(1500));
        let engine = Streamer {
            bulk: Bulk::FirstAudio,
            ..Streamer::at(url, Final::Stream)
        };
        let mut plugin = configured(engine, json!({}));
        let begin = json!({"requestId": "dictation-5", "language": "de"});
        let _written = begin_stream(&mut plugin, &begin);
        assert!(plugin.live_ready());
        // 5.1 seconds at once: the first chunk waits in the WebSocket, so
        // all of them are still to send, more than five.
        plugin.audio(vec![0.1; 81_600]);
        std::thread::sleep(Duration::from_millis(300));
        let ended = plugin.answer("transcription.end", &json!({"requestId": "dictation-5"}));
        assert_eq!(ended.unwrap()["text"], "Aus dem Upload.");
        assert_eq!(*plugin.engine().uploads.lock().unwrap(), [81_600]);
    }

    #[test]
    fn a_final_event_before_the_connection_took_the_end_leaves_the_text_to_the_batch_api() {
        // A service that ends the session on its own, as at its time limit,
        // while the end still waits in the WebSocket.
        let (url, _server) = fake_live_service(|_, socket| {
            socket.send(Message::Text("ready".into())).unwrap();
            std::thread::sleep(Duration::from_millis(500));
            for line in ["Aus dem Stream.", "done"] {
                let _ = socket.send(Message::Text(line.into()));
            }
            // Reading would let the end through before the plugin read the
            // final event.
            std::thread::sleep(Duration::from_secs(1));
            while socket.read().is_ok() {}
        });
        let engine = Streamer {
            bulk: Bulk::End,
            ..Streamer::at(url, Final::Stream)
        };
        let mut plugin = configured(engine, json!({}));
        let begin = json!({"requestId": "dictation-6", "language": "de"});
        let _written = begin_stream(&mut plugin, &begin);
        assert!(plugin.live_ready());
        plugin.audio(vec![0.1; 1600]);
        let ended = plugin.answer("transcription.end", &json!({"requestId": "dictation-6"}));
        assert_eq!(ended.unwrap()["text"], "Aus dem Upload.");
        assert_eq!(*plugin.engine().uploads.lock().unwrap(), [1600]);
    }
}
