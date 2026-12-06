//! The Recorder in the app: its settings, the recording that runs, the
//! folder and its recordings, the player, and the routes of the local API
//! under `/v1/recorder`.
//!
//! A saved recording goes to File Transcription when the user wants a
//! transcript, through the app's `add-files` action that `typewhisper
//! <files>` and Open With use too.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Map, Value, json};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::playback::{Event, Player};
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

#[derive(Default)]
pub(super) struct Recorder {
    running: Option<Running>,
    /// The file of the recording that is being closed, and its length.
    saving: Option<(PathBuf, f64)>,
    /// Ends once that recording is closed.
    closing: Option<mpsc::Receiver<()>>,
    /// Why the last recording ended or could not start.
    message: Option<String>,
    player: Option<Loaded>,
    timer: Option<glib::SourceId>,
    entries: Vec<Entry>,
    /// Why the folder could not be read.
    list_error: Option<String>,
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
    sessions: VecDeque<ApiSession>,
}

struct Running {
    session: Session,
    path: PathBuf,
    /// Its session for the local API.
    id: String,
    microphone: bool,
    system_audio: bool,
}

struct Loaded {
    player: Player,
    path: PathBuf,
}

/// A recording as `GET /v1/recorder/session` tells it, with the macOS
/// states.
struct ApiSession {
    id: String,
    status: ApiStatus,
    /// The recording's file, until it failed or went to the Trash.
    output_file: Option<PathBuf>,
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
    refresh_library(app);
    refresh_live(app);
}

/// Whether no recording runs or is being saved: the app may then quit at
/// once, as Delete All Data does.
pub(super) fn idle(app: &App) -> bool {
    let recorder = app.recorder.borrow();
    recorder.running.is_none() && recorder.saving.is_none()
}

/// Stops a recording that runs, so that its file is complete, at the quit,
/// and waits a while for it, or for one that was stopped and is being
/// closed. A file whose disk stopped answering, as a network folder can,
/// gets only so long.
pub(super) fn quit(app: &App) {
    let (running, closing) = {
        let mut recorder = app.recorder.borrow_mut();
        (recorder.running.take(), recorder.closing.take())
    };
    let deadline = Instant::now() + QUIT_SAVE_WAIT;
    let left = || deadline.saturating_duration_since(Instant::now());
    let stopped = running.is_none_or(|running| running.session.stop_within(left()).is_some());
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
            // The page offers Start only while it can start.
            if let Err(StartError::Failed(error)) = start_recording(app, microphone, system_audio) {
                app.recorder.borrow_mut().message = Some(error);
            }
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
            if let Some(loaded) = &app.recorder.borrow().player {
                loaded
                    .player
                    .seek(Duration::from_secs_f64(seconds.max(0.0)));
            }
        }
        Request::Transcribe(path) => transcribe(app, &path),
        Request::Rename(path, name) => {
            rename(app, &path, &name);
            refresh_library(app);
        }
        Request::Trash(path) => {
            glib::spawn_future_local(trash(Rc::clone(app), path));
        }
        Request::ShowInFolder(path) => show_in_folder(app, &path),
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
        Request::OpenFolder => open_folder(app),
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
/// session.
fn start_recording(
    app: &Rc<App>,
    microphone: bool,
    system_audio: bool,
) -> Result<String, StartError> {
    {
        let recorder = app.recorder.borrow();
        if recorder.running.is_some() {
            return Err(StartError::Recording);
        }
        if recorder.saving.is_some() {
            return Err(StartError::Saving);
        }
    }
    if !microphone && !system_audio {
        return Err(StartError::NoSource);
    }
    let failed = |error: String| {
        StartError::Failed(tr_with(
            "The recording could not be saved: {error}",
            &[("error", &error)],
        ))
    };
    let (folder, _) = folder(app);
    std::fs::create_dir_all(&folder).map_err(|e| failed(e.to_string()))?;
    let date = glib::DateTime::now_local()
        .and_then(|now| now.format("%Y%m%d"))
        .map_err(|e| failed(e.to_string()))?;
    // A name that File Transcription still has, also for a recording that
    // was moved to the Trash, would add nothing there.
    let path = recorder::new_recording_path(&folder, &date, &files::paths(app));
    let options = Options {
        microphone: microphone.then(|| microphone::source(app)),
        system_audio,
        tracks: tracks(app),
        echo: echo(app),
    };
    let id = discovery::new_uuid().map_err(|e| StartError::Failed(e.to_string()))?;
    let session = Session::start(&path, options).map_err(StartError::Failed)?;
    {
        let mut recorder = app.recorder.borrow_mut();
        recorder.message = None;
        recorder.running = Some(Running {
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

/// Stops the recording and closes its file on a worker thread; then it goes
/// to File Transcription, if the user wants a transcript.
fn stop_recording(app: &Rc<App>) {
    let Some(running) = app.recorder.borrow_mut().running.take() else {
        return;
    };
    let Running {
        session, path, id, ..
    } = running;
    let (closed, closing) = mpsc::channel::<()>();
    {
        let mut recorder = app.recorder.borrow_mut();
        recorder.saving = Some((path, session.seconds()));
        recorder.closing = Some(closing);
        set_status(&mut recorder, &id, ApiStatus::Finalizing, None);
    }
    refresh_live(app);
    // The worker starts now, so that a quit that comes before the main loop
    // turns again finds the file being closed and waits for it.
    let stopping = gio::spawn_blocking(move || {
        let outcome = session.stop();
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
        let file = outcome.saved.as_ref().map(|saved| saved.path.clone());
        if let Some(session) = recorder.sessions.iter_mut().find(|s| s.id == id) {
            session.output_file = file;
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
    let needed = recorder.running.is_some()
        || recorder.saving.is_some()
        || recorder.player.as_ref().is_some_and(|l| l.player.playing());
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
        (None, Some((_, seconds))) => Live {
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
/// recorded and the one that plays.
fn show_library(app: &App) {
    let (folder, chosen) = folder(app);
    let recorder = app.recorder.borrow();
    let recording = recorder
        .running
        .as_ref()
        .map(|r| r.path.as_path())
        .or(recorder.saving.as_ref().map(|(path, _)| path.as_path()));
    let playing = recorder
        .player
        .as_ref()
        .map(|l| (l.path.as_path(), l.player.playing()));
    app.ui.recorder.show_library(
        &recorder.entries,
        &Library {
            folder: &folder,
            chosen,
            recording,
            playing,
            error: recorder.list_error.as_deref(),
        },
    );
}

fn refresh_player(app: &App) {
    let recorder = app.recorder.borrow();
    let playing = recorder.player.as_ref().map(|loaded| Playing {
        path: &loaded.path,
        playing: loaded.player.playing(),
        position: loaded.player.position().map_or(0.0, |p| p.as_secs_f64()),
        duration: loaded.player.duration().map(|d| d.as_secs_f64()),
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
        app.recorder.borrow_mut().player = None;
        match Player::open(&path) {
            Ok(player) => app.recorder.borrow_mut().player = Some(Loaded { player, path }),
            Err(error) => {
                app.notice(&error);
                return;
            }
        }
    }
    if let Some(loaded) = &app.recorder.borrow().player {
        loaded.player.play();
    }
    ensure_timer(app);
}

fn rename(app: &App, path: &Path, name: &str) {
    match recorder::rename(path, name, &files::paths(app)) {
        Ok(renamed) => moved(app, path, &renamed),
        Err(failed) => match failed.moved_to {
            // It could not keep its name either and went to a free one.
            Some(kept) => {
                moved(app, path, &kept);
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
}

/// The recording at `from` is at `to` now: the player reads the same file
/// under its new name, File Transcription has it under that name, and so
/// does its session of the local API.
fn moved(app: &App, from: &Path, to: &Path) {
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
            if session.output_file.as_deref() == Some(from) {
                session.output_file = Some(to.to_owned());
            }
        }
    }
    files::renamed(app, from, to);
}

async fn trash(app: Rc<App>, path: PathBuf) {
    {
        let mut recorder = app.recorder.borrow_mut();
        if recorder.player.as_ref().is_some_and(|l| l.path == path) {
            recorder.player = None;
        }
    }
    refresh_player(&app);
    let trashed = gio::File::for_path(&path)
        .trash_future(glib::Priority::DEFAULT)
        .await;
    match trashed {
        // A later recording may take its name: the sessions of the local
        // API no longer have a file.
        Ok(()) => {
            for session in &mut app.recorder.borrow_mut().sessions {
                if session.output_file.as_deref() == Some(path.as_path()) {
                    session.output_file = None;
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

fn show_in_folder(app: &App, path: &Path) {
    let file = gio::File::for_path(path);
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

fn open_folder(app: &App) {
    let (folder, _) = folder(app);
    if let Err(error) = std::fs::create_dir_all(&folder) {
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
    if current.is_dir() {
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
    if let Some(folder) = folder {
        save_choice(
            &app,
            settings::RECORDER_FOLDER_PATH,
            &folder.to_string_lossy(),
        );
        refresh_library(&app);
    }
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
pub(super) fn api_start(app: &Rc<App>, request: &ApiRequest) -> Response {
    let (microphone, system_audio) = match (flag(request, "mic"), flag(request, "system_audio")) {
        (Ok(microphone), Ok(system_audio)) => (microphone, system_audio),
        (Err(refusal), _) | (_, Err(refusal)) => return refusal,
    };
    let (saved_microphone, saved_system_audio) = sources(app);
    let started = start_recording(
        app,
        microphone.unwrap_or(saved_microphone),
        system_audio.unwrap_or(saved_system_audio),
    );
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

/// `GET /v1/recorder/status`: a recording runs, also while it is paused.
pub(super) fn api_status(app: &App) -> Response {
    let recording = app.recorder.borrow().running.is_some();
    Response::json(200, &json!({"recording": recording}))
}

/// `GET /v1/recorder/session?id=…`. Linux has no transcript here, as the
/// recording goes to File Transcription.
pub(super) fn api_session(app: &App, request: &ApiRequest) -> Response {
    let Some(id) = request
        .head
        .query("id")
        .map(str::trim)
        .filter(|id| discovery::is_uuid(id))
    else {
        return Response::error(400, "Missing or invalid 'id' query parameter");
    };
    let recorder = app.recorder.borrow();
    let Some(session) = recorder
        .sessions
        .iter()
        .find(|s| s.id.eq_ignore_ascii_case(id))
    else {
        return Response::error(404, "Recorder session not found");
    };
    Response::json(
        200,
        &object(vec![
            ("id", json!(session.id)),
            ("status", json!(session.status.raw())),
            (
                "output_file",
                json!(
                    session
                        .output_file
                        .as_ref()
                        .map(|path| path.to_string_lossy())
                ),
            ),
            ("error", json!(session.error)),
        ]),
    )
}
