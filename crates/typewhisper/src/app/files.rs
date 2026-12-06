//! File Transcription: the files' queue, the batch that transcribes them,
//! Auto-Save, and copying and exporting.
//!
//! A batch runs the engine of Dictation in a plugin process of its own,
//! with the model, the language and the task as they are when it starts.
//! Dictations go on meanwhile, as on macOS, where both use the engine at
//! once. Stop ends that process, as the plugin protocol has no way to cancel
//! a transcription; the next batch starts it again.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use tw_platform::audio::SAMPLE_RATE;
use tw_platform::decode::{self, DecodeError};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings;
use tw_plugin_host::{InstalledPlugin, PluginProcess, Stopper};
use tw_plugin_protocol::Segment;

use super::{
    App, Asked, CallError, Plugin, Source, bind_setting, configure_plugin, discover, engine_name,
    load_model, save_choice, support, text_processing, vocabulary,
};
use crate::announce::{self, Urgency};
use crate::diagnostics::error_log::Category;
use crate::engine_setup::ModelInfo;
use crate::file_queue::{Finished, Item, Queue, State};
use crate::languages::TextLanguages;
use crate::pages::file_transcription::{Request, View};
use crate::postprocessing;
use crate::transcript_export::{self, Format, Transcript};
use crate::{sandbox, window};

#[derive(Default)]
pub(super) struct Files {
    queue: Queue,
    batch: Option<Batch>,
    /// Counts batches, so that a batch that was stopped does not end a newer
    /// one.
    generation: u64,
}

struct Batch {
    generation: u64,
    /// Stops the reading of a file.
    cancelled: Arc<AtomicBool>,
    /// Ends the batch's plugin process, once it runs.
    stopper: Option<Stopper>,
    /// The file that is read or transcribed.
    current: Option<u64>,
}

impl Batch {
    /// This is the batch of `generation`, and it was not stopped.
    fn goes_on(&self, generation: u64) -> bool {
        self.generation == generation && !self.cancelled.load(Ordering::SeqCst)
    }
}

impl Files {
    /// Starts a batch with every file that is not done, and returns its
    /// generation.
    fn begin(&mut self) -> u64 {
        self.queue.retry_all();
        self.generation += 1;
        self.batch = Some(Batch {
            generation: self.generation,
            cancelled: Arc::default(),
            stopper: None,
            current: None,
        });
        self.generation
    }

    /// The batch of `generation` while it goes on.
    fn running(&mut self, generation: u64) -> Option<&mut Batch> {
        self.batch.as_mut().filter(|b| b.goes_on(generation))
    }

    /// Ends the batch of `generation`, and returns what screen readers hear,
    /// as on macOS: that it was stopped, or how many files are done. They hear
    /// it with the window closed too, as the user may work elsewhere
    /// meanwhile. The next batch starts only once this one ended, see
    /// [`transcribe_all`].
    fn end(&mut self, generation: u64) -> Option<String> {
        let batch = self.batch.take_if(|b| b.generation == generation)?;
        if batch.cancelled.load(Ordering::SeqCst) {
            return Some(tr("Cancelled"));
        }
        let (done, failed) = self.queue.outcome();
        Some(announce::batch_complete(done, self.queue.total(), failed))
    }

    /// Stop: the file that runs is cancelled, the others wait, as on macOS.
    /// A plugin process that still starts has no stopper yet; the batch
    /// refuses it when it is ready, see [`start_plugin`].
    fn stop(&mut self) {
        let Some(batch) = self.batch.as_mut() else {
            return;
        };
        batch.cancelled.store(true, Ordering::SeqCst);
        if let Some(stopper) = &batch.stopper {
            stopper.stop();
        }
        if let Some(current) = batch.current {
            self.queue.set_state(current, State::Cancelled);
        }
    }
}

/// The app's action that opens File Transcription, for `--files`.
pub(super) const OPEN_PAGE: &str = "open-file-transcription";
/// The app's action that adds files, by path, and opens the page.
pub(super) const ADD_FILES: &str = "add-files";

pub(super) fn start(app: &Rc<App>) {
    if let Some(application) = app.ui.window.window.application() {
        let open = gio::SimpleAction::new(OPEN_PAGE, None);
        open.connect_activate(glib::clone!(
            #[weak]
            app,
            move |_, _| app.present(Some(window::FILE_TRANSCRIPTION), None)
        ));
        application.add_action(&open);
        let add_files = gio::SimpleAction::new(ADD_FILES, Some(glib::VariantTy::STRING_ARRAY));
        add_files.connect_activate(glib::clone!(
            #[weak]
            app,
            move |_, paths| {
                let paths: Vec<String> = paths.and_then(|p| p.get()).unwrap_or_default();
                add(&app, paths.into_iter().map(PathBuf::from).collect());
                app.present(Some(window::FILE_TRANSCRIPTION), None);
            }
        ));
        application.add_action(&add_files);
    }
    let page = &app.ui.files;
    bind_setting(
        app,
        &page.auto_save,
        settings::FILE_TRANSCRIPTION_AUTO_SAVE,
        false,
    );
    page.show_format(auto_save_format(app));
    page.format.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let format = app.ui.files.chosen_format();
            save_choice(
                &app,
                settings::FILE_TRANSCRIPTION_AUTO_SAVE_FORMAT,
                format.extension(),
            );
        }
    ));
    page.connect_requests(glib::clone!(
        #[weak]
        app,
        move |request| handle(&app, request)
    ));
    refresh(app);
}

fn handle(app: &Rc<App>, request: Request) {
    match request {
        Request::ChooseFiles => choose_files(app),
        Request::Add(paths) => add(app, paths),
        Request::TranscribeAll => transcribe_all(app),
        Request::Stop => app.files.borrow_mut().stop(),
        Request::ClearAll => {
            if app.files.borrow().batch.is_none() {
                app.files.borrow_mut().queue.clear();
            }
        }
        Request::Remove(id) => {
            if app.files.borrow().batch.is_none() {
                app.files.borrow_mut().queue.remove(id);
            }
        }
        Request::Copy(id) => {
            let text = app
                .files
                .borrow()
                .queue
                .item(id)
                .and_then(|i| i.text().map(str::to_owned));
            if let Some(text) = text {
                copy(app, &text);
            }
        }
        Request::CopyAll => {
            let text = {
                let files = app.files.borrow();
                let texts: Vec<&str> = files.queue.with_text().filter_map(Item::text).collect();
                texts.join("\n\n")
            };
            if !text.is_empty() {
                copy(app, &text);
            }
        }
        Request::Export(id, format) => {
            glib::spawn_future_local(export_one(Rc::clone(app), id, format));
        }
        Request::ExportAll(format) => {
            glib::spawn_future_local(export_all(Rc::clone(app), format));
        }
        Request::ChooseFolder => {
            glib::spawn_future_local(choose_folder(Rc::clone(app)));
        }
        Request::ResetFolder => {
            let saved = app.settings.borrow_mut().set_values(vec![(
                settings::FILE_TRANSCRIPTION_AUTO_SAVE_FOLDER,
                Value::Null,
            )]);
            if let Err(error) = saved {
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
        }
        Request::OpenDictation => app.present(Some(window::DICTATION), None),
    }
    refresh(app);
}

/// Shows the files and what can be done with them now.
pub(super) fn refresh(app: &App) {
    let ready = can_start(app);
    let folder = auto_save_folder(app);
    let files = app.files.borrow();
    app.ui.files.show(
        &files.queue,
        &View {
            ready,
            running: files.batch.is_some(),
            folder: folder.as_deref(),
            flatpak: sandbox::in_flatpak(),
        },
    );
}

/// The engine of Dictation is set up, so a batch can start with it.
fn can_start(app: &App) -> bool {
    !discover::restarting(app) && app.setup.borrow().is_set_up()
}

/// Adds files to the page, as the file dialog, a drop or Open With give
/// them.
pub(super) fn add(app: &App, paths: Vec<PathBuf>) {
    let added = app.files.borrow_mut().queue.add(paths);
    if added.unsupported > 0 {
        app.notice(&tr(
            "Some files were left out. Only audio and video files can be transcribed.",
        ));
    }
    refresh(app);
}

/// The files on the page, in any state.
pub(super) fn paths(app: &App) -> Vec<PathBuf> {
    let files = app.files.borrow();
    files.queue.items().iter().map(|i| i.path.clone()).collect()
}

/// The file at `from` is now at `to`, as after a rename in Recorder's
/// library: it stays on the page under its new name, and a new file can take
/// the old one. A file that is read already goes on from the file it
/// opened; its transcript is saved under the new name.
pub(super) fn renamed(app: &App, from: &Path, to: &Path) {
    let moved = {
        let mut files = app.files.borrow_mut();
        let ids: Vec<u64> = files
            .queue
            .items()
            .iter()
            .filter(|i| i.path == from)
            .map(|i| i.id)
            .collect();
        for &id in &ids {
            if let Some(item) = files.queue.item_mut(id) {
                item.path = to.to_owned();
                if let Some(name) = to.file_name() {
                    item.name = name.to_string_lossy().into_owned();
                }
            }
        }
        !ids.is_empty()
    };
    if moved {
        // The page keeps the rows it has, with the names they were made
        // with; after an empty list it makes them again.
        let running = app.files.borrow().batch.is_some();
        let view = View {
            ready: false,
            running,
            folder: None,
            flatpak: false,
        };
        app.ui.files.show(&Queue::default(), &view);
        refresh(app);
    }
}

/// Opens the file dialog and adds the files chosen.
pub(super) fn choose_files(app: &Rc<App>) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("Audio and video files")));
    filter.add_mime_type("audio/*");
    filter.add_mime_type("video/*");
    for extension in crate::file_queue::EXTENSIONS {
        filter.add_suffix(extension);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(tr("Choose Files"))
        .filters(&filters)
        .default_filter(&filter)
        .modal(true)
        .build();
    let app = Rc::clone(app);
    glib::spawn_future_local(async move {
        let window = app.ui.window.window.clone();
        let chosen = dialog.open_multiple_future(Some(&window)).await;
        let Some(files) = dialog_result(&app, chosen) else {
            return;
        };
        let paths: Vec<PathBuf> = (0..files.n_items())
            .filter_map(|i| files.item(i).and_downcast::<gio::File>())
            .filter_map(|f| f.path())
            .collect();
        add(&app, paths);
    });
}

fn copy(app: &App, text: &str) {
    app.ui.window.window.clipboard().set_text(text);
    app.notice(&tr("Copied to clipboard"));
}

fn transcribe_all(app: &Rc<App>) {
    if app.files.borrow().batch.is_some() || !can_start(app) {
        return;
    }
    let Some(engine) = app.engine() else {
        return;
    };
    let Some(model) = app.current_model() else {
        return;
    };
    if let Some(refusal) = app.audio_refusal(&engine, Some(&model.id)) {
        app.notice(&refusal.text());
        return;
    }
    let generation = app.files.borrow_mut().begin();
    let Asked {
        options,
        text_languages,
    } = app.transcription_options();
    let run = Run {
        source: app.source(),
        options,
        text_languages,
        processing: text_processing::options(app),
        engine_name: engine_name(Some(&engine)),
        engine,
        model,
        generation,
    };
    glib::spawn_future_local(run_batch(Rc::clone(app), run));
}

/// What a batch transcribes with, as it was when it started.
struct Run {
    engine: InstalledPlugin,
    model: ModelInfo,
    source: Source,
    options: tw_plugin_protocol::TranscriptionOptions,
    /// The languages of the text, for its numbers, dates and times.
    text_languages: TextLanguages,
    processing: postprocessing::Options,
    engine_name: String,
    generation: u64,
}

impl Run {
    /// This batch is the one that runs and was not stopped.
    fn goes_on(&self, app: &App) -> bool {
        app.files
            .borrow()
            .batch
            .as_ref()
            .is_some_and(|b| b.goes_on(self.generation))
    }

    fn cancelled(&self, app: &App) -> Arc<AtomicBool> {
        app.files
            .borrow()
            .batch
            .as_ref()
            .map(|b| Arc::clone(&b.cancelled))
            .unwrap_or_else(|| Arc::new(AtomicBool::new(true)))
    }
}

async fn run_batch(app: Rc<App>, run: Run) {
    let mut plugin: Option<Plugin> = None;
    while run.goes_on(&app) {
        let next = app.files.borrow().queue.next_waiting();
        let Some(id) = next else {
            break;
        };
        let Some(path) = app.files.borrow().queue.item(id).map(|i| i.path.clone()) else {
            break;
        };
        set_current(&app, id, State::Loading(None));

        let samples = match read(&app, &run, id, path).await {
            Ok(samples) => samples,
            Err(DecodeError::Cancelled) => break,
            Err(error) => {
                fail(&app, id, &decode_error(&error));
                continue;
            }
        };
        if !run.goes_on(&app) {
            break;
        }

        let ready = match plugin.clone() {
            Some(plugin) => Ok(plugin),
            None => start_plugin(&app, &run).await,
        };
        let started = match ready {
            Ok(started) => started,
            Err(_) if !run.goes_on(&app) => break,
            Err(error) => {
                // The engine does not start, so no file that waits can be
                // transcribed either.
                let text = error_text(error);
                fail(&app, id, &text);
                fail_waiting(&app, &text);
                break;
            }
        };
        plugin = Some(Arc::clone(&started));
        // Stop may come while the model loads; then nothing goes to the
        // engine, which for a cloud engine means no upload.
        if !run.goes_on(&app) {
            break;
        }

        // The managed settings may have changed since the batch began. They
        // apply where audio goes to the engine, so no file is sent after.
        if let Some(refusal) = app.audio_refusal(&run.engine, Some(&run.model.id)) {
            let text = refusal.text();
            fail(&app, id, &text);
            fail_waiting(&app, &text);
            break;
        }
        set_current(&app, id, State::Transcribing);
        let began = Instant::now();
        let duration = samples.len() as f64 / f64::from(SAMPLE_RATE);
        // Checked with the audio: the dictionary terms stay on the computer
        // where the managed settings keep text there now.
        let options = app.sendable_options(&run.engine, run.options.clone());
        let source = run.source.clone();
        let text_languages = run.text_languages.clone();
        let processing = run.processing.clone();
        let answer = gio::spawn_blocking(move || -> Result<Answer, CallError> {
            let mut process = started.lock().map_err(|_| CallError::Lost)?;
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
        if !run.goes_on(&app) {
            break;
        }
        match answer {
            Ok(mut answer) => {
                answer.correct(|texts| vocabulary::correct(&app, texts));
                let finished = Finished {
                    text: answer.text,
                    segments: answer.segments,
                    language: answer.language,
                    duration,
                    processing: began.elapsed().as_secs_f64(),
                    engine: run.engine_name.clone(),
                    date: SystemTime::now(),
                };
                {
                    let mut files = app.files.borrow_mut();
                    if let Some(item) = files.queue.item_mut(id) {
                        item.state = State::Done;
                        item.result = Some(finished);
                    }
                }
                auto_save(&app, id);
            }
            Err(error) => {
                // A plugin that stopped starts again for the next file.
                if matches!(error, CallError::Lost) {
                    plugin = None;
                }
                fail(&app, id, &error_text(error));
            }
        }
        refresh(&app);
    }
    // Stopping waits for the process to exit, so it happens off the main
    // thread.
    if let Some(plugin) = plugin {
        drop(gio::spawn_blocking(move || drop(plugin)));
    }
    let ended = app.files.borrow_mut().end(run.generation);
    refresh(&app);
    if let Some(message) = ended {
        app.announce(&message, Urgency::Normal);
    }
}

/// A file's transcript and its segments.
struct Answer {
    text: String,
    segments: Vec<Segment>,
    language: Option<String>,
}

impl Answer {
    /// The engine's answer with numbers, dates and times written as in
    /// every transcription, in the text and in each segment, as on macOS.
    fn normalized(
        answer: &Value,
        options: &tw_plugin_protocol::TranscriptionOptions,
        text_languages: &TextLanguages,
        processing: &postprocessing::Options,
    ) -> Self {
        let language = answer["language"]
            .as_str()
            .filter(|l| !l.is_empty())
            .map(str::to_owned);
        let source = postprocessing::Source {
            language: text_languages.language.as_deref(),
            language_hints: &text_languages.candidates,
            detected_language: language.as_deref(),
            translate: options.translate,
            ..postprocessing::Source::default()
        };
        let normalize =
            |text: &str| postprocessing::normalize_transcription(text, &source, processing);
        let text = normalize(answer["text"].as_str().unwrap_or_default())
            .trim()
            .to_owned();
        let segments = Segment::list_from(answer)
            .into_iter()
            .map(|segment| Segment {
                text: normalize(&segment.text),
                ..segment
            })
            .collect();
        Self {
            text,
            segments,
            language,
        }
    }

    /// Applies the dictionary corrections to the text and its segments, as
    /// on macOS, through `correct`, which gets the text first and then each
    /// segment. Snippets are for dictations only. A segment that a
    /// correction leaves blank goes, as blank ones from the engine do, so
    /// that subtitles get no empty cue.
    fn correct(&mut self, correct: impl FnOnce(&mut [String])) {
        let mut texts: Vec<String> = std::iter::once(std::mem::take(&mut self.text))
            .chain(
                self.segments
                    .iter_mut()
                    .map(|s| std::mem::take(&mut s.text)),
            )
            .collect();
        correct(&mut texts);
        let mut texts = texts.into_iter();
        self.text = texts.next().unwrap_or_default();
        for (segment, text) in self.segments.iter_mut().zip(texts) {
            segment.text = text;
        }
        self.segments
            .retain(|segment| !segment.text.trim().is_empty());
    }
}

fn set_current(app: &App, id: u64, state: State) {
    {
        let mut files = app.files.borrow_mut();
        if let Some(batch) = files.batch.as_mut() {
            batch.current = Some(id);
        }
        files.queue.set_state(id, state);
    }
    refresh(app);
}

fn fail(app: &App, id: u64, error: &str) {
    let path = {
        let mut files = app.files.borrow_mut();
        files.queue.set_state(id, State::Failed(error.to_owned()));
        files.queue.item(id).map(|item| item.path.clone())
    };
    refresh(app);
    // As on macOS, with the file's name, as the user may be elsewhere.
    let name = path
        .as_deref()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned());
    let reason = match name {
        Some(name) => format!("{name}: {error}"),
        None => error.to_owned(),
    };
    app.announce(&announce::error(&reason), Urgency::Error);
    if let Some(path) = path {
        record_failure(app, &path, error);
    }
}

/// Fails every file that waits with `error`, as the engine cannot take any
/// of them.
fn fail_waiting(app: &App, error: &str) {
    let paths: Vec<PathBuf> = {
        let mut files = app.files.borrow_mut();
        let failed = files.queue.fail_waiting(error);
        failed
            .into_iter()
            .filter_map(|id| files.queue.item(id).map(|item| item.path.clone()))
            .collect()
    };
    for path in paths {
        record_failure(app, &path, error);
    }
}

/// Keeps a file that failed in the Error Log, one entry for each file. The
/// macOS app keeps only dictations there.
fn record_failure(app: &App, path: &Path, error: &str) {
    support::record_error(app, &failure_entry(path, error), Category::Transcription);
}

/// The Error Log's entry for the file at `path` that failed with `error`:
/// its name and the reason, without its folders, which the support report
/// must not show. GStreamer names the whole path in a reason such as "Could
/// not open file … for reading."
fn failure_entry(path: &Path, error: &str) -> String {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return error.to_owned();
    };
    let mut reason = error.to_owned();
    // The address first, as it holds the path.
    if let Ok(uri) = glib::filename_to_uri(path, None) {
        reason = reason.replace(uri.as_str(), &name);
    }
    let reason = reason.replace(&*path.to_string_lossy(), &name);
    format!("{name}: {reason}")
}

/// Reads the audio of a file, showing how far it got.
async fn read(app: &App, run: &Run, id: u64, path: PathBuf) -> Result<Vec<f32>, DecodeError> {
    let (progress, fractions) = async_channel::unbounded::<f64>();
    let cancelled = run.cancelled(app);
    let reading = gio::spawn_blocking(move || {
        decode::decode(&path, &cancelled, |fraction| {
            let _ = progress.try_send(fraction);
        })
    });
    while let Ok(fraction) = fractions.recv().await {
        if !run.goes_on(app) {
            break;
        }
        app.files
            .borrow_mut()
            .queue
            .set_state(id, State::Loading(Some(fraction)));
        refresh(app);
    }
    reading
        .await
        .unwrap_or_else(|_| Err(DecodeError::Unreadable(tr("The file could not be read."))))
}

/// Starts the batch's own plugin process with the engine and model of
/// Dictation, as the engine setup does: its settings and keys, then the
/// model. The process runs in the background, so a dictation meanwhile gets
/// the cores first.
async fn start_plugin(app: &App, run: &Run) -> Result<Plugin, CallError> {
    let engine = run.engine.clone();
    let started = gio::spawn_blocking(move || {
        let data = tw_platform::plugin_data_dir(&engine.manifest.id).map_err(|e| e.to_string())?;
        PluginProcess::start_in_background(&engine, &data, env!("CARGO_PKG_VERSION"))
            .map(|(process, _)| process)
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap_or_else(|_| Err(tr("The plugin host crashed.")));
    let process = started.map_err(CallError::Failed)?;
    let takes_settings = process.takes_settings();
    let attached = match app.files.borrow_mut().running(run.generation) {
        Some(batch) => {
            batch.stopper = Some(process.stopper());
            true
        }
        None => false,
    };
    if !attached {
        // Stop came while the process started, or the batch is over. The
        // process ends off the main thread, as it waits for the plugin.
        drop(gio::spawn_blocking(move || drop(process)));
        return Err(CallError::Lost);
    }
    let plugin: Plugin = Arc::new(Mutex::new(process));
    if takes_settings {
        let configured =
            configure_plugin(app, &run.engine, Arc::clone(&plugin), Some(&run.model)).await?;
        if !configured.configured {
            return Err(CallError::NeedsKey);
        }
    }
    load_model(&run.engine, Arc::clone(&plugin), run.model.clone()).await?;
    Ok(plugin)
}

fn error_text(error: CallError) -> String {
    match error {
        CallError::Failed(error) => error,
        CallError::NeedsKey => tr("An API key is required for transcription."),
        CallError::Lost => tr("The speech model stopped unexpectedly."),
    }
}

fn decode_error(error: &DecodeError) -> String {
    match error {
        DecodeError::Unavailable(details) => {
            tr_with("GStreamer is not available: {error}", &[("error", details)])
        }
        DecodeError::Unreadable(details) => {
            tr_with("The file could not be read: {error}", &[("error", details)])
        }
        DecodeError::NotMedia => tr("This is not an audio or video file."),
        DecodeError::MissingCodec(Some(codec)) => tr_with(
            "The system lacks the {codec} to read this file.",
            &[("codec", codec)],
        ),
        DecodeError::MissingCodec(None) => {
            tr("The system lacks a decoder for the audio of this file.")
        }
        DecodeError::NoAudio => tr("The file has no audio."),
        DecodeError::Cancelled => tr("Cancelled"),
    }
}

fn auto_save_format(app: &App) -> Format {
    Format::from_stored(
        app.settings
            .borrow()
            .string(settings::FILE_TRANSCRIPTION_AUTO_SAVE_FORMAT)
            .as_deref(),
    )
}

fn auto_save_folder(app: &App) -> Option<PathBuf> {
    app.settings
        .borrow()
        .string(settings::FILE_TRANSCRIPTION_AUTO_SAVE_FOLDER)
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
}

/// The transcript of a done file, as its files describe it.
fn transcript(item: &Item) -> Option<Transcript<'_>> {
    let result = item.result.as_ref()?;
    Some(Transcript {
        file_name: &item.name,
        path: Some(&item.path),
        text: &result.text,
        segments: &result.segments,
        language: result.language.as_deref(),
        duration: result.duration,
        engine: &result.engine,
        date: result.date,
    })
}

/// Saves a done file's transcript to the chosen folder, or next to the
/// original file, as on macOS. The Flatpak cannot write next to it, so
/// there Auto-Save needs a folder. A chosen folder that is gone is reported,
/// not replaced by the original file's folder. An empty transcript is not
/// saved.
fn auto_save(app: &App, id: u64) {
    if !app
        .settings
        .borrow()
        .bool(settings::FILE_TRANSCRIPTION_AUTO_SAVE, false)
    {
        return;
    }
    let format = auto_save_format(app);
    let chosen = auto_save_folder(app);
    let mut files = app.files.borrow_mut();
    let Some(item) = files.queue.item(id) else {
        return;
    };
    let Some(content) = transcript(item).and_then(|t| transcript_export::content(&t, format))
    else {
        return;
    };
    let folder = match chosen {
        Some(folder) => Some(folder),
        None if sandbox::in_flatpak() => None,
        None => item.path.parent().map(PathBuf::from),
    };
    let base = transcript_export::base_name(&item.name).to_owned();
    let saved = folder.and_then(|folder| {
        transcript_export::write_new_file(&content, &folder, &base, format.extension())
            .inspect_err(|error| {
                eprintln!(
                    "typewhisper: Auto-Save failed in {}: {error}",
                    folder.display()
                );
            })
            .ok()
    });
    let Some(item) = files.queue.item_mut(id) else {
        return;
    };
    match saved {
        Some(path) => item.saved_as = Some(path),
        None => {
            item.save_error = Some(tr(
                "Couldn't save the transcript automatically. Choose an auto-save folder.",
            ));
        }
    }
}

/// Exports one transcript through the save dialog.
async fn export_one(app: Rc<App>, id: u64, format: Format) {
    let (content, name) = {
        let files = app.files.borrow();
        let Some(item) = files.queue.item(id) else {
            return;
        };
        let Some(content) = transcript(item).and_then(|t| transcript_export::content(&t, format))
        else {
            return;
        };
        (content, item.name.clone())
    };
    if !save_with_dialog(&app, &content, &name, format).await {
        export_failed(&app, &[name]);
    }
}

/// Export All: one transcript through the save dialog, several into a
/// folder, each under its own name, as on macOS.
async fn export_all(app: Rc<App>, format: Format) {
    let exports: Vec<(String, String)> = {
        let files = app.files.borrow();
        files
            .queue
            .with_text()
            .filter_map(|item| {
                let content =
                    transcript(item).and_then(|t| transcript_export::content(&t, format))?;
                Some((item.name.clone(), content))
            })
            .collect()
    };
    match exports.as_slice() {
        [] => {}
        [(name, content)] => {
            if !save_with_dialog(&app, content, name, format).await {
                export_failed(&app, std::slice::from_ref(name));
            }
        }
        _ => {
            let Some(folder) = pick_folder(&app, &tr("Export All")).await else {
                return;
            };
            let failed: Vec<String> = exports
                .iter()
                .filter(|(name, content)| {
                    let base = transcript_export::base_name(name);
                    transcript_export::write_new_file(content, &folder, base, format.extension())
                        .is_err()
                })
                .map(|(name, _)| name.clone())
                .collect();
            if !failed.is_empty() {
                export_failed(&app, &failed);
            }
        }
    }
}

/// Asks where to save `content` and saves it. False when the chosen file
/// could not be written; Cancel is no failure.
async fn save_with_dialog(app: &App, content: &str, file_name: &str, format: Format) -> bool {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&format.title()));
    filter.add_mime_type(format.mime_type());
    filter.add_suffix(format.extension());
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let base = transcript_export::base_name(file_name);
    let dialog = gtk::FileDialog::builder()
        .title(tr("Export Transcript"))
        .initial_name(format!("{base}.{}", format.extension()))
        .filters(&filters)
        .default_filter(&filter)
        .modal(true)
        .build();
    let window = app.ui.window.window.clone();
    let chosen = dialog.save_future(Some(&window)).await;
    let Some(file) = dialog_result(app, chosen) else {
        return true;
    };
    let written = file
        .replace_contents_future(
            content.as_bytes().to_vec(),
            None,
            false,
            gio::FileCreateFlags::REPLACE_DESTINATION,
        )
        .await;
    if let Err((_, error)) = &written {
        eprintln!("typewhisper: the transcript could not be exported: {error}");
    }
    written.is_ok()
}

async fn pick_folder(app: &App, title: &str) -> Option<PathBuf> {
    let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
    let window = app.ui.window.window.clone();
    let chosen = dialog.select_folder_future(Some(&window)).await;
    dialog_result(app, chosen)?.path()
}

/// A file dialog the user closed is no failure; one that did not open, such
/// as when the desktop's file chooser is missing, is told.
fn dialog_result<T>(app: &App, result: Result<T, glib::Error>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error)
            if error.matches(gtk::DialogError::Dismissed)
                || error.matches(gtk::DialogError::Cancelled) =>
        {
            None
        }
        Err(error) => {
            eprintln!("typewhisper: the file dialog failed: {error}");
            app.notice(&tr_with(
                "The file dialog could not be opened: {error}",
                &[("error", error.message())],
            ));
            None
        }
    }
}

async fn choose_folder(app: Rc<App>) {
    let Some(folder) = pick_folder(&app, &tr("Select Auto-Save Folder")).await else {
        return;
    };
    save_choice(
        &app,
        settings::FILE_TRANSCRIPTION_AUTO_SAVE_FOLDER,
        &folder.to_string_lossy(),
    );
    refresh(&app);
}

fn export_failed(app: &App, names: &[String]) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Export Failed"))
        .body(tr_with(
            "These transcripts weren't saved:\n{files}",
            &[("files", &names.join("\n"))],
        ))
        .build();
    dialog.add_response("ok", &tr("OK"));
    dialog.present(Some(&app.ui.window.window));
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::dictionary::{self, Dictionary, Kind};

    #[test]
    fn a_files_text_and_segments_are_normalized_and_corrected_alike() {
        let answer = json!({
            "text": "  twenty three apples, teh rest  ",
            "language": "en",
            "segments": [
                { "text": " twenty three apples, ", "start": 0.0, "end": 1.5 },
                // Blank: left out.
                { "text": " ", "start": 1.5, "end": 1.6 },
                { "text": "teh rest", "start": 1.6, "end": 2.0 },
            ],
        });
        let processing = postprocessing::Options {
            numbers: Some(postprocessing::DEFAULT_MINIMUM_NUMBER),
            keep_short_phrase_punctuation: true,
            punctuation: Default::default(),
            native_punctuation: false,
        };
        let languages = TextLanguages {
            language: Some("en".to_owned()),
            candidates: Vec::new(),
        };
        let mut answer = Answer::normalized(
            &answer,
            &tw_plugin_protocol::TranscriptionOptions::default(),
            &languages,
            &processing,
        );
        assert_eq!(answer.text, "23 apples, teh rest");
        assert_eq!(answer.language.as_deref(), Some("en"));

        let mut dictionary = Dictionary::default();
        for (original, replacement) in [("teh", "the"), ("pears", "apples")] {
            dictionary
                .add(
                    Kind::Correction,
                    &dictionary::Draft {
                        original: original.into(),
                        replacement: replacement.into(),
                        ..dictionary::Draft::default()
                    },
                )
                .unwrap();
        }
        answer.correct(|texts| {
            dictionary.apply_corrections_to_all(texts);
        });
        assert_eq!(answer.text, "23 apples, the rest");
        // Each segment keeps its text's place and its times.
        let segments: Vec<(&str, f64, f64)> = answer
            .segments
            .iter()
            .map(|s| (s.text.as_str(), s.start, s.end))
            .collect();
        assert_eq!(segments, [("23 apples,", 0.0, 1.5), ("the rest", 1.6, 2.0)]);
        // The correction counts once for the text and its segment.
        let counts: Vec<u64> = dictionary.entries().iter().map(|e| e.usage_count).collect();
        assert_eq!(counts, [1, 0]);

        // A segment that a correction leaves blank goes; the others keep
        // their times.
        answer.correct(|texts| texts[1] = " ".to_owned());
        let segments: Vec<(&str, f64, f64)> = answer
            .segments
            .iter()
            .map(|s| (s.text.as_str(), s.start, s.end))
            .collect();
        assert_eq!(segments, [("the rest", 1.6, 2.0)]);
        assert_eq!(answer.text, "23 apples, the rest");
    }

    #[test]
    fn a_batch_stopped_while_its_plugin_starts_goes_no_further() {
        let mut files = Files::default();
        files
            .queue
            .add([PathBuf::from("a.wav"), PathBuf::from("b.wav")]);
        let ids: Vec<u64> = files.queue.items().iter().map(|i| i.id).collect();
        let generation = files.begin();
        // The first file was read, and its plugin process still starts, so
        // the batch has no stopper yet.
        let batch = files.running(generation).expect("the batch runs");
        batch.current = Some(ids[0]);
        files.queue.set_state(ids[0], State::Loading(Some(1.0)));

        files.stop();

        assert!(files.running(generation).is_none());
        assert_eq!(files.queue.item(ids[0]).unwrap().state, State::Cancelled);
        assert_eq!(files.queue.item(ids[1]).unwrap().state, State::Waiting);
        // A newer batch goes on; the stopped one does not take its place.
        let newer = files.begin();
        assert!(files.running(newer).is_some());
        assert!(files.running(generation).is_none());
    }

    #[test]
    fn a_batch_says_how_it_ended() {
        let mut files = Files::default();
        files
            .queue
            .add(["a.wav", "b.wav", "c.wav"].map(PathBuf::from));
        let ids: Vec<u64> = files.queue.items().iter().map(|i| i.id).collect();
        let generation = files.begin();
        files.queue.set_state(ids[0], State::Done);
        files.queue.set_state(ids[1], State::Done);
        files
            .queue
            .set_state(ids[2], State::Failed("No speech".into()));
        assert_eq!(
            files.end(generation).as_deref(),
            Some("Transcription complete: 2 of 3 files, 1 failed")
        );
        assert!(files.batch.is_none());

        // A batch that was stopped ends once its file gave up.
        let stopped = files.begin();
        files.stop();
        assert_eq!(files.end(stopped).as_deref(), Some("Cancelled"));
        assert!(files.batch.is_none());
    }

    #[test]
    fn the_error_log_names_a_failed_file_without_its_folders() {
        let path = Path::new("/home/someone/Client Calls/call 1.m4a");
        assert_eq!(
            failure_entry(path, "An API key is required for transcription."),
            "call 1.m4a: An API key is required for transcription."
        );
        // GStreamer names the path, or the address with spaces escaped.
        assert_eq!(
            failure_entry(
                path,
                "The file could not be read: Could not open file \"/home/someone/Client Calls/call 1.m4a\" for reading."
            ),
            "call 1.m4a: The file could not be read: Could not open file \"call 1.m4a\" for reading."
        );
        let uri = glib::filename_to_uri(path, None).unwrap();
        assert!(uri.contains("Client%20Calls"));
        assert_eq!(
            failure_entry(path, &format!("The file could not be read: {uri}")),
            "call 1.m4a: The file could not be read: call 1.m4a"
        );
    }
}
