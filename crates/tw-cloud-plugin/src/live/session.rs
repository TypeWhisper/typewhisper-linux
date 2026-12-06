//! A live session in the background of a cloud plugin. It connects while
//! the recording starts, takes the audio as it comes, and at the end gives
//! its transcript, unless the plugin does better with the batch API: when
//! the session never opened, broke off, or still has much audio to send, as
//! when the host held the audio back until the model was ready.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use super::exchange::{self, Command, Ending, LiveError, Protocol};
use super::socket::{self, READY_TIMEOUT};
use crate::{Transcript, audio_length};

/// How long opening a session may take in all, from looking up the server
/// to its acknowledgement of the session's settings.
pub const OPEN_TIME: Duration = Duration::from_secs(20);
/// How long the server has, besides the audio still to send, for the final
/// transcript once the audio is complete.
pub const FINAL_TIME: Duration = Duration::from_secs(10);
/// How much audio may still wait to be sent at the end. With more, as when
/// the host held the audio back until the model was ready, the batch API is
/// faster than a stream at three times real time.
pub const LAG_LIMIT: Duration = Duration::from_secs(5);

/// A service's live session for one recording.
pub struct Live {
    /// The `wss` address, with the session's options in the query where the
    /// service takes them there.
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub protocol: Box<dyn Protocol + Send>,
    /// Where the final text comes from.
    pub final_from: Final,
}

/// Where the final text of a live session comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Final {
    /// The stream's transcript; the batch API only when the stream fails.
    Stream,
    /// The batch API, as for a service whose transcription models are more
    /// accurate than its realtime one; the stream's transcript only when
    /// the batch API fails.
    Batch,
}

/// What the session thread tells the plugin while it runs.
#[derive(Default)]
struct Progress {
    /// The server took the session's settings.
    ready: AtomicBool,
    /// Samples that went out.
    sent: AtomicUsize,
    /// The plugin dropped the session.
    dropped: AtomicBool,
}

/// A live session in its own thread. Dropping it ends the session, which
/// the thread then closes on its own, saying goodbye where the service
/// asks for it.
pub struct LiveSession {
    commands: mpsc::Sender<Command>,
    result: mpsc::Receiver<Result<Transcript, LiveError>>,
    /// The session's outcome, once it came.
    outcome: Option<Result<Transcript, LiveError>>,
    progress: Arc<Progress>,
    final_from: Final,
    /// Samples handed to the session.
    samples: usize,
}

impl LiveSession {
    /// Starts connecting. `on_partial` gets the text so far whenever it
    /// changes, and `on_interrupted` the failure that ends the session
    /// before its end, unless the plugin dropped it.
    pub fn start(
        live: Live,
        mut on_partial: Box<dyn FnMut(&str) + Send>,
        on_interrupted: Box<dyn FnOnce(&LiveError) + Send>,
    ) -> Self {
        let (commands, received) = mpsc::channel();
        let (result_tx, result) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let shared = Arc::clone(&progress);
        let Live {
            url,
            headers,
            mut protocol,
            final_from,
        } = live;
        // A thread that does not start drops the result's sender: the
        // session then counts as broken off.
        let _ = std::thread::Builder::new()
            .name("live-session".into())
            .spawn(move || {
                let mut ending = Ending::default();
                let outcome = run(
                    &url,
                    &headers,
                    &mut *protocol,
                    &received,
                    &shared,
                    &mut *on_partial,
                    &mut ending,
                );
                if let Err(error) = &outcome
                    && !ending.committed
                    && !ending.dropped
                    && !shared.dropped.load(Ordering::Acquire)
                {
                    on_interrupted(error);
                }
                let _ = result_tx.send(outcome);
            });
        Self {
            commands,
            result,
            outcome: None,
            progress,
            final_from,
            samples: 0,
        }
    }

    pub fn send_audio(&mut self, samples: Vec<f32>) {
        self.samples += samples.len();
        // A closed session reports its failure at the end.
        let _ = self.commands.send(Command::Audio(samples));
    }

    /// The server took the session's settings.
    pub fn is_ready(&self) -> bool {
        self.progress.ready.load(Ordering::Acquire)
    }

    pub fn final_from(&self) -> Final {
        self.final_from
    }

    /// Whether the stream may still give the final text: it opened, has not
    /// failed, and has sent all but [`LAG_LIMIT`] of the audio.
    pub fn can_finish(&mut self) -> bool {
        if !self.progress.ready.load(Ordering::Acquire) {
            return false;
        }
        if self.outcome.is_none() {
            match self.result.try_recv() {
                Ok(outcome) => self.outcome = Some(outcome),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return false,
            }
        }
        if matches!(self.outcome, Some(Err(_))) {
            return false;
        }
        audio_length(self.unsent()) <= LAG_LIMIT
    }

    /// Samples handed to the session that have not gone out yet.
    fn unsent(&self) -> usize {
        let sent = self.progress.sent.load(Ordering::Acquire);
        self.samples.saturating_sub(sent)
    }

    /// Completes the audio. Returns when the final transcript is due.
    pub fn commit(&mut self) -> Instant {
        let due = Instant::now() + FINAL_TIME + audio_length(self.unsent());
        let _ = self.commands.send(Command::Commit);
        due
    }

    /// Waits for the final transcript until `due`.
    pub fn transcript(&mut self, due: Instant) -> Result<Transcript, LiveError> {
        if let Some(outcome) = self.outcome.take() {
            return outcome;
        }
        let left = due.saturating_duration_since(Instant::now());
        match self.result.recv_timeout(left) {
            Ok(outcome) => outcome,
            Err(RecvTimeoutError::Timeout) => Err(LiveError::Unfinished),
            Err(RecvTimeoutError::Disconnected) => Err(LiveError::Closed),
        }
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        // Closing the channel ends the exchange at its next poll; a session
        // that still opens stops before it starts.
        self.progress.dropped.store(true, Ordering::Release);
    }
}

/// The session thread: connects, opens the session and exchanges audio and
/// events until the transcript is complete.
fn run(
    url: &str,
    headers: &[(&'static str, String)],
    protocol: &mut (dyn Protocol + Send),
    commands: &mpsc::Receiver<Command>,
    progress: &Progress,
    on_partial: &mut dyn FnMut(&str),
    ending: &mut Ending,
) -> Result<Transcript, LiveError> {
    let deadline = Instant::now() + OPEN_TIME;
    let (host, port) = socket::host_and_port(url)?;
    let mut socket = socket::connect(url, &host, port, headers, deadline)?;
    let ready_by = deadline.min(Instant::now() + READY_TIMEOUT);
    let dropped = || progress.dropped.load(Ordering::Acquire);
    exchange::open(&mut socket, protocol, ready_by, &dropped)?;
    progress.ready.store(true, Ordering::Release);
    let mut sent = |samples: usize| {
        progress.sent.fetch_add(samples, Ordering::AcqRel);
    };
    exchange::exchange(socket, protocol, commands, on_partial, &mut sent, ending)?;
    Ok(Transcript {
        text: protocol.final_text().trim().to_owned(),
        language: protocol.language(),
        ..Transcript::default()
    })
}
