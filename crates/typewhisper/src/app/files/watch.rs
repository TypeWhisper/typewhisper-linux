//! Watch Folder, as on macOS: while watching, every complete audio or video
//! file in the folder is transcribed, one after the other, with the engine,
//! the model and the spoken language of files, see [`crate::watch_folder`].
//!
//! The folder's monitor says when files change; a look every
//! [`POLL`] finds files where it says nothing, as in the Flatpak's document
//! portal or on network folders. The engine runs in a plugin process of its
//! own while files wait and stops when none does. Transcribe All goes first:
//! Watch Folder finishes its file and waits until the batch ends, so that
//! the engine does not run twice at once.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use tw_platform::audio::SAMPLE_RATE;
use tw_platform::decode::{self, DecodeError};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings;
use tw_plugin_host::Stopper;

use super::super::{App, CallError, Plugin, bind_setting, engine_name, save_choice, save_values};
use super::super::{text_processing, vocabulary};
use super::{
    Answer, Spec, decode_error, error_text, pick_folder, record_failure, start_plugin, stop_plugin,
};
use crate::pages::file_transcription::Request;
use crate::pages::watch_folder::{Activity, WatchView};
use crate::transcript_export::{self, Format, Transcript};
use crate::watch_folder::{self, Entry, Queue, Saves, Version, Watcher};

/// How often the folder is looked at besides what its monitor says.
const POLL: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(in crate::app) struct Watch {
    watcher: Watcher,
    history: Vec<Entry>,
    /// The folder watched now.
    active: Option<Active>,
    /// Counts the times watching started, so that what an earlier one
    /// started ends with it.
    generation: u64,
    /// The files that are complete, to transcribe in this order.
    pending: Queue,
    /// The worker transcribes files.
    working: bool,
    /// The file transcribed now.
    current: Option<Current>,
    /// Why the files that wait cannot be transcribed now.
    blocked: Option<String>,
    /// Why the folder could not be listed the last time it was looked at.
    unreadable: Option<String>,
    /// Why watching stopped by itself.
    stopped: Option<String>,
    /// A look at the folder runs, and another was asked for meanwhile.
    looking: bool,
    look_again: bool,
    saves: Saves,
}

struct Active {
    folder: PathBuf,
    monitor: Option<gio::FileMonitor>,
    poll: Option<glib::SourceId>,
    /// The next look, a moment after a change, and when it is due.
    timer: Option<(glib::SourceId, Instant)>,
}

impl Drop for Active {
    fn drop(&mut self) {
        if let Some(monitor) = &self.monitor {
            monitor.cancel();
        }
        let timer = self.timer.take().map(|(source, _)| source);
        for source in [self.poll.take(), timer].into_iter().flatten() {
            source.remove();
        }
    }
}

struct Current {
    path: PathBuf,
    name: String,
    cancelled: Arc<AtomicBool>,
    /// Ends the plugin process, once it runs.
    stopper: Option<Stopper>,
}

impl Watch {
    fn watching(&self, generation: u64) -> bool {
        self.active.is_some() && self.generation == generation
    }
}

/// The files the history and the fingerprints are kept in.
fn data_file(name: &str) -> Option<PathBuf> {
    tw_platform::data_dir().ok().map(|dir| dir.join(name))
}

pub(in crate::app) fn start(app: &Rc<App>) {
    let page = &app.ui.files.watch;
    page.show_format(output_format(app));
    page.format.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let format = app.ui.files.watch.chosen_format();
            save_choice(
                &app,
                settings::WATCH_FOLDER_OUTPUT_FORMAT,
                format.extension(),
            );
        }
    ));
    bind_setting(
        app,
        &page.delete_source,
        settings::WATCH_FOLDER_DELETE_SOURCE,
        false,
    );
    bind_setting(
        app,
        &page.auto_start,
        settings::WATCH_FOLDER_AUTO_START,
        false,
    );
    {
        let history = data_file(watch_folder::HISTORY_FILE)
            .map(|path| watch_folder::load(&path))
            .unwrap_or_default();
        let processed = data_file(watch_folder::PROCESSED_FILE)
            .map(|path| watch_folder::load(&path))
            .unwrap_or_default();
        let mut files = app.files.borrow_mut();
        files.watch.history = history;
        files.watch.watcher = Watcher::new(processed);
    }
    let auto_start = app
        .settings
        .borrow()
        .bool(settings::WATCH_FOLDER_AUTO_START, false);
    if auto_start && folder(app).is_some() {
        start_watching(app);
    }
}

pub(in crate::app) fn handle(app: &Rc<App>, request: Request) {
    match request {
        Request::ChooseWatchFolder => {
            glib::spawn_future_local(choose(Rc::clone(app), true));
        }
        Request::ChooseOutputFolder => {
            glib::spawn_future_local(choose(Rc::clone(app), false));
        }
        Request::ResetOutputFolder => {
            save_values(app, vec![(settings::WATCH_FOLDER_OUTPUT, Value::Null)]);
        }
        Request::StartWatching => start_watching(app),
        Request::StopWatching => stop_watching(app, None),
        Request::ClearHistory => {
            app.files.borrow_mut().watch.history.clear();
            save_history(app);
        }
        Request::OpenTranscript(path) => open(app, &path),
        _ => {}
    }
}

fn folder(app: &App) -> Option<PathBuf> {
    folder_setting(app, settings::WATCH_FOLDER)
}

fn folder_setting(app: &App, key: &str) -> Option<PathBuf> {
    app.settings
        .borrow()
        .string(key)
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
}

fn output_format(app: &App) -> Format {
    Format::from_stored(
        app.settings
            .borrow()
            .string(settings::WATCH_FOLDER_OUTPUT_FORMAT)
            .as_deref(),
    )
}

/// Asks for the watched folder, or for the output folder. In the Flatpak,
/// the desktop's portal gives the app access to the folder chosen.
async fn choose(app: Rc<App>, watched: bool) {
    let title = if watched {
        tr("Select Watch Folder…")
    } else {
        tr("Select Output Folder…")
    };
    let Some(chosen) = pick_folder(&app, title.trim_end_matches('…').trim_end()).await else {
        return;
    };
    let key = if watched {
        settings::WATCH_FOLDER
    } else {
        settings::WATCH_FOLDER_OUTPUT
    };
    save_choice(&app, key, &chosen.to_string_lossy());
    // Watching goes on with the new folder.
    if watched && app.files.borrow().watch.active.is_some() {
        start_watching(&app);
    }
    super::refresh(&app);
}

fn start_watching(app: &Rc<App>) {
    let Some(folder) = folder(app) else {
        return;
    };
    let generation = {
        let mut files = app.files.borrow_mut();
        let watch = &mut files.watch;
        cancel_current(watch);
        watch.active = None;
        watch.pending.clear();
        watch.blocked = None;
        watch.unreadable = None;
        watch.stopped = None;
        watch.generation += 1;
        watch.watcher.restart();
        watch.generation
    };
    if !folder.is_dir() {
        stop_watching(app, Some(gone(&folder)));
        return;
    }
    let monitor = gio::File::for_path(&folder)
        .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        .inspect_err(|error| {
            // Looking every few seconds finds the files anyway.
            eprintln!(
                "typewhisper: {} cannot be monitored: {error}",
                folder.display()
            );
        })
        .ok();
    if let Some(monitor) = &monitor {
        monitor.connect_changed(glib::clone!(
            #[weak]
            app,
            move |_, file, other, event| changed(&app, generation, file, other, event)
        ));
    }
    let poll = glib::timeout_add_local(
        POLL,
        glib::clone!(
            #[weak]
            app,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                look(&app, generation);
                glib::ControlFlow::Continue
            }
        ),
    );
    app.files.borrow_mut().watch.active = Some(Active {
        folder,
        monitor,
        poll: Some(poll),
        timer: None,
    });
    look(app, generation);
    super::refresh(app);
}

fn gone(folder: &Path) -> String {
    tr_with(
        "The watched folder cannot be read: {folder}",
        &[("folder", &folder.to_string_lossy())],
    )
}

/// Stops watching, and the file transcribed now, which is transcribed again
/// next time. `why` is set when watching stopped by itself.
fn stop_watching(app: &App, why: Option<String>) {
    {
        let mut files = app.files.borrow_mut();
        let watch = &mut files.watch;
        cancel_current(watch);
        watch.active = None;
        watch.pending.clear();
        watch.blocked = None;
        watch.unreadable = None;
        watch.stopped = why;
    }
    super::refresh(app);
}

fn cancel_current(watch: &mut Watch) {
    if let Some(current) = &watch.current {
        current.cancelled.store(true, Ordering::SeqCst);
        if let Some(stopper) = &current.stopper {
            stopper.stop();
        }
    }
}

/// What the folder's monitor says.
fn changed(
    app: &Rc<App>,
    generation: u64,
    file: &gio::File,
    other: Option<&gio::File>,
    event: gio::FileMonitorEvent,
) {
    use gio::FileMonitorEvent as Event;
    let Some(path) = file.path() else {
        return;
    };
    let now = Instant::now();
    let folder_gone = {
        let mut files = app.files.borrow_mut();
        let watch = &mut files.watch;
        let Some(active) = watch
            .active
            .as_ref()
            .filter(|_| watch.generation == generation)
        else {
            return;
        };
        let folder_gone = path == active.folder
            && matches!(
                event,
                Event::Deleted | Event::MovedOut | Event::Renamed | Event::Unmounted
            );
        match event {
            Event::Created | Event::Changed => watch.watcher.written(&path, now),
            Event::ChangesDoneHint | Event::MovedIn | Event::Deleted | Event::MovedOut => {
                watch.watcher.finished(&path);
            }
            Event::Renamed => {
                watch.watcher.finished(&path);
                if let Some(renamed) = other.and_then(|o| o.path()) {
                    watch.watcher.finished(&renamed);
                }
            }
            _ => {}
        }
        folder_gone.then(|| active.folder.clone())
    };
    if let Some(folder) = folder_gone {
        stop_watching(app, Some(gone(&folder)));
        return;
    }
    look_in(app, generation, watch_folder::QUIET);
}

/// Looks at the folder after `delay`, unless a look is due sooner, so that
/// a file written on and on does not hold back the others.
fn look_in(app: &Rc<App>, generation: u64, delay: Duration) {
    let mut files = app.files.borrow_mut();
    let watch = &mut files.watch;
    if !watch.watching(generation) {
        return;
    }
    let Some(active) = watch.active.as_mut() else {
        return;
    };
    let due = Instant::now() + delay;
    if let Some((timer, sooner)) = active.timer.take() {
        if sooner <= due {
            active.timer = Some((timer, sooner));
            return;
        }
        timer.remove();
    }
    let weak = Rc::downgrade(app);
    let timer = glib::timeout_add_local_once(delay, move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if let Some(active) = app.files.borrow_mut().watch.active.as_mut() {
            // It ran; it must not be removed.
            active.timer = None;
        }
        look(&app, generation);
    });
    active.timer = Some((timer, due));
}

/// Lists the folder and takes the files that are complete.
fn look(app: &Rc<App>, generation: u64) {
    let folder = {
        let mut files = app.files.borrow_mut();
        let watch = &mut files.watch;
        let Some(active) = watch
            .active
            .as_ref()
            .filter(|_| watch.generation == generation)
        else {
            return;
        };
        if watch.looking {
            watch.look_again = true;
            return;
        }
        watch.looking = true;
        active.folder.clone()
    };
    let app = Rc::clone(app);
    glib::spawn_future_local(async move {
        let listing = folder.clone();
        let began = Instant::now();
        // A network folder may be slow to list.
        let listed = gio::spawn_blocking(move || watch_folder::list(&listing))
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("the listing failed")));
        let (again, look_again) = {
            let mut files = app.files.borrow_mut();
            let watch = &mut files.watch;
            watch.looking = false;
            if !watch.watching(generation) {
                return;
            }
            let look_again = std::mem::take(&mut watch.look_again);
            match listed {
                Ok(listed) => {
                    watch.unreadable = None;
                    let look = watch.watcher.look(listed, began, Instant::now());
                    let current = watch.current.as_ref().map(|c| c.path.as_path());
                    watch.pending.update(look.ready, current);
                    (Ok(look.again), look_again)
                }
                Err(error) => (Err(error), look_again),
            }
        };
        match again {
            Ok(again) => {
                if let Some(again) = again {
                    look_in(&app, generation, again);
                }
            }
            Err(error) => {
                eprintln!(
                    "typewhisper: {} could not be listed: {error}",
                    folder.display()
                );
                if !folder.is_dir() {
                    stop_watching(&app, Some(gone(&folder)));
                    return;
                }
                // Watching goes on, as the folder may be readable again,
                // but the page says that no file is found now.
                let mut files = app.files.borrow_mut();
                if files.watch.watching(generation) {
                    files.watch.unreadable = Some(gone(&folder));
                }
            }
        }
        if look_again {
            look(&app, generation);
        }
        wake(&app);
        super::refresh(&app);
    });
}

/// Starts transcribing the files that wait, if they can be now.
pub(in crate::app) fn wake(app: &Rc<App>) {
    let generation = {
        let files = app.files.borrow();
        let watch = &files.watch;
        if watch.working
            || watch.active.is_none()
            || watch.pending.is_empty()
            || files.batch.is_some()
        {
            return;
        }
        watch.generation
    };
    // Waits without trying while the engine is not ready, or the managed
    // settings refuse its audio, so that the page's refresh does not start
    // a worker that stops at once, and again on its refresh.
    let blocked = match super::spec(app) {
        Ok(spec) => app
            .audio_refusal(&spec.engine, Some(&spec.model.id))
            .map(|refusal| refusal.text()),
        Err(crate::pages::file_transcription::Blocked::Dictation) => {
            Some(tr("Set up an engine on Dictation to transcribe files."))
        }
        Err(
            crate::pages::file_transcription::Blocked::Own(why)
            | crate::pages::file_transcription::Blocked::SetUp(why),
        ) => Some(why),
    };
    if let Some(why) = blocked {
        app.files.borrow_mut().watch.blocked = Some(why);
        return;
    }
    {
        let mut files = app.files.borrow_mut();
        files.watch.working = true;
        files.watch.blocked = None;
    }
    glib::spawn_future_local(work(Rc::clone(app), generation));
}

/// The worker runs, so a batch waits until it ends.
pub(in crate::app) fn busy(app: &App) -> bool {
    app.files.borrow().watch.working
}

/// What a file came to.
enum Outcome {
    /// The transcript was written here.
    Done(PathBuf),
    Failed(String),
    /// The managed settings refuse the audio now, or the engine lacks its
    /// API key: why. The file waits.
    Waits(String),
    /// The engine, its model or its settings changed while the file was
    /// read or the engine started; it is taken again with the new ones.
    Again,
    /// Watching stopped meanwhile.
    Cancelled,
}

/// The plugin process of the worker, and what it runs with.
struct Running {
    spec: Spec,
    plugin: Plugin,
    stopper: Stopper,
}

async fn work(app: Rc<App>, generation: u64) {
    let mut running: Option<Running> = None;
    loop {
        let path = {
            let mut files = app.files.borrow_mut();
            let batch = files.batch.is_some();
            let watch = &mut files.watch;
            if !watch.watching(generation) || batch {
                break;
            }
            watch.pending.pop()
        };
        let Some((path, found)) = path else {
            break;
        };
        let spec = match super::spec(&app) {
            Ok(spec) => spec,
            Err(_) => {
                // It waits again until the engine is ready.
                app.files.borrow_mut().watch.pending.push_front(path, found);
                break;
            }
        };
        if let Some(refusal) = app.audio_refusal(&spec.engine, Some(&spec.model.id)) {
            let mut files = app.files.borrow_mut();
            files.watch.pending.push_front(path, found);
            files.watch.blocked = Some(refusal.text());
            break;
        }
        // Gone, no longer a file, or written since a look found it
        // complete, as it waited: a later look takes it again once it is
        // complete.
        let now = Version::read(&path);
        if !app
            .files
            .borrow()
            .watch
            .watcher
            .still_complete(&path, found, now)
        {
            continue;
        }
        let version = found;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cancelled = Arc::new(AtomicBool::new(false));
        app.files.borrow_mut().watch.current = Some(Current {
            path: path.clone(),
            name: name.clone(),
            cancelled: Arc::clone(&cancelled),
            stopper: running.as_ref().map(|r| r.stopper.clone()),
        });
        super::refresh(&app);
        let outcome = transcribe(&app, &mut running, &path, &name, &cancelled).await;
        app.files.borrow_mut().watch.current = None;
        if !app.files.borrow().watch.watching(generation) {
            break;
        }
        match outcome {
            Outcome::Cancelled => {}
            Outcome::Again => app.files.borrow_mut().watch.pending.push_front(path, found),
            Outcome::Waits(why) => {
                let mut files = app.files.borrow_mut();
                files.watch.pending.push_front(path, found);
                files.watch.blocked = Some(why);
                break;
            }
            Outcome::Done(output) => {
                {
                    let mut files = app.files.borrow_mut();
                    files.watch.watcher.transcribed(&path, version);
                    watch_folder::record(
                        &mut files.watch.history,
                        Entry::new(&name, Ok(&output), SystemTime::now()),
                    );
                }
                delete_source(&app, &path, version).await;
                save_history(&app);
            }
            Outcome::Failed(error) => {
                {
                    let mut files = app.files.borrow_mut();
                    files.watch.watcher.failed(&path, version);
                    watch_folder::record(
                        &mut files.watch.history,
                        Entry::new(&name, Err(&error), SystemTime::now()),
                    );
                }
                record_failure(&app, &path, &error);
                save_history(&app);
            }
        }
        super::refresh(&app);
    }
    // The engine runs only while files wait.
    if let Some(running) = running {
        stop_plugin(running.plugin);
    }
    app.files.borrow_mut().watch.working = false;
    super::refresh(&app);
}

/// Transcribes the file at `path` and writes its transcript, with what
/// files are transcribed with once it is read.
async fn transcribe(
    app: &Rc<App>,
    running: &mut Option<Running>,
    path: &Path,
    name: &str,
    cancelled: &Arc<AtomicBool>,
) -> Outcome {
    let reading = path.to_owned();
    let stop = Arc::clone(cancelled);
    let samples = gio::spawn_blocking(move || decode::decode(&reading, &stop, |_| {}))
        .await
        .unwrap_or_else(|_| Err(DecodeError::Unreadable(tr("The file could not be read."))));
    let samples = match samples {
        Ok(samples) => samples,
        Err(DecodeError::Cancelled) => return Outcome::Cancelled,
        Err(error) => return Outcome::Failed(decode_error(&error)),
    };
    if cancelled.load(Ordering::SeqCst) {
        return Outcome::Cancelled;
    }
    // The engine, its model or its settings, such as a server profile, may
    // have changed while the file was read.
    let Ok(spec) = super::spec(app) else {
        return Outcome::Again;
    };
    let spec = &spec;

    // They changed since the last file.
    if let Some(old) = running.take_if(|r| !r.spec.same(spec)) {
        stop_plugin(old.plugin);
    }
    if running.is_none() {
        let stopper = std::cell::RefCell::new(None);
        let started = start_plugin(app, spec, |app, process_stopper| {
            if cancelled.load(Ordering::SeqCst) {
                return false;
            }
            if let Some(current) = app.files.borrow_mut().watch.current.as_mut() {
                current.stopper = Some(process_stopper.clone());
            }
            *stopper.borrow_mut() = Some(process_stopper);
            true
        })
        .await;
        match (started, stopper.into_inner()) {
            (Ok(plugin), Some(stopper)) => {
                *running = Some(Running {
                    spec: spec.clone(),
                    plugin,
                    stopper,
                });
            }
            (Ok(plugin), None) => {
                stop_plugin(plugin);
                return Outcome::Cancelled;
            }
            (Err(_), _) if cancelled.load(Ordering::SeqCst) => return Outcome::Cancelled,
            (Err(CallError::NeedsKey), _) => {
                // The key went after the engine's models were listed. The
                // file waits until the engine is set up again, unless files
                // could still go to it.
                super::models::needs_key(app, &spec.engine);
                let why = error_text(CallError::NeedsKey);
                return match super::spec(app) {
                    Ok(_) => Outcome::Failed(why),
                    Err(_) => Outcome::Waits(why),
                };
            }
            (Err(error), _) => return Outcome::Failed(error_text(error)),
        }
    }
    let Some(plugin) = running.as_ref().map(|r| Arc::clone(&r.plugin)) else {
        return Outcome::Cancelled;
    };
    if cancelled.load(Ordering::SeqCst) {
        return Outcome::Cancelled;
    }

    // What files are transcribed with may change while the engine starts
    // too: no file goes to an engine that runs with old settings.
    if !super::spec(app).is_ok_and(|now| now.same(spec)) {
        return Outcome::Again;
    }
    // The managed settings may have changed while the file was read or the
    // model loaded. They apply where audio goes to the engine, as for a
    // batch, so no file is sent after.
    if let Some(refusal) = app.audio_refusal(&spec.engine, Some(&spec.model.id)) {
        return Outcome::Waits(refusal.text());
    }
    let asked = super::asked(app, spec);
    // Checked with the audio, as for a batch.
    let options = app.sendable_options(&spec.engine, asked.options);
    let text_languages = asked.text_languages;
    let processing = text_processing::options(app);
    let source = spec.source();
    let duration = samples.len() as f64 / f64::from(SAMPLE_RATE);
    let answer = gio::spawn_blocking(move || -> Result<Answer, CallError> {
        let mut process = plugin.lock().map_err(|_| CallError::Lost)?;
        let answer = process
            .transcribe_with(&samples, &options)
            .map_err(|e| CallError::from_plugin(e, &source))?;
        Ok(Answer::normalized(
            &answer,
            &options,
            &text_languages,
            &processing,
        ))
    })
    .await
    .unwrap_or(Err(CallError::Lost));
    if cancelled.load(Ordering::SeqCst) {
        return Outcome::Cancelled;
    }
    let mut answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            // A plugin that stopped starts again for the next file.
            if matches!(error, CallError::Lost)
                && let Some(lost) = running.take()
            {
                stop_plugin(lost.plugin);
            }
            return Outcome::Failed(error_text(error));
        }
    };
    answer.correct(|texts| vocabulary::correct(app, texts));
    write(app, spec, path, name, &answer, duration).await
}

/// Writes the transcript to the output folder, or to the watched one.
async fn write(
    app: &App,
    spec: &Spec,
    path: &Path,
    name: &str,
    answer: &Answer,
    duration: f64,
) -> Outcome {
    let format = output_format(app);
    let deletes = app
        .settings
        .borrow()
        .bool(settings::WATCH_FOLDER_DELETE_SOURCE, false);
    let Some(folder) = folder_setting(app, settings::WATCH_FOLDER_OUTPUT)
        .or_else(|| path.parent().map(Path::to_path_buf))
    else {
        return Outcome::Failed(tr("The transcript could not be saved."));
    };
    let engine = engine_name(Some(&spec.engine));
    let transcript = Transcript {
        file_name: name,
        // A source that goes is not named, as on macOS.
        path: (!deletes).then_some(path),
        text: &answer.text,
        segments: &answer.segments,
        language: answer.language.as_deref(),
        duration,
        engine: &engine,
        date: SystemTime::now(),
    };
    let Some(content) = transcript_export::content(&transcript, format) else {
        return Outcome::Failed(tr("No text found"));
    };
    let base = transcript_export::base_name(name).to_owned();
    let extension = format.extension();
    // A network folder may be slow to write to; the window goes on
    // meanwhile.
    let written = gio::spawn_blocking(move || {
        transcript_export::write_new_file(&content, &folder, &base, extension)
    })
    .await;
    match written {
        Ok(Ok(written)) => Outcome::Done(written),
        Ok(Err(error)) => Outcome::Failed(tr_with(
            "The transcript could not be saved: {error}",
            &[("error", &error.to_string())],
        )),
        Err(_) => Outcome::Failed(tr("The transcript could not be saved.")),
    }
}

/// Deletes the source after its transcript was saved, when the setting
/// asks for it and the file did not change meanwhile.
/// Moves the transcribed file to the trash, where a program that still
/// writes it after a long pause keeps writing, instead of losing it. Where
/// the folder has no trash, the file is deleted as on macOS.
async fn delete_source(app: &App, path: &Path, version: Version) {
    let deletes = app
        .settings
        .borrow()
        .bool(settings::WATCH_FOLDER_DELETE_SOURCE, false);
    if !deletes || Version::read(path) != Some(version) {
        return;
    }
    let file = gio::File::for_path(path);
    let mut result = file.trash_future(glib::Priority::DEFAULT).await;
    if let Err(error) = &result
        && error.matches(gio::IOErrorEnum::NotSupported)
    {
        // Another program may have put a new file there meanwhile, which
        // must stay.
        if Version::read(path) != Some(version) {
            return;
        }
        result = file.delete_future(glib::Priority::DEFAULT).await;
    }
    if let Err(error) = result {
        eprintln!(
            "typewhisper: {} could not be deleted: {error}",
            path.display()
        );
    }
}

/// Keeps the history and the fingerprints for the next start, one save at
/// a time, see [`Saves`].
fn save_history(app: &Rc<App>) {
    if !app.files.borrow_mut().watch.saves.start() {
        return;
    }
    let app = Rc::clone(app);
    glib::spawn_future_local(async move {
        loop {
            let (history, processed) = {
                let files = app.files.borrow();
                (files.watch.history.clone(), files.watch.watcher.processed())
            };
            let saved = gio::spawn_blocking(move || {
                for (name, saved) in [
                    (
                        watch_folder::HISTORY_FILE,
                        data_file(watch_folder::HISTORY_FILE)
                            .map(|path| watch_folder::save(&path, &history)),
                    ),
                    (
                        watch_folder::PROCESSED_FILE,
                        data_file(watch_folder::PROCESSED_FILE)
                            .map(|path| watch_folder::save(&path, &processed)),
                    ),
                ] {
                    if let Some(Err(error)) = saved {
                        eprintln!("typewhisper: {name} could not be saved: {error}");
                    }
                }
            })
            .await;
            if saved.is_err() {
                eprintln!("typewhisper: the Watch Folder history could not be saved");
            }
            if !app.files.borrow_mut().watch.saves.next() {
                break;
            }
        }
    });
}

/// Opens a transcript with the desktop's app for it.
fn open(app: &Rc<App>, path: &Path) {
    let launcher = gtk::FileLauncher::new(Some(&gio::File::for_path(path)));
    let weak = Rc::downgrade(app);
    launcher.launch(
        Some(&app.ui.window.window),
        gio::Cancellable::NONE,
        move |result| {
            if let (Err(error), Some(app)) = (result, weak.upgrade())
                && !error.matches(gtk::DialogError::Dismissed)
            {
                app.notice(&tr_with(
                    "The transcript could not be opened: {error}",
                    &[("error", error.message())],
                ));
            }
        },
    );
}

/// Shows what watching does now.
pub(in crate::app) fn refresh(app: &App) {
    let folder = folder(app);
    let output = folder_setting(app, settings::WATCH_FOLDER_OUTPUT);
    let files = app.files.borrow();
    let watch = &files.watch;
    let activity = if let Some(why) = &watch.stopped {
        Activity::Stopped(why.clone())
    } else if watch.active.is_none() {
        Activity::Off
    } else if let Some(current) = &watch.current {
        Activity::Transcribing(current.name.clone())
    } else if let Some(why) = watch.unreadable.as_ref().or(watch.blocked.as_ref()) {
        Activity::Blocked(why.clone())
    } else if !watch.pending.is_empty() && files.batch.is_some() {
        Activity::Waiting
    } else {
        Activity::Watching
    };
    app.ui.files.watch.show(&WatchView {
        folder: folder.as_deref(),
        output: output.as_deref(),
        activity: &activity,
        history: &watch.history,
    });
}
