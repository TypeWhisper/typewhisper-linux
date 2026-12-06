//! AssemblyAI's speech to text as a TypeWhisper plugin process.
//!
//! As the macOS and Windows plugins do without live text, the plugin sends a
//! recording, dictated or from a file, to AssemblyAI's Sync API, which
//! answers in the same request, or with the Dictation mode to the Dictation
//! API, which also cleans the text up. A recording these APIs do not take
//! (Universal-2, over 20 minutes or with more than 100 dictionary terms), the
//! Async mode and a failed Sync request go to the async API: the plugin
//! uploads the file, starts a job and asks for it once a second. A Sync
//! request may take as long as on Windows and still leaves the async API time
//! of its own, so the plugin asks the host for more time than other cloud
//! plugins get.
//!
//! In the Live mode, the default as on macOS and Windows, dictations with
//! AssemblyAI-STT-3.7 stream to the realtime API while the user speaks, see
//! [`Turns`], and its turns are the final text. Recordings, files and
//! dictations the stream cannot finish go to the Sync API. With dictionary
//! terms beyond what the realtime API takes, the final text comes from the
//! recording with all of them, as on macOS.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};
use tw_cloud_plugin::live::{self, Final, Live, Message, Protocol};
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
use tw_openai_transcription::{self as openai, Method};

const PLUGIN_ID: &str = "com.typewhisper.assemblyai";
const BASE_URL: &str = "https://api.assemblyai.com";
const LIVE_URL: &str = "wss://streaming.assemblyai.com";
const SYNC_URL: &str = "https://sync.assemblyai.com/v1/transcribe";
const DICTATION_URL: &str = "https://dictation.assemblyai.com/v1/transcribe";
/// AssemblyAI's limit for an uploaded file, 2.2 GB.
const MAXIMUM_UPLOAD_BYTES: usize = 2_200_000_000;
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// The time a failed or stalled Sync request leaves for the async API: the
/// upload, the job and its polls. A short recording took 6.4 s that way in a
/// live test.
const ASYNC_RESERVE: Duration = Duration::from_secs(30);
/// The time for a recording's requests besides its length: the 45 s Windows
/// gives a Sync request and the reserve for the async API. The Dictation API's
/// longer timeout fits into it with the length of the recording.
const REQUEST_TIME: Duration = Duration::from_secs(75);
/// The setting with the API the recordings go to.
const MODE: &str = "transcriptionMode";
/// The mode that streams dictations, the default.
const LIVE: &str = "live";
/// The setting with the realtime model of the Live mode.
const LIVE_MODEL: &str = "liveModel";
/// The realtime models: built for voice agents, the text so far grows word
/// by word and rarely changes ($0.45/h, the default); built for captions,
/// cheaper, but revised more often while the user speaks ($0.30/h).
const REALTIME_AGENT: &str = "assemblyai-stt-3-7-realtime-agent";
const REALTIME: &str = "assemblyai-stt-3-7-realtime";
/// The realtime API's limits for dictionary terms.
const LIVE_MAXIMUM_TERMS: usize = 100;
const LIVE_MAXIMUM_TERM_CHARACTERS: usize = 50;
/// 100 ms of audio in each frame of a live session; the realtime API takes
/// frames of 50 ms to 1 s.
const LIVE_CHUNK: usize = cloud::SAMPLE_RATE as usize / 10;
const LIVE_SHORTEST_FRAME: usize = cloud::SAMPLE_RATE as usize / 20;

/// The Sync API's model, which also routes the retired universal-3-5-pro, and
/// the limits of the Sync and Dictation APIs.
const SYNC_MODEL: &str = "universal-3-6-pro";
const SYNC_MAXIMUM_AUDIO: Duration = Duration::from_secs(20 * 60);
const SYNC_MAXIMUM_BYTES: usize = 256 * 1024 * 1024;
const SYNC_MAXIMUM_TERMS: usize = 100;
const SYNC_MAXIMUM_TERM_CHARACTERS: usize = 8_000;

static STT_37: Model = Model::new("assemblyai-stt-3-7", "AssemblyAI-STT-3.7");
static UNIVERSAL_2: Model =
    Model::new("universal-2", "Universal-2").with_languages(UNIVERSAL_2_LANGUAGES);

/// The 32 languages of AssemblyAI-STT-3.7 and of the Sync and Dictation APIs,
/// as the macOS and Windows plugins list them.
const LANGUAGES: &[&str] = &[
    "en", "es", "de", "fr", "it", "pt", "tr", "nl", "sv", "no", "da", "fi", "hi", "vi", "ar", "he",
    "ja", "ur", "zh", "ko", "ca", "gl", "ru", "ro", "et", "fa", "yue", "af", "mr", "zu", "xh",
    "nn",
];

const UNIVERSAL_2_LANGUAGES: &[&str] = &[
    "bg", "ca", "cs", "da", "de", "el", "en", "es", "et", "fi", "fr", "hi", "hr", "hu", "id", "it",
    "ja", "ko", "lt", "lv", "ms", "nl", "no", "pl", "pt", "ro", "ru", "sk", "sl", "sq", "sr", "sv",
    "th", "tr", "uk", "vi", "zh",
];

/// Where a dictation goes when it fits the Sync API's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endpoint {
    /// The verbatim transcript.
    Sync,
    /// The same request, with the text cleaned up by an LLM: filler words
    /// removed, punctuation and capitalization fixed.
    Dictation,
}

impl Endpoint {
    fn name(self) -> &'static str {
        match self {
            Endpoint::Sync => "Sync",
            Endpoint::Dictation => "Dictation",
        }
    }

    /// How long a request may take, the upload at 1 MB/s included, as on
    /// Windows. The Sync server gives up after 30 s; AssemblyAI recommends 90 s
    /// for the Dictation API, which also rewrites the text.
    fn timeout(self, audio: Duration, bytes: usize) -> Duration {
        let answer = match self {
            Endpoint::Sync => Duration::from_secs(45),
            Endpoint::Dictation => (Duration::from_secs(30) + audio).min(Duration::from_secs(90)),
        };
        answer + Duration::from_secs_f64(bytes as f64 / 1_000_000.0)
    }
}

struct AssemblyAi {
    base_url: String,
    sync_url: String,
    dictation_url: String,
    /// Where live sessions go; without one, dictations wait for the
    /// recording, as in the tests of the batch requests.
    live_url: Option<String>,
    poll_interval: Duration,
    request_time: Duration,
    async_reserve: Duration,
}

impl AssemblyAi {
    fn new() -> Self {
        Self {
            base_url: BASE_URL.to_owned(),
            sync_url: SYNC_URL.to_owned(),
            dictation_url: DICTATION_URL.to_owned(),
            live_url: Some(LIVE_URL.to_owned()),
            poll_interval: POLL_INTERVAL,
            request_time: REQUEST_TIME,
            async_reserve: ASYNC_RESERVE,
        }
    }

    /// The address of a live session, as the macOS plugin builds it: the
    /// realtime model, the language when the realtime models take it, and
    /// the dictionary terms they take.
    fn live_url(&self, base: &str, job: &Job<'_>, terms: &[String]) -> String {
        let model = match job.setting(LIVE_MODEL) {
            Some(REALTIME) => REALTIME,
            _ => REALTIME_AGENT,
        };
        let mut url = format!(
            "{base}/v3/ws?sample_rate={}&speech_model={model}",
            cloud::SAMPLE_RATE
        );
        if let Ok(Some(language)) = language(job) {
            url.push_str(&format!(
                "&language_codes={}",
                encoded_json(&json!([language]))
            ));
        }
        if !terms.is_empty() {
            url.push_str(&format!("&keyterms_prompt={}", encoded_json(&json!(terms))));
        }
        url
    }

    /// The Sync or Dictation API's answer.
    fn sync(
        &self,
        job: &Job<'_>,
        endpoint: Endpoint,
        language: Option<&str>,
        terms: &[String],
        wav: &[u8],
    ) -> Result<Transcript, Error> {
        let mut config = Map::new();
        // Word timings cost up to 0.2 s, as on Windows. The Dictation API has
        // none and rejects unknown fields.
        if endpoint == Endpoint::Sync {
            config.insert("timestamps".into(), json!(true));
        }
        if let Some(language) = language {
            config.insert("language_codes".into(), json!([language]));
        }
        if !terms.is_empty() {
            config.insert("keyterms_prompt".into(), json!(terms));
        }
        let config = Value::Object(config).to_string();
        let body = openai::form_named("audio", &[("config", &config)], wav);
        let mut headers = vec![("Authorization", job.api_key)];
        let url = match endpoint {
            Endpoint::Sync => {
                headers.push(("X-AAI-Model", SYNC_MODEL));
                &self.sync_url
            }
            Endpoint::Dictation => &self.dictation_url,
        };
        let audio = cloud::audio_length(job.samples.len());
        let left = job.time_left()?.saturating_sub(self.async_reserve);
        if left.is_zero() {
            return Err(Error::new(
                ErrorKind::Timeout,
                "No time left for the Sync API.",
            ));
        }
        let timeout = endpoint.timeout(audio, wav.len()).min(left);
        let answer = openai::post(url, &headers, &body.content_type, &body.bytes, timeout)?;
        parse_sync(&answer, endpoint, language, audio)
    }

    /// Uploads the file, starts a job and asks for it until it is done.
    fn async_job(
        &self,
        job: &Job<'_>,
        language: Option<&str>,
        terms: &[String],
        wav: &[u8],
    ) -> Result<Transcript, Error> {
        let headers = [("Authorization", job.api_key)];
        let upload = format!("{}/v2/upload", self.base_url);
        let uploaded = parse(&openai::post(
            &upload,
            &headers,
            "application/octet-stream",
            wav,
            job.time_left()?,
        )?)?;
        let audio_url = required(&uploaded, "upload_url")?;
        if !audio_url.starts_with("https://") {
            return Err(invalid_response());
        }
        let body = submit_body(audio_url, job.model, language, terms).to_string();
        let submit = format!("{}/v2/transcript", self.base_url);
        let submitted = parse(&openai::post(
            &submit,
            &headers,
            "application/json",
            body.as_bytes(),
            job.time_left()?,
        )?)?;
        let id = required(&submitted, "id")?;
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(invalid_response());
        }
        let poll = format!("{}/v2/transcript/{id}", self.base_url);
        loop {
            std::thread::sleep(self.poll_interval.min(job.time_left()?));
            let answer = openai::request(Method::Get, &poll, &headers, None, job.time_left()?)?;
            let state = parse(&answer.into_text()?)?;
            match state["status"].as_str() {
                Some("completed") => return parse_completed(&state, language),
                Some("queued" | "processing") => continue,
                Some("error") => {
                    let reason = state["error"].as_str().unwrap_or("no reason given");
                    return Err(Error::new(
                        ErrorKind::InvalidRequest,
                        format!("AssemblyAI could not transcribe the recording: {reason}"),
                    ));
                }
                _ => return Err(invalid_response()),
            }
        }
    }
}

impl Engine for AssemblyAi {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "AssemblyAI"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&STT_37, &UNIVERSAL_2]
    }

    /// Unknown models and the earlier defaults, which AssemblyAI retired on
    /// November 17, 2026, give way to AssemblyAI-STT-3.7, as on macOS and
    /// Windows.
    fn model(&self, id: &str) -> Option<&'static Model> {
        Some(if id == UNIVERSAL_2.id {
            &UNIVERSAL_2
        } else {
            &STT_37
        })
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn request_time(&self) -> Duration {
        self.request_time
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let language = language(job)?;
        let terms = terms(job);
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let audio = cloud::audio_length(job.samples.len());
        if let Some(endpoint) = sync_endpoint(job, &terms, audio, wav.len()) {
            match self.sync(job, endpoint, language, &terms, &wav) {
                Ok(transcript) => return Ok(transcript),
                // Another key would not help the async API either.
                Err(error) if error.kind == ErrorKind::Authentication => return Err(error),
                Err(error) => eprintln!(
                    "AssemblyAI: the {} API failed ({error}); transcribing with the async API.",
                    endpoint.name()
                ),
            }
        }
        self.async_job(job, language, &terms, &wav)
    }

    /// AssemblyAI-STT-3.7 streams in the Live mode; Universal-2 has no
    /// realtime model.
    fn streams(&self, model: &'static Model, settings: &Map<String, Value>) -> bool {
        let mode = settings.get(MODE).and_then(Value::as_str).unwrap_or(LIVE);
        mode == LIVE && model.id == STT_37.id
    }

    fn live(&self, job: &Job<'_>) -> Option<Live> {
        let base = self.live_url.as_deref()?;
        // A language the model does not transcribe gets its error from the
        // Sync API.
        let language = language(job).ok()?;
        let all = terms(job);
        let fitting: Vec<String> = all
            .iter()
            .filter(|t| t.chars().count() <= LIVE_MAXIMUM_TERM_CHARACTERS)
            .take(LIVE_MAXIMUM_TERMS)
            .cloned()
            .collect();
        // With terms the realtime API does not take, the recording with all
        // of them writes the final text.
        let final_from = if fitting.len() < all.len() {
            eprintln!(
                "AssemblyAI: the live session streams {} of {} dictionary terms; the final text comes from the recording.",
                fitting.len(),
                all.len()
            );
            Final::Batch
        } else {
            Final::Stream
        };
        Some(Live {
            url: self.live_url(base, job, &fitting),
            headers: vec![("Authorization", job.api_key.to_owned())],
            protocol: Box::new(Turns::new(language.map(str::to_owned))),
            final_from,
        })
    }
}

fn encoded_json(value: &Value) -> String {
    utf8_percent_encode(&value.to_string(), NON_ALPHANUMERIC).to_string()
}

/// The realtime API's turns, as the macOS plugin reads them: a turn grows
/// with the words heard so far and ends with a formatted `Turn`. After
/// `Terminate`, the server sends the turns of the remaining audio and then
/// `Termination`. The transcript is complete then, or, as on macOS, as soon
/// as no turn is open or waits for its formatted end and the audio after the
/// last word is quiet. In tests on Linux the text came 0.11 to 0.18 s after
/// the stop that way, against 0.56 to 0.62 s with `Termination`, and was the
/// same. A turn of soft speech after the last word, which counts as quiet,
/// may be left out.
/// <https://www.assemblyai.com/docs/streaming/message-sequence>
#[derive(Default)]
struct Turns {
    begun: bool,
    /// The finished turns by their order, with the end of their last word.
    finished: BTreeMap<i64, (String, Option<f64>)>,
    /// The turn in progress.
    partial: Option<(i64, String)>,
    /// Finished turns whose end came unformatted, until the formatted one
    /// comes.
    unformatted: BTreeSet<i64>,
    terminate_sent: bool,
    terminated: bool,
    levels: Levels,
    language: Option<String>,
    error: Option<String>,
}

impl Turns {
    fn new(language: Option<String>) -> Self {
        Self {
            language,
            ..Self::default()
        }
    }

    fn frame(&mut self, samples: &[f32]) -> Message {
        self.levels.append(samples);
        Message::Binary(live::pcm16_bytes(samples).into())
    }

    fn turn(&mut self, event: &Value) {
        let order = event["turn_order"]
            .as_i64()
            .unwrap_or_else(|| self.finished.keys().max().map_or(0, |last| last + 1));
        let text = event["transcript"].as_str().unwrap_or_default().trim();
        if event["end_of_turn"].as_bool() != Some(true) {
            if !self.finished.contains_key(&order) {
                self.partial = Some((order, text.to_owned()));
            }
            return;
        }
        // The realtime models can send an unformatted end of a turn before
        // the formatted one.
        let formatted = event["turn_is_formatted"].as_bool().unwrap_or(true);
        if formatted || !self.finished.contains_key(&order) {
            let last_word = event["words"]
                .as_array()
                .and_then(|words| words.last())
                .and_then(|word| milliseconds(word, "end"));
            self.finished.insert(order, (text.to_owned(), last_word));
            if formatted {
                self.unformatted.remove(&order);
            } else {
                self.unformatted.insert(order);
            }
        }
        if self
            .partial
            .as_ref()
            .is_some_and(|(open, _)| *open == order)
        {
            self.partial = None;
        }
    }

    /// After `Terminate`: no turn is open or waits for its formatted end,
    /// and the audio after the last word is quiet, so no word of a turn
    /// still on its way is left.
    fn covers_the_audio(&self) -> bool {
        if !self.terminate_sent || self.partial.is_some() || !self.unformatted.is_empty() {
            return false;
        }
        let last = self
            .finished
            .values()
            .rev()
            .find(|(text, _)| !text.is_empty());
        match last.and_then(|(_, end)| *end) {
            Some(end) => self.levels.quiet_after(end),
            None => false,
        }
    }
}

impl Protocol for Turns {
    fn ready(&self) -> bool {
        self.begun
    }

    fn chunk(&self) -> usize {
        LIVE_CHUNK
    }

    fn audio(&mut self, samples: &[f32]) -> Message {
        self.frame(samples)
    }

    /// The rest, padded with silence to the shortest frame the API takes.
    fn rest(&mut self, samples: &[f32]) -> Option<Message> {
        if samples.is_empty() {
            return None;
        }
        let mut frame = samples.to_vec();
        frame.resize(frame.len().max(LIVE_SHORTEST_FRAME), 0.0);
        Some(self.frame(&frame))
    }

    fn end(&mut self) -> Vec<Message> {
        vec![Message::Text(r#"{"type":"Terminate"}"#.into())]
    }

    /// AssemblyAI bills a session until it hears `Terminate`.
    fn goodbye(&mut self) -> Vec<Message> {
        self.end()
    }

    fn heard(&mut self, event: &str) {
        let Ok(event) = serde_json::from_str::<Value>(event) else {
            return;
        };
        match event["type"].as_str().unwrap_or_default() {
            "Begin" => self.begun = true,
            "Turn" => self.turn(&event),
            "Termination" => self.terminated = true,
            "Error" => {
                let detail = event["error"].as_str().unwrap_or("Unknown realtime error");
                let code = event["error_code"]
                    .as_i64()
                    .map(|code| format!(" ({code})"))
                    .unwrap_or_default();
                self.error = Some(format!("{detail}{code}"));
            }
            _ => {}
        }
    }

    fn error(&mut self) -> Option<String> {
        self.error.take()
    }

    fn text(&self) -> String {
        let open = self
            .partial
            .as_ref()
            .filter(|(order, _)| !self.finished.contains_key(order))
            .map(|(_, text)| text.as_str());
        live::joined(
            self.finished
                .values()
                .map(|(text, _)| text.as_str())
                .chain(open),
        )
    }

    fn language(&self) -> Option<String> {
        self.language.clone()
    }

    fn is_final(&self) -> bool {
        self.terminated || self.covers_the_audio()
    }

    fn refused(&self, code: u16, reason: &str) -> Option<String> {
        (code != 1000 && !reason.is_empty()).then(|| format!("{reason} ({code})"))
    }

    fn ended(&mut self) {
        self.terminate_sent = true;
    }
}

/// The loudness of the audio a live session sent, in windows of 50 ms, to
/// tell whether the audio after the last word could hold another word, as
/// the macOS plugin does.
#[derive(Default)]
struct Levels {
    windows: Vec<f32>,
    partial: Vec<f32>,
}

impl Levels {
    const WINDOW: usize = cloud::SAMPLE_RATE as usize / 20;
    const WINDOW_SECONDS: f64 = 0.05;
    /// A window is quiet below this share of the loudest one (26 dB down),
    /// and always below the absolute level.
    const RELATIVE_QUIET: f32 = 0.05;
    const ABSOLUTE_QUIET: f32 = 0.001;
    /// Word ends can come a little early; audio this soon after does not
    /// count.
    const WORD_END_TOLERANCE: f64 = 0.1;

    fn append(&mut self, samples: &[f32]) {
        self.partial.extend_from_slice(samples);
        let whole = self.partial.len() / Self::WINDOW * Self::WINDOW;
        for window in self.partial[..whole].chunks(Self::WINDOW) {
            self.windows.push(level(window));
        }
        self.partial.drain(..whole);
    }

    /// Whether every window that ends after `seconds` from the start, plus
    /// the tolerance, is quiet.
    fn quiet_after(&self, seconds: f64) -> bool {
        let mut windows = self.windows.clone();
        if !self.partial.is_empty() {
            windows.push(level(&self.partial));
        }
        let loudest = windows.iter().copied().fold(0.0, f32::max);
        let quiet = Self::ABSOLUTE_QUIET.max(loudest * Self::RELATIVE_QUIET);
        let first = ((seconds + Self::WORD_END_TOLERANCE) / Self::WINDOW_SECONDS).floor();
        let first = if first > 0.0 { first as usize } else { 0 };
        windows.iter().skip(first).all(|&level| level < quiet)
    }
}

/// The root mean square of `samples`.
fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// The spoken language as the model lists it, or an error for one it does
/// not transcribe.
fn language(job: &Job<'_>) -> Result<Option<&'static str>, Error> {
    let Some(requested) = job.language() else {
        return Ok(None);
    };
    let languages = job.model.languages.unwrap_or(LANGUAGES);
    let requested = requested.to_ascii_lowercase();
    let base = requested.split(['-', '_']).next().unwrap_or_default();
    languages
        .iter()
        .find(|&&code| code == requested || code == base)
        .map(|&code| Some(code))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidRequest,
                format!("{} does not support this language.", job.model.name),
            )
        })
}

/// The dictionary terms within the model's limits, as on Windows: up to 1000
/// of at most six words for AssemblyAI-STT-3.7, up to 100 of at most 50
/// characters for Universal-2. A term may also end at a semicolon or a line.
fn terms(job: &Job<'_>) -> Vec<String> {
    let universal_2 = job.model.id == UNIVERSAL_2.id;
    let mut terms: Vec<String> = Vec::new();
    let parts = job
        .terms()
        .into_iter()
        .flat_map(|t| t.split([';', '\n', '\r']));
    for term in parts.map(str::trim).filter(|t| !t.is_empty()) {
        let fits = if universal_2 {
            term.chars().count() <= 50
        } else {
            term.split_whitespace().count() <= 6
        };
        if fits
            && !terms
                .iter()
                .any(|t| t.to_lowercase() == term.to_lowercase())
        {
            terms.push(term.to_owned());
        }
    }
    terms.truncate(if universal_2 { 100 } else { 1_000 });
    terms
}

/// The API for a dictation, or `None` when it goes to the async API: the
/// Async mode, Universal-2, or audio or terms over the Sync API's limits.
fn sync_endpoint(
    job: &Job<'_>,
    terms: &[String],
    audio: Duration,
    bytes: usize,
) -> Option<Endpoint> {
    let endpoint = match job.setting(MODE) {
        Some("async") => return None,
        Some("dictation") => Endpoint::Dictation,
        _ => Endpoint::Sync,
    };
    let characters: usize = terms.iter().map(|t| t.chars().count()).sum();
    let fits = job.model.id == STT_37.id
        && audio <= SYNC_MAXIMUM_AUDIO
        && bytes <= SYNC_MAXIMUM_BYTES
        && terms.len() <= SYNC_MAXIMUM_TERMS
        && characters <= SYNC_MAXIMUM_TERM_CHARACTERS;
    fits.then_some(endpoint)
}

/// The job for the async API. AssemblyAI-STT-3.7 falls back to Universal-2 for
/// a detected language it does not transcribe, and leaves out filler words and
/// false starts, as the models before it did.
fn submit_body(audio_url: &str, model: &Model, language: Option<&str>, terms: &[String]) -> Value {
    let universal_2 = model.id == UNIVERSAL_2.id;
    let speech_models: &[&str] = if universal_2 {
        &[UNIVERSAL_2.id]
    } else {
        &[STT_37.id, UNIVERSAL_2.id]
    };
    let mut body = json!({
        "audio_url": audio_url,
        "speech_models": speech_models,
        "disfluencies": false,
    });
    match language {
        Some(language) => body["language_code"] = json!(language),
        None => body["language_detection"] = json!(true),
    }
    if !terms.is_empty() {
        if universal_2 {
            body["word_boost"] = json!(terms);
            body["boost_param"] = json!("high");
        } else {
            body["keyterms_prompt"] = json!(terms);
        }
    }
    body
}

/// The text of a Sync or Dictation answer. The Dictation API returns the
/// cleaned-up text in `llm_response`, or null when the rewrite failed, and
/// then the verbatim transcript is still usable. Neither reports a language.
fn parse_sync(
    body: &str,
    endpoint: Endpoint,
    language: Option<&str>,
    audio: Duration,
) -> Result<Transcript, Error> {
    let json = parse(body)?;
    let text = text(&json)?;
    let mut duration = json["audio_duration_ms"]
        .as_f64()
        .map_or(audio.as_secs_f64(), |ms| ms / 1000.0);
    let (text, segments) = match endpoint {
        Endpoint::Dictation => {
            let cleaned = json["llm_response"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty());
            if cleaned.is_none() {
                let reason = json["llm_error"].as_str().unwrap_or("no rewrite");
                eprintln!(
                    "AssemblyAI: the Dictation API returned the text without cleanup ({reason})."
                );
            }
            (cleaned.unwrap_or(text).to_owned(), Vec::new())
        }
        Endpoint::Sync => (text.to_owned(), sentences(&json)),
    };
    if let Some(end) = segments.iter().map(|s| s.end).reduce(f64::max) {
        duration = duration.max(end);
    }
    Ok(Transcript {
        text: text.trim().to_owned(),
        language: language.map(str::to_owned),
        duration: Some(duration),
        segments,
    })
}

/// The longest a segment gets, in seconds. Text AssemblyAI does not
/// punctuate would otherwise be a single subtitle; a word that would take a
/// segment past this starts the next one.
const MAXIMUM_SEGMENT_SECONDS: f64 = 10.0;

/// The marks that end a sentence: full stops, question and exclamation marks
/// in Latin, CJK, Arabic, Urdu and Devanagari script.
const SENTENCE_ENDS: &[char] = &['.', '!', '?', '。', '！', '？', '｡', '؟', '۔', '।'];

/// Closing quotes and brackets, which may follow a sentence's last mark.
const CLOSING_MARKS: &[char] = &['"', '\'', '”', '’', '»', ')', ']', '）', '」', '』'];

/// The words of a Sync answer or a finished job as a segment per sentence,
/// from the start of its first word to the end of its last, as the
/// Speechmatics and Deepgram plugins hand them over. The Windows plugin sends
/// a segment per word, a subtitle per word in a file's SRT or WebVTT export.
/// A sentence ends after a word with a mark from [`SENTENCE_ENDS`], or before
/// a word that would take it past [`MAXIMUM_SEGMENT_SECONDS`]. Words keep the
/// spacing the text gives them, so Chinese and Japanese get no spaces.
///
/// The Sync API leaves out the times of words it cannot align, and a word
/// that starts before the word before it keeps its text but not its times.
/// A sentence without any times joins the segment before it (or the next
/// one, at the start), so no text is lost.
fn sentences(json: &Value) -> Vec<Segment> {
    let text = json["text"].as_str().unwrap_or_default();
    let mut segments = Vec::new();
    let mut sentence = Sentence::default();
    // Where the search for the next word in the text starts, and where the
    // word before it ended when the text has it.
    let mut search_from = 0;
    let mut previous_end: Option<usize> = None;
    let mut previous_start: Option<f64> = None;
    for word in json["words"].as_array().into_iter().flatten() {
        let Some(content) = word["text"]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        else {
            continue;
        };
        let at = text[search_from..]
            .find(content)
            .map(|offset| search_from + offset);
        let separator = if at.is_some() && at == previous_end {
            ""
        } else {
            " "
        };
        previous_end = at.map(|at| at + content.len());
        search_from = previous_end.unwrap_or(search_from);
        let times = milliseconds(word, "start")
            .zip(milliseconds(word, "end"))
            .filter(|&(start, end)| end >= start && previous_start.is_none_or(|p| start >= p));
        if let Some((start, end)) = times {
            previous_start = Some(start);
            if sentence
                .start
                .is_some_and(|first| end - first > MAXIMUM_SEGMENT_SECONDS)
            {
                sentence.finish(&mut segments);
            }
        }
        sentence.add(content, separator, times);
        if ends_sentence(content) {
            sentence.finish(&mut segments);
        }
    }
    sentence.finish(&mut segments);
    segments
}

/// Whether a word ends with a mark that ends a sentence, perhaps followed by
/// closing quotes or brackets.
fn ends_sentence(word: &str) -> bool {
    word.trim_end_matches(CLOSING_MARKS)
        .ends_with(SENTENCE_ENDS)
}

/// The sentence being read: its text, the spacing before its first word and
/// the times of its words.
#[derive(Default)]
struct Sentence {
    text: String,
    separator: &'static str,
    start: Option<f64>,
    end: Option<f64>,
}

impl Sentence {
    /// Adds a word after `separator`, which a sentence does not start with.
    fn add(&mut self, word: &str, separator: &'static str, times: Option<(f64, f64)>) {
        if self.text.is_empty() {
            self.separator = separator;
        } else {
            self.text.push_str(separator);
        }
        self.text.push_str(word);
        if let Some((start, end)) = times {
            self.start = self.start.or(Some(start));
            self.end = Some(self.end.map_or(end, |e| e.max(end)));
        }
    }

    /// Hands the sentence over as a segment, or without times to the segment
    /// before it, and starts the next sentence. Without a segment before it,
    /// an untimed sentence stays to start the next one.
    fn finish(&mut self, segments: &mut Vec<Segment>) {
        let text = std::mem::take(&mut self.text);
        if let (Some(start), Some(end)) = (self.start, self.end) {
            segments.push(Segment {
                text,
                start,
                end,
                no_speech_probability: None,
            });
        } else if let Some(last) = segments.last_mut().filter(|_| !text.is_empty()) {
            last.text.push_str(self.separator);
            last.text.push_str(&text);
        } else {
            self.text = text;
            return;
        }
        *self = Self::default();
    }
}

/// A finished job: the text, the detected language or else the requested
/// one, and a segment per sentence.
fn parse_completed(json: &Value, requested: Option<&str>) -> Result<Transcript, Error> {
    let text = text(json)?;
    let segments = sentences(json);
    let last_word = segments.iter().map(|s| s.end).reduce(f64::max);
    let duration = match (json["audio_duration"].as_f64(), last_word) {
        (Some(audio), Some(last)) => Some(audio.max(last)),
        (audio, last) => audio.or(last),
    };
    let language = json["language_code"]
        .as_str()
        .filter(|l| !l.trim().is_empty())
        .or(requested);
    Ok(Transcript {
        text: text.trim().to_owned(),
        language: language.map(str::to_owned),
        duration,
        segments,
    })
}

/// The `text` of an answer; a silent recording legitimately has none.
fn text(json: &Value) -> Result<&str, Error> {
    match &json["text"] {
        Value::String(text) => Ok(text),
        Value::Null if json.get("text").is_some() => Ok(""),
        _ => Err(invalid_response()),
    }
}

/// A time in milliseconds as seconds, when it is a number of at least zero.
fn milliseconds(word: &Value, name: &str) -> Option<f64> {
    word[name]
        .as_f64()
        .filter(|ms| ms.is_finite() && *ms >= 0.0)
        .map(|ms| ms / 1000.0)
}

fn parse(body: &str) -> Result<Value, Error> {
    serde_json::from_str::<Value>(body)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(invalid_response)
}

fn required<'a>(json: &'a Value, name: &str) -> Result<&'a str, Error> {
    json[name]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(invalid_response)
}

fn invalid_response() -> Error {
    Error::new(
        ErrorKind::Server,
        "AssemblyAI returned an invalid or incomplete response.",
    )
}

fn main() -> std::io::Result<()> {
    cloud::run(AssemblyAi::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};

    /// A plugin whose three APIs are paths of the fake service.
    fn at(url: &str) -> AssemblyAi {
        AssemblyAi {
            base_url: url.to_owned(),
            sync_url: format!("{url}/sync"),
            dictation_url: format!("{url}/dictation"),
            live_url: None,
            poll_interval: Duration::from_millis(1),
            request_time: REQUEST_TIME,
            async_reserve: ASYNC_RESERVE,
        }
    }

    fn configured(url: &str, values: Value) -> Plugin<AssemblyAi> {
        let mut plugin = Plugin::new(at(url));
        configure(
            &mut plugin,
            json!({"values": values, "secrets": {"api-key": "aai-test"}}),
        );
        plugin
    }

    fn ok(body: Value) -> (&'static str, String) {
        ("200 OK", body.to_string())
    }

    /// The JSON of the form's `config` part.
    fn config(request: &Received) -> Value {
        let text = request.text();
        let part = text.split("name=\"config\"\r\n\r\n").nth(1).unwrap();
        serde_json::from_str(part.split("\r\n").next().unwrap()).unwrap()
    }

    fn json_body(request: &Received) -> Value {
        serde_json::from_slice(&request.body).unwrap()
    }

    #[test]
    fn offers_both_models_with_their_languages() {
        let mut plugin = Plugin::new(AssemblyAi::new());
        let info = initialize(&mut plugin);
        let models = info["models"].as_array().unwrap();
        assert_eq!(models[0]["id"], "assemblyai-stt-3-7");
        assert_eq!(models[1]["id"], "universal-2");
        assert_eq!(
            models[1]["supportedLanguages"].as_array().unwrap().len(),
            37
        );
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 32);
        assert_eq!(info["supportsTranslation"], false);
        // The host waits as long as the plugin, five seconds more.
        assert_eq!(info["transcriptionTimeout"], json!({"baseSeconds": 80}));
        let engine = AssemblyAi::new();
        for retired in ["universal-3-5-pro", "universal-3-pro", "unknown"] {
            assert_eq!(engine.model(retired), Some(&STT_37));
        }
    }

    #[test]
    fn sends_a_dictation_to_the_sync_api() {
        let words = json!([{"text": "Hallo", "start": 120, "end": 480},
                           {"text": "Welt.", "start": 520, "end": 900}]);
        let body = json!({"text": " Hallo Welt. ", "audio_duration_ms": 1000, "words": words});
        let (url, received) = fake_service(vec![ok(body)]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "prompt": "TypeWhisper; Groq, Linux"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hallo Welt.");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hallo Welt.", "start": 0.12, "end": 0.9}])
        );
        let request = received.recv().unwrap();
        assert!(request.head.starts_with("POST /sync "));
        assert_eq!(request.header("Authorization"), Some("aai-test"));
        assert_eq!(request.header("X-AAI-Model"), Some("universal-3-6-pro"));
        assert!(
            request
                .text()
                .contains("name=\"audio\"; filename=\"audio.wav\"")
        );
        assert_eq!(
            config(&request),
            json!({"timestamps": true, "language_codes": ["de"],
                   "keyterms_prompt": ["TypeWhisper", "Groq", "Linux"]})
        );
    }

    #[test]
    fn the_dictation_mode_takes_the_cleaned_up_text() {
        let cleaned = json!({"text": "ähm also hallo", "llm_response": "Hallo."});
        let failed = json!({"text": "ähm also hallo", "llm_response": null, "llm_error": "busy"});
        let (url, received) = fake_service(vec![ok(cleaned), ok(failed)]);
        let mut plugin = configured(&url, json!({"transcriptionMode": "dictation"}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "Hallo.");
        let request = received.recv().unwrap();
        assert!(request.head.starts_with("POST /dictation "));
        assert_eq!(request.header("X-AAI-Model"), None);
        assert_eq!(config(&request), json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "ähm also hallo");
    }

    #[test]
    fn the_async_mode_uploads_starts_a_job_and_asks_until_it_is_done() {
        let words = json!([{"text": "Hello", "start": 0, "end": 400},
                           {"text": "there.", "start": 450, "end": 800}]);
        let (url, received) = fake_service(vec![
            ok(json!({"upload_url": "https://cdn.assemblyai.com/upload/abc"})),
            ok(json!({"id": "job-1", "status": "queued"})),
            ok(json!({"id": "job-1", "status": "processing"})),
            ok(
                json!({"id": "job-1", "status": "completed", "text": "Hello there.",
                      "language_code": "en", "audio_duration": 1, "words": words}),
            ),
        ]);
        let mut plugin = configured(&url, json!({"transcriptionMode": "async"}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": "TypeWhisper"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hello there.");
        assert_eq!(reply["result"]["language"], "en");
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hello there.", "start": 0.0, "end": 0.8}])
        );
        let upload = received.recv().unwrap();
        assert!(upload.head.starts_with("POST /v2/upload "));
        assert_eq!(
            upload.header("Content-Type"),
            Some("application/octet-stream")
        );
        assert!(upload.body.starts_with(b"RIFF"));
        let submit = received.recv().unwrap();
        assert!(submit.head.starts_with("POST /v2/transcript "));
        assert_eq!(
            json_body(&submit),
            json!({"audio_url": "https://cdn.assemblyai.com/upload/abc",
                   "speech_models": ["assemblyai-stt-3-7", "universal-2"],
                   "disfluencies": false, "language_detection": true,
                   "keyterms_prompt": ["TypeWhisper"]})
        );
        for _ in 0..2 {
            let poll = received.recv().unwrap();
            assert!(poll.head.starts_with("GET /v2/transcript/job-1 "));
            assert_eq!(poll.header("Authorization"), Some("aai-test"));
        }
    }

    #[test]
    fn universal_2_goes_to_the_async_api_with_word_boost() {
        let (url, received) = fake_service(vec![
            ok(json!({"upload_url": "https://cdn.assemblyai.com/upload/abc"})),
            ok(json!({"id": "job-2", "status": "queued"})),
            ok(json!({"status": "completed", "text": "Dobrý den."})),
        ]);
        let mut plugin = configured(&url, json!({"selectedModel": "universal-2"}));
        let long = "x".repeat(51);
        let prompt = format!("TypeWhisper, {long}");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "cs", "prompt": prompt}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Dobrý den.");
        assert_eq!(reply["result"]["language"], "cs");
        received.recv().unwrap();
        assert_eq!(
            json_body(&received.recv().unwrap()),
            json!({"audio_url": "https://cdn.assemblyai.com/upload/abc",
                   "speech_models": ["universal-2"], "disfluencies": false,
                   "language_code": "cs", "word_boost": ["TypeWhisper"],
                   "boost_param": "high"})
        );
    }

    #[test]
    fn a_failed_sync_request_falls_back_to_the_async_api_but_a_wrong_key_does_not() {
        let (url, received) = fake_service(vec![
            (
                "503 Service Unavailable",
                json!({"error": "busy"}).to_string(),
            ),
            ok(json!({"upload_url": "https://cdn.assemblyai.com/upload/abc"})),
            ok(json!({"id": "job-3", "status": "completed", "text": "Fine."})),
            ok(json!({"id": "job-3", "status": "completed", "text": "Fine."})),
            (
                "401 Unauthorized",
                json!({"error": "Invalid API key"}).to_string(),
            ),
        ]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "Fine.");
        let paths: Vec<String> = (0..4)
            .map(|_| {
                received
                    .recv()
                    .unwrap()
                    .head
                    .lines()
                    .next()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert!(paths[0].starts_with("POST /sync "));
        assert!(paths[1].starts_with("POST /v2/upload "));
        assert!(paths[3].starts_with("GET /v2/transcript/job-3 "));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "authentication");
    }

    #[test]
    fn a_stalled_sync_request_leaves_time_for_the_async_api() {
        // Takes the request and never answers.
        let stalled = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let (url, received) = fake_service(vec![
            ok(json!({"upload_url": "https://cdn.assemblyai.com/upload/abc"})),
            ok(json!({"id": "job-6", "status": "queued"})),
            ok(json!({"id": "job-6", "status": "completed", "text": "Still here."})),
        ]);
        let engine = AssemblyAi {
            sync_url: format!("http://{}/sync", stalled.local_addr().unwrap()),
            request_time: Duration::from_secs(2),
            async_reserve: Duration::from_secs(1),
            ..at(&url)
        };
        let mut plugin = Plugin::new(engine);
        configure(&mut plugin, json!({"secrets": {"api-key": "aai-test"}}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "Still here.");
        assert!(
            received
                .recv()
                .unwrap()
                .head
                .starts_with("POST /v2/upload ")
        );
    }

    #[test]
    fn too_many_terms_skip_the_sync_api() {
        let prompt: Vec<String> = (0..101).map(|i| format!("Term{i}")).collect();
        let (url, received) = fake_service(vec![
            ok(json!({"upload_url": "https://cdn.assemblyai.com/upload/abc"})),
            ok(json!({"id": "job-4", "status": "completed", "text": "Ok."})),
            ok(json!({"id": "job-4", "status": "completed", "text": "Ok."})),
        ]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": prompt.join(", ")}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Ok.");
        assert!(
            received
                .recv()
                .unwrap()
                .head
                .starts_with("POST /v2/upload ")
        );
    }

    #[test]
    fn a_failed_job_is_an_invalid_request() {
        let (url, _received) = fake_service(vec![
            ok(json!({"upload_url": "https://cdn.assemblyai.com/upload/abc"})),
            ok(json!({"id": "job-5", "status": "queued"})),
            ok(json!({"id": "job-5", "status": "error", "error": "Audio too short"})),
        ]);
        let mut plugin = configured(&url, json!({"transcriptionMode": "async"}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
    }

    #[test]
    fn refuses_a_language_the_model_does_not_transcribe() {
        let (url, received) = fake_service(vec![]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "cs"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert!(received.try_recv().is_err());
    }

    /// The segments' texts and times in milliseconds.
    fn segments_of(text: &str, words: Value) -> Vec<(String, u64, u64)> {
        sentences(&json!({"text": text, "words": words}))
            .into_iter()
            .map(|s| {
                let ms = |seconds: f64| (seconds * 1000.0).round() as u64;
                (s.text, ms(s.start), ms(s.end))
            })
            .collect()
    }

    /// A word with its times in milliseconds.
    fn word(text: &str, start: u64, end: u64) -> Value {
        json!({"text": text, "start": start, "end": end})
    }

    fn segment(text: &str, start: u64, end: u64) -> (String, u64, u64) {
        (text.to_owned(), start, end)
    }

    #[test]
    fn each_sentence_is_a_segment_and_the_last_needs_no_mark() {
        let words = json!([
            word("Hello", 100, 400),
            word("there.", 450, 800),
            word("How", 1500, 1700),
            word("are", 1750, 1900),
            word("you?", 1950, 2300),
            word("\"Fine!\"", 2600, 3000),
            word("And", 3400, 3600),
            word("then", 3650, 3900)
        ]);
        assert_eq!(
            segments_of("Hello there. How are you? \"Fine!\" And then", words),
            [
                segment("Hello there.", 100, 800),
                segment("How are you?", 1500, 2300),
                segment("\"Fine!\"", 2600, 3000),
                segment("And then", 3400, 3900),
            ]
        );
    }

    #[test]
    fn a_segment_without_a_mark_ends_before_it_gets_too_long() {
        // A word a second, without punctuation.
        let words: Vec<Value> = (0..25)
            .map(|i| word("la", i * 1000, i * 1000 + 600))
            .collect();
        let text = ["la"; 25].join(" ");
        let segments = segments_of(&text, json!(words));
        let lengths: Vec<usize> = segments
            .iter()
            .map(|(text, ..)| text.split(' ').count())
            .collect();
        assert_eq!(lengths, [10, 10, 5]);
        assert_eq!(segments[0], segment(&["la"; 10].join(" "), 0, 9600));
        assert_eq!(segments[1].1, 10_000);
        for (_, start, end) in &segments {
            assert!(end - start <= 10_000);
        }
    }

    #[test]
    fn cjk_sentences_end_at_their_marks_without_spaces() {
        let words = json!([
            word("今日は", 0, 500),
            word("晴れ", 500, 800),
            word("です。", 800, 1200),
            word("本当", 1500, 1800),
            word("？", 1800, 1800),
            word("你好", 2000, 2400),
            word("！", 2400, 2400)
        ]);
        assert_eq!(
            segments_of("今日は晴れです。本当？你好！", words),
            [
                segment("今日は晴れです。", 0, 1200),
                segment("本当？", 1500, 1800),
                segment("你好！", 2000, 2400),
            ]
        );
    }

    #[test]
    fn no_words_give_no_segments() {
        assert!(segments_of("", json!([])).is_empty());
        assert!(sentences(&json!({"text": "Hello."})).is_empty());
    }

    #[test]
    fn words_without_times_join_their_neighbours() {
        let body = json!({"text": "so Hello. Okay. late big world.", "words": [
            {"text": "so"}, {"text": "Hello.", "start": 100, "end": 300},
            {"text": "Okay."},
            {"text": "late", "start": 50, "end": 80}, {"text": "big"},
            {"text": "world.", "start": 400, "end": 1200}]});
        let transcript = parse_sync(
            &body.to_string(),
            Endpoint::Sync,
            Some("en"),
            Duration::ZERO,
        )
        .unwrap();
        let segments: Vec<(&str, f64, f64)> = transcript
            .segments
            .iter()
            .map(|s| (s.text.as_str(), s.start, s.end))
            .collect();
        assert_eq!(
            segments,
            [("so Hello. Okay.", 0.1, 0.3), ("late big world.", 0.4, 1.2)]
        );
        assert_eq!(transcript.duration, Some(1.2));
    }

    #[test]
    fn a_silent_recording_has_no_text() {
        let body = json!({"status": "completed", "text": null, "audio_duration": 2});
        let transcript = parse_completed(&body, None).unwrap();
        assert_eq!(transcript.text, "");
        assert_eq!(transcript.duration, Some(2.0));
        assert!(parse_completed(&json!({"status": "completed"}), None).is_err());
    }

    #[test]
    fn the_manifest_names_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-assemblyai");
        let options: Vec<&str> = manifest["settings"][0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap())
            .collect();
        assert_eq!(options, ["live", "sync", "dictation", "async"]);
        assert_eq!(manifest["settings"][0]["default"], LIVE);
        let live_model = &manifest["settings"][1];
        assert_eq!(live_model["key"], LIVE_MODEL);
        assert_eq!(live_model["default"], REALTIME_AGENT);
        assert_eq!(live_model["options"][1]["value"], REALTIME);
        // The host sends the dictionary terms only to a plugin that asks.
        assert_eq!(manifest["dictionaryTerms"]["support"], "supported");
    }

    #[test]
    fn streams_assemblyai_stt_3_7_in_the_live_mode() {
        let mut plugin = Plugin::new(AssemblyAi::new());
        let info = initialize(&mut plugin);
        assert_eq!(info["models"][0]["streaming"], true);
        assert!(info["models"][1].get("streaming").is_none());
        let sync = configure(
            &mut plugin,
            json!({"values": {"transcriptionMode": "sync"}, "secrets": {"api-key": "k"}}),
        );
        assert!(sync["models"][0].get("streaming").is_none(), "{sync}");
    }

    fn job_with<'a>(
        options: &'a cloud::TranscriptionOptions,
        settings: &'a Map<String, Value>,
    ) -> Job<'a> {
        Job {
            api_key: "aai-test",
            model: &STT_37,
            samples: &[],
            options,
            settings,
            deadline: std::time::Instant::now(),
        }
    }

    #[test]
    fn opens_the_live_session_of_the_macos_plugin() {
        let engine = AssemblyAi {
            live_url: Some(LIVE_URL.to_owned()),
            ..at("http://127.0.0.1:9")
        };
        let options: cloud::TranscriptionOptions =
            serde_json::from_value(json!({"language": "de-CH", "prompt": "TypeWhisper, Groq"}))
                .unwrap();
        let settings = Map::new();
        let live = engine.live(&job_with(&options, &settings)).unwrap();
        assert_eq!(
            live.url,
            "wss://streaming.assemblyai.com/v3/ws?sample_rate=16000\
             &speech_model=assemblyai-stt-3-7-realtime-agent\
             &language_codes=%5B%22de%22%5D\
             &keyterms_prompt=%5B%22TypeWhisper%22%2C%22Groq%22%5D"
        );
        assert_eq!(live.headers, [("Authorization", "aai-test".to_owned())]);
        assert_eq!(live.final_from, Final::Stream);

        // The cheaper model, without a language.
        let cheaper: Map<String, Value> =
            serde_json::from_value(json!({"liveModel": REALTIME})).unwrap();
        let auto: cloud::TranscriptionOptions = serde_json::from_value(json!({})).unwrap();
        let live = engine.live(&job_with(&auto, &cheaper)).unwrap();
        assert_eq!(
            live.url,
            "wss://streaming.assemblyai.com/v3/ws?sample_rate=16000\
             &speech_model=assemblyai-stt-3-7-realtime"
        );

        // Terms the realtime API does not take leave the final text to the
        // recording, which keeps all of them.
        let long = format!("TypeWhisper, {}", "x".repeat(51));
        let options: cloud::TranscriptionOptions =
            serde_json::from_value(json!({"prompt": long})).unwrap();
        let live = engine.live(&job_with(&options, &settings)).unwrap();
        assert_eq!(live.final_from, Final::Batch);
        assert!(
            live.url
                .ends_with("&keyterms_prompt=%5B%22TypeWhisper%22%5D")
        );
        let many: Vec<String> = (0..101).map(|i| format!("Term{i}")).collect();
        let options: cloud::TranscriptionOptions =
            serde_json::from_value(json!({"prompt": many.join(", ")})).unwrap();
        assert_eq!(
            engine
                .live(&job_with(&options, &settings))
                .unwrap()
                .final_from,
            Final::Batch
        );
        // A language the model does not transcribe goes to the Sync API,
        // which explains it.
        let polish: cloud::TranscriptionOptions =
            serde_json::from_value(json!({"language": "pl"})).unwrap();
        assert!(engine.live(&job_with(&polish, &settings)).is_none());
    }

    /// A turn as the realtime API sends it, shortened.
    fn turn(order: i64, text: &str, end_of_turn: bool, formatted: bool, last_end: u64) -> String {
        json!({"type": "Turn", "turn_order": order, "turn_is_formatted": formatted,
               "end_of_turn": end_of_turn, "transcript": text,
               "end_of_turn_confidence": 0.5,
               "words": [{"start": 100, "end": last_end, "text": text,
                          "confidence": 0.9, "word_is_final": true}],
               "utterance": ""})
        .to_string()
    }

    #[test]
    fn shows_the_formatted_turns_realtime_agent_sends_while_the_turn_is_open() {
        // As AssemblyAI's Realtime-Agent answered in November 2026, shortened.
        let mut turns = Turns::new(Some("en".into()));
        turns.heard(
            r#"{"type": "Begin", "id": "da74", "expires_at": 1796594070,
                "configuration": {"model": "assemblyai-stt-3-7-realtime-agent", "mode": "balanced"}}"#,
        );
        turns.heard(r#"{"type": "SpeechStarted", "timestamp": 0, "confidence": 0.919002}"#);
        turns.heard(&turn(0, "Good morning.", false, true, 286));
        assert_eq!(turns.text(), "Good morning.");
        turns.heard(&turn(
            0,
            "Good morning, today I am testing",
            false,
            true,
            1788,
        ));
        assert_eq!(turns.text(), "Good morning, today I am testing");
        turns.heard(&turn(
            0,
            "Good morning! Today I am testing live transcription.",
            true,
            true,
            2784,
        ));
        turns.heard(
            r#"{"type": "Termination", "audio_duration_seconds": 17, "session_duration_seconds": 17}"#,
        );
        assert!(turns.is_final());
        assert_eq!(
            turns.final_text(),
            "Good morning! Today I am testing live transcription."
        );
    }

    #[test]
    fn collects_the_turns_as_the_macos_plugin_does() {
        let mut turns = Turns::new(Some("de".into()));
        assert!(!turns.ready());
        turns.heard(r#"{"type":"Begin","id":"5c4a","expires_at":1765000000}"#);
        assert!(turns.ready());
        turns.heard(&turn(0, "hallo", false, false, 400));
        assert_eq!(turns.text(), "hallo");
        turns.heard(&turn(0, "hallo welt", true, false, 800));
        turns.heard(&turn(0, "Hallo Welt.", true, true, 800));
        // A late unformatted end does not replace the formatted one.
        turns.heard(&turn(0, "hallo welt", true, false, 800));
        turns.heard(&turn(1, "wie", false, false, 1200));
        assert_eq!(turns.text(), "Hallo Welt. wie");
        assert!(!turns.is_final());
        turns.heard(&turn(1, "Wie geht's?", true, true, 1500));
        assert_eq!(turns.text(), "Hallo Welt. Wie geht's?");
        assert_eq!(turns.language().as_deref(), Some("de"));
        turns.heard(
            r#"{"type":"Termination","audio_duration_seconds":2,"session_duration_seconds":3}"#,
        );
        assert!(turns.is_final());

        let mut refused = Turns::new(None);
        refused
            .heard(r#"{"type":"Error","error":"Insufficient account balance","error_code":3005}"#);
        assert_eq!(
            refused.error().as_deref(),
            Some("Insufficient account balance (3005)")
        );
        assert_eq!(
            refused.refused(1008, "Unauthorized connection"),
            Some("Unauthorized connection (1008)".into())
        );
        let mut chinese = Turns::new(None);
        chinese.heard(&turn(0, "你好。", true, true, 500));
        chinese.heard(&turn(1, "谢谢。", true, true, 900));
        assert_eq!(chinese.text(), "你好。谢谢。");
    }

    #[test]
    fn the_transcript_is_complete_once_the_audio_after_the_last_word_is_quiet() {
        let mut turns = Turns::new(None);
        turns.heard(r#"{"type":"Begin"}"#);
        // One second of speech, then half a second of near silence.
        turns.audio(&[0.3; 16_000]);
        turns.rest(&[0.0001; 8_000]);
        turns.heard(&turn(0, "Hallo.", true, true, 950));
        assert!(!turns.is_final(), "not before Terminate");
        turns.end();
        turns.ended();
        assert!(turns.is_final());
        // Speech after the last word waits for Termination.
        let mut more = Turns::new(None);
        more.audio(&[0.3; 16_000]);
        more.audio(&[0.3; 8_000]);
        more.heard(&turn(0, "Hallo.", true, true, 950));
        more.ended();
        assert!(!more.is_final());
        // So does a turn that is still open.
        let mut open = Turns::new(None);
        open.audio(&[0.0001; 16_000]);
        open.heard(&turn(0, "Hallo.", true, true, 100));
        open.heard(&turn(1, "und", false, false, 900));
        open.ended();
        assert!(!open.is_final());
        // So does a turn whose end came unformatted, until the formatted one.
        let mut unformatted = Turns::new(None);
        unformatted.audio(&[0.3; 16_000]);
        unformatted.rest(&[0.0001; 8_000]);
        unformatted.ended();
        unformatted.heard(&turn(0, "hallo", true, false, 950));
        assert!(!unformatted.is_final());
        unformatted.heard(&turn(0, "Hallo.", true, true, 950));
        assert!(unformatted.is_final());
        assert_eq!(unformatted.final_text(), "Hallo.");
        // The rest is padded to the shortest frame.
        let mut padded = Turns::new(None);
        let frame = padded.rest(&[0.5; 10]).unwrap();
        assert_eq!(frame.len(), LIVE_SHORTEST_FRAME * 2);
        assert!(padded.rest(&[]).is_none());
    }

    /// A realtime API stand-in: `Begin`, a turn per half second of audio and
    /// `Termination` after `Terminate`. Returns the bytes of audio and the
    /// text messages it got.
    fn realtime_service() -> (
        String,
        std::thread::JoinHandle<(cloud::testing::Upgrade, usize, Vec<String>)>,
    ) {
        cloud::testing::fake_live_service(|upgrade, socket| {
            // A client that is gone takes nothing more.
            let send = |socket: &mut cloud::testing::ServerSocket, text: String| {
                let _ = socket.send(Message::Text(text.into()));
            };
            send(
                socket,
                r#"{"type":"Begin","id":"5c4a","expires_at":1765000000}"#.into(),
            );
            let (mut audio, mut texts, mut order) = (0, Vec::new(), 0);
            loop {
                let Ok(message) = socket.read() else { break };
                match message {
                    Message::Binary(bytes) => {
                        audio += bytes.len();
                        if audio % 16_000 == 0 {
                            send(socket, turn(order, "Hallo.", true, true, 450));
                            order += 1;
                        }
                    }
                    Message::Text(text) => {
                        texts.push(text.to_string());
                        if text.as_str() == r#"{"type":"Terminate"}"# {
                            send(socket, r#"{"type":"Termination"}"#.into());
                        }
                    }
                    _ => {}
                }
            }
            (upgrade, audio, texts)
        })
    }

    #[test]
    fn a_dictation_streams_and_ends_with_the_turns() {
        let (live_url, server) = realtime_service();
        let mut plugin = Plugin::new(AssemblyAi {
            live_url: Some(live_url),
            ..at("http://127.0.0.1:9")
        });
        configure(
            &mut plugin,
            json!({"values": {}, "secrets": {"api-key": "aai-test"}}),
        );
        let begin = json!({"requestId": "dictation-1", "language": "de"});
        // One second and a bit: the rest is padded.
        let (reply, notifications) = cloud::testing::stream(
            &mut plugin,
            begin,
            &[0.1; 16_400],
            Duration::from_millis(10),
        );
        assert_eq!(reply["result"]["text"], "Hallo. Hallo.", "{reply}");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(notifications[0]["params"]["text"], "Hallo.");
        drop(plugin);
        let (upgrade, audio, texts) = server.join().unwrap();
        assert_eq!(upgrade.header("Authorization"), Some("aai-test"));
        assert_eq!(upgrade.query("speech_model"), [REALTIME_AGENT]);
        assert_eq!(upgrade.query("language_codes"), [r#"["de"]"#]);
        assert_eq!(audio, (16_000 + LIVE_SHORTEST_FRAME) * 2);
        assert_eq!(texts, [r#"{"type":"Terminate"}"#]);
    }

    #[test]
    fn a_dictation_waits_for_the_formatted_end_of_its_last_turn() {
        // After `Terminate`, the end of the last turn comes unformatted, the
        // formatted one a moment later, then `Termination`.
        let (live_url, server) = cloud::testing::fake_live_service(|_, socket| {
            let send = |socket: &mut cloud::testing::ServerSocket, text: String| {
                let _ = socket.send(Message::Text(text.into()));
            };
            send(socket, r#"{"type":"Begin","id":"5c4a"}"#.into());
            loop {
                match socket.read() {
                    Ok(Message::Text(text)) if text.as_str() == r#"{"type":"Terminate"}"# => break,
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
            send(socket, turn(0, "hallo welt", true, false, 950));
            std::thread::sleep(Duration::from_millis(300));
            send(socket, turn(0, "Hallo Welt.", true, true, 950));
            std::thread::sleep(Duration::from_millis(300));
            send(socket, r#"{"type":"Termination"}"#.into());
            while socket.read().is_ok() {}
        });
        let mut plugin = Plugin::new(AssemblyAi {
            live_url: Some(live_url),
            ..at("http://127.0.0.1:9")
        });
        configure(
            &mut plugin,
            json!({"values": {}, "secrets": {"api-key": "aai-test"}}),
        );
        let begin = json!({"requestId": "dictation-1", "language": "de"});
        // A word, then a quiet second.
        let mut samples = vec![0.3; 16_000];
        samples.extend([0.0001; 16_000]);
        let (reply, _) =
            cloud::testing::stream(&mut plugin, begin, &samples, Duration::from_millis(5));
        assert_eq!(reply["result"]["text"], "Hallo Welt.", "{reply}");
        drop(plugin);
        server.join().unwrap();
    }

    #[test]
    fn a_dictation_with_speech_after_the_last_word_waits_for_its_turn() {
        // After `Terminate`, the formatted end of the first turn, and a
        // moment later the turn of the speech after it.
        let (live_url, server) = cloud::testing::fake_live_service(|_, socket| {
            let send = |socket: &mut cloud::testing::ServerSocket, text: String| {
                let _ = socket.send(Message::Text(text.into()));
            };
            send(socket, r#"{"type":"Begin","id":"5c4a"}"#.into());
            loop {
                match socket.read() {
                    Ok(Message::Text(text)) if text.as_str() == r#"{"type":"Terminate"}"# => break,
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
            send(socket, turn(0, "Hallo Welt.", true, true, 950));
            std::thread::sleep(Duration::from_millis(300));
            send(socket, turn(1, "Danke.", true, true, 1400));
            send(socket, r#"{"type":"Termination"}"#.into());
            while socket.read().is_ok() {}
        });
        let mut plugin = Plugin::new(AssemblyAi {
            live_url: Some(live_url),
            ..at("http://127.0.0.1:9")
        });
        configure(
            &mut plugin,
            json!({"values": {}, "secrets": {"api-key": "aai-test"}}),
        );
        let begin = json!({"requestId": "dictation-1", "language": "de"});
        // A second and a half of speech: the first turn ends after one.
        let (reply, _) =
            cloud::testing::stream(&mut plugin, begin, &[0.3; 24_000], Duration::from_millis(5));
        assert_eq!(reply["result"]["text"], "Hallo Welt. Danke.", "{reply}");
        drop(plugin);
        server.join().unwrap();
    }

    #[test]
    fn a_stream_without_text_leaves_the_recording_to_the_sync_api() {
        // `Termination` right after `Terminate`, without a turn.
        let (live_url, server) = cloud::testing::fake_live_service(|_, socket| {
            let _ = socket.send(Message::Text(r#"{"type":"Begin","id":"5c4a"}"#.into()));
            loop {
                match socket.read() {
                    Ok(Message::Text(text)) if text.as_str() == r#"{"type":"Terminate"}"# => break,
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
            let _ = socket.send(Message::Text(r#"{"type":"Termination"}"#.into()));
            while socket.read().is_ok() {}
        });
        let body = json!({"text": "Danke.", "audio_duration_ms": 500});
        let (url, received) = fake_service(vec![ok(body)]);
        let mut plugin = Plugin::new(AssemblyAi {
            live_url: Some(live_url),
            ..at(&url)
        });
        configure(
            &mut plugin,
            json!({"values": {}, "secrets": {"api-key": "aai-test"}}),
        );
        let begin = json!({"requestId": "dictation-1", "language": "de"});
        let (reply, _) =
            cloud::testing::stream(&mut plugin, begin, &[0.1; 8_000], Duration::from_millis(5));
        assert_eq!(reply["result"]["text"], "Danke.", "{reply}");
        assert!(received.recv().unwrap().head.starts_with("POST /sync "));
        drop(plugin);
        server.join().unwrap();
    }

    #[test]
    fn a_session_the_service_ends_before_the_audio_does_is_interrupted() {
        // `Termination` after the first audio, as at the session's limit.
        let (live_url, server) = cloud::testing::fake_live_service(|_, socket| {
            let send = |socket: &mut cloud::testing::ServerSocket, text: String| {
                let _ = socket.send(Message::Text(text.into()));
            };
            send(socket, r#"{"type":"Begin","id":"5c4a"}"#.into());
            loop {
                match socket.read() {
                    Ok(Message::Binary(_)) => break,
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
            send(socket, turn(0, "Hallo.", true, true, 450));
            send(socket, r#"{"type":"Termination"}"#.into());
            while socket.read().is_ok() {}
        });
        let body = json!({"text": "Hallo Welt.", "audio_duration_ms": 2000});
        let (url, received) = fake_service(vec![ok(body)]);
        let mut plugin = Plugin::new(AssemblyAi {
            live_url: Some(live_url),
            ..at(&url)
        });
        configure(
            &mut plugin,
            json!({"values": {}, "secrets": {"api-key": "aai-test"}}),
        );
        let begin = json!({"requestId": "dictation-1", "language": "de"});
        let (reply, notifications) = cloud::testing::stream(
            &mut plugin,
            begin,
            &[0.1; 32_000],
            Duration::from_millis(20),
        );
        assert_eq!(reply["result"]["text"], "Hallo Welt.", "{reply}");
        assert!(received.recv().unwrap().head.starts_with("POST /sync "));
        assert!(
            notifications
                .iter()
                .any(|n| n["method"] == "transcription.interrupted"),
            "{notifications:?}"
        );
        drop(plugin);
        server.join().unwrap();
    }

    #[test]
    fn a_cancelled_dictation_terminates_its_session() {
        let (live_url, server) = realtime_service();
        let mut plugin = Plugin::new(AssemblyAi {
            live_url: Some(live_url),
            ..at("http://127.0.0.1:9")
        });
        configure(
            &mut plugin,
            json!({"values": {}, "secrets": {"api-key": "aai-test"}}),
        );
        let begin = json!({"requestId": "dictation-1"});
        cloud::testing::begin_stream(&mut plugin, &begin);
        let cancel = json!({"requestId": "dictation-1"});
        let cancelled = cloud::testing::request(&mut plugin, "transcription.cancel", &cancel);
        assert_eq!(cancelled, Ok(json!({})));
        let (_, audio, texts) = server.join().unwrap();
        assert_eq!(audio, 0);
        assert_eq!(texts, [r#"{"type":"Terminate"}"#]);
    }
}
