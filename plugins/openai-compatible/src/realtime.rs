//! Realtime transcription over the `/v1/realtime` WebSocket, as in the Windows
//! app: one transcription session per dictation, audio as 24 kHz PCM16, no
//! server-side turn detection, and a commit at the end whose transcript is the
//! result. Audio that waits, as a whole recording does, goes out at three times
//! real time, so that the server keeps up with it.
//!
//! The session opens with `transcription.begin` and takes audio as it arrives,
//! so it also works while a recording is still running. Interim text goes out
//! as `transcription.partial` notifications, and a session that breaks off
//! before the commit says so with `transcription.interrupted`. Until the
//! connection took the commit, the session pings the server, so that a
//! connection that drops without a word is noticed within
//! [`SILENCE_LIMIT`](tw_cloud_plugin::live::exchange::SILENCE_LIMIT). The
//! connection and the exchange are the cloud plugins' live building block,
//! [`tw_cloud_plugin::live`]; this module adds OpenAI's events.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};
use tw_cloud_plugin::live::exchange::{self, Command, Ending, LiveError, Protocol};
use tw_cloud_plugin::live::socket::{self, READY_TIMEOUT, Socket, SocketError};
use tw_cloud_plugin::live::{Message, pcm16};
use tw_openai_compatible::server_url::{self, withholds_api_key};
use tw_openai_compatible::{Profile, endpoint};

use crate::batch::{self, Options, Transcript};
use crate::failure::{self, Failure};

pub const SOURCE_RATE: u32 = 16_000;
pub const TARGET_RATE: u32 = 24_000;
/// How long opening a session may take in all, from looking up the server
/// to its acknowledgement of the session settings. The host stops a plugin
/// whose `transcription.begin` of a stream takes 30 seconds, and the
/// recording then goes to the plugin again after the dictation; the plugin
/// reports a slow server well before.
const OPEN_TIME: Duration = Duration::from_secs(20);
/// How long the server has, besides the length of the audio, to send the
/// final transcript after the commit.
const FINAL_TIME: Duration = Duration::from_secs(10);
/// 200 ms of source audio per `input_audio_buffer.append`, as on Windows.
const CHUNK_SAMPLES: usize = SOURCE_RATE as usize / 5;

/// An open session. Dropping it closes the connection.
pub struct Session {
    commands: mpsc::Sender<Command>,
    result: mpsc::Receiver<Result<String, Failure>>,
    thread: Option<JoinHandle<()>>,
    /// Whisper-family sessions take one language and report none back.
    language: Option<String>,
}

impl Session {
    /// Connects and waits until the server has accepted the session settings.
    /// `on_partial` gets the text so far whenever it changes, and
    /// `on_interrupted` the failure that ends the session before the commit.
    pub fn open(
        profile: &Profile,
        key: Option<&str>,
        options: &Options,
        on_partial: Box<dyn FnMut(&str) + Send>,
        on_interrupted: Box<dyn FnOnce(&Failure) + Send>,
    ) -> Result<Self, Failure> {
        if options.translate {
            return Err(Failure::RealtimeTranslation);
        }
        let model = profile.selected_model_id.trim();
        if model.is_empty() {
            return Err(Failure::NotConfigured(failure::NO_TRANSCRIPTION_MODEL));
        }
        let url = endpoint::realtime_url(profile)?;
        let withheld = withholds_api_key(&url, key);
        let deadline = Instant::now() + OPEN_TIME;
        let mut socket =
            connect(&url, key, deadline).map_err(|f| f.explain_withheld_key(withheld))?;
        let live = profile.uses_live_protocol();
        let hints = if live {
            live_languages(options)
        } else {
            batch::language_hint(options.language.as_deref())
                .map(|l| vec![l.to_owned()])
                .unwrap_or_default()
        };
        let update = session_update(model, live, &hints, options.prompt.as_deref());
        let mut realtime = Realtime::new(update);
        let ready_by = deadline.min(Instant::now() + READY_TIMEOUT);
        exchange::open(&mut socket, &mut realtime, ready_by, &|| false).map_err(from_live)?;

        let (commands, command_rx) = mpsc::channel();
        let (result_tx, result) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("realtime-session".into())
            .spawn(move || {
                let outcome = run(socket, realtime, command_rx, on_partial, on_interrupted);
                let _ = result_tx.send(outcome);
            })
            .map_err(failure::network)?;
        Ok(Self {
            commands,
            result,
            thread: Some(thread),
            language: if live { None } else { hints.into_iter().next() },
        })
    }

    pub fn send_audio(&self, samples: Vec<f32>) {
        // A closed session reports its failure in `finish`.
        let _ = self.commands.send(Command::Audio(samples));
    }

    /// Commits the audio, `samples` samples in all, and waits for its final
    /// transcript.
    pub fn finish(mut self, samples: usize) -> Result<Transcript, Failure> {
        let _ = self.commands.send(Command::Commit);
        let limit = FINAL_TIME + batch::audio_length(samples);
        let text = match self.result.recv_timeout(limit) {
            Ok(result) => result?,
            Err(RecvTimeoutError::Timeout) => return Err(from_live(LiveError::Unfinished)),
            Err(RecvTimeoutError::Disconnected) => return Err(interrupted()),
        };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        Ok(Transcript {
            text,
            language: self.language.take(),
            duration_seconds: None,
            no_speech_probability: None,
            segments: Vec::new(),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Closing the channel ends the thread at its next poll.
        let (closed, _) = mpsc::channel();
        self.commands = closed;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn interrupted() -> Failure {
    Failure::Realtime("Live transcription was interrupted or returned an invalid response.")
}

/// Opens the WebSocket with a connect timeout, the key under the key rule and
/// TLS from the same roots as the HTTP requests, by `deadline`.
fn connect(url: &str, key: Option<&str>, deadline: Instant) -> Result<Socket, Failure> {
    let parts = server_url::parse(url).map_err(|_| Failure::NotConfigured(failure::INVALID_URL))?;
    let port = parts
        .port
        .unwrap_or(if parts.scheme == "wss" { 443 } else { 80 });
    let headers = endpoint::authentication_headers(url, key);
    socket::connect(url, parts.host, port, &headers, deadline)
        .map_err(|e| from_live(LiveError::Socket(e)))
}

/// The failure of a live session, in the words this plugin has always used.
fn from_live(error: LiveError) -> Failure {
    match error {
        LiveError::Socket(SocketError::Status { status, body }) => {
            failure::from_status(status, &body)
        }
        LiveError::Socket(SocketError::Timeout) => failure::timeout(),
        LiveError::Socket(SocketError::Network(reason)) => failure::network(reason),
        LiveError::Socket(SocketError::Invalid(text)) => Failure::NotConfigured(text),
        LiveError::Socket(SocketError::Broken) | LiveError::Closed | LiveError::Dropped => {
            interrupted()
        }
        LiveError::Rejected(reason) => Failure::RealtimeRejected(reason),
        LiveError::NotReady => {
            Failure::Realtime("The server did not acknowledge the live session settings.")
        }
        LiveError::Silent => {
            Failure::Realtime("The server stopped answering the live transcription.")
        }
        LiveError::Unfinished => {
            Failure::Realtime("The server did not confirm the final transcript.")
        }
    }
}

/// The session thread: the shared exchange, which ends with the committed
/// item's transcript. A failure before the host asks for the commit goes to
/// `on_interrupted` as well, unless the session was dropped.
fn run(
    socket: Socket,
    mut realtime: Realtime,
    commands: mpsc::Receiver<Command>,
    mut on_partial: Box<dyn FnMut(&str) + Send>,
    on_interrupted: Box<dyn FnOnce(&Failure) + Send>,
) -> Result<String, Failure> {
    let mut ending = Ending::default();
    let outcome = exchange::exchange(
        socket,
        &mut realtime,
        &commands,
        &mut *on_partial,
        &mut |_| {},
        &mut ending,
    )
    .map(|()| realtime.text())
    .map_err(from_live);
    if let Err(failure) = &outcome
        && !ending.committed
        && !ending.dropped
    {
        on_interrupted(failure);
    }
    outcome
}

/// OpenAI's realtime events: the session settings first, audio as appends
/// of 24 kHz PCM16, and a commit at the end.
struct Realtime {
    /// The `session.update` still to send.
    update: Option<Value>,
    collector: Collector,
    upsampler: Upsampler,
}

impl Realtime {
    fn new(update: Value) -> Self {
        Self {
            update: Some(update),
            collector: Collector::default(),
            upsampler: Upsampler::default(),
        }
    }
}

impl Protocol for Realtime {
    fn opening(&mut self) -> Vec<Message> {
        self.update
            .take()
            .map(|update| vec![Message::Text(update.to_string().into())])
            .unwrap_or_default()
    }

    fn ready(&self) -> bool {
        self.collector.session_ready
    }

    fn chunk(&self) -> usize {
        CHUNK_SAMPLES
    }

    fn audio(&mut self, samples: &[f32]) -> Message {
        let pcm = self.upsampler.push(samples);
        Message::Text(audio_append(&pcm).to_string().into())
    }

    fn rest(&mut self, samples: &[f32]) -> Option<Message> {
        let mut pcm = self.upsampler.push(samples);
        pcm.extend(self.upsampler.finish());
        (!pcm.is_empty()).then(|| Message::Text(audio_append(&pcm).to_string().into()))
    }

    fn end(&mut self) -> Vec<Message> {
        let commit = json!({"type": "input_audio_buffer.commit"}).to_string();
        vec![Message::Text(commit.into())]
    }

    fn heard(&mut self, event: &str) {
        self.collector.apply(event);
    }

    fn error(&mut self) -> Option<String> {
        self.collector.error.take()
    }

    fn text(&self) -> String {
        self.collector.current_text()
    }

    fn is_final(&self) -> bool {
        self.collector.is_final()
    }
}

/// `input_audio_buffer.append` with 24 kHz PCM16 in base64.
pub fn audio_append(pcm: &[i16]) -> Value {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({
        "type": "input_audio_buffer.append",
        "audio": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// The languages a Live Transcribe session gets, as on macOS: the chosen
/// language, then the hints, each once and without the `auto` sentinel.
pub fn live_languages(options: &batch::Options) -> Vec<String> {
    let mut languages: Vec<String> = Vec::new();
    let candidates = options.language.iter().chain(&options.language_hints);
    for language in candidates.filter_map(|l| batch::language_hint(Some(l))) {
        if !languages.iter().any(|l| l.eq_ignore_ascii_case(language)) {
            languages.push(language.to_owned());
        }
    }
    languages
}

/// The `session.update` that opens a transcription session. Live Transcribe
/// models take language hints and a prompt; Whisper-family models one language.
pub fn session_update(model: &str, live: bool, hints: &[String], prompt: Option<&str>) -> Value {
    let mut transcription = json!({"model": model});
    if live {
        if !hints.is_empty() {
            transcription["languages"] = json!(hints);
        }
        if let Some(prompt) = prompt.map(str::trim).filter(|p| !p.is_empty()) {
            transcription["prompt"] = json!(prompt);
        }
    } else if let Some(language) = hints.first() {
        transcription["language"] = json!(language);
    }
    json!({
        "type": "session.update",
        "session": {
            "type": "transcription",
            "audio": {
                "input": {
                    "format": {"type": "audio/pcm", "rate": TARGET_RATE},
                    "transcription": transcription,
                    "turn_detection": null,
                }
            }
        }
    })
}

const UNIDENTIFIED_ITEM: &str = "__unidentified_item__";

/// Collects the transcript from the session's events, as the Windows app's
/// collector does: completed items in order, then items still in progress.
#[derive(Default)]
pub struct Collector {
    completed_order: Vec<String>,
    completed: HashMap<String, String>,
    deltas: HashMap<String, String>,
    committed_item: Option<String>,
    completed_items: HashSet<String>,
    pub session_ready: bool,
    pub error: Option<String>,
}

impl Collector {
    pub fn apply(&mut self, event: &str) {
        let Ok(event) = serde_json::from_str::<Value>(event) else {
            self.error = Some("invalid event".into());
            return;
        };
        let item = event["item_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or(UNIDENTIFIED_ITEM)
            .to_owned();
        match event["type"].as_str().unwrap_or_default() {
            "conversation.item.input_audio_transcription.delta" => {
                if !self.completed.contains_key(&item) {
                    let delta = event["delta"].as_str().unwrap_or_default();
                    self.deltas.entry(item).or_default().push_str(delta);
                }
            }
            "conversation.item.input_audio_transcription.completed" => {
                self.completed_items.insert(item.clone());
                if !self.completed.contains_key(&item) {
                    let transcript = event["transcript"].as_str().unwrap_or_default().trim();
                    self.completed_order.push(item.clone());
                    self.completed.insert(item.clone(), transcript.to_owned());
                    self.deltas.remove(&item);
                }
            }
            "input_audio_buffer.committed" => self.committed_item = Some(item),
            "session.updated" | "transcription_session.updated" => self.session_ready = true,
            "conversation.item.input_audio_transcription.failed" | "error" => {
                self.error = Some(error_message(&event));
            }
            _ => {}
        }
    }

    /// The committed item has its final transcript.
    pub fn is_final(&self) -> bool {
        self.committed_item
            .as_ref()
            .is_some_and(|item| self.completed_items.contains(item))
    }

    pub fn current_text(&self) -> String {
        let mut parts: Vec<&str> = self
            .completed_order
            .iter()
            .filter_map(|id| self.completed.get(id).map(String::as_str))
            .collect();
        let mut open: Vec<(&String, &String)> = self
            .deltas
            .iter()
            .filter(|(id, text)| !self.completed.contains_key(*id) && !text.trim().is_empty())
            .collect();
        open.sort_by_key(|(id, _)| *id);
        parts.extend(open.into_iter().map(|(_, text)| text.as_str()));
        parts.join(" ").trim().to_owned()
    }
}

fn error_message(event: &Value) -> String {
    let error = &event["error"];
    error["message"]
        .as_str()
        .or_else(|| error["type"].as_str())
        .or_else(|| error.as_str())
        .or_else(|| event["message"].as_str())
        .unwrap_or("realtime transcription failed")
        .to_owned()
}

/// Linear 16 to 24 kHz conversion that gives, however the audio is split, the
/// same samples as the Windows app's conversion of the whole recording.
#[derive(Default)]
pub struct Upsampler {
    /// Source samples seen so far.
    seen: u64,
    /// The last of them.
    last: i16,
    /// The next output sample.
    next: u64,
}

impl Upsampler {
    pub fn push(&mut self, samples: &[f32]) -> Vec<i16> {
        let chunk: Vec<i16> = pcm16(samples).collect();
        let start = self.seen;
        let total = start + chunk.len() as u64;
        let sample = |index: u64, last: i16| -> f64 {
            if index < start {
                f64::from(last)
            } else {
                f64::from(chunk[(index - start) as usize])
            }
        };
        let mut out = Vec::with_capacity(chunk.len() * 3 / 2 + 1);
        loop {
            let lower = self.next * 2 / 3;
            if lower + 1 >= total {
                break;
            }
            let fraction = (self.next * 2 % 3) as f64 / 3.0;
            let (a, b) = (sample(lower, self.last), sample(lower + 1, self.last));
            out.push(round(a + (b - a) * fraction));
            self.next += 1;
        }
        if let Some(last) = chunk.last() {
            self.last = *last;
        }
        self.seen = total;
        out
    }

    /// The samples at the end that need no later audio.
    pub fn finish(&mut self) -> Vec<i16> {
        if self.seen == 0 {
            return Vec::new();
        }
        let count = (self.seen * 3).div_ceil(2);
        let mut out = Vec::new();
        while self.next < count {
            out.push(self.last);
            self.next += 1;
        }
        out
    }
}

fn round(value: f64) -> i16 {
    value
        .round()
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Windows app's conversion of a whole recording.
    fn reference(source: &[i16]) -> Vec<i16> {
        let n = source.len();
        let count = ((n as f64) * 1.5).round().max(1.0) as usize;
        (0..count)
            .map(|t| {
                let position = t as f64 * 16_000.0 / 24_000.0;
                let lower = (position.floor() as usize).min(n - 1);
                let upper = (lower + 1).min(n - 1);
                let fraction = position - lower as f64;
                let (a, b) = (f64::from(source[lower]), f64::from(source[upper]));
                round(a + (b - a) * fraction)
            })
            .collect()
    }

    #[test]
    fn upsamples_like_the_windows_app_however_the_audio_is_split() {
        let samples: Vec<f32> = (0..1001).map(|i| ((i as f32) * 0.37).sin() * 0.8).collect();
        let pcm: Vec<i16> = pcm16(&samples).collect();
        let expected = reference(&pcm);
        for split in [1, 2, 3, 7, 160, 1600, 5000] {
            let mut upsampler = Upsampler::default();
            let mut out = Vec::new();
            for chunk in samples.chunks(split) {
                out.extend(upsampler.push(chunk));
            }
            out.extend(upsampler.finish());
            assert_eq!(out.len(), expected.len(), "split {split}");
            for (i, (a, b)) in out.iter().zip(&expected).enumerate() {
                assert!((a - b).abs() <= 1, "split {split}, sample {i}: {a} vs {b}");
            }
        }
        let mut empty = Upsampler::default();
        assert!(empty.push(&[]).is_empty() && empty.finish().is_empty());
    }

    #[test]
    fn session_update_follows_the_model_family() {
        let hints = vec!["de".to_owned()];
        let live = session_update("gpt-live-transcribe", true, &hints, Some("Names: Ada"));
        let input = &live["session"]["audio"]["input"];
        assert_eq!(live["type"], "session.update");
        assert_eq!(live["session"]["type"], "transcription");
        assert_eq!(input["format"], json!({"type": "audio/pcm", "rate": 24000}));
        assert_eq!(input["turn_detection"], Value::Null);
        assert_eq!(
            input["transcription"],
            json!({"model": "gpt-live-transcribe", "languages": ["de"], "prompt": "Names: Ada"})
        );
        let whisper = session_update("gpt-realtime-whisper", false, &hints, Some("ignored"));
        assert_eq!(
            whisper["session"]["audio"]["input"]["transcription"],
            json!({"model": "gpt-realtime-whisper", "language": "de"})
        );
        let options = batch::Options {
            language_hints: vec!["de".into(), " en ".into(), "DE".into(), "auto".into()],
            ..batch::Options::default()
        };
        assert_eq!(live_languages(&options), ["de", "en"]);
        let bare = session_update("m", true, &[], None);
        assert_eq!(
            bare["session"]["audio"]["input"]["transcription"],
            json!({"model": "m"})
        );
    }

    #[test]
    fn sends_the_settings_once_and_the_commit_behind_the_rest_of_the_audio() {
        use std::io::Cursor;
        use tw_cloud_plugin::live::exchange::Outgoing;
        use tw_cloud_plugin::live::tungstenite::WebSocket;
        use tw_cloud_plugin::live::tungstenite::protocol::Role;

        let mut realtime = Realtime::new(json!({"type": "session.update"}));
        assert_eq!(realtime.opening().len(), 1);
        assert!(realtime.opening().is_empty());
        assert!(!realtime.ready());
        realtime.heard(&event(json!({"type": "session.updated"})));
        assert!(realtime.ready());

        // A chunk and a half: one append, then the rest and the commit.
        let mut socket = WebSocket::from_raw_socket(Cursor::new(Vec::new()), Role::Client, None);
        let mut outgoing = Outgoing::default();
        outgoing.pending = vec![0.25; CHUNK_SAMPLES * 3 / 2];
        outgoing
            .pump(&mut socket, &mut realtime, true, Instant::now())
            .unwrap();
        assert!(outgoing.end_sent());
        let sent = socket.get_ref().get_ref().clone();
        let mut server = WebSocket::from_raw_socket(Cursor::new(sent), Role::Server, None);
        let events: Vec<Value> = std::iter::from_fn(|| server.read().ok())
            .map(|message| serde_json::from_str(message.to_text().unwrap()).unwrap())
            .collect();
        let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            [
                "input_audio_buffer.append",
                "input_audio_buffer.append",
                "input_audio_buffer.commit"
            ]
        );
        // All of the audio at 24 kHz, the samples that waited included.
        let bytes: usize = events[..2]
            .iter()
            .map(|e| {
                let audio = e["audio"].as_str().unwrap();
                base64::engine::general_purpose::STANDARD
                    .decode(audio)
                    .unwrap()
                    .len()
            })
            .sum();
        assert_eq!(bytes / 2, CHUNK_SAMPLES * 3 / 2 * 3 / 2);
        // Without audio, the commit goes alone.
        assert!(Realtime::new(json!({})).rest(&[]).is_none());
    }

    #[test]
    fn appends_base64_pcm() {
        let append = audio_append(&[1, -2]);
        assert_eq!(append["type"], "input_audio_buffer.append");
        assert_eq!(append["audio"], "AQD+/w==");
    }

    fn event(value: Value) -> String {
        value.to_string()
    }

    #[test]
    fn waits_for_the_committed_items_final_transcript() {
        let mut c = Collector::default();
        c.apply(&event(json!({"type": "session.updated"})));
        assert!(c.session_ready);
        c.apply(&event(json!({"type": "conversation.item.input_audio_transcription.delta", "item_id": "a", "delta": "Hel"})));
        c.apply(&event(json!({"type": "conversation.item.input_audio_transcription.delta", "item_id": "a", "delta": "lo"})));
        assert_eq!(c.current_text(), "Hello");
        assert!(!c.is_final());
        c.apply(&event(
            json!({"type": "input_audio_buffer.committed", "item_id": "a"}),
        ));
        assert!(!c.is_final());
        c.apply(&event(json!({"type": "conversation.item.input_audio_transcription.completed", "item_id": "a", "transcript": " Hello. "})));
        assert!(c.is_final());
        assert_eq!(c.current_text(), "Hello.");
        // A repeated final changes nothing.
        c.apply(&event(json!({"type": "conversation.item.input_audio_transcription.completed", "item_id": "a", "transcript": "Other"})));
        c.apply(&event(json!({"type": "conversation.item.input_audio_transcription.delta", "item_id": "a", "delta": "late"})));
        assert_eq!(c.current_text(), "Hello.");
    }

    #[test]
    fn missing_item_ids_still_complete_the_session_in_either_order() {
        for completed_first in [false, true] {
            let mut c = Collector::default();
            let committed = event(json!({"type": "input_audio_buffer.committed"}));
            let completed = event(
                json!({"type": "conversation.item.input_audio_transcription.completed", "transcript": "Done"}),
            );
            if completed_first {
                c.apply(&completed);
                c.apply(&committed);
            } else {
                c.apply(&committed);
                c.apply(&completed);
            }
            assert!(c.is_final());
            assert_eq!(c.current_text(), "Done");
        }
        let mut deltas = Collector::default();
        for delta in ["One", " two"] {
            deltas.apply(&event(json!({"type": "conversation.item.input_audio_transcription.delta", "delta": delta})));
        }
        assert_eq!(deltas.current_text(), "One two");
    }

    #[test]
    fn keeps_the_servers_error() {
        let mut c = Collector::default();
        c.apply(&event(json!({"type": "error", "error": {"type": "invalid_request_error", "message": "Unknown model"}})));
        assert_eq!(c.error.as_deref(), Some("Unknown model"));
        let mut failed = Collector::default();
        failed.apply(&event(json!({"type": "conversation.item.input_audio_transcription.failed", "error": {"type": "server_error"}})));
        assert_eq!(failed.error.as_deref(), Some("server_error"));
        let mut garbage = Collector::default();
        garbage.apply("not json");
        assert!(garbage.error.is_some());
    }
}
