//! The text of a dictation while the user still speaks, as on macOS and
//! Windows. For a model that streams, the recording's samples go to the
//! plugin as they come, its text so far shows beside the indicator or in a
//! window of its own, and its final text is the dictation's result. A stream
//! that fails, that missed some of the samples, or that stopped returning
//! text leaves the result to a transcription of the whole recording, as
//! before. For a local model that does not stream, a local engine previews
//! the text, see [`preview`], and the dictation's engine transcribes the
//! whole recording at its end.
//!
//! A worker thread talks to the plugin, holding its lock only for one short
//! call at a time. It keeps the samples until the model is ready, so that a
//! model that loads again for the dictation still gets all of them. A
//! dictation that is cancelled, whose audio the managed settings no longer
//! allow to go out, or whose preview the user turned off stops its stream at
//! once, also while the recorder hands over its last samples or the stream
//! waits for its text, and the stream of the next dictation on the same
//! plugin is safe from its last calls.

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

use super::{App, Plugin, State, dictation_options};
use crate::engine_setup::ForDictation;

mod preview;
mod stabilize;

pub(super) use preview::{
    MATCH_DICTATION, can_preview as previews, has_model, is_local, refusal as preview_refusal,
};
use stabilize::{Activity, Tracker};

/// How often the worker looks for the plugin's text between samples, and
/// the dictation for a stop while it waits for the stream's text.
const POLL: Duration = Duration::from_millis(50);
/// Samples go to the plugin in frames of 100 ms.
const FRAME: usize = 1600;

/// The stream of the dictation that records.
pub(super) struct Live {
    commands: mpsc::Sender<Command>,
    /// The options the dictation asked for, before the managed settings.
    asked: TranscriptionOptions,
    /// What the stream asked of the engine. A dictation whose options
    /// changed by the end goes to the engine again.
    options: TranscriptionOptions,
    events: Option<async_channel::Receiver<StreamEvent>>,
    flags: Arc<Flags>,
    finished: bool,
    /// A preview, rather than a stream, and its engine.
    preview: Option<preview::Engine>,
}

/// What the app and the worker both know of a stream.
#[derive(Default)]
struct Flags {
    /// Set when the stream must stop at once, before the samples that still
    /// wait: the dictation was cancelled, the managed settings no longer let
    /// its audio go out, or the user turned the preview off.
    stopped: AtomicBool,
    /// Set once the recording has stopped and the stream got all of it:
    /// what is left to send then goes out at once, and the preview no
    /// longer stops it.
    finishing: AtomicBool,
    /// Set once the recording has stopped: no preview begins any more, so
    /// the dictation's engine is free for the whole recording.
    recorded: AtomicBool,
    /// Set while the text shows nowhere, as after a switch to a place that
    /// does not show it: the preview waits until it shows again.
    hidden: AtomicBool,
}

/// What the app keeps of the stream of dictation `run` until the dictation
/// ends, to stop it: after the recording, the recorder still hands over its
/// last samples, and the stream then waits for its text.
#[derive(Clone)]
pub(super) struct Control {
    run: u64,
    commands: mpsc::Sender<Command>,
    asked: TranscriptionOptions,
    options: TranscriptionOptions,
    flags: Arc<Flags>,
    /// The preview's engine of its own, which the managed settings may also
    /// refuse while the dictation runs.
    own: Option<Box<tw_plugin_host::InstalledPlugin>>,
}

impl Control {
    fn is_stopped(&self) -> bool {
        self.flags.stopped.load(Ordering::SeqCst)
    }

    fn stop(&self) {
        stop(&self.flags, &self.commands);
    }
}

enum Command {
    Audio(Vec<f32>),
    Plugin(Plugin),
    /// What a preview asks of the model of an engine of its own, which
    /// comes before that engine's plugin.
    Options(TranscriptionOptions),
    Finish {
        samples: usize,
        plugin: Plugin,
        reply: mpsc::Sender<Result<Value, String>>,
    },
    Cancel,
}

impl Live {
    /// A stream for the dictation that begins, when the user wants the text
    /// while speaking and the model takes audio that way, or else a preview,
    /// when the text shows somewhere and a local engine previews it. The
    /// app's `state` is borrowed while the dictation begins.
    pub(super) fn start(app: &App, state: &State) -> Option<Self> {
        // A window on X11 that the user closed for the last dictation
        // shows this one's text again.
        super::appearance::dictation_begins(app);
        let (wanted, chosen) = {
            let settings = app.settings.borrow();
            (
                settings.bool(settings::INDICATOR_TRANSCRIPT_PREVIEW_ENABLED, true),
                settings
                    .string(settings::LIVE_PREVIEW_ENGINE_ID)
                    .unwrap_or_default(),
            )
        };
        if !wanted {
            return None;
        }
        let streams = app.current_model()?.streams;
        let preview = if streams {
            None
        } else {
            // A preview that shows nowhere would only cost time.
            if !super::appearance::shows_live_text(app, state) {
                return None;
            }
            let engine = app.engine();
            Some(preview::engine(
                app,
                &state.plugins,
                &chosen,
                engine.as_ref(),
            )?)
        };
        let asked = app.transcription_options().options;
        let options = dictation_options(app, asked.clone()).ok()?;
        let (commands, received) = mpsc::channel();
        let (events, shown) = async_channel::unbounded();
        let flags = Arc::new(Flags::default());
        let spawned = match &preview {
            None => {
                let begin = options.clone();
                let stream = Stream {
                    flags: Arc::clone(&flags),
                    ..Stream::default()
                };
                std::thread::Builder::new()
                    .name("live-transcription".into())
                    .spawn(move || run(stream, &received, &begin, &events))
            }
            Some(engine) => {
                let own = matches!(engine, preview::Engine::Own(_));
                // An engine of its own gets the options of the model it
                // loads, with its plugin.
                let begin = if own {
                    TranscriptionOptions::default()
                } else {
                    options.clone()
                };
                let worker = Arc::clone(&flags);
                std::thread::Builder::new()
                    .name("live-preview".into())
                    .spawn(move || preview::run(&worker, own, &received, &begin, &events))
            }
        };
        if let Err(error) = spawned {
            eprintln!("typewhisper: starting the live transcription: {error}");
            return None;
        }
        Some(Self {
            commands,
            asked,
            options,
            events: Some(shown),
            flags,
            finished: false,
            preview,
        })
    }

    /// What the app keeps to stop the stream of dictation `run`, see
    /// [`Control`].
    pub(super) fn control(&self, run: u64) -> Control {
        let own = match &self.preview {
            Some(preview::Engine::Own(engine)) => Some(engine.clone()),
            _ => None,
        };
        Control {
            run,
            commands: self.commands.clone(),
            asked: self.asked.clone(),
            options: self.options.clone(),
            flags: Arc::clone(&self.flags),
            own,
        }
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
        let flags = Arc::clone(&self.flags);
        let (asked, options) = (self.asked.clone(), self.options.clone());
        let weak = Rc::downgrade(app);
        if let Some(preview::Engine::Own(engine)) = &self.preview {
            glib::spawn_future_local(start_own(
                weak.clone(),
                (**engine).clone(),
                run,
                commands,
                flags,
            ));
        } else {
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
                                stop(&flags, &commands);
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
        }
        let Some(events) = self.events.take() else {
            return;
        };
        let weak = Rc::downgrade(app);
        let flags = Arc::clone(&self.flags);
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
                    // A stream stopped by the managed settings or the
                    // preview's switch took its text away; a call that was
                    // under way does not bring it back.
                    StreamEvent::Partial(_) if flags.stopped.load(Ordering::SeqCst) => {}
                    StreamEvent::Partial(text) => app.live_text(&text),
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

    /// Whether the live text only previews the dictation, which the
    /// dictation's engine then transcribes as a whole.
    pub(super) fn previews(&self) -> bool {
        self.preview.is_some()
    }

    /// The stream's result for a recording of `samples` samples, which the
    /// dictation asked of `plugin` with `options`; `Err` when the recording
    /// has to go to the engine again, or when the stream was stopped. Blocks
    /// until the plugin has answered, or the stream is stopped meanwhile;
    /// its answer then goes nowhere. A model that loaded during the
    /// recording may come here first; the stream then gets all samples now.
    pub(super) fn finish(
        mut self,
        samples: usize,
        options: &TranscriptionOptions,
        plugin: &Plugin,
    ) -> Result<Value, String> {
        // The preview ends as it drops; one that runs still holds the
        // plugin, which the dictation's transcription then waits for.
        if self.preview.is_some() {
            return Err(preview::PREVIEW_ONLY.into());
        }
        if *options != self.options {
            return Err("the dictation's options changed".into());
        }
        self.flags.finishing.store(true, Ordering::SeqCst);
        if self.is_stopped() {
            return Err(STOPPED.into());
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
        loop {
            match result.recv_timeout(POLL) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) if self.is_stopped() => return Err(STOPPED.into()),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("the live transcription ended".into());
                }
            }
        }
    }

    fn is_stopped(&self) -> bool {
        self.flags.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if !self.finished {
            stop(&self.flags, &self.commands);
        }
    }
}

/// Why a stream that was stopped gives no result.
const STOPPED: &str = "the live transcription was stopped";

/// Stops the stream at once: the worker sends nothing more but the cancel,
/// which a newer stream on the same plugin is safe from.
fn stop(flags: &Flags, commands: &mpsc::Sender<Command>) {
    flags.stopped.store(true, Ordering::SeqCst);
    let _ = commands.send(Command::Cancel);
}

/// Whether the managed settings still let the dictation's audio go out as
/// the stream began, with the options it asked for.
fn allowed(app: &App, asked: &TranscriptionOptions, options: &TranscriptionOptions) -> bool {
    dictation_options(app, asked.clone()).is_ok_and(|now| now == *options)
}

/// Stops the stream of the dictation that runs when the managed settings
/// changed so that its audio may no longer go out as it began, also after
/// its recording stopped, and its preview when they no longer allow the
/// preview's engine of its own. They apply to a dictation that already
/// runs: its own transcription refuses it at the end, as one without a
/// stream.
pub(super) fn recheck(app: &App) {
    let refused = {
        let state = app.state.borrow();
        let Some(control) = state.live.as_ref() else {
            return;
        };
        if control.is_stopped() {
            return;
        }
        let own_refused = control
            .own
            .as_ref()
            .is_some_and(|own| preview::refusal(&app.restrictions(), own).is_some());
        if !own_refused && allowed(app, &control.asked, &control.options) {
            return;
        }
        control.stop();
        true
    };
    if refused {
        eprintln!("typewhisper: the managed settings stopped the live transcription");
        app.live_text("");
    }
}

/// Lets the preview of the dictation that runs go on while its text `shows`
/// somewhere, and holds it while it shows nowhere, as after a switch to a
/// place that does not show it. A stream goes on either way: its text is
/// the dictation's result.
pub(super) fn shows(app: &App, shows: bool) {
    if let Some(control) = app.state.borrow().live.as_ref() {
        control.flags.hidden.store(!shows, Ordering::SeqCst);
    }
}

/// Stops the stream of the dictation that runs when the user turns the
/// preview off, unless the stream already has the whole recording: no more
/// audio goes out while the user speaks, and the whole recording goes to the
/// engine after the recording.
pub(super) fn preview_off(app: &App) {
    let state = app.state.borrow();
    let Some(control) = state.live.as_ref() else {
        return;
    };
    if control.is_stopped() || control.flags.finishing.load(Ordering::SeqCst) {
        return;
    }
    eprintln!("typewhisper: the live transcription stopped, as the preview was turned off");
    control.stop();
}

/// Stops the stream of the dictation that is cancelled, also once its
/// recording has stopped; nothing of it goes to the engine any more.
pub(super) fn cancelled(control: Option<Control>) {
    if let Some(control) = control {
        control.stop();
    }
}

/// Dictation `run` has ended, so its stream needs no stopping any more.
pub(super) fn ended(app: &App, run: u64) {
    let mut state = app.state.borrow_mut();
    if state
        .live
        .as_ref()
        .is_some_and(|control| control.run == run)
    {
        state.live = None;
    }
}

/// The recording of the dictation stopped: a preview that runs ends, and
/// none begins any more, so that the dictation's engine is free for the
/// whole recording. A stream goes on until it has all samples.
pub(super) fn recording_stopped(live: Option<&Live>) {
    if let Some(live) = live {
        live.flags.recorded.store(true, Ordering::SeqCst);
    }
}

/// Starts the preview's own engine for dictation `run` and hands it to the
/// worker. A dictation that ended meanwhile stops it again.
async fn start_own(
    weak: std::rc::Weak<App>,
    engine: tw_plugin_host::InstalledPlugin,
    run: u64,
    commands: mpsc::Sender<Command>,
    flags: Arc<Flags>,
) {
    let Some(app) = weak.upgrade() else {
        return;
    };
    let started = preview::start_own(&app, &engine).await;
    let over = !app.state.borrow().runs.is_current(run)
        || flags.stopped.load(Ordering::SeqCst)
        || flags.recorded.load(Ordering::SeqCst);
    match started {
        Ok((plugin, _)) if over => preview::stop(plugin),
        Ok((plugin, options)) => {
            let _ = commands.send(Command::Options(options));
            if let Err(mpsc::SendError(Command::Plugin(plugin))) =
                commands.send(Command::Plugin(plugin))
            {
                preview::stop(plugin);
            }
        }
        Err(error) => eprintln!(
            "typewhisper: the preview engine {} did not start: {error}",
            engine.manifest.id
        ),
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
            // Only for a preview's engine of its own.
            Ok(Command::Options(_)) => {}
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
        stream.tell(forward);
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
    /// The indicator heard that the stream broke off.
    told: bool,
    /// See [`Flags`].
    flags: Arc<Flags>,
    /// The text so far, kept steady, and whether the stream still
    /// transcribes.
    tracker: Tracker,
}

impl Stream {
    fn is_stopped(&self) -> bool {
        self.flags.stopped.load(Ordering::SeqCst)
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
                self.tracker.sent(&Activity::of(pending));
                self.sent += length;
                self.pending.drain(..length);
            }
            Some(Err(reason)) => self.fail(reason),
            None => {}
        }
    }

    fn events(&mut self, forward: &mut dyn FnMut(StreamEvent)) {
        let mut got = Vec::new();
        let read = self.with_plugin(|process, ticket| {
            process.stream_events(ticket, &mut |event| got.push(event))
        });
        let mut interrupted = None;
        for event in got {
            if let StreamEvent::Interrupted(reason) = &event {
                interrupted = Some(reason.clone());
            }
            self.pass(event, forward);
        }
        if interrupted.is_some() {
            self.told = true;
        }
        if let Some(Err(reason)) = read {
            self.fail(reason);
        } else if let Some(reason) = interrupted {
            self.fail(reason);
        }
    }

    /// Passes an event on, with the text so far kept steady. Text that only
    /// adds words while the user is silent is likely made up, and waits.
    fn pass(&mut self, event: StreamEvent, forward: &mut dyn FnMut(StreamEvent)) {
        match event {
            StreamEvent::Partial(text) => {
                if let Some(shown) = self.tracker.text(&text, true) {
                    forward(StreamEvent::Partial(shown));
                }
            }
            other => forward(other),
        }
    }

    /// Tells the indicator once that a stream that had begun broke off
    /// without a word from the plugin, as when the plugin exited, so that it
    /// no longer shows the text so far. A stream stopped on purpose says
    /// nothing.
    fn tell(&mut self, forward: &mut dyn FnMut(StreamEvent)) {
        let Some(reason) = self.failed.as_ref() else {
            return;
        };
        if self.told || self.open.is_none() || self.is_stopped() {
            return;
        }
        self.told = true;
        forward(StreamEvent::Interrupted(reason.clone()));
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
        let mut got = Vec::new();
        let Some(result) = self.with_plugin(|process, ticket| {
            process.finish_stream(ticket, samples, &mut |event| got.push(event))
        }) else {
            // Stopped meanwhile: the plugin drops the stream.
            self.cancel();
            return Err(STOPPED.into());
        };
        self.open = None;
        for event in got {
            self.pass(event, forward);
        }
        let mut result = result?;
        let text = result["text"].as_str().unwrap_or_default().to_owned();
        // As on macOS: a stream that stayed connected but stopped returning
        // text gives the whole recording to the engine.
        if self.tracker.stalled(&text) {
            return Err("the stream stopped returning text".into());
        }
        if let Some(shown) = self.tracker.instead_of(&text) {
            eprintln!(
                "typewhisper: the live text is the result, as the final text looked like a short unrelated tail"
            );
            result["text"] = shown.into();
            result["language"] = Value::Null;
        }
        Ok(result)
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

/// The end of `text` that fits `room` letters, from the start of a word,
/// with an ellipsis where it leaves out the beginning. A wide character, as
/// in Chinese or Japanese, counts twice.
pub(super) fn shown_text(text: &str, room: usize) -> String {
    let text = text.trim();
    let mut width = 0;
    let mut start = 0;
    for (index, character) in text.char_indices().rev() {
        width += if wide(character) { 2 } else { 1 };
        if width > room {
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

    const SHOWN_WIDTH: usize = 200;

    #[test]
    fn shows_short_text_whole() {
        assert_eq!(shown_text("  Hello there ", SHOWN_WIDTH), "Hello there");
        assert_eq!(shown_text("", SHOWN_WIDTH), "");
    }

    #[test]
    fn shows_the_end_of_long_text_from_a_word() {
        let words: Vec<String> = (0..100).map(|n| format!("word{n}")).collect();
        let text = words.join(" ");
        let shown = shown_text(&text, SHOWN_WIDTH);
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
        let shown = shown_text(&text, SHOWN_WIDTH);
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
    pub(super) fn fake_plugin(name: &str) -> (Plugin, std::path::PathBuf) {
        let empty = vec![serde_json::json!({}); 4];
        let (plugin, input, go) = held_plugin(name, empty, Vec::new());
        std::fs::write(go, "").unwrap();
        (plugin, input)
    }

    /// A plugin that answers its requests in turn with the results `first`,
    /// and with the results `later` once the last file it returns is there.
    /// It keeps everything it gets in the first file it returns, once it
    /// has given all answers.
    pub(super) fn held_plugin(
        name: &str,
        first: Vec<Value>,
        later: Vec<Value>,
    ) -> (Plugin, std::path::PathBuf, std::path::PathBuf) {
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
        let first_count = first.len();
        for (file, results, offset) in [("first", first, 1), ("later", later, first_count + 1)] {
            let mut answers = Vec::new();
            for (index, result) in results.into_iter().enumerate() {
                let id = offset + index;
                let answer = serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result});
                write_frame(&mut answers, &Frame::Json(answer)).unwrap();
            }
            std::fs::write(dir.join(file), answers).unwrap();
        }
        let (input, go) = (dir.join("input"), dir.join("go"));
        let script = format!(
            "#!/bin/sh\ncat '{first}'\nwhile [ ! -e '{go}' ]; do sleep 0.02; done\ncat '{later}'\nexec cat > '{input}'\n",
            first = dir.join("first").display(),
            later = dir.join("later").display(),
            go = go.display(),
            input = input.display()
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
                Ok((process, _)) => {
                    return (Arc::new(std::sync::Mutex::new(process)), input, go);
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        panic!("the fake plugin did not start");
    }

    /// The requests and the samples the plugin got.
    pub(super) fn received(input: &std::path::Path) -> (Vec<String>, Vec<f32>) {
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
    fn tells_the_indicator_once_when_the_plugin_goes_away() {
        // The fake plugin closes its output once it has answered, as a
        // plugin that exited.
        let (plugin, input) = fake_plugin("gone");
        let mut stream = Stream::default();
        stream.begin(Arc::clone(&plugin), &TranscriptionOptions::default());
        assert!(stream.open.is_some());
        let mut events = Vec::new();
        let forward = &mut |event| events.push(event);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while stream.failed.is_none() && std::time::Instant::now() < deadline {
            stream.events(forward);
            stream.tell(forward);
            std::thread::sleep(Duration::from_millis(20));
        }
        stream.tell(forward);
        assert!(
            matches!(events.as_slice(), [StreamEvent::Interrupted(_)]),
            "{events:?}"
        );
        drop((stream, plugin));
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());

        // A stream that was stopped on purpose says nothing.
        let (plugin, input) = fake_plugin("stopped");
        let mut stream = Stream::default();
        stream.begin(Arc::clone(&plugin), &TranscriptionOptions::default());
        stream.flags.stopped.store(true, Ordering::SeqCst);
        stream.fail("closed".into());
        let mut events = Vec::new();
        stream.tell(&mut |event| events.push(event));
        assert!(events.is_empty());
        drop((stream, plugin));
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_stop_ends_the_wait_for_the_streams_text() {
        let (plugin, input) = fake_plugin("wait");
        let (commands, worker) = mpsc::channel();
        let live = Live {
            commands,
            asked: TranscriptionOptions::default(),
            options: TranscriptionOptions::default(),
            events: None,
            flags: Arc::default(),
            finished: false,
            preview: None,
        };
        let control = live.control(7);
        let waiting = std::thread::spawn(move || {
            live.finish(1600, &TranscriptionOptions::default(), &plugin)
        });
        // The worker has the request, and its plugin takes its time.
        let Ok(Command::Finish { reply, .. }) = worker.recv() else {
            panic!("no finish");
        };
        std::thread::sleep(Duration::from_millis(200));
        assert!(!waiting.is_finished());
        // A cancel after the recording stopped, or the managed settings.
        control.stop();
        assert_eq!(waiting.join().unwrap(), Err(STOPPED.to_owned()));
        assert!(matches!(worker.recv(), Ok(Command::Cancel)));
        drop(reply);
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_stream_stopped_at_its_end_is_dropped_in_the_plugin() {
        let (plugin, input) = fake_plugin("stopped-end");
        let mut stream = Stream::default();
        stream.begin(Arc::clone(&plugin), &TranscriptionOptions::default());
        stream.audio(&[0.25; 1600]);
        stream.send(false);
        // Stopped after the recorder handed over all samples.
        stream.flags.stopped.store(true, Ordering::SeqCst);
        assert_eq!(stream.finish(1600, &mut |_| {}), Err(STOPPED.to_owned()));
        drop((stream, plugin));
        let (methods, audio) = received(&input);
        assert_eq!(audio, vec![0.25; 1600]);
        assert_eq!(
            methods,
            [
                "initialize",
                "transcription.begin",
                "transcription.cancel",
                "shutdown"
            ]
        );
        let _ = std::fs::remove_dir_all(input.parent().unwrap().parent().unwrap());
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
        late.flags.stopped.store(true, Ordering::SeqCst);
        late.begin(Arc::clone(&plugin), &options);
        assert!(late.open.is_none());
        new.audio(&[0.5; 1600]);
        new.send(false);
        // Once stopped, as when the managed settings refuse the engine, a
        // stream sends nothing more.
        new.audio(&[0.75; 1600]);
        new.flags.stopped.store(true, Ordering::SeqCst);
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
