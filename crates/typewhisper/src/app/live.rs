//! The text of a dictation while the user still speaks, for a model that
//! streams, as on macOS and Windows: the recording's samples go to the plugin
//! as they come, its text so far shows beside the indicator, and its final
//! text is the dictation's result. A stream that fails, or that missed some
//! of the samples, leaves the result to a transcription of the whole
//! recording, as before.
//!
//! A worker thread talks to the plugin, holding its lock only for one short
//! call at a time. It keeps the samples until the model is ready, so that a
//! model that loads again for the dictation still gets all of them. A
//! dictation that is cancelled, or whose audio the managed settings no
//! longer allow to go out, stops its stream at once, and the stream of the
//! next dictation on the same plugin is safe from its last calls.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use gtk::glib;
use serde_json::Value;
use tw_platform::i18n::tr;
use tw_platform::settings;
use tw_plugin_host::{PluginError, PluginProcess, StreamEvent, StreamTicket};
use tw_plugin_protocol::TranscriptionOptions;

use super::{App, Plugin, dictation_options};
use crate::engine_setup::ForDictation;

/// How often the worker looks for the plugin's text between samples.
const POLL: Duration = Duration::from_millis(50);
/// Samples go to the plugin in frames of 100 ms.
const FRAME: usize = 1600;
/// How much text the indicator shows: about four lines of its card. A wide
/// character, as in Chinese or Japanese, counts twice.
const SHOWN_WIDTH: usize = 200;

/// The stream of the dictation that records.
pub(super) struct Live {
    commands: mpsc::Sender<Command>,
    /// The options the dictation asked for, before the managed settings.
    asked: TranscriptionOptions,
    /// What the stream asked of the engine. A dictation whose options
    /// changed by the end goes to the engine again.
    options: TranscriptionOptions,
    events: Option<async_channel::Receiver<StreamEvent>>,
    /// Set when the stream must stop at once, before the samples that still
    /// wait: the dictation was cancelled, or the managed settings no longer
    /// let its audio go out.
    stopped: Arc<AtomicBool>,
    finished: bool,
}

enum Command {
    Audio(Vec<f32>),
    Plugin(Plugin),
    Finish {
        samples: usize,
        plugin: Plugin,
        reply: mpsc::Sender<Result<Value, String>>,
    },
    Cancel,
}

impl Live {
    /// A stream for the dictation that begins, when the user wants the text
    /// while speaking and the model takes audio that way.
    pub(super) fn start(app: &App) -> Option<Self> {
        let wanted = app
            .settings
            .borrow()
            .bool(settings::INDICATOR_TRANSCRIPT_PREVIEW_ENABLED, true);
        if !wanted || !app.current_model().is_some_and(|model| model.streams) {
            return None;
        }
        let asked = app.transcription_options().options;
        let options = dictation_options(app, asked.clone()).ok()?;
        let (commands, received) = mpsc::channel();
        let (events, shown) = async_channel::unbounded();
        let stopped = Arc::new(AtomicBool::new(false));
        let begin = options.clone();
        let stream = Stream {
            stopped: Arc::clone(&stopped),
            ..Stream::default()
        };
        let spawned = std::thread::Builder::new()
            .name("live-transcription".into())
            .spawn(move || run(stream, &received, &begin, &events));
        if let Err(error) = spawned {
            eprintln!("typewhisper: starting the live transcription: {error}");
            return None;
        }
        Some(Self {
            commands,
            asked,
            options,
            events: Some(shown),
            stopped,
            finished: false,
        })
    }

    /// What the recorder's tap calls with each chunk, besides the tap.
    pub(super) fn feed(&self) -> impl FnMut(&[f32]) + Send + 'static {
        let commands = self.commands.clone();
        move |samples: &[f32]| {
            let _ = commands.send(Command::Audio(samples.to_vec()));
        }
    }

    /// Hands the plugin to the stream once the model is ready, and the text
    /// to the indicator while dictation `run` lasts. The managed settings
    /// decide again once the model is known.
    pub(super) fn follow(&mut self, app: &Rc<App>, run: u64) {
        let commands = self.commands.clone();
        let stopped = Arc::clone(&self.stopped);
        let (asked, options) = (self.asked.clone(), self.options.clone());
        let weak = Rc::downgrade(app);
        glib::spawn_future_local(async move {
            loop {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                if !app.state.borrow().runs.is_current(run) {
                    return;
                }
                let changed = app.setup_changed();
                let now = app.setup.borrow().dictation_plugin();
                match now {
                    ForDictation::Ready { plugin, .. } => {
                        if allowed(&app, &asked, &options) {
                            let _ = commands.send(Command::Plugin(plugin));
                        } else {
                            eprintln!(
                                "typewhisper: the managed settings stopped the live transcription"
                            );
                            stop(&stopped, &commands);
                        }
                        return;
                    }
                    ForDictation::Loading => {}
                    // The dictation's own transcription reports why.
                    ForDictation::Failed(_) | ForDictation::None => return,
                }
                drop(app);
                let _ = changed.recv().await;
            }
        });
        let Some(events) = self.events.take() else {
            return;
        };
        let weak = Rc::downgrade(app);
        glib::spawn_future_local(async move {
            while let Ok(mut event) = events.recv().await {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                if !app.state.borrow().runs.is_current(run) {
                    return;
                }
                // Only the newest text counts.
                while let Ok(next) = events.try_recv() {
                    if matches!(event, StreamEvent::Interrupted(_)) {
                        break;
                    }
                    event = next;
                }
                match event {
                    StreamEvent::Partial(text) => app.live_text(&shown_text(&text)),
                    StreamEvent::Interrupted(reason) => {
                        eprintln!("typewhisper: the live transcription broke off: {reason}");
                        app.live_text("");
                        app.notice(&tr(
                            "Live connection interrupted. The full recording will be transcribed after stopping.",
                        ));
                    }
                }
            }
        });
    }

    /// The stream's result for a recording of `samples` samples, which the
    /// dictation asked of `plugin` with `options`; `Err` when the recording
    /// has to go to the engine again. Blocks until the plugin has answered.
    /// A model that loaded during the recording may come here first; the
    /// stream then gets all samples now.
    pub(super) fn finish(
        mut self,
        samples: usize,
        options: &TranscriptionOptions,
        plugin: &Plugin,
    ) -> Result<Value, String> {
        if *options != self.options {
            return Err("the dictation's options changed".into());
        }
        if self.stopped.load(Ordering::SeqCst) {
            return Err("the managed settings stopped the live transcription".into());
        }
        self.finished = true;
        let (reply, result) = mpsc::channel();
        let finish = Command::Finish {
            samples,
            plugin: Arc::clone(plugin),
            reply,
        };
        self.commands
            .send(finish)
            .map_err(|_| "the live transcription ended".to_owned())?;
        result
            .recv()
            .unwrap_or_else(|_| Err("the live transcription ended".into()))
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if !self.finished {
            stop(&self.stopped, &self.commands);
        }
    }
}

/// Stops the stream at once: the worker sends nothing more but the cancel,
/// which a newer stream on the same plugin is safe from.
fn stop(stopped: &AtomicBool, commands: &mpsc::Sender<Command>) {
    stopped.store(true, Ordering::SeqCst);
    let _ = commands.send(Command::Cancel);
}

/// Whether the managed settings still let the dictation's audio go out as
/// the stream began, with the options it asked for.
fn allowed(app: &App, asked: &TranscriptionOptions, options: &TranscriptionOptions) -> bool {
    dictation_options(app, asked.clone()).is_ok_and(|now| now == *options)
}

/// Stops the stream of the dictation that records when the managed settings
/// changed so that its audio may no longer go out as it began. They apply to
/// a dictation that already runs: its own transcription refuses it at the
/// end, as one without a stream.
pub(super) fn recheck(app: &App) {
    let refused = {
        let state = app.state.borrow();
        let Some(live) = state.recorder.as_ref().and_then(|r| r.live.as_ref()) else {
            return;
        };
        if live.stopped.load(Ordering::SeqCst) || allowed(app, &live.asked, &live.options) {
            return;
        }
        stop(&live.stopped, &live.commands);
        true
    };
    if refused {
        eprintln!("typewhisper: the managed settings stopped the live transcription");
        app.live_text("");
    }
}

/// The recorder's `tap`, which also hands each chunk to `live`.
pub(super) fn with_feed(
    live: Option<&Live>,
    mut tap: impl FnMut(&[f32]) + Send + 'static,
) -> impl FnMut(&[f32]) + Send + 'static {
    let mut feed = live.map(Live::feed);
    move |samples: &[f32]| {
        tap(samples);
        if let Some(feed) = feed.as_mut() {
            feed(samples);
        }
    }
}

/// The worker: begins the stream once the plugin comes, sends the samples
/// and passes the plugin's text on, until the dictation finishes or ends.
fn run(
    mut stream: Stream,
    commands: &mpsc::Receiver<Command>,
    options: &TranscriptionOptions,
    events: &async_channel::Sender<StreamEvent>,
) {
    let forward = &mut |event: StreamEvent| {
        let _ = events.try_send(event);
    };
    loop {
        let command = commands.recv_timeout(POLL);
        // Samples that still wait for a stopped stream go nowhere.
        if stream.is_stopped() {
            stream.cancel();
            return;
        }
        match command {
            Ok(Command::Audio(samples)) => stream.audio(&samples),
            Ok(Command::Plugin(plugin)) => stream.begin(plugin, options),
            Ok(Command::Finish {
                samples,
                plugin,
                reply,
            }) => {
                stream.begin(plugin, options);
                let _ = reply.send(stream.finish(samples, forward));
                return;
            }
            Ok(Command::Cancel) | Err(RecvTimeoutError::Disconnected) => {
                stream.cancel();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        stream.send(false);
        stream.events(forward);
    }
}

/// The worker's side of the stream.
#[derive(Default)]
struct Stream {
    /// The plugin, once the stream has begun there, and the stream's ticket.
    open: Option<(Plugin, StreamTicket)>,
    /// Samples not sent yet: all of them until the plugin comes.
    pending: Vec<f32>,
    /// The samples the recorder gave, and those the plugin got.
    received: usize,
    sent: usize,
    /// Why the stream cannot give the result.
    failed: Option<String>,
    /// See [`Live::stopped`].
    stopped: Arc<AtomicBool>,
}

impl Stream {
    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    fn audio(&mut self, samples: &[f32]) {
        self.received += samples.len();
        if self.failed.is_none() {
            self.pending.extend_from_slice(samples);
        }
    }

    fn begin(&mut self, plugin: Plugin, options: &TranscriptionOptions) {
        if self.failed.is_some() || self.open.is_some() {
            return;
        }
        let begun = match plugin.lock() {
            // Asked under the lock: the stream of the next dictation may
            // already be open, and a new begin would replace it.
            Ok(_) if self.is_stopped() => return,
            Ok(mut process) => process.begin_stream(options).map_err(|e| e.to_string()),
            Err(_) => Err("the plugin is gone".into()),
        };
        match begun {
            Ok(ticket) => self.open = Some((plugin, ticket)),
            Err(reason) => self.fail(reason),
        }
    }

    /// Runs `call` with the plugin's process and the stream's ticket, unless
    /// the stream failed or stopped; `None` then.
    fn with_plugin<T>(
        &self,
        call: impl FnOnce(&mut PluginProcess, StreamTicket) -> Result<T, PluginError>,
    ) -> Option<Result<T, String>> {
        let (plugin, ticket) = self.open.as_ref()?;
        if self.failed.is_some() {
            return None;
        }
        Some(match plugin.lock() {
            Ok(_) if self.is_stopped() => return None,
            Ok(mut process) => call(&mut process, *ticket).map_err(|e| e.to_string()),
            Err(_) => Err("the plugin is gone".into()),
        })
    }

    /// Sends the whole frames that wait, and with `all` the rest too.
    fn send(&mut self, all: bool) {
        let length = if all {
            self.pending.len()
        } else {
            self.pending.len() / FRAME * FRAME
        };
        if length == 0 {
            return;
        }
        let pending = &self.pending[..length];
        match self.with_plugin(|process, ticket| process.stream_audio(ticket, pending)) {
            Some(Ok(())) => {
                self.sent += length;
                self.pending.drain(..length);
            }
            Some(Err(reason)) => self.fail(reason),
            None => {}
        }
    }

    fn events(&mut self, forward: &mut dyn FnMut(StreamEvent)) {
        let mut interrupted = None;
        let read = self.with_plugin(|process, ticket| {
            process.stream_events(ticket, &mut |event| {
                if let StreamEvent::Interrupted(reason) = &event {
                    interrupted = Some(reason.clone());
                }
                forward(event);
            })
        });
        if let Some(Err(reason)) = read {
            self.fail(reason);
        } else if let Some(reason) = interrupted {
            self.fail(reason);
        }
    }

    fn finish(
        &mut self,
        samples: usize,
        forward: &mut dyn FnMut(StreamEvent),
    ) -> Result<Value, String> {
        self.send(true);
        if let Some(reason) = self.failed.take() {
            self.cancel();
            return Err(reason);
        }
        if self.open.is_none() {
            return Err("the model was not ready before the recording ended".into());
        }
        // The recorder hands the tap the same samples as the recording;
        // a stream that missed some would give a text with a gap.
        if self.sent != samples || self.received != samples {
            self.cancel();
            return Err(format!("the stream got {} of {samples} samples", self.sent));
        }
        let result = self
            .with_plugin(|process, ticket| process.finish_stream(ticket, samples, forward))
            .unwrap_or_else(|| Err("the live transcription stopped".into()));
        self.open = None;
        result
    }

    /// Drops the stream in the plugin, unless a newer one replaced it.
    fn cancel(&mut self) {
        if let Some((plugin, ticket)) = self.open.take()
            && let Ok(mut process) = plugin.lock()
        {
            let _ = process.cancel_stream(ticket);
        }
    }

    fn fail(&mut self, reason: String) {
        if self.failed.is_none() {
            eprintln!("typewhisper: the live transcription stopped: {reason}");
            self.failed = Some(reason);
        }
        self.pending = Vec::new();
    }
}

/// The end of `text` that the indicator shows, from the start of a word, with
/// an ellipsis where it leaves out the beginning.
pub(super) fn shown_text(text: &str) -> String {
    let text = text.trim();
    let mut width = 0;
    let mut start = 0;
    for (index, character) in text.char_indices().rev() {
        width += if wide(character) { 2 } else { 1 };
        if width > SHOWN_WIDTH {
            break;
        }
        start = index;
    }
    if start == 0 {
        return text.to_owned();
    }
    let rest = &text[start..];
    // A word cut in two starts after the next space; text without spaces,
    // as in Chinese, is cut anywhere.
    let rest = match rest.find(char::is_whitespace) {
        Some(space) if !text[..start].ends_with(char::is_whitespace) && space < rest.len() / 2 => {
            &rest[space..]
        }
        _ => rest,
    };
    format!("…{}", rest.trim_start())
}

/// Takes the room of two letters, as East Asian wide characters do.
fn wide(character: char) -> bool {
    matches!(
        u32::from(character),
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x3FFFD
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_short_text_whole() {
        assert_eq!(shown_text("  Hello there "), "Hello there");
        assert_eq!(shown_text(""), "");
    }

    #[test]
    fn shows_the_end_of_long_text_from_a_word() {
        let words: Vec<String> = (0..100).map(|n| format!("word{n}")).collect();
        let text = words.join(" ");
        let shown = shown_text(&text);
        assert!(shown.starts_with("…word"), "{shown}");
        assert!(shown.ends_with("word99"));
        assert!(shown.chars().count() <= SHOWN_WIDTH + 1);
        // No word cut in two.
        let first = shown.trim_start_matches('…').split(' ').next().unwrap();
        assert!(words.iter().any(|w| w == first), "{first}");
    }

    #[test]
    fn counts_wide_characters_twice() {
        let text = "文".repeat(300);
        let shown = shown_text(&text);
        assert_eq!(shown.chars().count(), SHOWN_WIDTH / 2 + 1);
        assert!(shown.starts_with('…'));
    }

    #[test]
    fn a_stream_without_its_plugin_leaves_the_result_to_the_engine() {
        let mut stream = Stream::default();
        stream.audio(&[0.0; 4000]);
        stream.send(false);
        assert_eq!(stream.pending.len(), 4000);
        let finished = stream.finish(4000, &mut |_| {});
        assert!(finished.is_err());
    }

    #[test]
    fn a_failed_stream_drops_its_samples() {
        let mut stream = Stream::default();
        stream.audio(&[0.0; 1600]);
        stream.fail("closed".into());
        stream.audio(&[0.0; 1600]);
        assert!(stream.pending.is_empty());
        assert_eq!(stream.received, 3200);
        assert_eq!(stream.finish(3200, &mut |_| {}), Err("closed".into()));
    }

    /// A plugin that answers the first four requests with an empty result,
    /// and keeps everything it gets in the file it returns.
    fn fake_plugin(name: &str) -> (Plugin, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        use tw_plugin_host::{Host, Origin, discover};
        use tw_plugin_protocol::{Frame, write_frame};

        let root = std::env::temp_dir().join(format!("tw-live-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("fake");
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "id": "com.typewhisper.fake", "name": "Fake", "version": "1.0.0",
            "protocolVersion": 1, "minHostVersion": "0.1.0", "executable": "plugin",
            "categories": ["transcription"], "locality": "local",
            "architectures": ["x64", "arm64"]
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        let mut answers = Vec::new();
        for id in 1..=4 {
            let answer = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {}});
            write_frame(&mut answers, &Frame::Json(answer)).unwrap();
        }
        std::fs::write(dir.join("answers"), answers).unwrap();
        let input = dir.join("input");
        let script = format!(
            "#!/bin/sh\ncat '{}'\nexec cat > '{}'\n",
            dir.join("answers").display(),
            input.display()
        );
        let executable = dir.join("plugin");
        std::fs::write(&executable, script).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let installed = discover(&[(root.clone(), Origin::Development)], Host::this("0.1.0"))
            .pop()
            .unwrap();
        // Another test's fork may still hold the new script open for writing.
        for _ in 0..50 {
            match PluginProcess::start(&installed, &root.join("data"), "0.1.0") {
                Ok((process, _)) => return (Arc::new(std::sync::Mutex::new(process)), input),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        panic!("the fake plugin did not start");
    }

    /// The requests and the samples the plugin got.
    fn received(input: &std::path::Path) -> (Vec<String>, Vec<f32>) {
        use tw_plugin_protocol::{Frame, read_frame};
        let bytes = std::fs::read(input).unwrap();
        let mut reader = bytes.as_slice();
        let (mut methods, mut audio) = (Vec::new(), Vec::new());
        while let Ok(Some(frame)) = read_frame(&mut reader) {
            match frame {
                Frame::Json(message) => {
                    methods.push(message["method"].as_str().unwrap_or_default().to_owned());
                }
                Frame::Pcm(samples) => audio.extend(samples),
            }
        }
        (methods, audio)
    }

    #[test]
    fn a_cancelled_stream_leaves_the_next_dictations_stream_alone() {
        let (plugin, input) = fake_plugin("cancelled");
        let options = TranscriptionOptions::default();
        // The cancelled dictation's stream has begun, with samples waiting,
        // when the next dictation's stream begins on the same plugin.
        let mut old = Stream::default();
        old.begin(Arc::clone(&plugin), &options);
        old.audio(&[0.25; 1600]);
        let mut new = Stream::default();
        new.begin(Arc::clone(&plugin), &options);
        assert!(old.open.is_some() && new.open.is_some());
        // Even before its worker sees the cancel, the old stream's samples
        // and its cancel no longer reach the plugin.
        old.send(true);
        assert!(old.failed.is_some());
        old.cancel();
        // A stream stopped before its plugin came does not begin at all.
        let mut late = Stream::default();
        late.stopped.store(true, Ordering::SeqCst);
        late.begin(Arc::clone(&plugin), &options);
        assert!(late.open.is_none());
        new.audio(&[0.5; 1600]);
        new.send(false);
        // Once stopped, as when the managed settings refuse the engine, a
        // stream sends nothing more.
        new.audio(&[0.75; 1600]);
        new.stopped.store(true, Ordering::SeqCst);
        new.send(true);
        new.cancel();
        drop((old, new, late, plugin));
        let (methods, audio) = received(&input);
        assert_eq!(audio, vec![0.5; 1600]);
        assert_eq!(
            methods,
            [
                "initialize",
                "transcription.begin",
                "transcription.begin",
                "transcription.cancel",
                "shutdown"
            ]
        );
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());
    }
}
