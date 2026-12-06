//! A record stream for the Recorder through the PulseAudio API, as in
//! `audio`, at the Recorder's rate and with its channels. The dictation's
//! stream stays as it is: it delivers 16 kHz mono in fixed chunks to a
//! recording that may take over the pre-roll, which the Recorder never does.

use libpulse_binding::context::{Context, FlagSet as ContextFlags, State as ContextState};
use libpulse_binding::def::BufferAttr;
use libpulse_binding::mainloop::standard::Mainloop;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::{FlagSet as StreamFlags, PeekResult, State as StreamState, Stream};
use libpulse_binding::time::MicroSeconds;

use std::sync::{Mutex, PoisonError};

use super::{POLL, RATE};

/// Held while a connection to the audio server is made. libpulse sets the
/// process's umask for a moment while it connects and sets it back after;
/// two threads that connect at once can leave it at 077, and every file the
/// app creates after that is the user's alone. The microphone and the system
/// audio open on threads of their own, so they take turns here.
static CONNECTING: Mutex<()> = Mutex::new(());

/// The monitor of the default output. The server follows the default as it
/// changes, as when headphones are plugged in.
pub const DEFAULT_MONITOR: &str = "@DEFAULT_MONITOR@";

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
        let connecting = CONNECTING.lock().unwrap_or_else(PoisonError::into_inner);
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
        drop(connecting);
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
        let mut input = Self {
            stream,
            context,
            mainloop,
            partial: Vec::with_capacity(4),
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
            match self.stream.peek().map_err(|e| format!("{e}"))? {
                PeekResult::Empty => return Ok(()),
                PeekResult::Hole(bytes) => push(&mut self.partial, &vec![0; bytes], out),
                PeekResult::Data(bytes) => push(&mut self.partial, bytes, out),
            }
            self.stream.discard().map_err(|e| format!("{e}"))?;
        }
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
