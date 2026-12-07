//! File Transcription: the files' queue, the batch that transcribes them,
//! Auto-Save, copying and exporting, the engine and the spoken language of
//! files, and Watch Folder.
//!
//! Files use the engine, the model and the spoken language of Dictation, or
//! ones of their own, as on macOS. A batch runs its engine in a plugin
//! process of its own, with the model, the language and the task as they
//! are when it starts. Dictations go on meanwhile, as on macOS, where both
//! use the engine at once. Stop ends that process, as the plugin protocol
//! has no way to cancel a transcription; the next batch starts it again.

mod models;
mod watch;

pub(super) use models::{download_refusal, listed_for_preview};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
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
    is_cloud, is_server_engine, load_model, managed_model, save_choice, save_values, support,
    text_processing, vocabulary,
};
use crate::announce::{self, Urgency};
use crate::diagnostics::error_log::Category;
use crate::engine_setup::{ModelInfo, ModelState};
use crate::file_queue::{self, EngineChoice, Finished, Item, Queue, State};
use crate::languages::{self, LanguageSelection, Task, TextLanguages};
use crate::pages::file_engine::{Control, EngineView, ModelView};
use crate::pages::file_transcription::{Blocked, Request, View};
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
    models: models::Models,
    watch: watch::Watch,
    /// The task of files with a spoken language of their own. It lasts for
    /// the session, as on macOS.
    task: Task,
    /// Counts the changes of each plugin's settings and keys, by plugin ID,
    /// see [`settings_changed`].
    revisions: HashMap<String, u64>,
    /// The app, for the steps that [`refresh`] starts.
    app: Weak<App>,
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
    app.files.borrow_mut().app = Rc::downgrade(app);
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
    watch::start(app);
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
        Request::SetUpEngine => {
            if let Chosen::Own(engine) = chosen(app) {
                app.ui
                    .window
                    .show(&window::plugin_page(&engine.manifest.id));
            }
        }
        Request::ChooseEngine(engine) => {
            // A model of the engine before means nothing to the new one.
            let engine = engine.map_or(Value::Null, Value::String);
            save_values(
                app,
                vec![
                    (settings::FILE_TRANSCRIPTION_ENGINE, engine),
                    (settings::FILE_TRANSCRIPTION_MODEL, Value::Null),
                ],
            );
        }
        Request::ChooseModel(model) => {
            save_choice(app, settings::FILE_TRANSCRIPTION_MODEL, &model);
        }
        Request::DownloadModel => {
            if let Some((engine, model)) = own_model(app) {
                models::download(app, &engine, &model);
            }
        }
        Request::CancelDownload => models::cancel_download(app),
        Request::ListModels => {
            if let Chosen::Own(engine) = chosen(app) {
                models::list_again(app, &engine);
            }
        }
        Request::OwnLanguage(own) => {
            // Files start from Dictation's language and task.
            let language = own.then(|| Value::String(app.language_selection().stored()));
            if own {
                app.files.borrow_mut().task = app.task();
            }
            save_values(
                app,
                vec![(
                    settings::FILE_TRANSCRIPTION_LANGUAGE,
                    language.unwrap_or(Value::Null),
                )],
            );
        }
        Request::Language(selection) => {
            save_choice(
                app,
                settings::FILE_TRANSCRIPTION_LANGUAGE,
                &selection.stored(),
            );
        }
        Request::Task(task) => app.files.borrow_mut().task = task,
        Request::ChooseWatchFolder
        | Request::ChooseOutputFolder
        | Request::ResetOutputFolder
        | Request::StartWatching
        | Request::StopWatching
        | Request::ClearHistory
        | Request::OpenTranscript(_) => watch::handle(app, request),
    }
    refresh(app);
    // The engine, the model or the language may have changed.
    watch::wake(app);
}

/// Shows the files and what can be done with them now.
pub(super) fn refresh(app: &App) {
    let chosen = chosen(app);
    if let Chosen::Own(engine) = &chosen {
        // The models of an engine other than Dictation's, once.
        let this = app.files.borrow().app.upgrade();
        if let Some(this) = this {
            models::ensure_listed(&this, engine);
        }
    }
    let blocked = spec(app).err();
    let folder = auto_save_folder(app);
    app.ui.files.engine.show(&engine_view(app, &chosen));
    {
        let files = app.files.borrow();
        app.ui.files.show(
            &files.queue,
            &View {
                blocked,
                running: files.batch.is_some(),
                folder: folder.as_deref(),
                flatpak: sandbox::in_flatpak(),
            },
        );
    }
    watch::refresh(app);
    // Files that wait in the watched folder, once their engine is ready.
    let this = app.files.borrow().app.upgrade();
    if let Some(this) = this {
        watch::wake(&this);
    }
}

/// The engine files use, see [`file_queue::engine_choice`].
enum Chosen {
    /// Dictation's engine and model. `unavailable` names the engine chosen
    /// for files that cannot be used now.
    Dictation {
        unavailable: Option<String>,
    },
    Own(Box<InstalledPlugin>),
}

/// The engines files can use: those Dictation offers, without those the
/// managed settings refuse.
fn offered(app: &App) -> Vec<InstalledPlugin> {
    let offered: Vec<InstalledPlugin> = app.setup.borrow().offered().cloned().collect();
    offered
        .into_iter()
        .filter(|engine| app.engine_refusal(&engine.manifest.id).is_none())
        .collect()
}

fn chosen(app: &App) -> Chosen {
    let offered = offered(app);
    let saved = app
        .settings
        .borrow()
        .string(settings::FILE_TRANSCRIPTION_ENGINE)
        .filter(|id| !id.is_empty());
    let enforced = app.restrictions().locks_engine();
    match file_queue::engine_choice(&offered, saved.as_deref(), enforced) {
        EngineChoice::Own(engine) => Chosen::Own(Box::new(engine.clone())),
        EngineChoice::Dictation { unavailable } => {
            let name = unavailable.map(|id| {
                let setup = app.setup.borrow();
                setup
                    .engines()
                    .iter()
                    .find(|e| e.manifest.id == id)
                    .map_or_else(|| id.to_owned(), |e| e.manifest.name.clone())
            });
            Chosen::Dictation { unavailable: name }
        }
    }
}

/// The models of the files' own engine as listed, and the one they use.
fn own_models(app: &App, engine: &InstalledPlugin) -> Option<(Vec<ModelInfo>, Option<usize>)> {
    let models = app.files.borrow().models.of(&engine.manifest.id)?.to_vec();
    let saved = app
        .settings
        .borrow()
        .string(settings::FILE_TRANSCRIPTION_MODEL);
    let chosen = file_queue::model_choice(
        &models,
        saved.as_deref(),
        default_model(app, engine, &models).as_deref(),
    );
    Some((models, chosen))
}

/// The model of `engine` when files have none saved: the one the managed
/// settings pick, a cloud engine's own, or Dictation's when files use
/// Dictation's engine with a model of their own.
fn default_model(app: &App, engine: &InstalledPlugin, models: &[ModelInfo]) -> Option<String> {
    managed_model(app, engine, models)
        .or_else(|| app.plugin_model(engine))
        .or_else(|| {
            let setup = app.setup.borrow();
            setup
                .engine()
                .filter(|e| e.manifest.id == engine.manifest.id)
                .and(setup.current_model())
                .map(|model| model.id.clone())
        })
}

/// The files' own engine and the model they use with it.
fn own_model(app: &App) -> Option<(InstalledPlugin, ModelInfo)> {
    let Chosen::Own(engine) = chosen(app) else {
        return None;
    };
    let (models, chosen) = own_models(app, &engine)?;
    let model = models.into_iter().nth(chosen?)?;
    Some((*engine, model))
}

/// The engine and the model that transcribe files.
#[derive(Clone)]
struct Spec {
    engine: InstalledPlugin,
    model: ModelInfo,
    /// The revision of the engine's settings and keys, see
    /// [`settings_changed`].
    revision: u64,
}

impl Spec {
    /// The same plugin, model and settings, so that a plugin process that
    /// runs with `other` can go on.
    fn same(&self, other: &Spec) -> bool {
        let (a, b) = (&self.engine, &other.engine);
        a.manifest.id == b.manifest.id
            && a.manifest.version == b.manifest.version
            && a.dir == b.dir
            && self.model.id == other.model.id
            && self.revision == other.revision
    }

    fn source(&self) -> Source {
        Source::new(Some(&self.engine), Some(&self.model))
    }
}

/// Dictation downloaded `model` of `engine`: files that use the engine have
/// it too, also once Dictation uses another engine.
pub(super) fn model_downloaded(app: &Rc<App>, engine: &InstalledPlugin, model: &str) {
    models::downloaded_for_dictation(app, engine, model);
}

/// Whether `engine` has a model for which `fits` holds, as its plugin
/// listed them last for files or for the live preview; `None` while they
/// are not listed.
pub(super) fn has_model(
    app: &App,
    engine: &InstalledPlugin,
    fits: impl Fn(&ModelInfo) -> bool,
) -> Option<bool> {
    app.files.borrow().models.has(&engine.manifest.id, fits)
}

/// Lists the models of `engine` in the background, unless they are listed
/// already, as for Appearance's choice of an engine to preview with.
pub(super) fn list_models(app: &App, engine: &InstalledPlugin) {
    let this = app.files.borrow().app.upgrade();
    if let Some(this) = this {
        models::ensure_listed(&this, engine);
    }
}

/// A plugin's settings or keys changed, such as a server profile of the
/// OpenAI-compatible engine. A plugin process that Watch Folder runs with
/// the old ones stops before the next file, and a new one gets the new ones.
pub(super) fn settings_changed(app: &App, plugin: &str) {
    *app.files
        .borrow_mut()
        .revisions
        .entry(plugin.to_owned())
        .or_default() += 1;
}

impl Files {
    /// The revision of the settings and keys of the plugin `plugin`.
    fn revision(&self, plugin: &str) -> u64 {
        self.revisions.get(plugin).copied().unwrap_or_default()
    }
}

/// What files are transcribed with now, or why they cannot be.
fn spec(app: &App) -> Result<Spec, Blocked> {
    if discover::restarting(app) {
        return Err(Blocked::Dictation);
    }
    let revision = |engine: &InstalledPlugin| app.files.borrow().revision(&engine.manifest.id);
    match chosen(app) {
        Chosen::Dictation { .. } => {
            let setup = app.setup.borrow();
            let engine = setup.engine().filter(|_| setup.is_set_up());
            match (engine, setup.current_model()) {
                (Some(engine), Some(model)) => Ok(Spec {
                    engine: engine.clone(),
                    model: model.clone(),
                    revision: revision(engine),
                }),
                _ => Err(Blocked::Dictation),
            }
        }
        Chosen::Own(engine) => {
            let status = models::status(app, &engine, own_models(app, &engine).and_then(|m| m.1));
            match status {
                models::Status::Model {
                    model,
                    state: ModelState::Ready,
                    ..
                } => Ok(Spec {
                    revision: revision(&engine),
                    engine: *engine,
                    model,
                }),
                status @ models::Status::Model {
                    state: ModelState::NeedsKey,
                    ..
                } => Err(Blocked::SetUp(not_ready_text(&engine, &status))),
                status => Err(Blocked::Own(not_ready_text(&engine, &status))),
            }
        }
    }
}

/// Why the files' own engine cannot transcribe yet.
fn not_ready_text(engine: &InstalledPlugin, status: &models::Status) -> String {
    let name = &engine.manifest.name;
    match status {
        models::Status::Listing => {
            tr_with("Looking for the models of {engine}…", &[("engine", name)])
        }
        models::Status::Unlisted(error) => error.clone(),
        models::Status::NoModel => {
            tr_with("{engine} has no model to use yet.", &[("engine", name)])
        }
        models::Status::Model { model, state, .. } => match state {
            ModelState::Downloading(_) => {
                tr_with("Downloading {model}…", &[("model", &model.label())])
            }
            // As Dictation says it, with "Set Up" to the engine's page.
            ModelState::NeedsKey => tr("An API key is required for transcription."),
            _ => tr_with(
                "Download the {engine} model {model} below to transcribe files.",
                &[("engine", name), ("model", &model.label())],
            ),
        },
    }
}

/// What the engine group shows.
fn engine_view(app: &App, chosen: &Chosen) -> EngineView {
    let offered = offered(app);
    let engines: Vec<(String, String)> = offered
        .iter()
        .map(|e| (e.manifest.id.clone(), e.manifest.name.clone()))
        .collect();
    let dictation = app.engine().map(|e| e.manifest.name.clone());
    let locked = app.restrictions().locks_engine();
    let (selection, task) = language(app);
    let own_language = app
        .settings
        .borrow()
        .string(settings::FILE_TRANSCRIPTION_LANGUAGE)
        .is_some();
    let language = own_language.then_some((selection, task));
    match chosen {
        Chosen::Dictation { unavailable } => EngineView {
            engines,
            engine: None,
            dictation,
            note: unavailable.as_ref().map(|name| {
                tr_with(
                    "{engine} is not available now, so files use the default engine.",
                    &[("engine", name)],
                )
            }),
            locked,
            models: Vec::new(),
            model: None,
            status: None,
            language,
            support: app.current_model().map(|m| m.languages),
            engine_name: engine_name(app.engine().as_ref()),
        },
        Chosen::Own(engine) => {
            let listed = own_models(app, engine);
            let index = listed.as_ref().and_then(|(_, chosen)| *chosen);
            let status = models::status(app, engine, index);
            let models: Vec<(String, String)> = listed
                .as_ref()
                .map(|(models, _)| models.iter().map(|m| (m.id.clone(), m.label())).collect())
                .unwrap_or_default();
            let support = match &status {
                models::Status::Model { model, .. } => Some(model.languages.clone()),
                _ => None,
            };
            EngineView {
                engine: offered
                    .iter()
                    .position(|e| e.manifest.id == engine.manifest.id),
                engines,
                dictation,
                note: None,
                locked,
                models,
                model: index,
                status: Some(model_view(engine, &status)),
                language,
                support,
                engine_name: engine.manifest.name.clone(),
            }
        }
    }
}

/// The model row of the files' own engine.
fn model_view(engine: &InstalledPlugin, status: &models::Status) -> ModelView {
    let name = engine.manifest.name.clone();
    match status {
        models::Status::Listing => ModelView {
            title: name,
            subtitle: tr("Starting…"),
            control: Control::Busy,
        },
        models::Status::Unlisted(error) => ModelView {
            title: name,
            subtitle: error.clone(),
            control: Control::ListAgain,
        },
        models::Status::NoModel => ModelView {
            title: name,
            subtitle: not_ready_text(engine, status),
            control: Control::ListAgain,
        },
        models::Status::Model {
            model,
            state,
            refused,
            failed,
            dictation,
        } => {
            let summary = if is_server_engine(engine) || is_cloud(engine) {
                tr(super::CLOUD_MODEL_SUMMARY)
            } else {
                tr(super::MODEL_SUMMARY)
            };
            let (subtitle, control) = match state {
                // Cancel here would not reach Dictation's download.
                ModelState::Downloading(Some(fraction)) if *dictation => (
                    tr("Downloading for Dictation…"),
                    Control::Progress {
                        fraction: *fraction,
                        cancel: false,
                    },
                ),
                ModelState::Downloading(Some(fraction)) => (
                    tr("Downloading…"),
                    Control::Progress {
                        fraction: *fraction,
                        cancel: true,
                    },
                ),
                ModelState::Downloading(None) => (tr("Unpacking…"), Control::Busy),
                ModelState::NeedsKey => (not_ready_text(engine, status), Control::SetUp),
                ModelState::Ready => (summary, Control::Ready),
                _ => match (refused, failed) {
                    (Some(refused), _) => (format!("{summary} {refused}"), Control::Nothing),
                    (None, Some(failed)) => (failed.clone(), Control::Download),
                    (None, None) => (
                        format!(
                            "{summary} {}",
                            tr_with(
                                "Connect to the internet to download it ({size}).",
                                &[("size", &glib::format_size(model.size_bytes))],
                            )
                        ),
                        Control::Download,
                    ),
                },
            };
            ModelView {
                title: format!("{name} {}", model.label()),
                subtitle,
                control,
            }
        }
    }
}

/// The spoken language and the task files use: their own, or Dictation's.
fn language(app: &App) -> (LanguageSelection, Task) {
    let own = app
        .settings
        .borrow()
        .string(settings::FILE_TRANSCRIPTION_LANGUAGE);
    match own {
        Some(stored) => (
            LanguageSelection::from_stored(Some(&stored)),
            app.files.borrow().task,
        ),
        None => (app.language_selection(), app.task()),
    }
}

/// What files ask of the engine with `spec`: their spoken language and
/// task, as far as the model takes them, and the dictionary terms. The text
/// keeps the selected languages also where the engine takes none.
fn asked(app: &App, spec: &Spec) -> Asked {
    let support = &spec.model.languages;
    let (selection, task) = language(app);
    let mut options = languages::options(&selection, task, support);
    options.prompt = vocabulary::terms_prompt_for(app, &spec.engine);
    Asked {
        text_languages: languages::text_languages(&selection, support, &options),
        options,
    }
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
        // The rows stay, with their new names, and so do the focus and the
        // place the list is scrolled to.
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
    if app.files.borrow().batch.is_some() {
        return;
    }
    let Ok(spec) = spec(app) else {
        return;
    };
    if let Some(refusal) = app.audio_refusal(&spec.engine, Some(&spec.model.id)) {
        app.notice(&refusal.text());
        return;
    }
    let generation = app.files.borrow_mut().begin();
    let Asked {
        options,
        text_languages,
    } = asked(app, &spec);
    let run = Run {
        source: spec.source(),
        options,
        text_languages,
        processing: text_processing::options(app),
        engine_name: engine_name(Some(&spec.engine)),
        spec,
        generation,
    };
    glib::spawn_future_local(run_batch(Rc::clone(app), run));
}

/// What a batch transcribes with, as it was when it started.
struct Run {
    spec: Spec,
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
    // Watch Folder finishes its file first, so that the engine does not run
    // twice at once.
    while watch::busy(&app) && run.goes_on(&app) {
        glib::timeout_future(std::time::Duration::from_millis(250)).await;
    }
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
            None => {
                let generation = run.generation;
                start_plugin(&app, &run.spec, |app, stopper| {
                    match app.files.borrow_mut().running(generation) {
                        Some(batch) => {
                            batch.stopper = Some(stopper);
                            true
                        }
                        None => false,
                    }
                })
                .await
            }
        };
        let started = match ready {
            Ok(started) => started,
            Err(_) if !run.goes_on(&app) => break,
            Err(error) => {
                // The key went after the engine's models were listed; the
                // page asks for it again.
                if matches!(error, CallError::NeedsKey) {
                    models::needs_key(&app, &run.spec.engine);
                }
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
        if let Some(refusal) = app.audio_refusal(&run.spec.engine, Some(&run.spec.model.id)) {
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
        let options = app.sendable_options(&run.spec.engine, run.options.clone());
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
    if let Some(plugin) = plugin {
        stop_plugin(plugin);
    }
    let ended = app.files.borrow_mut().end(run.generation);
    refresh(&app);
    if let Some(message) = ended {
        app.announce(&message, Urgency::Normal);
    }
    // Files that came into the watched folder meanwhile.
    watch::wake(&app);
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

/// Starts a plugin process of its own with the engine and model of `spec`,
/// as the engine setup does: its settings and keys, then the model. The
/// process runs in the background, so a dictation meanwhile gets the cores
/// first. `attach` keeps its stopper, or says that it is no longer wanted,
/// as when Stop came while it started.
async fn start_plugin(
    app: &App,
    spec: &Spec,
    attach: impl FnOnce(&App, Stopper) -> bool,
) -> Result<Plugin, CallError> {
    let engine = spec.engine.clone();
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
    if !attach(app, process.stopper()) {
        // Stop came while the process started, or the run is over. The
        // process ends off the main thread, as it waits for the plugin.
        drop(gio::spawn_blocking(move || drop(process)));
        return Err(CallError::Lost);
    }
    let plugin: Plugin = Arc::new(Mutex::new(process));
    let loaded = configure_and_load(app, spec, &plugin, takes_settings).await;
    if let Err(error) = loaded {
        stop_plugin(plugin);
        return Err(error);
    }
    Ok(plugin)
}

async fn configure_and_load(
    app: &App,
    spec: &Spec,
    plugin: &Plugin,
    takes_settings: bool,
) -> Result<(), CallError> {
    if takes_settings {
        let configured =
            configure_plugin(app, &spec.engine, Arc::clone(plugin), Some(&spec.model)).await?;
        if lacks_setup(&spec.engine, configured.configured) {
            return Err(CallError::NeedsKey);
        }
    }
    load_model(&spec.engine, Arc::clone(plugin), spec.model.clone()).await
}

/// Whether the plugin's answer to its settings keeps files from loading the
/// model. The OpenAI-compatible engine answers for the profile Dictation
/// chose, which may not be the files' one; loading the files' profile checks
/// that one and names it when it lacks a server or a model.
fn lacks_setup(engine: &InstalledPlugin, configured: bool) -> bool {
    !configured && !is_server_engine(engine)
}

/// Stopping waits for the process to exit, so it happens off the main
/// thread.
fn stop_plugin(plugin: Plugin) {
    drop(gio::spawn_blocking(move || drop(plugin)));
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
    fn a_process_with_old_settings_does_not_transcribe_the_next_file() {
        let engine = |version: &str| InstalledPlugin {
            manifest: serde_json::from_value(json!({
                "id": tw_openai_compatible::PLUGIN_ID, "name": "OpenAI Compatible",
                "version": version, "protocolVersion": 1, "minHostVersion": "0.1.0",
                "executable": "bin/plugin", "categories": ["transcription"],
                "locality": "cloud", "architectures": ["x64", "arm64"]
            }))
            .unwrap(),
            dir: "openai-compatible".into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        };
        let model = |id: &str| ModelInfo {
            id: id.into(),
            name: id.into(),
            english_only: false,
            recommended: false,
            size_bytes: 0,
            installed: true,
            languages: Default::default(),
            streams: false,
        };
        let mut files = Files::default();
        let spec = |files: &Files, version: &str, id: &str| Spec {
            engine: engine(version),
            model: model(id),
            revision: files.revision(tw_openai_compatible::PLUGIN_ID),
        };
        let running = spec(&files, "1.0.0", "profile-1");
        assert!(running.same(&spec(&files, "1.0.0", "profile-1")));
        assert!(!running.same(&spec(&files, "1.0.1", "profile-1")));
        assert!(!running.same(&spec(&files, "1.0.0", "profile-2")));

        // The profile's server or model changed; its ID did not.
        *files
            .revisions
            .entry(tw_openai_compatible::PLUGIN_ID.to_owned())
            .or_default() += 1;
        assert!(!running.same(&spec(&files, "1.0.0", "profile-1")));
        // Other plugins' settings do not count.
        let running = spec(&files, "1.0.0", "profile-1");
        files.revisions.insert("com.typewhisper.groq".to_owned(), 5);
        assert!(running.same(&spec(&files, "1.0.0", "profile-1")));
    }

    #[test]
    fn dictations_download_shows_without_cancel() {
        let engine = InstalledPlugin {
            manifest: serde_json::from_value(json!({
                "id": "com.typewhisper.whisper-cpp", "name": "Whisper",
                "version": "1.0.0", "protocolVersion": 1, "minHostVersion": "0.1.0",
                "executable": "bin/plugin", "categories": ["transcription"],
                "locality": "local", "architectures": ["x64", "arm64"]
            }))
            .unwrap(),
            dir: "whisper-cpp".into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        };
        let status = |dictation: bool| models::Status::Model {
            model: ModelInfo {
                id: "base".into(),
                name: "Base".into(),
                english_only: false,
                recommended: false,
                size_bytes: 0,
                installed: false,
                languages: Default::default(),
                streams: false,
            },
            state: ModelState::Downloading(Some(0.5)),
            refused: None,
            failed: None,
            dictation,
        };
        let own = model_view(&engine, &status(false));
        assert_eq!(own.subtitle, "Downloading…");
        assert_eq!(
            own.control,
            Control::Progress {
                fraction: 0.5,
                cancel: true
            }
        );
        let dictations = model_view(&engine, &status(true));
        assert_eq!(dictations.subtitle, "Downloading for Dictation…");
        assert_eq!(
            dictations.control,
            Control::Progress {
                fraction: 0.5,
                cancel: false
            }
        );
    }

    #[test]
    fn a_cloud_engine_without_its_key_is_set_up_on_its_page() {
        let engine = InstalledPlugin {
            manifest: serde_json::from_value(json!({
                "id": "com.typewhisper.groq", "name": "Groq",
                "version": "1.0.0", "protocolVersion": 1, "minHostVersion": "0.1.0",
                "executable": "bin/plugin", "categories": ["transcription"],
                "locality": "cloud", "architectures": ["x64", "arm64"]
            }))
            .unwrap(),
            dir: "groq".into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        };
        let status = models::Status::Model {
            model: ModelInfo {
                id: "whisper-large-v3-turbo".into(),
                name: "Whisper Large V3 Turbo".into(),
                english_only: false,
                recommended: false,
                size_bytes: 0,
                installed: true,
                languages: Default::default(),
                streams: false,
            },
            state: ModelState::NeedsKey,
            refused: None,
            failed: None,
            dictation: false,
        };
        // As Dictation says it.
        let view = model_view(&engine, &status);
        assert_eq!(view.subtitle, "An API key is required for transcription.");
        assert_eq!(view.control, Control::SetUp);
        assert_eq!(
            not_ready_text(&engine, &status),
            "An API key is required for transcription."
        );
    }

    #[test]
    fn a_server_profile_for_files_is_checked_when_it_loads() {
        let engine = |id: &str, locality: &str| InstalledPlugin {
            manifest: serde_json::from_value(json!({
                "id": id, "name": id,
                "version": "1.0.0", "protocolVersion": 1, "minHostVersion": "0.1.0",
                "executable": "bin/plugin", "categories": ["transcription"],
                "locality": locality, "architectures": ["x64", "arm64"]
            }))
            .unwrap(),
            dir: id.into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        };
        // Its answer is about Dictation's profile, so it stops nothing.
        let server = engine(tw_openai_compatible::PLUGIN_ID, "configurable");
        assert!(!lacks_setup(&server, false));
        assert!(!lacks_setup(&server, true));
        // A cloud engine without its key does not load.
        let groq = engine("com.typewhisper.groq", "cloud");
        assert!(lacks_setup(&groq, false));
        assert!(!lacks_setup(&groq, true));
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
