//! The exchange of a live session once its WebSocket is open: the session's
//! opening, audio at most at [`PACE`], the server's events, a heartbeat until
//! the end of the audio is on its way, and the transcript at the end. What a
//! service sends and expects is its [`Protocol`].

use std::io::{Read, Write};
use std::sync::mpsc::{self, TryRecvError};
use std::time::{Duration, Instant};

use tungstenite::error::ProtocolError;
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, WebSocket};

use super::socket::{self, Socket, SocketError, flushed, queue, waits};
use crate::audio_length;

/// How often the session thread looks for new audio while it waits for
/// events. A write waits no longer for room in the send buffer.
pub const POLL: Duration = Duration::from_millis(20);
/// How much faster than real time the audio goes out. OpenAI's sessions
/// send the final transcript about six seconds after the commit with what
/// they have transcribed by then, and they transcribe at about four times
/// real time: a 52-second recording sent at once came back with only its
/// first 28 seconds.
pub const PACE: u32 = 3;
/// How much audio may go out at once, as after a stall, before the pace
/// holds it back.
pub const HEAD_START: Duration = Duration::from_secs(2);
/// How often the session pings the server until the end of the audio.
pub const PING_EVERY: Duration = Duration::from_secs(2);
/// How long the server may send nothing, not even a pong, before the end of
/// the audio until the session counts as broken off. Without the pings, a
/// connection that dropped its packets showed only once the send buffer was
/// full, after about half a minute. After the end a server may take its
/// time, as a local one does while it transcribes.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How long a read waits while the session opens, so that a session that is
/// dropped meanwhile stops soon.
const OPEN_POLL: Duration = Duration::from_millis(100);

/// What a service sends and expects in a live session.
pub trait Protocol {
    /// Messages to send now: once the connection is open, and after each
    /// event while the session opens, such as the settings once the server
    /// says it created the session.
    fn opening(&mut self) -> Vec<Message> {
        Vec::new()
    }

    /// The server took the session's settings; audio may go out.
    fn ready(&self) -> bool;

    /// Source samples, at 16 kHz, in each audio message.
    fn chunk(&self) -> usize;

    /// The message with one chunk of audio.
    fn audio(&mut self, samples: &[f32]) -> Message;

    /// The message with the rest of the audio at the end, shorter than a
    /// chunk, if there is any to send.
    fn rest(&mut self, samples: &[f32]) -> Option<Message>;

    /// The messages that end the audio and ask for the final transcript.
    fn end(&mut self) -> Vec<Message>;

    /// The messages that end a session dropped before its end, as for a
    /// service that bills until it hears them.
    fn goodbye(&mut self) -> Vec<Message> {
        Vec::new()
    }

    /// Takes an event of the server.
    fn heard(&mut self, event: &str);

    /// The server's refusal or failure, once it reported one.
    fn error(&mut self) -> Option<String>;

    /// The transcript so far, for the text while the user speaks.
    fn text(&self) -> String;

    /// The final transcript, once [`Protocol::is_final`] or the server
    /// closed the connection after the end.
    fn final_text(&self) -> String {
        self.text()
    }

    /// The spoken language, as a code, where the session knows it.
    fn language(&self) -> Option<String> {
        None
    }

    /// The transcript is complete.
    fn is_final(&self) -> bool;

    /// The server closed the connection after the end of the audio, with
    /// 1000 or without a close frame; true when that completes the
    /// transcript, as it does for services that close once they sent the
    /// last of it. Any other close code is a failure.
    fn closed(&mut self) -> bool {
        false
    }

    /// The server's refusal in the code and reason of its close frame, for
    /// services that close a session they refuse that way.
    fn refused(&self, _code: u16, _reason: &str) -> Option<String> {
        None
    }

    /// The audio of a chunk, or of the rest, went out.
    fn sent(&mut self, _samples: &[f32]) {}

    /// The messages that end the audio went out.
    fn ended(&mut self) {}
}

/// What the session thread gets from the plugin.
pub enum Command {
    Audio(Vec<f32>),
    /// The audio is complete: send the rest and the end, and wait for the
    /// final transcript.
    Commit,
}

/// Why a live session ended without its transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveError {
    /// The connection failed or broke.
    Socket(SocketError),
    /// The server refused the session or failed, in its words.
    Rejected(String),
    /// The server closed the connection before the transcript was complete.
    Closed,
    /// The server did not take the session's settings in time.
    NotReady,
    /// The server sent nothing for [`SILENCE_LIMIT`] before the end.
    Silent,
    /// The plugin dropped the session.
    Dropped,
    /// The final transcript did not come in time.
    Unfinished,
}

impl LiveError {
    /// The English text, for the log; the app explains an interruption in
    /// its own words.
    pub fn message(&self) -> String {
        match self {
            LiveError::Socket(SocketError::Status { status, body }) => {
                tw_openai_transcription::status_error(*status, body).message
            }
            LiveError::Socket(SocketError::Timeout) => "API request timed out.".into(),
            LiveError::Socket(SocketError::Network(reason)) => format!("Network error: {reason}"),
            LiveError::Socket(SocketError::Invalid(text)) => (*text).to_owned(),
            LiveError::Socket(SocketError::Broken) | LiveError::Closed | LiveError::Dropped => {
                "Live transcription was interrupted or returned an invalid response.".into()
            }
            LiveError::Rejected(reason) => {
                format!("The server rejected the live transcription: {reason}")
            }
            LiveError::NotReady => {
                "The server did not acknowledge the live session settings.".into()
            }
            LiveError::Silent => "The server stopped answering the live transcription.".into(),
            LiveError::Unfinished => "The server did not confirm the final transcript.".into(),
        }
    }
}

impl From<SocketError> for LiveError {
    fn from(error: SocketError) -> Self {
        LiveError::Socket(error)
    }
}

impl From<tungstenite::Error> for LiveError {
    fn from(error: tungstenite::Error) -> Self {
        LiveError::Socket(error.into())
    }
}

/// Opens the session on `socket` by `deadline`: sends what the protocol
/// asks for and reads events until the server took the settings. `stop`
/// says that the session was dropped meanwhile.
pub fn open<P: Protocol + ?Sized>(
    socket: &mut Socket,
    protocol: &mut P,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Result<(), LiveError> {
    loop {
        if stop() {
            // The server may have begun the session with the connection.
            for message in protocol.goodbye() {
                let _ = socket.send(message);
            }
            let _ = socket.close(None);
            return Err(LiveError::Dropped);
        }
        for message in protocol.opening() {
            socket.send(message)?;
        }
        if protocol.ready() {
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(LiveError::NotReady);
        }
        socket::set_read_timeout(socket, left.min(OPEN_POLL));
        match socket.read() {
            Ok(Message::Text(text)) => {
                protocol.heard(text.as_str());
                if let Some(error) = protocol.error() {
                    return Err(LiveError::Rejected(error));
                }
            }
            Ok(Message::Close(frame)) => return Err(closed(protocol, frame.as_ref())),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if waits(&e) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Why the server closed the connection before the transcript was
/// complete.
fn closed<P: Protocol + ?Sized>(protocol: &P, frame: Option<&CloseFrame>) -> LiveError {
    frame
        .and_then(|frame| protocol.refused(u16::from(frame.code), frame.reason.as_str()))
        .map_or(LiveError::Closed, LiveError::Rejected)
}

/// The server closed the connection as done, with 1000 or without a code.
fn normal(frame: Option<&CloseFrame>) -> bool {
    frame.is_none_or(|frame| frame.code == CloseCode::Normal)
}

/// The connection ended without a close frame.
fn dropped(error: &tungstenite::Error) -> bool {
    matches!(
        error,
        tungstenite::Error::ConnectionClosed
            | tungstenite::Error::AlreadyClosed
            | tungstenite::Error::Protocol(ProtocolError::ResetWithoutClosingHandshake)
    )
}

/// How a session thread's exchange ended, besides its outcome.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Ending {
    /// The plugin asked for the commit.
    pub committed: bool,
    /// The plugin dropped the session.
    pub dropped: bool,
}

/// The session thread's exchange: sends audio as it comes, at most at
/// [`PACE`], reads events in between, and ends once the transcript is
/// complete. `on_partial` gets the text so far whenever it changes, and
/// `sent` the count of samples that went out.
pub fn exchange<P: Protocol + ?Sized>(
    mut socket: Socket,
    protocol: &mut P,
    commands: &mpsc::Receiver<Command>,
    on_partial: &mut dyn FnMut(&str),
    sent: &mut dyn FnMut(usize),
    ending: &mut Ending,
) -> Result<(), LiveError> {
    // Over TLS every read first writes what is still queued. A write that
    // waited longer for room in a full send buffer would hold up the
    // heartbeat: with ten seconds, the session noticed a silent connection
    // only after half a minute.
    socket::set_timeouts(&socket, POLL);
    let mut outgoing = Outgoing::default();
    let mut heartbeat = Heartbeat::new(Instant::now());
    let mut last_partial = String::new();
    loop {
        loop {
            match commands.try_recv() {
                Ok(Command::Audio(samples)) if !ending.committed => {
                    outgoing.pending.extend(samples);
                }
                Ok(Command::Audio(_)) => {}
                // The end goes out after the audio before it.
                Ok(Command::Commit) => ending.committed = true,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    ending.dropped = true;
                    if !outgoing.end_queued {
                        for message in protocol.goodbye() {
                            let _ = queue(&mut socket, message);
                        }
                    }
                    let _ = socket.close(None);
                    return Err(LiveError::Dropped);
                }
            }
        }
        let before = outgoing.pending.len();
        outgoing.pump(&mut socket, protocol, ending.committed, Instant::now())?;
        if outgoing.pending.len() < before {
            sent(before - outgoing.pending.len());
        }
        if !outgoing.end_sent() {
            let now = Instant::now();
            if heartbeat.lost(now) {
                // Closing would wait on a connection that takes nothing.
                return Err(LiveError::Silent);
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
                protocol.heard(text.as_str());
                if let Some(error) = protocol.error() {
                    let _ = socket.close(None);
                    return Err(LiveError::Rejected(error));
                }
                let current = protocol.text();
                if current != last_partial && !current.is_empty() {
                    on_partial(&current);
                    last_partial = current;
                }
                if protocol.is_final() {
                    let _ = socket.close(None);
                    // A service that ends the session on its own before the
                    // end of the audio, as at its time limit, did not hear
                    // all of it.
                    if !outgoing.end_queued {
                        return Err(LiveError::Closed);
                    }
                    return Ok(());
                }
            }
            Ok(Message::Close(frame)) => {
                // A server that fails after the end, as with 1011 before the
                // rest of the transcript, leaves the recording to the batch
                // API.
                if outgoing.end_sent() && normal(frame.as_ref()) && protocol.closed() {
                    return Ok(());
                }
                return Err(closed(protocol, frame.as_ref()));
            }
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if waits(&e) => {
                // Sends what is still queued: audio the connection did not
                // take yet, or a pong to the server's ping.
                let taken = flushed(&mut socket)?;
                outgoing.took(taken);
            }
            // A service that ends the connection once it sent the last of
            // the transcript may leave out the close frame.
            Err(error) if dropped(&error) && outgoing.end_sent() && protocol.closed() => {
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// The audio and the end on their way to the server, at most at [`PACE`].
/// While the connection takes nothing, no more audio joins what waits in the
/// WebSocket, so that once it takes data again the pace still holds back the
/// audio that came meanwhile, rather than all of it going out at once.
#[derive(Default)]
pub struct Outgoing {
    /// Audio not sent yet.
    pub pending: Vec<f32>,
    pacer: Pacer,
    /// A message waits for room in the send buffer.
    pub blocked: bool,
    /// The end is queued, behind the rest of the audio.
    pub end_queued: bool,
    /// The connection took the end.
    end_sent: bool,
}

impl Outgoing {
    /// Sends what may go out at `now`, and once the plugin asked for the
    /// commit, the rest of the audio and the end.
    pub fn pump<S: Read + Write, P: Protocol + ?Sized>(
        &mut self,
        socket: &mut WebSocket<S>,
        protocol: &mut P,
        committed: bool,
        now: Instant,
    ) -> Result<(), SocketError> {
        if self.blocked {
            let taken = flushed(socket)?;
            self.took(taken);
        }
        let chunk = protocol.chunk();
        while !self.blocked && self.pending.len() >= chunk && self.pacer.take(chunk, now) {
            let samples: Vec<f32> = self.pending.drain(..chunk).collect();
            let message = protocol.audio(&samples);
            let taken = queue(socket, message)?;
            protocol.sent(&samples);
            self.took(taken);
        }
        if committed
            && !self.end_queued
            && !self.blocked
            && self.pending.len() < chunk
            && self.pacer.take(self.pending.len(), now)
        {
            let rest = std::mem::take(&mut self.pending);
            if let Some(message) = protocol.rest(&rest) {
                queue(socket, message)?;
                protocol.sent(&rest);
            }
            // Right behind the rest; the connection takes them in order.
            self.end_queued = true;
            let mut taken = true;
            for message in protocol.end() {
                taken = queue(socket, message)?;
            }
            protocol.ended();
            self.took(taken);
        }
        Ok(())
    }

    /// Notes whether the connection took everything that was queued.
    pub fn took(&mut self, all: bool) {
        self.blocked = !all;
        if all && self.end_queued {
            self.end_sent = true;
        }
    }

    /// The connection took the end: from then on the server may take its
    /// time for the final transcript.
    pub fn end_sent(&self) -> bool {
        self.end_sent
    }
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
        let cost = audio_length(samples);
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

/// 16-bit samples, rounded like the WAV files of the batch upload.
pub fn pcm16(samples: &[f32]) -> impl Iterator<Item = i16> + '_ {
    samples.iter().map(|&sample| {
        let sample = if sample.is_finite() { sample } else { 0.0 };
        let scaled = (f64::from(sample.clamp(-1.0, 1.0)) * 32768.0).round_ties_even();
        scaled.clamp(-32768.0, 32767.0) as i16
    })
}

/// The little-endian bytes of [`pcm16`], as services take raw audio.
pub fn pcm16_bytes(samples: &[f32]) -> Vec<u8> {
    pcm16(samples).flat_map(i16::to_le_bytes).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SAMPLE_RATE;
    use std::io::ErrorKind;
    use tungstenite::protocol::Role;

    /// 200 ms of source audio per message, as OpenAI's sessions take it.
    const CHUNK: usize = SAMPLE_RATE as usize / 5;

    /// A protocol that sends each chunk as a binary message and ends with
    /// a text message.
    #[derive(Default)]
    struct Plain {
        sent: usize,
        ended: bool,
    }

    impl Protocol for Plain {
        fn ready(&self) -> bool {
            true
        }
        fn chunk(&self) -> usize {
            CHUNK
        }
        fn audio(&mut self, samples: &[f32]) -> Message {
            Message::Binary(pcm16_bytes(samples).into())
        }
        fn rest(&mut self, samples: &[f32]) -> Option<Message> {
            (!samples.is_empty()).then(|| Message::Binary(pcm16_bytes(samples).into()))
        }
        fn end(&mut self) -> Vec<Message> {
            vec![Message::Text("end".into())]
        }
        fn heard(&mut self, _: &str) {}
        fn error(&mut self) -> Option<String> {
            None
        }
        fn text(&self) -> String {
            String::new()
        }
        fn is_final(&self) -> bool {
            false
        }
        fn sent(&mut self, samples: &[f32]) {
            self.sent += samples.len();
        }
        fn ended(&mut self) {
            self.ended = true;
        }
    }

    #[test]
    fn paces_the_audio_to_three_times_real_time_after_a_head_start() {
        let second = SAMPLE_RATE as usize;
        let start = Instant::now();
        let mut pacer = Pacer::default();
        // Two seconds go out at once, then nothing more.
        assert!(pacer.take(2 * second, start));
        assert!(!pacer.take(CHUNK, start));
        // Half a second later, one and a half more.
        let later = start + Duration::from_millis(500);
        assert!(pacer.take(3 * second / 2, later));
        assert!(!pacer.take(CHUNK, later));
        // A long stall earns no more than the head start.
        let stalled = later + Duration::from_secs(60);
        assert!(pacer.take(2 * second, stalled));
        assert!(!pacer.take(CHUNK, stalled));
        // Audio that comes in real time is never held back.
        let mut live = Pacer::default();
        for step in 0..600 {
            let now = start + Duration::from_millis(200 * step);
            assert!(live.take(CHUNK, now), "chunk {step}");
        }
    }

    #[test]
    fn a_whole_recording_takes_a_third_of_its_length() {
        // 52 seconds at once, as after the recording, sent whenever the
        // session thread looks.
        let start = Instant::now();
        let mut pacer = Pacer::default();
        let mut left = 52 * SAMPLE_RATE as usize;
        let mut now = start;
        while left > 0 {
            while left >= CHUNK && pacer.take(CHUNK, now) {
                left -= CHUNK;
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
        let clogged = Clogged {
            room: 10,
            sent: Vec::new(),
        };
        let mut socket = WebSocket::from_raw_socket(clogged, Role::Client, None);
        let audio = Message::Text("audio".into());
        // A full send buffer is no failure: the heartbeat decides.
        assert_eq!(queue(&mut socket, audio.clone()).ok(), Some(false));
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
        assert_eq!(server.read().unwrap(), audio);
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
        let mut server = WebSocket::from_raw_socket(std::io::Cursor::new(sent), Role::Server, None);
        std::iter::from_fn(|| server.read().ok()).collect()
    }

    #[test]
    fn a_blocked_connection_takes_no_more_audio_and_paces_it_afterwards() {
        let clogged = Clogged {
            room: 10,
            sent: Vec::new(),
        };
        let mut socket = WebSocket::from_raw_socket(clogged, Role::Client, None);
        let mut protocol = Plain::default();
        // Twenty seconds of audio wait, as after a stall.
        let waiting = SAMPLE_RATE as usize * 20;
        let mut outgoing = Outgoing {
            pending: vec![0.25; waiting],
            ..Outgoing::default()
        };
        let start = Instant::now();
        outgoing
            .pump(&mut socket, &mut protocol, false, start)
            .unwrap();
        // The first chunk did not fit, and nothing joins it.
        assert!(outgoing.blocked);
        assert_eq!(outgoing.pending.len(), waiting - CHUNK);
        outgoing
            .pump(
                &mut socket,
                &mut protocol,
                false,
                start + Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(outgoing.pending.len(), waiting - CHUNK);
        // Ten seconds on, the connection takes data again: the chunk that
        // waited goes out, and the head start, not the ten seconds since.
        socket.get_mut().room = usize::MAX;
        outgoing
            .pump(
                &mut socket,
                &mut protocol,
                false,
                start + Duration::from_secs(10),
            )
            .unwrap();
        assert!(!outgoing.blocked);
        let head_start = (HEAD_START.as_millis() / 200) as usize;
        let sent = messages(std::mem::take(&mut socket.get_mut().sent));
        assert_eq!(sent.len(), 1 + head_start);
        assert_eq!(outgoing.pending.len(), waiting - (1 + head_start) * CHUNK);
        assert_eq!(protocol.sent, (1 + head_start) * CHUNK);
    }

    #[test]
    fn the_end_counts_once_the_connection_took_it() {
        let clogged = Clogged {
            room: 0,
            sent: Vec::new(),
        };
        let mut socket = WebSocket::from_raw_socket(clogged, Role::Client, None);
        let mut protocol = Plain::default();
        let mut outgoing = Outgoing {
            pending: vec![0.25; CHUNK / 2],
            ..Outgoing::default()
        };
        let start = Instant::now();
        outgoing
            .pump(&mut socket, &mut protocol, true, start)
            .unwrap();
        // Queued behind the rest of the audio, but not taken: the heartbeat
        // still watches the connection.
        assert!(outgoing.end_queued && !outgoing.end_sent());
        assert!(protocol.ended);
        outgoing
            .pump(
                &mut socket,
                &mut protocol,
                true,
                start + Duration::from_secs(1),
            )
            .unwrap();
        assert!(!outgoing.end_sent());
        socket.get_mut().room = usize::MAX;
        outgoing
            .pump(
                &mut socket,
                &mut protocol,
                true,
                start + Duration::from_secs(2),
            )
            .unwrap();
        assert!(outgoing.end_sent());
        // A pong that waits later does not wake the heartbeat again.
        outgoing.took(false);
        assert!(outgoing.end_sent());
        let sent = messages(std::mem::take(&mut socket.get_mut().sent));
        assert_eq!(sent.len(), 2);
        assert!(sent[0].is_binary());
        assert_eq!(sent[1], Message::Text("end".into()));
    }

    #[test]
    fn rounds_samples_like_the_wav_upload() {
        let samples = [0.0, 1.0, -1.0, 0.5, f32::NAN, 2.0];
        let pcm: Vec<i16> = pcm16(&samples).collect();
        assert_eq!(pcm, [0, 32767, -32768, 16384, 0, 32767]);
        assert_eq!(pcm16_bytes(&[0.5]), [0x00, 0x40]);
    }
}
