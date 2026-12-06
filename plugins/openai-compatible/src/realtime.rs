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
//! connection that drops without a word is noticed within [`SILENCE_LIMIT`].

use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};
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
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the server has to accept the session settings.
const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the server has, besides the length of the audio, to send the
/// final transcript after the commit.
const FINAL_TIME: Duration = Duration::from_secs(10);
/// How often the session thread looks for new audio while it waits for events.
/// A write waits no longer for room in the send buffer.
const POLL: Duration = Duration::from_millis(20);
/// Windows refuses larger messages.
const MAX_MESSAGE: usize = 1 << 20;
/// 200 ms of source audio per `input_audio_buffer.append`, as on Windows.
const CHUNK_SAMPLES: usize = SOURCE_RATE as usize / 5;
/// How much faster than real time the audio goes out. OpenAI's sessions send
/// the final transcript about six seconds after the commit with what they
/// have transcribed by then, and they transcribe at about four times real
/// time: a 52-second recording sent at once came back with only its first
/// 28 seconds.
const PACE: u32 = 3;
/// How much audio may go out at once, as after a stall, before the pace
/// holds it back.
const HEAD_START: Duration = Duration::from_secs(2);
/// How often the session pings the server until the commit.
const PING_EVERY: Duration = Duration::from_secs(2);
/// How long the server may send nothing, not even a pong, before the commit
/// until the session counts as broken off. Without the pings, a connection
/// that dropped its packets showed only once the send buffer was full, after
/// about half a minute. After the commit a server may take its time, as a
/// local one does while it transcribes.
const SILENCE_LIMIT: Duration = Duration::from_secs(10);

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

enum Command {
    Audio(Vec<f32>),
    Commit,
}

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
        send(&mut socket, update.to_string())?;
        let mut collector = Collector::default();
        wait_until_ready(&mut socket, &mut collector, deadline)?;

        let (commands, command_rx) = mpsc::channel();
        let (result_tx, result) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("realtime-session".into())
            .spawn(move || {
                let outcome = run(socket, collector, command_rx, on_partial, on_interrupted);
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
            Err(RecvTimeoutError::Timeout) => {
                return Err(Failure::Realtime(
                    "The server did not confirm the final transcript.",
                ));
            }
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
    let addresses = resolve(parts.host, port, deadline)?;
    let mut last_error = None;
    let mut stream = None;
    for address in addresses {
        let left = time_left(deadline)?;
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT.min(left)) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(e) => last_error = Some(e),
        }
    }
    let stream = stream.ok_or_else(|| {
        failure::network(last_error.map_or_else(|| "no address".to_owned(), |e| e.to_string()))
    })?;
    let timeout = READY_TIMEOUT.min(time_left(deadline)?);
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
        .and_then(|()| stream.set_nodelay(true))
        .map_err(failure::network)?;

    let mut request = url
        .into_client_request()
        .map_err(|_| Failure::NotConfigured(failure::INVALID_URL))?;
    for (name, value) in endpoint::authentication_headers(url, key) {
        let value = value
            .parse()
            .map_err(|_| Failure::NotConfigured(failure::INVALID_KEY))?;
        request.headers_mut().insert(name, value);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    match tungstenite::client_tls_with_config(request, stream, Some(config), None) {
        Ok((socket, _)) => Ok(socket),
        Err(tungstenite::HandshakeError::Failure(error)) => Err(from_socket_error(error)),
        Err(tungstenite::HandshakeError::Interrupted(_)) => Err(failure::timeout()),
    }
}

/// The server's addresses. A lookup takes no timeout, so it runs in a thread
/// of its own, which the session leaves behind at the deadline.
fn resolve(host: &str, port: u16, deadline: Instant) -> Result<Vec<SocketAddr>, Failure> {
    let (found, addresses) = mpsc::channel();
    let host = host.to_owned();
    std::thread::Builder::new()
        .name("realtime-lookup".into())
        .spawn(move || {
            let looked_up = (host.as_str(), port).to_socket_addrs();
            let _ = found.send(looked_up.map(Iterator::collect));
        })
        .map_err(failure::network)?;
    match addresses.recv_timeout(time_left(deadline)?) {
        Ok(addresses) => addresses.map_err(failure::network),
        Err(_) => Err(failure::timeout()),
    }
}

/// The time until `deadline`; a timeout once it has passed.
fn time_left(deadline: Instant) -> Result<Duration, Failure> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(failure::timeout())
    } else {
        Ok(left)
    }
}

fn from_socket_error(error: tungstenite::Error) -> Failure {
    match error {
        tungstenite::Error::Http(response) => {
            let body = response
                .body()
                .as_deref()
                .map(String::from_utf8_lossy)
                .unwrap_or_default();
            failure::from_status(response.status().as_u16(), &body)
        }
        tungstenite::Error::Io(e) if waits(&e) => failure::timeout(),
        tungstenite::Error::Io(e) => failure::network(e),
        tungstenite::Error::Tls(e) => failure::network(e),
        _ => interrupted(),
    }
}

fn send(socket: &mut Socket, text: String) -> Result<(), Failure> {
    socket
        .send(Message::Text(text.into()))
        .map_err(from_socket_error)
}

/// Sends `message` during the exchange; false while the connection takes
/// nothing. The message then stays queued for the next write or flush, and
/// the heartbeat decides when the connection is gone.
fn queue<S: Read + Write>(socket: &mut WebSocket<S>, message: Message) -> Result<bool, Failure> {
    match socket.send(message) {
        Ok(()) => Ok(true),
        Err(tungstenite::Error::Io(e)) if waits(&e) => Ok(false),
        Err(error) => Err(from_socket_error(error)),
    }
}

/// Writes what is still queued; true once the connection took all of it.
fn flushed<S: Read + Write>(socket: &mut WebSocket<S>) -> Result<bool, Failure> {
    match socket.flush() {
        Ok(()) => Ok(true),
        Err(tungstenite::Error::Io(e)) if waits(&e) => Ok(false),
        Err(error) => Err(from_socket_error(error)),
    }
}

/// The connection took or had nothing within its timeout.
fn waits(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

fn tcp(socket: &Socket) -> Option<&TcpStream> {
    match socket.get_ref() {
        MaybeTlsStream::Plain(stream) => Some(stream),
        MaybeTlsStream::Rustls(stream) => Some(stream.get_ref()),
        _ => None,
    }
}

fn set_read_timeout(socket: &Socket, timeout: Duration) {
    if let Some(stream) = tcp(socket) {
        let _ = stream.set_read_timeout(Some(timeout));
    }
}

fn wait_until_ready(
    socket: &mut Socket,
    collector: &mut Collector,
    deadline: Instant,
) -> Result<(), Failure> {
    let deadline = deadline.min(Instant::now() + READY_TIMEOUT);
    while !collector.session_ready {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Failure::Realtime(
                "The server did not acknowledge the live session settings.",
            ));
        }
        set_read_timeout(socket, left);
        match socket.read() {
            Ok(Message::Text(text)) => {
                collector.apply(text.as_str());
                if let Some(error) = collector.error.take() {
                    return Err(rejected(&error));
                }
            }
            Ok(Message::Close(_)) => return Err(interrupted()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if waits(&e) => {}
            Err(error) => return Err(from_socket_error(error)),
        }
    }
    Ok(())
}

fn rejected(message: &str) -> Failure {
    Failure::RealtimeRejected(message.to_owned())
}

/// The session thread: sends audio as it comes, at most at [`PACE`], reads
/// events in between, and ends with the committed item's transcript. A
/// failure before the host asks for the commit goes to `on_interrupted` as
/// well, unless the session was dropped.
fn run(
    socket: Socket,
    collector: Collector,
    commands: mpsc::Receiver<Command>,
    on_partial: Box<dyn FnMut(&str) + Send>,
    on_interrupted: Box<dyn FnOnce(&Failure) + Send>,
) -> Result<String, Failure> {
    let mut committed = false;
    let mut dropped = false;
    let outcome = exchange(
        socket,
        collector,
        &commands,
        on_partial,
        &mut committed,
        &mut dropped,
    );
    if let Err(failure) = &outcome
        && !committed
        && !dropped
    {
        on_interrupted(failure);
    }
    outcome
}

fn exchange(
    mut socket: Socket,
    mut collector: Collector,
    commands: &mpsc::Receiver<Command>,
    mut on_partial: Box<dyn FnMut(&str) + Send>,
    committed: &mut bool,
    dropped: &mut bool,
) -> Result<String, Failure> {
    // Over TLS every read first writes what is still queued. A write that
    // waited longer for room in a full send buffer would hold up the
    // heartbeat: with ten seconds, the session noticed a silent connection
    // only after half a minute.
    if let Some(stream) = tcp(&socket) {
        let _ = stream.set_read_timeout(Some(POLL));
        let _ = stream.set_write_timeout(Some(POLL));
    }
    let mut outgoing = Outgoing::default();
    let mut heartbeat = Heartbeat::new(Instant::now());
    let mut last_partial = String::new();
    loop {
        loop {
            match commands.try_recv() {
                Ok(Command::Audio(samples)) if !*committed => outgoing.pending.extend(samples),
                Ok(Command::Audio(_)) => {}
                // The commit goes out after the audio before it.
                Ok(Command::Commit) => *committed = true,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    *dropped = true;
                    let _ = socket.close(None);
                    return Err(interrupted());
                }
            }
        }
        outgoing.pump(&mut socket, *committed, Instant::now())?;
        if !outgoing.commit_sent() {
            let now = Instant::now();
            if heartbeat.lost(now) {
                // Closing would wait on a connection that takes nothing.
                return Err(Failure::Realtime(
                    "The server stopped answering the live transcription.",
                ));
            }
            // A ping would only wait behind what the connection does not
            // take; the next one goes once it takes data again.
            if !outgoing.blocked && heartbeat.ping_due(now) {
                let taken = queue(&mut socket, Message::Ping(Vec::new().into()))?;
                outgoing.took(taken);
            }
        }
        let read = socket.read();
        if read.is_ok() {
            heartbeat.heard(Instant::now());
        }
        match read {
            Ok(Message::Text(text)) => {
                collector.apply(text.as_str());
                if let Some(error) = collector.error.take() {
                    let _ = socket.close(None);
                    return Err(rejected(&error));
                }
                let current = collector.current_text();
                if current != last_partial && !current.is_empty() {
                    on_partial(&current);
                    last_partial = current;
                }
                if collector.is_final() {
                    let _ = socket.close(None);
                    return Ok(collector.current_text());
                }
            }
            Ok(Message::Close(_)) => return Err(interrupted()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if waits(&e) => {
                // Sends what is still queued: audio the connection did not
                // take yet, or a pong to the server's ping.
                let taken = flushed(&mut socket)?;
                outgoing.took(taken);
            }
            Err(error) => return Err(from_socket_error(error)),
        }
    }
}

/// The audio and the commit on their way to the server, at most at
/// [`PACE`]. While the connection takes nothing, no more audio joins what
/// waits in the WebSocket, so that once it takes data again the pace still
/// holds back the audio that came meanwhile, rather than all of it going out
/// at once.
#[derive(Default)]
struct Outgoing {
    /// Audio not sent yet.
    pending: Vec<f32>,
    upsampler: Upsampler,
    pacer: Pacer,
    /// A message waits for room in the send buffer.
    blocked: bool,
    /// The commit is queued, behind the rest of the audio.
    commit_queued: bool,
    /// The connection took the commit.
    commit_sent: bool,
}

impl Outgoing {
    /// Sends what may go out at `now`, and once the host asked for the
    /// commit, the rest of the audio and the commit.
    fn pump<S: Read + Write>(
        &mut self,
        socket: &mut WebSocket<S>,
        committed: bool,
        now: Instant,
    ) -> Result<(), Failure> {
        if self.blocked {
            let taken = flushed(socket)?;
            self.took(taken);
        }
        while !self.blocked
            && self.pending.len() >= CHUNK_SAMPLES
            && self.pacer.take(CHUNK_SAMPLES, now)
        {
            let chunk: Vec<f32> = self.pending.drain(..CHUNK_SAMPLES).collect();
            let pcm = self.upsampler.push(&chunk);
            let taken = send_audio(socket, &pcm)?;
            self.took(taken);
        }
        if committed
            && !self.commit_queued
            && !self.blocked
            && self.pending.len() < CHUNK_SAMPLES
            && self.pacer.take(self.pending.len(), now)
        {
            let mut rest = self.upsampler.push(&self.pending);
            self.pending.clear();
            rest.extend(self.upsampler.finish());
            send_audio(socket, &rest)?;
            // Right behind the rest; the connection takes them in order.
            let commit = json!({"type": "input_audio_buffer.commit"}).to_string();
            self.commit_queued = true;
            let taken = queue(socket, Message::Text(commit.into()))?;
            self.took(taken);
        }
        Ok(())
    }

    /// Notes whether the connection took everything that was queued.
    fn took(&mut self, all: bool) {
        self.blocked = !all;
        if all && self.commit_queued {
            self.commit_sent = true;
        }
    }

    /// The connection took the commit: from then on the server may take its
    /// time for the final transcript.
    fn commit_sent(&self) -> bool {
        self.commit_sent
    }
}

/// Sends an append of `pcm`; false while the connection takes nothing.
fn send_audio<S: Read + Write>(socket: &mut WebSocket<S>, pcm: &[i16]) -> Result<bool, Failure> {
    if pcm.is_empty() {
        return Ok(true);
    }
    queue(socket, Message::Text(audio_append(pcm).to_string().into()))
}

/// Holds the audio back to [`PACE`] times real time, with up to
/// [`HEAD_START`] at once.
pub struct Pacer {
    /// The audio that may go out now.
    budget: Duration,
    last: Option<Instant>,
}

impl Default for Pacer {
    fn default() -> Self {
        Self {
            budget: HEAD_START,
            last: None,
        }
    }
}

impl Pacer {
    /// True, and taken from the budget, when `samples` source samples may go
    /// out at `now`.
    pub fn take(&mut self, samples: usize, now: Instant) -> bool {
        if let Some(last) = self.last {
            let earned = now.saturating_duration_since(last) * PACE;
            self.budget = (self.budget + earned).min(HEAD_START);
        }
        self.last = Some(now);
        let cost = batch::audio_length(samples);
        if cost > self.budget {
            return false;
        }
        self.budget -= cost;
        true
    }
}

/// Pings the server every [`PING_EVERY`] and notices when it has sent
/// nothing for [`SILENCE_LIMIT`].
pub struct Heartbeat {
    heard: Instant,
    pinged: Instant,
}

impl Heartbeat {
    pub fn new(now: Instant) -> Self {
        Self {
            heard: now,
            pinged: now,
        }
    }

    /// Something came from the server at `now`: a pong, an event or its
    /// own ping.
    pub fn heard(&mut self, now: Instant) {
        self.heard = now;
    }

    /// True when a ping is due at `now`, which then counts as sent.
    pub fn ping_due(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.pinged) < PING_EVERY {
            return false;
        }
        self.pinged = now;
        true
    }

    /// The server has sent nothing for [`SILENCE_LIMIT`].
    pub fn lost(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.heard) >= SILENCE_LIMIT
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

/// 16-bit samples, rounded like the WAV files of the batch upload.
pub fn pcm16(samples: &[f32]) -> impl Iterator<Item = i16> + '_ {
    samples.iter().map(|&sample| {
        let sample = if sample.is_finite() { sample } else { 0.0 };
        let scaled = (f64::from(sample.clamp(-1.0, 1.0)) * 32768.0).round_ties_even();
        scaled.clamp(-32768.0, 32767.0) as i16
    })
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
    fn paces_the_audio_to_three_times_real_time_after_a_head_start() {
        let second = SOURCE_RATE as usize;
        let start = Instant::now();
        let mut pacer = Pacer::default();
        // Two seconds go out at once, then nothing more.
        assert!(pacer.take(2 * second, start));
        assert!(!pacer.take(CHUNK_SAMPLES, start));
        // Half a second later, one and a half more.
        let later = start + Duration::from_millis(500);
        assert!(pacer.take(3 * second / 2, later));
        assert!(!pacer.take(CHUNK_SAMPLES, later));
        // A long stall earns no more than the head start.
        let stalled = later + Duration::from_secs(60);
        assert!(pacer.take(2 * second, stalled));
        assert!(!pacer.take(CHUNK_SAMPLES, stalled));
        // Audio that comes in real time is never held back.
        let mut live = Pacer::default();
        for step in 0..600 {
            let now = start + Duration::from_millis(200 * step);
            assert!(live.take(CHUNK_SAMPLES, now), "chunk {step}");
        }
    }

    #[test]
    fn a_whole_recording_takes_a_third_of_its_length() {
        // 52 seconds at once, as after the recording, sent whenever the
        // session thread looks.
        let start = Instant::now();
        let mut pacer = Pacer::default();
        let mut left = 52 * SOURCE_RATE as usize;
        let mut now = start;
        while left > 0 {
            while left >= CHUNK_SAMPLES && pacer.take(CHUNK_SAMPLES, now) {
                left -= CHUNK_SAMPLES;
            }
            if left > 0 {
                now += POLL;
            }
        }
        let took = now - start;
        assert!(
            took >= Duration::from_millis(16_600) && took <= Duration::from_millis(16_800),
            "{took:?}"
        );
    }

    #[test]
    fn a_server_silent_for_ten_seconds_counts_as_gone() {
        let start = Instant::now();
        let mut heartbeat = Heartbeat::new(start);
        let mut pings = 0;
        let mut lost_at = None;
        // The session looks every 20 ms; the server never answers.
        for step in 0..600 {
            let now = start + POLL * step;
            if heartbeat.lost(now) {
                lost_at = Some(now - start);
                break;
            }
            if heartbeat.ping_due(now) {
                pings += 1;
            }
        }
        assert_eq!(lost_at, Some(Duration::from_secs(10)));
        // One ping every two seconds, the first after two.
        assert_eq!(pings, 4);
        assert!(!heartbeat.lost(start + Duration::from_millis(9_980)));

        // A pong, or any other frame, starts the ten seconds anew.
        let mut answered = Heartbeat::new(start);
        answered.heard(start + Duration::from_secs(9));
        assert!(!answered.lost(start + Duration::from_secs(18)));
        assert!(answered.lost(start + Duration::from_secs(19)));
        // No two pings within two seconds.
        assert!(!answered.ping_due(start + Duration::from_millis(1_999)));
        assert!(answered.ping_due(start + Duration::from_secs(2)));
        assert!(!answered.ping_due(start + Duration::from_secs(3)));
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

    /// A connection with `room` bytes of space left in its send buffer and
    /// nothing to read.
    struct Clogged {
        room: usize,
        sent: Vec<u8>,
    }

    impl Read for Clogged {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(ErrorKind::WouldBlock.into())
        }
    }

    impl Write for Clogged {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.room == 0 {
                return Err(ErrorKind::WouldBlock.into());
            }
            let taken = bytes.len().min(self.room);
            self.room -= taken;
            self.sent.extend_from_slice(&bytes[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn audio_waits_while_the_connection_takes_nothing() {
        use tungstenite::protocol::Role;

        let clogged = Clogged {
            room: 10,
            sent: Vec::new(),
        };
        let mut socket = WebSocket::from_raw_socket(clogged, Role::Client, None);
        let audio = audio_append(&[1, -2, 3]).to_string();
        // A full send buffer is no failure: the heartbeat decides.
        assert_eq!(
            queue(&mut socket, Message::Text(audio.clone().into())).ok(),
            Some(false)
        );
        assert_eq!(
            queue(&mut socket, Message::Ping(Vec::new().into())).ok(),
            Some(false)
        );
        assert_eq!(socket.get_ref().sent.len(), 10);
        assert_eq!(flushed(&mut socket).ok(), Some(false));

        // Once the connection takes data again, all of it goes out in order.
        socket.get_mut().room = usize::MAX;
        assert_eq!(flushed(&mut socket).ok(), Some(true));
        let sent = std::mem::take(&mut socket.get_mut().sent);
        let mut server = WebSocket::from_raw_socket(std::io::Cursor::new(sent), Role::Server, None);
        assert_eq!(server.read().unwrap(), Message::Text(audio.into()));
        assert_eq!(server.read().unwrap(), Message::Ping(Vec::new().into()));

        // A connection that fails for good still ends the session.
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(ErrorKind::BrokenPipe.into())
            }
        }
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut broken = WebSocket::from_raw_socket(Broken, Role::Client, None);
        assert!(queue(&mut broken, Message::Ping(Vec::new().into())).is_err());
    }

    /// The messages a client sent, as the server reads them.
    fn messages(sent: Vec<u8>) -> Vec<Message> {
        use tungstenite::protocol::Role;
        let mut server = WebSocket::from_raw_socket(std::io::Cursor::new(sent), Role::Server, None);
        std::iter::from_fn(|| server.read().ok()).collect()
    }

    #[test]
    fn a_blocked_connection_takes_no_more_audio_and_paces_it_afterwards() {
        use tungstenite::protocol::Role;

        let clogged = Clogged {
            room: 10,
            sent: Vec::new(),
        };
        let mut socket = WebSocket::from_raw_socket(clogged, Role::Client, None);
        // Twenty seconds of audio wait, as after a stall.
        let waiting = SOURCE_RATE as usize * 20;
        let mut outgoing = Outgoing {
            pending: vec![0.25; waiting],
            ..Outgoing::default()
        };
        let start = Instant::now();
        outgoing.pump(&mut socket, false, start).unwrap();
        // The first append did not fit, and nothing joins it.
        assert!(outgoing.blocked);
        assert_eq!(outgoing.pending.len(), waiting - CHUNK_SAMPLES);
        outgoing
            .pump(&mut socket, false, start + Duration::from_secs(5))
            .unwrap();
        assert_eq!(outgoing.pending.len(), waiting - CHUNK_SAMPLES);
        // Ten seconds on, the connection takes data again: the append that
        // waited goes out, and the head start, not the ten seconds since.
        socket.get_mut().room = usize::MAX;
        outgoing
            .pump(&mut socket, false, start + Duration::from_secs(10))
            .unwrap();
        assert!(!outgoing.blocked);
        let head_start = (HEAD_START.as_millis() / 200) as usize;
        let sent = messages(std::mem::take(&mut socket.get_mut().sent));
        assert_eq!(sent.len(), 1 + head_start);
        assert_eq!(
            outgoing.pending.len(),
            waiting - (1 + head_start) * CHUNK_SAMPLES
        );
    }

    #[test]
    fn the_commit_counts_once_the_connection_took_it() {
        use tungstenite::protocol::Role;

        let clogged = Clogged {
            room: 0,
            sent: Vec::new(),
        };
        let mut socket = WebSocket::from_raw_socket(clogged, Role::Client, None);
        let mut outgoing = Outgoing {
            pending: vec![0.25; CHUNK_SAMPLES / 2],
            ..Outgoing::default()
        };
        let start = Instant::now();
        outgoing.pump(&mut socket, true, start).unwrap();
        // Queued behind the rest of the audio, but not taken: the heartbeat
        // still watches the connection.
        assert!(outgoing.commit_queued && !outgoing.commit_sent());
        outgoing
            .pump(&mut socket, true, start + Duration::from_secs(1))
            .unwrap();
        assert!(!outgoing.commit_sent());
        socket.get_mut().room = usize::MAX;
        outgoing
            .pump(&mut socket, true, start + Duration::from_secs(2))
            .unwrap();
        assert!(outgoing.commit_sent());
        // A pong that waits later does not wake the heartbeat again.
        outgoing.took(false);
        assert!(outgoing.commit_sent());
        let sent = messages(std::mem::take(&mut socket.get_mut().sent));
        let types: Vec<String> = sent
            .iter()
            .map(|message| {
                let event: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
                event["type"].as_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(
            types,
            ["input_audio_buffer.append", "input_audio_buffer.commit"]
        );
    }

    #[test]
    fn opening_gives_up_by_its_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // A server that takes the connection and never answers the handshake.
        std::thread::spawn(move || {
            let held = listener.accept();
            std::thread::sleep(Duration::from_secs(5));
            drop(held);
        });
        let started = Instant::now();
        let url = format!("ws://127.0.0.1:{port}/v1/realtime");
        let opened = connect(&url, None, started + Duration::from_millis(300));
        assert!(opened.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // A deadline that has passed tries nothing.
        assert!(connect(&url, None, Instant::now()).is_err());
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
