//! A record stream for the Recorder through the PulseAudio API, as in
//! `audio`, at the Recorder's rate and with its channels. The dictation's
//! stream stays as it is: it delivers 16 kHz mono in fixed chunks to a
//! recording that may take over the pre-roll, which the Recorder never does.
//!
//! The stream of the system audio also hears from the server when playback
//! streams appear and go, so that the Recorder can keep TypeWhisper's own
//! cues out (see `cues`): those that play on the output whose monitor it
//! records.

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::introspect::SinkInputInfo;
use libpulse_binding::context::subscribe::{Facility, InterestMaskSet, Operation};
use libpulse_binding::context::{Context, FlagSet as ContextFlags, State as ContextState};
use libpulse_binding::def::{BufferAttr, INVALID_INDEX};
use libpulse_binding::mainloop::standard::Mainloop;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::{FlagSet as StreamFlags, PeekResult, State as StreamState, Stream};
use libpulse_binding::time::MicroSeconds;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::cues::Heard;
use super::{POLL, RATE};
use crate::sound::CUE_MARKER;

/// The monitor of the default output. The server follows the default as it
/// changes, as when headphones are plugged in.
pub const DEFAULT_MONITOR: &str = "@DEFAULT_MONITOR@";

/// How long the server may take to answer when the cues are first watched.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a cue that has no output yet is asked about again. The server
/// can name a playback stream before it is linked to an output; the
/// Recorder holds the audio back for this long, as `cues` does.
const UNLINKED_FOR: Duration = Duration::from_millis(500);

/// An open record stream, read in the thread that opened it. Dropping it
/// ends the stream and the connection.
pub struct Input {
    // Dropped in this order: the stream before its context, the context
    // before its main loop.
    stream: Stream,
    context: Context,
    mainloop: Mainloop,
    /// The start of a sample that a fragment cut off.
    partial: Vec<u8>,
    /// The bytes of a frame.
    frame: u64,
    /// The bytes taken from the stream so far, holes included.
    taken: Rc<Cell<u64>>,
    /// The bytes that arrived and wait to be taken. With `taken`, the place
    /// the recording has reached when the server reports something, since
    /// its messages and the audio come in the order it sent them.
    waiting: Rc<Cell<u64>>,
    watch: Option<Watch>,
}

/// What the stream hears about playback streams, once it watches the cues.
struct Watch {
    heard: Rc<RefCell<Vec<Heard>>>,
    /// Streams that appeared and are still to be looked up.
    appeared: Rc<RefCell<Vec<u32>>>,
    /// When the streams being looked up were first asked about.
    asked: Rc<RefCell<HashMap<u32, Instant>>>,
    /// The output whose monitor the stream records, once the server told.
    monitored: Rc<Cell<Option<u32>>>,
    /// The server moved the stream to another source, as when the default
    /// output changed.
    moved: Rc<Cell<bool>>,
}

impl Input {
    /// Opens `source`, a PulseAudio source name, or the default input, with
    /// `channels` channels. `name` names the stream in the desktop's sound
    /// settings. `None` once `wanted` says while it connects that nobody
    /// wants it any more.
    pub fn open(
        source: Option<&str>,
        name: &str,
        channels: u8,
        wanted: &dyn Fn() -> bool,
    ) -> Result<Option<Self>, String> {
        // The other connections in the app take turns with this one.
        let Some(turn) = crate::pulse::connecting(wanted) else {
            return Ok(None);
        };
        let mut mainloop = Mainloop::new().ok_or("no main loop")?;
        let mut context = Context::new(&mainloop, "TypeWhisper").ok_or("no context")?;
        context
            .connect(None, ContextFlags::NOAUTOSPAWN, None)
            .map_err(|e| format!("{e}"))?;
        loop {
            match context.get_state() {
                ContextState::Ready => break,
                ContextState::Failed | ContextState::Terminated => {
                    return Err(format!("{}", context.errno()));
                }
                _ => {}
            }
            if !wanted() {
                context.disconnect();
                return Ok(None);
            }
            wait(&mut mainloop)?;
        }
        drop(turn);
        let spec = Spec {
            format: Format::F32le,
            channels,
            rate: RATE,
        };
        let mut stream = Stream::new(&mut context, name, &spec, None)
            .ok_or_else(|| format!("{}", context.errno()))?;
        // About 33 ms a fragment. Without one, PipeWire delivers in 2 s
        // blocks.
        let attr = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: RATE / 30 * u32::from(channels) * 4,
        };
        stream
            .connect_record(source, Some(&attr), StreamFlags::ADJUST_LATENCY)
            .map_err(|e| format!("{e}"))?;
        let waiting = Rc::new(Cell::new(0));
        let arrived = Rc::clone(&waiting);
        stream.set_read_callback(Some(Box::new(move |bytes| arrived.set(bytes as u64))));
        let mut input = Self {
            stream,
            context,
            mainloop,
            partial: Vec::with_capacity(4),
            frame: u64::from(channels) * 4,
            taken: Rc::new(Cell::new(0)),
            waiting,
            watch: None,
        };
        loop {
            match input.stream.get_state() {
                StreamState::Ready => return Ok(Some(input)),
                StreamState::Failed | StreamState::Terminated => {
                    return Err(format!("{}", input.context.errno()));
                }
                _ => {}
            }
            if !wanted() {
                return Ok(None);
            }
            wait(&mut input.mainloop)?;
        }
    }

    /// Appends what the server has delivered to `out`, as interleaved
    /// samples, after waiting for it at most [`POLL`]. A hole, audio the
    /// server lost, counts as silence, so that the time stays right.
    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        let before = out.len();
        self.take_fragments(out)?;
        if out.len() > before {
            return Ok(());
        }
        let ended = matches!(
            self.stream.get_state(),
            StreamState::Failed | StreamState::Terminated
        ) || matches!(
            self.context.get_state(),
            ContextState::Failed | ContextState::Terminated
        );
        if ended {
            return Err(format!("{}", self.context.errno()));
        }
        wait(&mut self.mainloop)?;
        self.take_fragments(out)
    }

    fn take_fragments(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        loop {
            let taken = match self.stream.peek().map_err(|e| format!("{e}"))? {
                PeekResult::Empty => {
                    self.waiting.set(0);
                    return Ok(());
                }
                PeekResult::Hole(bytes) => {
                    push(&mut self.partial, &vec![0; bytes], out);
                    bytes
                }
                PeekResult::Data(bytes) => {
                    push(&mut self.partial, bytes, out);
                    bytes.len()
                }
            };
            self.stream.discard().map_err(|e| format!("{e}"))?;
            self.taken.set(self.taken.get() + taken as u64);
        }
    }

    /// From now on hears when playback streams appear and go, and which of
    /// them are TypeWhisper's cues; [`Input::heard`] tells. The cues that
    /// play already count from the start. `false` once `wanted` says while
    /// it waits for the server that nobody wants the stream any more.
    pub fn watch_cues(&mut self, wanted: &dyn Fn() -> bool) -> Result<bool, String> {
        let heard = Rc::new(RefCell::new(Vec::new()));
        let appeared = Rc::new(RefCell::new(Vec::new()));
        let monitored = Rc::new(Cell::new(None));
        let moved = Rc::new(Cell::new(false));
        let moves = Rc::clone(&moved);
        self.stream
            .set_moved_callback(Some(Box::new(move || moves.set(true))));
        // Answered before the list, as the server answers in order.
        let told = self.ask_monitored(&monitored);
        let (events, lookups) = (Rc::clone(&heard), Rc::clone(&appeared));
        let (taken, waiting, frame) =
            (Rc::clone(&self.taken), Rc::clone(&self.waiting), self.frame);
        self.context
            .set_subscribe_callback(Some(Box::new(move |facility, operation, index| {
                if facility != Some(Facility::SinkInput) {
                    return;
                }
                let at = (taken.get() + waiting.get()) / frame;
                match operation {
                    Some(Operation::New) => {
                        events.borrow_mut().push(Heard::Appeared { index, at });
                        lookups.borrow_mut().push(index);
                    }
                    Some(Operation::Removed) => events.borrow_mut().push(Heard::Gone { index, at }),
                    _ => {}
                }
            })));
        let subscribed = Rc::new(Cell::new(None));
        let answer = Rc::clone(&subscribed);
        self.context
            .subscribe(InterestMaskSet::SINK_INPUT, move |ok| answer.set(Some(ok)));
        let listed = Rc::new(Cell::new(None));
        let (done, found, sink) = (Rc::clone(&listed), Rc::clone(&heard), Rc::clone(&monitored));
        let unlinked = Rc::clone(&appeared);
        self.context
            .introspect()
            .get_sink_input_info_list(move |result| match result {
                ListResult::Item(info) => {
                    let index = info.index;
                    match identify(info, sink.get()) {
                        Some(true) => found.borrow_mut().extend([
                            Heard::Appeared { index, at: 0 },
                            Heard::Identified { index, cue: true },
                        ]),
                        Some(false) => {}
                        None => {
                            found.borrow_mut().push(Heard::Appeared { index, at: 0 });
                            unlinked.borrow_mut().push(index);
                        }
                    }
                }
                ListResult::End => done.set(Some(true)),
                ListResult::Error => done.set(Some(false)),
            });
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            match (subscribed.get(), listed.get()) {
                (Some(true), Some(true)) if told.get() => break,
                (Some(false), _) | (_, Some(false)) => {
                    return Err("the playback streams could not be watched".into());
                }
                _ => {}
            }
            if !wanted() {
                return Ok(false);
            }
            if Instant::now() > deadline
                || matches!(
                    self.context.get_state(),
                    ContextState::Failed | ContextState::Terminated
                )
            {
                return Err("the audio server did not answer in time".into());
            }
            wait(&mut self.mainloop)?;
        }
        self.watch = Some(Watch {
            heard,
            appeared,
            asked: Rc::new(RefCell::new(HashMap::new())),
            monitored,
            moved,
        });
        Ok(true)
    }

    /// Asks the server which output's monitor the stream records; it goes
    /// to `monitored`. The cell returned says once the answer came. Without
    /// one, every cue counts, wherever it plays.
    fn ask_monitored(&mut self, monitored: &Rc<Cell<Option<u32>>>) -> Rc<Cell<bool>> {
        let told = Rc::new(Cell::new(false));
        let Some(source) = self.stream.get_device_index() else {
            monitored.set(None);
            told.set(true);
            return told;
        };
        let (sink, done) = (Rc::clone(monitored), Rc::clone(&told));
        self.context
            .introspect()
            .get_source_info_by_index(source, move |result| match result {
                ListResult::Item(info) => sink.set(info.monitor_of_sink),
                ListResult::End => done.set(true),
                ListResult::Error => {
                    sink.set(None);
                    done.set(true);
                }
            });
        told
    }

    /// What was heard about playback streams since the last look, after
    /// [`Input::watch_cues`]. Asks the server about the streams that
    /// appeared; its answers come with a later look.
    pub fn heard(&mut self) -> Vec<Heard> {
        let Some(watch) = &self.watch else {
            return Vec::new();
        };
        if watch.moved.replace(false) {
            let monitored = Rc::clone(&watch.monitored);
            self.ask_monitored(&monitored);
        }
        let Some(watch) = &self.watch else {
            return Vec::new();
        };
        let now = Instant::now();
        for index in watch.appeared.take() {
            let since = *watch.asked.borrow_mut().entry(index).or_insert(now);
            let heard = Rc::clone(&watch.heard);
            let monitored = Rc::clone(&watch.monitored);
            let (again, asked) = (Rc::clone(&watch.appeared), Rc::clone(&watch.asked));
            let mut found = false;
            self.context
                .introspect()
                .get_sink_input_info(index, move |result| {
                    let cue = match result {
                        ListResult::Item(info) => {
                            found = true;
                            match identify(info, monitored.get()) {
                                Some(cue) => cue,
                                None if since.elapsed() < UNLINKED_FOR => {
                                    again.borrow_mut().push(index);
                                    return;
                                }
                                // Still on no output: kept out, as when the
                                // recorded output is not known.
                                None => true,
                            }
                        }
                        // A stream that went before the answer played next
                        // to nothing.
                        ListResult::End | ListResult::Error if !found => false,
                        ListResult::End | ListResult::Error => return,
                    };
                    asked.borrow_mut().remove(&index);
                    heard.borrow_mut().push(Heard::Identified { index, cue });
                });
        }
        watch.heard.take()
    }
}

/// Whether a playback stream is one of TypeWhisper's cues on the output
/// whose monitor is recorded, `monitored`, or on any output while that is
/// not known. `None` for a cue that is on no output yet.
fn identify(info: &SinkInputInfo, monitored: Option<u32>) -> Option<bool> {
    if info.proplist.get_str(CUE_MARKER).is_none() {
        return Some(false);
    }
    match monitored {
        None => Some(true),
        Some(_) if info.sink == INVALID_INDEX => None,
        Some(sink) => Some(info.sink == sink),
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        let _ = self.stream.disconnect();
        self.context.disconnect();
    }
}

/// Waits for the audio server for at most [`POLL`] and handles what it sent.
fn wait(mainloop: &mut Mainloop) -> Result<(), String> {
    let timeout = MicroSeconds(POLL.as_micros() as u64);
    mainloop
        .prepare(Some(timeout))
        .map_err(|e| format!("{e}"))?;
    mainloop.poll().map_err(|e| format!("{e}"))?;
    mainloop.dispatch().map_err(|e| format!("{e}"))?;
    Ok(())
}

/// Turns the bytes of 32-bit float samples into samples, and keeps the start
/// of a sample that a fragment cut off in `partial` for the next one.
fn push(partial: &mut Vec<u8>, mut bytes: &[u8], out: &mut Vec<f32>) {
    if !partial.is_empty() {
        let missing = (4 - partial.len()).min(bytes.len());
        partial.extend_from_slice(&bytes[..missing]);
        bytes = &bytes[missing..];
        if let Ok(whole) = <[u8; 4]>::try_from(partial.as_slice()) {
            out.push(f32::from_le_bytes(whole));
            partial.clear();
        }
    }
    let (whole, rest) = bytes.as_chunks::<4>();
    out.extend(whole.iter().map(|b| f32::from_le_bytes(*b)));
    partial.extend_from_slice(rest);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_cut_between_fragments_are_put_together() {
        let values = [0.25f32, -1.0, 0.5];
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut partial = Vec::new();
        let mut out = Vec::new();
        push(&mut partial, &bytes[..3], &mut out);
        push(&mut partial, &bytes[3..9], &mut out);
        push(&mut partial, &bytes[9..], &mut out);
        assert_eq!(out, values);
        assert!(partial.is_empty());
    }
}
