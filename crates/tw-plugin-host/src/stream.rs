//! A transcription that takes its audio while the user still speaks, for a
//! model that says it streams. See the crate `tw-plugin-protocol`, section
//! Streaming.
//!
//! The calls are short, so that the caller can hold the plugin's lock for one
//! of them at a time and other work on the plugin, such as listing models for
//! the settings, still gets through during a long dictation.
//!
//! A plugin keeps only the newest stream. Each call after the start names its
//! stream by the ticket the start gave, and one whose stream another stream or
//! transcription has replaced reaches the plugin no more: its audio would go
//! to the newer stream, and its cancel would drop it. Each stream has a
//! request ID of its own, so that what a replaced stream still reports is no
//! news for the stream that replaced it.

use std::io;
use std::os::fd::AsRawFd;

use serde_json::{Value, json};
use tw_plugin_protocol::{
    Frame, TRANSCRIPTION_CANCEL, TRANSCRIPTION_INTERRUPTED, TRANSCRIPTION_PARTIAL,
    TranscriptionOptions, read_frame, write_frame,
};

use super::{Limit, PluginError, PluginProcess};

/// Audio goes out in frames of 100 ms, as in a transcription after the fact.
const FRAME_SAMPLES: usize = 1600;

/// What a plugin reports while it streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// The whole text so far.
    Partial(String),
    /// The stream broke off; the plugin's words for why.
    Interrupted(String),
}

impl StreamEvent {
    /// The event a notification of the stream with `request_id` carries, if
    /// any.
    fn from_notification(method: &str, params: &Value, request_id: &str) -> Option<Self> {
        if params["requestId"].as_str() != Some(request_id) {
            return None;
        }
        let text = params["text"].as_str();
        match method {
            TRANSCRIPTION_PARTIAL => text.map(|t| Self::Partial(t.to_owned())),
            TRANSCRIPTION_INTERRUPTED => Some(Self::Interrupted(
                params["message"].as_str().unwrap_or_default().to_owned(),
            )),
            _ => None,
        }
    }
}

/// Names a stream that [`PluginProcess::begin_stream`] opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamTicket(u64);

impl StreamTicket {
    /// The stream's request ID in the plugin.
    fn request_id(self) -> String {
        format!("dictation-{}", self.0)
    }
}

/// The stream that is open in a plugin.
#[derive(Debug)]
pub(super) struct OpenStream {
    ticket: StreamTicket,
    /// What the plugin reported for the stream before it answered
    /// `transcription.begin`, as for a service that dropped the stream as
    /// soon as it opened.
    early: Vec<StreamEvent>,
}

impl PluginProcess {
    /// Opens a stream with the loaded model, which must say it streams. It
    /// replaces any stream that was open.
    pub fn begin_stream(
        &mut self,
        options: &TranscriptionOptions,
    ) -> Result<StreamTicket, PluginError> {
        let limit = Limit::Total(self.limits.quick);
        // The ID of the request that opens the stream, which is unique for
        // the process.
        let ticket = StreamTicket(self.next_id + 1);
        let request_id = ticket.request_id();
        // Only a stream says that its audio comes while the user speaks, so
        // that the plugin opens its service's live session.
        let live = TranscriptionOptions {
            live: true,
            ..options.clone()
        };
        let mut begin = serde_json::to_value(&live).map_err(io::Error::from)?;
        begin["requestId"] = json!(request_id);
        // The plugin drops the open stream, whether or not the new one opens.
        self.stream = None;
        let mut early = Vec::new();
        self.within("transcription", limit, |process| {
            process
                .request(
                    "transcription.begin",
                    begin,
                    limit,
                    &mut |method, params| {
                        early.extend(StreamEvent::from_notification(method, params, &request_id));
                    },
                )
                .map(drop)
        })?;
        debug_assert_eq!(self.next_id, ticket.0);
        self.stream = Some(OpenStream { ticket, early });
        Ok(ticket)
    }

    /// Sends audio to the open stream.
    pub fn stream_audio(
        &mut self,
        ticket: StreamTicket,
        samples: &[f32],
    ) -> Result<(), PluginError> {
        self.open_stream(ticket)?;
        // A plugin that stops reading fills the pipe, and the write blocks.
        let limit = Limit::Total(self.limits.quick);
        self.within("transcription", limit, |process| {
            for chunk in samples.chunks(FRAME_SAMPLES) {
                write_frame(&mut process.input, &Frame::Pcm(chunk.to_vec()))?;
            }
            Ok(())
        })
    }

    /// Hands what the plugin reported since the last call to `on_event`,
    /// without waiting for more.
    pub fn stream_events(
        &mut self,
        ticket: StreamTicket,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<(), PluginError> {
        std::mem::take(&mut self.open_stream(ticket)?.early)
            .into_iter()
            .for_each(&mut *on_event);
        let request_id = ticket.request_id();
        let limit = Limit::Total(self.limits.quick);
        self.within("transcription", limit, |process| {
            while process.has_output()? {
                match read_frame(&mut process.output)? {
                    None => {
                        return Err(PluginError::Protocol(
                            "plugin exited during transcription".into(),
                        ));
                    }
                    Some(Frame::Pcm(_)) => {
                        return Err(PluginError::Protocol("unexpected audio from plugin".into()));
                    }
                    Some(Frame::Json(message)) => {
                        let method = message["method"].as_str().unwrap_or_default();
                        let params = message.get("params").unwrap_or(&Value::Null);
                        if let Some(event) =
                            StreamEvent::from_notification(method, params, &request_id)
                        {
                            on_event(event);
                        }
                    }
                }
            }
            Ok(())
        })
    }

    /// Ends the stream after `samples` samples in all and waits for the
    /// result, which has the members of `transcription.end`'s answer.
    pub fn finish_stream(
        &mut self,
        ticket: StreamTicket,
        samples: usize,
        on_event: &mut dyn FnMut(StreamEvent),
    ) -> Result<Value, PluginError> {
        std::mem::take(&mut self.open_stream(ticket)?.early)
            .into_iter()
            .for_each(&mut *on_event);
        self.stream = None;
        let request_id = ticket.request_id();
        let limit = Limit::Total(self.limits.transcription(samples));
        self.within("transcription", limit, |process| {
            process.request(
                "transcription.end",
                json!({"requestId": request_id}),
                limit,
                &mut |method, params| {
                    if let Some(event) = StreamEvent::from_notification(method, params, &request_id)
                    {
                        on_event(event);
                    }
                },
            )
        })
    }

    /// Drops the stream without a result, unless another one has replaced
    /// it. A plugin that does not know the request has nothing open that
    /// would need it.
    pub fn cancel_stream(&mut self, ticket: StreamTicket) -> Result<(), PluginError> {
        if self.open_stream(ticket).is_err() {
            return Ok(());
        }
        self.stream = None;
        match self.call(
            TRANSCRIPTION_CANCEL,
            json!({"requestId": ticket.request_id()}),
            &mut |_, _| {},
        ) {
            Ok(_) | Err(PluginError::Plugin { .. }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The stream `ticket` names; an error for one that another stream or
    /// transcription has replaced.
    fn open_stream(&mut self, ticket: StreamTicket) -> Result<&mut OpenStream, PluginError> {
        match self.stream.as_mut() {
            Some(open) if open.ticket == ticket => Ok(open),
            _ => Err(PluginError::Protocol(
                "another transcription replaced the stream".into(),
            )),
        }
    }

    /// The plugin has written something that has not been read yet, or has
    /// closed its output.
    fn has_output(&mut self) -> Result<bool, PluginError> {
        if !self.output.buffer().is_empty() {
            return Ok(true);
        }
        let mut poll = libc::pollfd {
            fd: self.output.get_ref().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: one valid pollfd for the plugin's open stdout, no wait.
            let ready = unsafe { libc::poll(&raw mut poll, 1, 0) };
            if ready >= 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error.into());
            }
        }
        // A closed output reads as the end of the plugin.
        Ok(poll.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_the_events_of_the_stream() {
        let ours = StreamTicket(7).request_id();
        let partial = json!({"requestId": ours, "text": "Hello"});
        assert_eq!(
            StreamEvent::from_notification(TRANSCRIPTION_PARTIAL, &partial, &ours),
            Some(StreamEvent::Partial("Hello".into()))
        );
        for other in ["file", "dictation", "dictation-6"] {
            let other = json!({"requestId": other, "text": "Hello"});
            assert_eq!(
                StreamEvent::from_notification(TRANSCRIPTION_PARTIAL, &other, &ours),
                None
            );
        }
        let interrupted = json!({"requestId": ours, "message": "closed"});
        assert_eq!(
            StreamEvent::from_notification(TRANSCRIPTION_INTERRUPTED, &interrupted, &ours),
            Some(StreamEvent::Interrupted("closed".into()))
        );
        assert_eq!(
            StreamEvent::from_notification("download.progress", &partial, &ours),
            None
        );
    }
}
