//! The Recorder in the app: its settings, the recording that runs, the
//! folder and its recordings, the player, and the routes of the local API
//! under `/v1/recorder`.
//!
//! A saved recording goes to File Transcription when the user wants a
//! transcript, through the app's `add-files` action that `typewhisper
//! <files>` and Open With use too.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Map, Value, json};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::playback::{Event, Playback};
use tw_platform::recorder::wav::FileId;
use tw_platform::recorder::{EchoHandling, Options, Outcome, Session, Source, Tracks, lost_text};
use tw_platform::settings;

use super::{App, bind_setting, files, microphone, save_choice};
use crate::api::discovery;
use crate::api::http::{Request as ApiRequest, Response};
use crate::pages::recorder::{Library, Live, Phase, Playing, Request};
use crate::recorder::{self, Entry, FOLDER_NAME};

/// How often the page shows the time, the levels and the player's position.
const TICK: Duration = Duration::from_millis(100);
/// How long the folder is quiet before the list is read again.
const SETTLE: Duration = Duration::from_millis(300);
/// The sessions kept for `GET /v1/recorder/session`.
const KEPT_SESSIONS: usize = 32;
/// How long the quit waits for the Recorder's file to be closed.
const QUIT_SAVE_WAIT: Duration = Duration::from_secs(10);
/// How long `GET /v1/recorder/session` waits to learn whether its
/// recording is still where it was, as the folder may not answer.
const SESSION_LOOKUP_WAIT: Duration = Duration::from_secs(1);
/// How long the folder chooser waits to learn whether the folder is there,
/// to open in it, as one on a network share may not answer.
const FOLDER_PROBE_WAIT: Duration = Duration::from_millis(250);
/// The folder in the app's state folder with the marks of recordings whose
/// file is not closed yet, see [`recorder::mark_unfinished`].
const UNFINISHED: &str = "recorder-unfinished";

#[derive(Default)]
pub(super) struct Recorder {
    /// A recording whose file is being created.
    starting: Option<Starting>,
    running: Option<Running>,
    /// The file of the recording that is being closed, its length and the
    /// file itself, whatever its name.
    saving: Option<(PathBuf, f64, Option<FileId>)>,
    /// Ends once that recording is closed.
    closing: Option<mpsc::Receiver<()>>,
    /// Why the last recording ended or could not start.
    message: Option<String>,
    player: Option<Loaded>,
    timer: Option<glib::SourceId>,
    entries: Vec<Entry>,
    /// Why the folder could not be read.
    list_error: Option<String>,
    /// The folder that `entries` and `list_error` are of.
    listed: Option<PathBuf>,
    /// Hears files added, renamed or removed in the folder, also by others.
    monitor: Option<(PathBuf, gio::FileMonitor)>,
    /// The list is read again once the folder is quiet.
    relist: Option<glib::SourceId>,
    /// The folder whose list is being read on a worker thread, and which
    /// read of the list that is.
    reading: Option<(PathBuf, u64)>,
    reads: u64,
    /// The list is read again once that read is done.
    read_again: bool,
    /// The sessions of the local API whose file is being looked for on a
    /// worker thread, which a folder that does not answer holds.
    looking: Rc<RefCell<HashSet<String>>>,
    sessions: VecDeque<ApiSession>,
}

/// What the worker thread that creates a recording's file gives: the
/// recording and its file, or why it could not start.
type Opened = Result<(Session, PathBuf), String>;

/// A recording whose file is created on a worker thread, as the folder may
/// be on a network share that does not answer. No other recording starts
/// meanwhile.
struct Starting {
    /// Its session for the local API.
    id: String,
    opened: Arc<Mutex<Option<Opened>>>,
    /// Ends once the worker is done.
    done: mpsc::Receiver<()>,
}

struct Running {
    session: Session,
    path: PathBuf,
    /// The file, whatever a file manager names it.
    file: Option<FileId>,
    /// Its session for the local API.
    id: String,
    microphone: bool,
    system_audio: bool,
}

struct Loaded {
    player: Playback,
    path: PathBuf,
    /// The second a seek goes to, until the player got there.
    seeking: Option<f64>,
}

/// A recording as `GET /v1/recorder/session` tells it, with the macOS
/// states.
struct ApiSession {
    id: String,
    status: ApiStatus,
    /// The recording's file, until it failed or went to the Trash.
    output_file: Option<PathBuf>,
    /// That file, once it was saved, whatever its name.
    file: Option<FileId>,
    error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApiStatus {
    Recording,
    Finalizing,
    Completed,
    Failed,
}

impl ApiStatus {
    fn raw(self) -> &'static str {
        match self {
            ApiStatus::Recording => "recording",
            ApiStatus::Finalizing => "finalizing",
            ApiStatus::Completed => "completed",
            ApiStatus::Failed => "failed",
        }
    }
}

/// Why a recording did not start.
enum StartError {
    NoSource,
    Recording,
    Saving,
    Failed(String),
}

pub(super) fn start(app: &Rc<App>) {
    let page = &app.ui.recorder;
    bind_setting(app, &page.microphone, settings::RECORDER_MIC_ENABLED, true);
    bind_setting(
        app,
        &page.system_audio,
        settings::RECORDER_SYSTEM_AUDIO_ENABLED,
        false,
    );
    bind_setting(
        app,
        &page.transcribe,
        settings::RECORDER_TRANSCRIPTION_ENABLED,
        true,
    );
    for row in [&page.microphone, &page.system_audio] {
        row.connect_active_notify(glib::clone!(
            #[weak]
            app,
            move |_| refresh_live(&app)
        ));
    }
    page.show_tracks(tracks(app));
    page.tracks.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let tracks = app.ui.recorder.chosen_tracks();
            save_choice(&app, settings::RECORDER_TRACK_MODE, tracks.raw());
            refresh_live(&app);
        }
    ));
    page.show_echo(echo(app));
    page.echo.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let echo = app.ui.recorder.chosen_echo();
            save_choice(&app, settings::RECORDER_MIC_DUCKING_MODE, echo.raw());
        }
    ));
    page.connect_requests(glib::clone!(
        #[weak]
        app,
        move |request| handle(&app, request)
    ));
    page.connect_held(glib::clone!(
        #[weak]
        app,
        #[upgrade_or_default]
        move || files::paths(&app)
    ));
    clean_unfinished(app);
    refresh_library(app);
    refresh_live(app);
}

/// The folder with the marks of recordings whose file is not closed yet.
fn marks() -> Option<PathBuf> {
    match tw_platform::state_dir() {
        Ok(dir) => Some(dir.join(UNFINISHED)),
        Err(error) => {
            eprintln!("typewhisper: recorder: no state folder for unfinished recordings: {error}");
            None
        }
    }
}

/// The recording `id` has its file closed, or none: it is not unfinished.
fn unmark(id: &str) {
    if let Some(marks) = marks() {
        recorder::unmark(&marks, id);
    }
}

/// Removes the empty files that an earlier run created for a recording and
/// could not close, as when it quit while a folder that stopped answering
/// still created the file. A file with samples stays. A file that cannot be
/// found or looked at keeps its mark for a later run, as its folder may be
/// mounted then, until the mark is older than [`recorder::KEEP_MARK`]. On a
/// worker thread, as that folder may still not answer; the marks are read
/// now, so that those of this run's recordings are not among them.
fn clean_unfinished(app: &Rc<App>) {
    let Some(marks) = marks() else {
        return;
    };
    let left = recorder::unfinished(&marks);
    if left.is_empty() {
        return;
    }
    let cleaning = gio::spawn_blocking(move || {
        let mut removed = false;
        for (id, path) in left {
            match recorder::remove_if_empty(&path) {
                Ok(gone) => {
                    removed |= gone;
                    recorder::unmark(&marks, &id);
                }
                Err(error) => {
                    let expired = recorder::mark_expired(&marks, &id, SystemTime::now());
                    eprintln!(
                        "typewhisper: recorder: cannot look at the unfinished recording {}{}: {error}",
                        path.display(),
                        if expired { ", giving up on it" } else { "" }
                    );
                    if expired {
                        recorder::unmark(&marks, &id);
                    }
                }
            }
        }
        removed
    });
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            if let Ok(true) = cleaning.await {
                refresh_library(&app);
            }
        }
    ));
}

/// Whether no recording starts, runs or is being saved: the app may then
/// quit at once, as Delete All Data does.
pub(super) fn idle(app: &App) -> bool {
    let recorder = app.recorder.borrow();
    recorder.starting.is_none() && recorder.running.is_none() && recorder.saving.is_none()
}

/// Stops a recording that runs, so that its file is complete, at the quit,
/// and waits a while for it, or for one that was stopped and is being
/// closed. A file whose disk stopped answering, as a network folder can,
/// gets only so long.
pub(super) fn quit(app: &App) {
    let (starting, running, closing) = {
        let mut recorder = app.recorder.borrow_mut();
        (
            recorder.starting.take(),
            recorder.running.take(),
            recorder.closing.take(),
        )
    };
    let deadline = Instant::now() + QUIT_SAVE_WAIT;
    let left = || deadline.saturating_duration_since(Instant::now());
    // A recording whose file was being created is stopped as soon as it
    // runs, which leaves no file, as nothing was recorded. One whose file is
    // not created in time stays marked: the next start removes the empty
    // file that its folder may create once it answers.
    let mut opened = true;
    let mut session = running.map(|running| (running.session, running.id));
    if let Some(starting) = starting {
        opened = starting.done.recv_timeout(left()) != Err(mpsc::RecvTimeoutError::Timeout);
        let started = starting
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(Ok((started, _))) = started {
            session = Some((started, starting.id));
        }
    }
    let stopped = opened
        && session.is_none_or(|(session, id)| {
            let closed = session.stop_within(left()).is_some();
            if closed {
                unmark(&id);
            }
            closed
        });
    let closed = stopped
        && closing.is_none_or(|closing| {
            closing.recv_timeout(left()) != Err(mpsc::RecvTimeoutError::Timeout)
        });
    if !closed {
        eprintln!("typewhisper: recorder: the recording was not closed in time; quitting anyway");
    }
    app.recorder.borrow_mut().player = None;
}

fn handle(app: &Rc<App>, request: Request) {
    match request {
        Request::Start => {
            let (microphone, system_audio) = sources(app);
            glib::spawn_future_local(glib::clone!(
                #[strong]
                app,
                async move {
                    // The page offers Start only while it can start.
                    let started = start_recording(&app, microphone, system_audio).await;
                    if let Err(StartError::Failed(error)) = started {
                        app.recorder.borrow_mut().message = Some(error);
                        refresh_live(&app);
                    }
                }
            ));
        }
        Request::Pause => {
            if let Some(running) = &app.recorder.borrow().running {
                running.session.pause();
            }
        }
        Request::Resume => {
            if let Some(running) = &app.recorder.borrow().running {
                running.session.resume();
            }
        }
        Request::Stop => stop_recording(app),
        Request::Play(path) => play(app, path),
        Request::ResumePlayback => {
            if let Some(loaded) = &app.recorder.borrow().player {
                loaded.player.play();
            }
            ensure_timer(app);
        }
        Request::PausePlayback => {
            if let Some(loaded) = &app.recorder.borrow().player {
                loaded.player.pause();
            }
        }
        Request::StopPlayback => app.recorder.borrow_mut().player = None,
        Request::Seek(seconds) => {
            if let Some(loaded) = app.recorder.borrow_mut().player.as_mut() {
                let seconds = seconds.max(0.0);
                loaded.player.seek(Duration::from_secs_f64(seconds));
                loaded.seeking = Some(seconds);
            }
            // Also a paused player shows where it went, once it got there.
            ensure_timer(app);
        }
        Request::Transcribe(path) => transcribe(app, &path),
        Request::Rename(path, name) => {
            glib::spawn_future_local(rename(Rc::clone(app), path, name));
        }
        Request::Trash(path) => {
            glib::spawn_future_local(trash(Rc::clone(app), path));
        }
        Request::ShowInFolder(path) => {
            glib::spawn_future_local(show_in_folder(Rc::clone(app), path));
        }
        Request::ChooseFolder => {
            glib::spawn_future_local(choose_folder(Rc::clone(app)));
        }
        Request::ResetFolder => {
            let saved = app
                .settings
                .borrow_mut()
                .set_values(vec![(settings::RECORDER_FOLDER_PATH, Value::Null)]);
            if let Err(error) = saved {
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
            refresh_library(app);
        }
        Request::OpenFolder => {
            glib::spawn_future_local(open_folder(Rc::clone(app)));
        }
    }
    show_library(app);
    refresh_player(app);
    refresh_live(app);
}

/// The microphone and the system audio as the switches have them.
fn sources(app: &App) -> (bool, bool) {
    let settings = app.settings.borrow();
    (
        settings.bool(settings::RECORDER_MIC_ENABLED, true),
        settings.bool(settings::RECORDER_SYSTEM_AUDIO_ENABLED, false),
    )
}

fn tracks(app: &App) -> Tracks {
    app.settings
        .borrow()
        .string(settings::RECORDER_TRACK_MODE)
        .and_then(|raw| Tracks::from_raw(&raw))
        .unwrap_or_default()
}

fn echo(app: &App) -> EchoHandling {
    app.settings
        .borrow()
        .string(settings::RECORDER_MIC_DUCKING_MODE)
        .and_then(|raw| EchoHandling::from_raw(&raw))
        .unwrap_or_default()
}

/// The folder for new recordings, and whether the user chose it.
fn folder(app: &App) -> (PathBuf, bool) {
    let chosen = app
        .settings
        .borrow()
        .string(settings::RECORDER_FOLDER_PATH)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    match chosen {
        Some(folder) => (folder, true),
        None => (default_folder(), false),
    }
}

/// `TypeWhisper Recordings` in Documents, as on macOS.
fn default_folder() -> PathBuf {
    glib::user_special_dir(glib::UserDirectory::Documents)
        .unwrap_or_else(|| glib::home_dir().join("Documents"))
        .join(FOLDER_NAME)
}

/// Starts a recording into a new file in the folder, and returns its API
/// session. The file is created on a worker thread.
async fn start_recording(
    app: &Rc<App>,
    microphone: bool,
    system_audio: bool,
) -> Result<String, StartError> {
    {
        let recorder = app.recorder.borrow();
        if recorder.running.is_some() || recorder.starting.is_some() {
            return Err(StartError::Recording);
        }
        if recorder.saving.is_some() {
            return Err(StartError::Saving);
        }
    }
    if !microphone && !system_audio {
        return Err(StartError::NoSource);
    }
    // Delete All Data quits without stopping a recording. A request of the
    // local API that came before it began may still ask for one.
    if super::backup::erasing() {
        return Err(StartError::Failed(tr("Deleting all data…")));
    }
    let date = glib::DateTime::now_local()
        .and_then(|now| now.format("%Y%m%d"))
        .map_err(|e| StartError::Failed(unsaved(&e.to_string())))?
        .to_string();
    let (folder, _) = folder(app);
    // A name that File Transcription still has, also for a recording that
    // was moved to the Trash, would add nothing there.
    let held = files::paths(app);
    let options = Options {
        microphone: microphone.then(|| microphone::source(app)),
        system_audio,
        tracks: tracks(app),
        echo: echo(app),
    };
    let id = discovery::new_uuid().map_err(|e| StartError::Failed(e.to_string()))?;
    let opened: Arc<Mutex<Option<Opened>>> = Arc::default();
    let (finished, done) = mpsc::channel::<()>();
    let slot = Arc::clone(&opened);
    let marked = id.clone();
    let opening = gio::spawn_blocking(move || {
        let result = open(&folder, &date, &held, options, &marked);
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
        drop(finished);
    });
    app.recorder.borrow_mut().starting = Some(Starting {
        id: id.clone(),
        opened,
        done,
    });
    refresh_live(app);
    let _ = opening.await;
    // Gone when the app quits meanwhile; the quit stops the recording.
    let Some(starting) = app.recorder.borrow_mut().starting.take() else {
        return Err(StartError::Failed(tr("The recorder stopped unexpectedly.")));
    };
    let opened = starting
        .opened
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .unwrap_or_else(|| Err(tr("The recorder stopped unexpectedly.")));
    let (session, path) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            refresh_live(app);
            return Err(StartError::Failed(error));
        }
    };
    {
        let mut recorder = app.recorder.borrow_mut();
        recorder.message = None;
        recorder.running = Some(Running {
            file: session.file(),
            session,
            path: path.clone(),
            id: id.clone(),
            microphone,
            system_audio,
        });
        recorder.sessions.push_back(ApiSession {
            id: id.clone(),
            status: ApiStatus::Recording,
            output_file: Some(path.clone()),
            file: None,
            error: None,
        });
        while recorder.sessions.len() > KEPT_SESSIONS {
            recorder.sessions.pop_front();
        }
    }
    ensure_timer(app);
    refresh_library(app);
    refresh_live(app);
    Ok(id)
}

/// Why a recording's file could not be created.
fn unsaved(error: &str) -> String {
    tr_with(
        "The recording could not be saved: {error}",
        &[("error", error)],
    )
}

/// Creates the folder and a new file in it, named as on macOS, and starts
/// recording into it. The recording is marked as unfinished, under its
/// session `id`, until its file is closed. Runs on a worker thread.
fn open(folder: &Path, date: &str, held: &[PathBuf], options: Options, id: &str) -> Opened {
    std::fs::create_dir_all(folder).map_err(|e| unsaved(&e.to_string()))?;
    let path = recorder::new_recording_path(folder, date, held);
    // Marked before the file is created, as a folder that stopped answering
    // may still create it after the app quit.
    let marks = marks();
    if let Some(marks) = &marks
        && let Err(error) = recorder::mark_unfinished(marks, id, &path)
    {
        eprintln!("typewhisper: recorder: cannot mark the recording as unfinished: {error}");
    }
    match Session::start(&path, options) {
        Ok(session) => Ok((session, path)),
        Err(error) => {
            if let Some(marks) = &marks {
                recorder::unmark(marks, id);
            }
            Err(error)
        }
    }
}

/// Stops the recording and closes its file on a worker thread; then it goes
/// to File Transcription, if the user wants a transcript.
fn stop_recording(app: &Rc<App>) {
    let Some(running) = app.recorder.borrow_mut().running.take() else {
        return;
    };
    let Running {
        session,
        path,
        id,
        file,
        ..
    } = running;
    let (closed, closing) = mpsc::channel::<()>();
    {
        let mut recorder = app.recorder.borrow_mut();
        recorder.saving = Some((path, session.seconds(), file));
        recorder.closing = Some(closing);
        set_status(&mut recorder, &id, ApiStatus::Finalizing, None);
    }
    refresh_live(app);
    // The worker starts now, so that a quit that comes before the main loop
    // turns again finds the file being closed and waits for it.
    let closing_id = id.clone();
    let stopping = gio::spawn_blocking(move || {
        let outcome = session.stop();
        unmark(&closing_id);
        drop(closed);
        outcome
    });
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let outcome = stopping.await.unwrap_or_else(|_| Outcome {
                saved: None,
                problem: Some(tr("The recorder stopped unexpectedly.")),
            });
            saved(&app, &id, outcome);
        }
    ));
}

fn saved(app: &Rc<App>, id: &str, outcome: Outcome) {
    {
        let mut recorder = app.recorder.borrow_mut();
        recorder.saving = None;
        recorder.closing = None;
        recorder.message = outcome.problem.clone();
        let (status, error) = match &outcome.saved {
            Some(_) => (ApiStatus::Completed, outcome.problem.clone()),
            None => (
                ApiStatus::Failed,
                Some(
                    outcome
                        .problem
                        .clone()
                        .unwrap_or_else(|| tr("Nothing was recorded.")),
                ),
            ),
        };
        set_status(&mut recorder, id, status, error);
        // Where the file is now, as it may have been renamed meanwhile; a
        // recording without a file has none.
        if let Some(session) = recorder.sessions.iter_mut().find(|s| s.id == id) {
            session.output_file = outcome.saved.as_ref().map(|saved| saved.path.clone());
            session.file = outcome.saved.as_ref().map(|saved| saved.file);
        }
    }
    if let Some(problem) = &outcome.problem {
        app.notice(problem);
    }
    let wanted = app
        .settings
        .borrow()
        .bool(settings::RECORDER_TRANSCRIPTION_ENABLED, true);
    if let Some(saved) = outcome.saved.filter(|_| wanted) {
        transcribe(app, &saved.path);
    }
    refresh_library(app);
    refresh_live(app);
}

fn set_status(recorder: &mut Recorder, id: &str, status: ApiStatus, error: Option<String>) {
    if let Some(session) = recorder.sessions.iter_mut().find(|s| s.id == id) {
        session.status = status;
        session.error = error;
    }
}

/// Hands the recording to File Transcription, which opens with it.
fn transcribe(app: &App, path: &Path) {
    let Some(application) = app.ui.window.window.application() else {
        return;
    };
    let paths = vec![path.to_string_lossy().into_owned()];
    application.activate_action(files::ADD_FILES, Some(&paths.to_variant()));
}

fn ensure_timer(app: &Rc<App>) {
    if app.recorder.borrow().timer.is_some() {
        return;
    }
    let timer = glib::timeout_add_local(
        TICK,
        glib::clone!(
            #[weak]
            app,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || tick(&app)
        ),
    );
    app.recorder.borrow_mut().timer = Some(timer);
}

fn tick(app: &Rc<App>) -> glib::ControlFlow {
    let ended = app
        .recorder
        .borrow()
        .running
        .as_ref()
        .is_some_and(|r| r.session.ended());
    if ended {
        stop_recording(app);
    }
    let event = app
        .recorder
        .borrow()
        .player
        .as_ref()
        .and_then(|l| l.player.event());
    match event {
        Some(Event::Ended) => show_library(app),
        Some(Event::Failed(error)) => {
            app.recorder.borrow_mut().player = None;
            app.notice(&tr_with(
                "The recording could not be played: {error}",
                &[("error", &error)],
            ));
            show_library(app);
        }
        None => {}
    }
    refresh_live(app);
    refresh_player(app);
    let mut recorder = app.recorder.borrow_mut();
    // A seek or a pause the player is still getting to.
    let settling = recorder
        .player
        .as_ref()
        .is_some_and(|l| l.player.settling());
    if !settling && let Some(loaded) = recorder.player.as_mut() {
        loaded.seeking = None;
    }
    // An end or a failure that came after the event was taken above, as
    // the player stopped, is taken on the next tick: asked after playing.
    let needed = recorder.running.is_some()
        || recorder.saving.is_some()
        || settling
        || recorder.player.as_ref().is_some_and(|l| l.player.playing())
        || recorder.player.as_ref().is_some_and(|l| l.player.pending());
    if needed {
        glib::ControlFlow::Continue
    } else {
        recorder.timer = None;
        glib::ControlFlow::Break
    }
}

/// Shows the state, the time and the levels of the recording.
fn refresh_live(app: &App) {
    let page = &app.ui.recorder;
    let can_start = page.microphone.is_active() || page.system_audio.is_active();
    let recorder = app.recorder.borrow();
    let lost: Option<String> = recorder.running.as_ref().and_then(|running| {
        let lost = running.session.lost();
        (!lost.is_empty()).then(|| {
            lost.iter()
                .map(|(source, error)| lost_text(*source, error))
                .collect::<Vec<_>>()
                .join("\n")
        })
    });
    let message = lost.as_deref().or(recorder.message.as_deref());
    let live = match (&recorder.running, &recorder.saving) {
        (None, None) if recorder.starting.is_some() => Live {
            phase: Phase::Starting,
            seconds: 0.0,
            microphone: None,
            system: None,
            message,
            can_start,
        },
        (Some(running), _) => Live {
            phase: if running.session.paused() {
                Phase::Paused
            } else {
                Phase::Recording
            },
            seconds: running.session.seconds(),
            microphone: running
                .microphone
                .then(|| running.session.level(Source::Microphone)),
            system: running
                .system_audio
                .then(|| running.session.level(Source::SystemAudio)),
            message,
            can_start,
        },
        (None, Some((_, seconds, _))) => Live {
            phase: Phase::Saving,
            seconds: *seconds,
            microphone: None,
            system: None,
            message,
            can_start,
        },
        (None, None) => Live {
            phase: Phase::Idle,
            seconds: 0.0,
            microphone: None,
            system: None,
            message,
            can_start,
        },
    };
    page.show_live(&live);
}

/// Reads the folder again and shows its recordings. The folder is read on a
/// worker thread, as one on a network share may not answer; a list that
/// comes once the Recorder has another folder is dropped. A folder that
/// answered is watched for changes.
fn refresh_library(app: &Rc<App>) {
    let (folder, _) = folder(app);
    let read = {
        let mut recorder = app.recorder.borrow_mut();
        if recorder
            .reading
            .as_ref()
            .is_some_and(|(reading, _)| *reading == folder)
        {
            recorder.read_again = true;
            return;
        }
        recorder.reads += 1;
        recorder.reading = Some((folder.clone(), recorder.reads));
        recorder.reads
    };
    // The folder shows at once; its list says it is being read, until it
    // was read once.
    show_library(app);
    let path = folder.clone();
    let listing = gio::spawn_blocking(move || recorder::list(&path));
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            // A read that panicked, which `list` does not.
            let listed = listing
                .await
                .unwrap_or_else(|_| Err(std::io::ErrorKind::Other.into()));
            let again = {
                let mut recorder = app.recorder.borrow_mut();
                if recorder.reading.as_ref() != Some(&(folder.clone(), read)) {
                    // Another folder was chosen meanwhile.
                    return;
                }
                recorder.reading = None;
                if self::folder(&app).0 != folder {
                    // The folder changed without a read of its own, as
                    // through an imported settings backup.
                    drop(recorder);
                    refresh_library(&app);
                    return;
                }
                match listed {
                    Ok(entries) => {
                        recorder.entries = entries;
                        recorder.list_error = None;
                    }
                    Err(error) => {
                        recorder.entries.clear();
                        recorder.list_error = Some(error.to_string());
                    }
                }
                recorder.listed = Some(folder.clone());
                std::mem::take(&mut recorder.read_again)
            };
            show_library(&app);
            watch_folder(&app);
            if again {
                refresh_library(&app);
            }
        }
    ));
}

/// Shows the recordings as the folder was last read, with the one that is
/// recorded and the one that plays. Until the folder chosen now was read,
/// the list is empty, so that no row stands for a file of another folder,
/// and says that it is being read.
fn show_library(app: &App) {
    let (folder, chosen) = folder(app);
    let recorder = app.recorder.borrow();
    let current = recorder.listed.as_deref() == Some(folder.as_path());
    let entries: &[Entry] = if current { &recorder.entries } else { &[] };
    let recording = recorder
        .running
        .as_ref()
        .map(|r| (r.path.as_path(), r.file))
        .or(recorder
            .saving
            .as_ref()
            .map(|(path, _, file)| (path.as_path(), *file)))
        .map(|(path, file)| recorder::listed_at(entries, path, file));
    let playing = recorder
        .player
        .as_ref()
        .map(|l| (l.path.as_path(), l.player.playing()));
    app.ui.recorder.show_library(
        entries,
        &Library {
            folder: &folder,
            chosen,
            loading: !current,
            recording,
            playing,
            error: recorder.list_error.as_deref().filter(|_| current),
        },
    );
}

fn refresh_player(app: &App) {
    let recorder = app.recorder.borrow();
    let playing = recorder.player.as_ref().map(|loaded| {
        // While a seek is under way, the player may not know its position
        // yet: the place it goes to.
        let position = match loaded.seeking {
            Some(to) if loaded.player.settling() => Some(to),
            seeking => loaded
                .player
                .position()
                .map(|p| p.as_secs_f64())
                .or(seeking),
        };
        Playing {
            path: &loaded.path,
            playing: loaded.player.playing(),
            position: position.unwrap_or(0.0),
            duration: loaded.player.duration().map(|d| d.as_secs_f64()),
        }
    });
    app.ui.recorder.show_player(playing.as_ref());
}

/// Watches the folder for new recordings, for renames and removals, also
/// those of the file manager. The file that is recorded changes every
/// second; that alone does not read the list again.
fn watch_folder(app: &Rc<App>) {
    let (folder, _) = folder(app);
    if app
        .recorder
        .borrow()
        .monitor
        .as_ref()
        .is_some_and(|(watched, _)| *watched == folder)
    {
        return;
    }
    let monitor = gio::File::for_path(&folder)
        .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE);
    let monitor = match monitor {
        Ok(monitor) => monitor,
        Err(error) => {
            eprintln!(
                "typewhisper: recorder: cannot watch {}: {error}",
                folder.display()
            );
            app.recorder.borrow_mut().monitor = None;
            return;
        }
    };
    monitor.connect_changed(glib::clone!(
        #[weak]
        app,
        move |_, file, _, event| {
            let recorded = app
                .recorder
                .borrow()
                .running
                .as_ref()
                .is_some_and(|r| file.path().as_deref() == Some(r.path.as_path()));
            if recorded
                && matches!(
                    event,
                    gio::FileMonitorEvent::Changed
                        | gio::FileMonitorEvent::ChangesDoneHint
                        | gio::FileMonitorEvent::AttributeChanged
                )
            {
                return;
            }
            relist_soon(&app);
        }
    ));
    app.recorder.borrow_mut().monitor = Some((folder, monitor));
}

fn relist_soon(app: &Rc<App>) {
    if let Some(pending) = app.recorder.borrow_mut().relist.take() {
        pending.remove();
    }
    let relist = glib::timeout_add_local_once(
        SETTLE,
        glib::clone!(
            #[weak]
            app,
            move || {
                app.recorder.borrow_mut().relist = None;
                refresh_library(&app);
            }
        ),
    );
    app.recorder.borrow_mut().relist = Some(relist);
}

fn play(app: &Rc<App>, path: PathBuf) {
    let loaded = app
        .recorder
        .borrow()
        .player
        .as_ref()
        .is_some_and(|l| l.path == path);
    if !loaded {
        // The recording played before is let go at once; its thread stops
        // it once it is free, as its folder may not answer.
        app.recorder.borrow_mut().player = None;
        match Playback::open(&path) {
            Ok(player) => {
                app.recorder.borrow_mut().player = Some(Loaded {
                    player,
                    path,
                    seeking: None,
                });
            }
            Err(error) => {
                app.notice(&tr_with(
                    "The recording could not be played: {error}",
                    &[("error", &error.to_string())],
                ));
                return;
            }
        }
    }
    if let Some(loaded) = &app.recorder.borrow().player {
        loaded.player.play();
    }
    ensure_timer(app);
}

/// Renames the recording at `path` on a worker, as a folder that does not
/// answer would hold up the window, and then follows it to its new name.
async fn rename(app: Rc<App>, path: PathBuf, name: String) {
    let held = files::paths(&app);
    // The sessions of the local API with this file; one that starts
    // meanwhile may take its old name.
    let sessions = sessions_of(&app, &path);
    let from = path.clone();
    let renaming = gio::spawn_blocking(move || recorder::rename(&from, &name, &held));
    let Ok(result) = renaming.await else {
        return;
    };
    match result {
        Ok(renamed) => moved(&app, &path, &renamed, &sessions),
        Err(failed) => match failed.moved_to {
            // It could not keep its name either and went to a free one.
            Some(kept) => {
                moved(&app, &path, &kept, &sessions);
                let name = kept
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                app.notice(&tr_with(
                    "The recording could not be renamed and is now named “{name}”: {error}",
                    &[("name", &name), ("error", &failed.error)],
                ));
            }
            None => app.notice(&tr_with(
                "The recording could not be renamed: {error}",
                &[("error", &failed.error)],
            )),
        },
    }
    refresh_library(&app);
}

/// The recording at `from` is at `to` now: the player reads the same file
/// under its new name, File Transcription has it under that name, and so
/// does its session of the local API.
fn moved(app: &App, from: &Path, to: &Path, sessions: &[String]) {
    if to == from {
        return;
    }
    {
        let mut recorder = app.recorder.borrow_mut();
        if let Some(loaded) = recorder.player.as_mut()
            && loaded.path == from
        {
            loaded.path = to.to_owned();
        }
        for session in &mut recorder.sessions {
            if sessions.contains(&session.id) && session.output_file.as_deref() == Some(from) {
                session.output_file = Some(to.to_owned());
            }
        }
    }
    files::renamed(app, from, to);
}

/// The sessions of the local API whose file is at `path`.
fn sessions_of(app: &App, path: &Path) -> Vec<String> {
    app.recorder
        .borrow()
        .sessions
        .iter()
        .filter(|s| s.output_file.as_deref() == Some(path))
        .map(|s| s.id.clone())
        .collect()
}

async fn trash(app: Rc<App>, path: PathBuf) {
    // The sessions of the local API that have this file; one that starts
    // meanwhile may take its name once it went.
    let sessions: Vec<String> = {
        let mut recorder = app.recorder.borrow_mut();
        if recorder.player.as_ref().is_some_and(|l| l.path == path) {
            recorder.player = None;
        }
        recorder
            .sessions
            .iter()
            .filter(|s| s.output_file.as_deref() == Some(path.as_path()))
            .map(|s| s.id.clone())
            .collect()
    };
    refresh_player(&app);
    let trashed = gio::File::for_path(&path)
        .trash_future(glib::Priority::DEFAULT)
        .await;
    match trashed {
        // A later recording may take its name: those sessions no longer
        // have a file.
        Ok(()) => {
            for session in &mut app.recorder.borrow_mut().sessions {
                if sessions.contains(&session.id)
                    && session.output_file.as_deref() == Some(path.as_path())
                {
                    session.output_file = None;
                    session.file = None;
                }
            }
        }
        Err(error) => app.notice(&tr_with(
            "The recording could not be moved to the Trash: {error}",
            &[("error", error.message())],
        )),
    }
    refresh_library(&app);
}

/// Shows the recording in its folder. GTK opens the file for the desktop's
/// portal on the window's thread, which a folder that does not answer would
/// hold up: a worker opens it first, as GTK does. Only an open asks a
/// network folder itself; a look at the file can come from a cache.
async fn show_in_folder(app: Rc<App>, path: PathBuf) {
    let probe = path.clone();
    let looking = gio::spawn_blocking(move || std::fs::File::open(&probe).is_ok());
    if looking.await.is_err() {
        return;
    }
    let file = gio::File::for_path(&path);
    gtk::FileLauncher::new(Some(&file)).open_containing_folder(
        Some(&app.ui.window.window),
        gio::Cancellable::NONE,
        |result| {
            if let Err(error) = result {
                eprintln!("typewhisper: recorder: showing a recording: {error}");
            }
        },
    );
}

/// Makes the folder on a worker, as one that does not answer would hold up
/// the window, and then opens it. The worker also opens the folder as GTK
/// will: making a folder that is there can be answered from a cache.
async fn open_folder(app: Rc<App>) {
    let (folder, _) = folder(&app);
    let made = folder.clone();
    let making = gio::spawn_blocking(move || {
        std::fs::create_dir_all(&made).and_then(|()| std::fs::File::open(&made).map(drop))
    });
    let Ok(made) = making.await else {
        return;
    };
    if let Err(error) = made {
        app.notice(&tr_with(
            "The folder could not be opened: {error}",
            &[("error", &error.to_string())],
        ));
        return;
    }
    gtk::FileLauncher::new(Some(&gio::File::for_path(&folder))).launch(
        Some(&app.ui.window.window),
        gio::Cancellable::NONE,
        |result| {
            if let Err(error) = result {
                eprintln!("typewhisper: recorder: opening the folder: {error}");
            }
        },
    );
}

async fn choose_folder(app: Rc<App>) {
    let (current, _) = folder(&app);
    let dialog = gtk::FileDialog::builder()
        .title(tr("Choose the folder for new recordings."))
        .modal(true)
        .build();
    // Asked on a worker thread and only so long, as the folder may be on a
    // network share that does not answer; the chooser opens anyway.
    let probe = current.clone();
    let probing = gio::spawn_blocking(move || probe.is_dir());
    if let Ok(Ok(true)) = glib::future_with_timeout(FOLDER_PROBE_WAIT, probing).await {
        dialog.set_initial_folder(Some(&gio::File::for_path(&current)));
    }
    let chosen = dialog
        .select_folder_future(Some(&app.ui.window.window))
        .await;
    let folder = match chosen {
        Ok(folder) => folder.path(),
        Err(error)
            if error.matches(gtk::DialogError::Dismissed)
                || error.matches(gtk::DialogError::Cancelled) =>
        {
            None
        }
        Err(error) => {
            app.notice(&tr_with(
                "The file dialog could not be opened: {error}",
                &[("error", error.message())],
            ));
            None
        }
    };
    let Some(folder) = folder else {
        return;
    };
    // The setting is text, as on macOS and Windows: a path that is not would
    // name another folder.
    let Some(text) = folder.to_str() else {
        app.notice(&tr(
            "TypeWhisper cannot save the path of this folder because its name is not valid text. Choose another folder.",
        ));
        return;
    };
    save_choice(&app, settings::RECORDER_FOLDER_PATH, text);
    refresh_library(&app);
}

/// An object without the members that are `null`, as the macOS app leaves
/// out what it has not got.
fn object(members: Vec<(&str, Value)>) -> Value {
    Value::Object(
        members
            .into_iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<Map<_, _>>(),
    )
}

/// `true`, `1`, `false` or `0`, as on macOS.
fn flag(request: &ApiRequest, name: &str) -> Result<Option<bool>, Response> {
    let Some(value) = request.head.query(name) else {
        return Ok(None);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" => Ok(Some(true)),
        "false" | "0" => Ok(Some(false)),
        _ => Err(Response::error(
            400,
            &format!("Invalid '{name}' query parameter"),
        )),
    }
}

/// `POST /v1/recorder/start?mic=…&system_audio=…`: the sources default to
/// the switches on the page, which the request does not change.
pub(super) async fn api_start(app: &Rc<App>, request: &ApiRequest) -> Response {
    let (microphone, system_audio) = match (flag(request, "mic"), flag(request, "system_audio")) {
        (Ok(microphone), Ok(system_audio)) => (microphone, system_audio),
        (Err(refusal), _) | (_, Err(refusal)) => return refusal,
    };
    let (saved_microphone, saved_system_audio) = sources(app);
    let started = start_recording(
        app,
        microphone.unwrap_or(saved_microphone),
        system_audio.unwrap_or(saved_system_audio),
    )
    .await;
    match started {
        Ok(id) => Response::json(200, &json!({"id": id, "status": "recording"})),
        Err(StartError::NoSource) => {
            Response::error(400, "At least one audio source must be enabled.")
        }
        Err(StartError::Recording) => Response::error(409, "Already recording"),
        Err(StartError::Saving) => Response::error(409, "Recorder is finalizing"),
        Err(StartError::Failed(error)) => Response::error(409, &error),
    }
}

/// `POST /v1/recorder/stop`. It also stops a recording started on the page.
pub(super) fn api_stop(app: &Rc<App>) -> Response {
    let Some(id) = app.recorder.borrow().running.as_ref().map(|r| r.id.clone()) else {
        return Response::error(409, "Not recording");
    };
    stop_recording(app);
    show_library(app);
    Response::json(200, &json!({"id": id, "status": "finalizing"}))
}

/// `GET /v1/recorder/status`: a recording runs, also while it is paused,
/// and from the moment it starts, while its file is being created, as on
/// macOS.
pub(super) fn api_status(app: &App) -> Response {
    let recorder = app.recorder.borrow();
    let recording = recorder.running.is_some() || recorder.starting.is_some();
    Response::json(200, &json!({"recording": recording}))
}

/// `GET /v1/recorder/session?id=…`. Linux has no transcript here, as the
/// recording goes to File Transcription.
pub(super) async fn api_session(app: &App, request: &ApiRequest) -> Response {
    let Some(id) = request
        .head
        .query("id")
        .map(str::trim)
        .filter(|id| discovery::is_uuid(id))
    else {
        return Response::error(400, "Missing or invalid 'id' query parameter");
    };
    let found = app
        .recorder
        .borrow()
        .sessions
        .iter()
        .find(|s| s.id.eq_ignore_ascii_case(id))
        .map(|s| {
            (
                s.id.clone(),
                s.status,
                s.output_file.clone(),
                s.file,
                s.error.clone(),
            )
        });
    let Some((id, status, output_file, file, error)) = found else {
        return Response::error(404, "Recorder session not found");
    };
    // A file manager may have moved the recording, and a later one may
    // have taken its name: only the recording's own file is named. Looked
    // at on a worker thread and only so long, as the folder may not answer;
    // a session whose earlier look still waits is not looked at again, so
    // that polls do not hold more workers.
    let output_file = match (output_file, file) {
        (Some(path), Some(file)) => {
            let looking = Rc::clone(&app.recorder.borrow().looking);
            if looking.borrow().contains(&id) {
                None
            } else {
                looking.borrow_mut().insert(id.clone());
                let at = path.clone();
                let worker = gio::spawn_blocking(move || FileId::at(&at) == Some(file));
                let done = id.clone();
                // Runs on until the worker answers, also once this request
                // stopped waiting.
                let lookup = glib::spawn_future_local(async move {
                    let ours = worker.await.unwrap_or(false);
                    looking.borrow_mut().remove(&done);
                    ours
                });
                let ours = glib::future_with_timeout(SESSION_LOOKUP_WAIT, lookup).await;
                matches!(ours, Ok(Ok(true))).then_some(path)
            }
        }
        (output_file, _) => output_file,
    };
    Response::json(
        200,
        &object(vec![
            ("id", json!(id)),
            ("status", json!(status.raw())),
            (
                "output_file",
                json!(output_file.as_ref().map(|path| path.to_string_lossy())),
            ),
            ("error", json!(error)),
        ]),
    )
}
