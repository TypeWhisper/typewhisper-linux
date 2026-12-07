//! The models of the engine chosen for files, and their downloads.
//!
//! An engine other than Dictation's does not run while files wait, so its
//! models are not known from Dictation. A plugin process of its own lists
//! them in the background and stops; another one downloads a model and
//! stops. Neither touches the engine of Dictation. A list is made again
//! when the plugin is updated or its settings or keys change, as server
//! profiles bring the OpenAI-compatible engine's models. A cloud engine
//! says then whether it has its API key, which it needs before files can go
//! to it, as for Dictation.
//!
//! Only one model of an engine downloads at a time, for files or for
//! Dictation, as a plugin may remove what another download of its models
//! left behind: whisper.cpp removes every partial model when a download
//! starts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gtk::{gio, glib};
use serde_json::{Value, json};
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_host::{InstalledPlugin, PluginProcess, Stopper};

use super::super::{
    App, CallError, Plugin, Source, configure_plugin, is_cloud, managed_models, models,
};
use crate::engine_setup::{ModelInfo, ModelState};

/// What a list of models was made with: the plugin, which an update
/// replaces, its settings, and the revision of its settings and keys, see
/// [`super::settings_changed`].
#[derive(Clone, Debug, PartialEq)]
struct Key {
    version: String,
    dir: PathBuf,
    values: String,
    revision: u64,
}

impl Key {
    fn of(app: &App, engine: &InstalledPlugin) -> Self {
        let values = app.settings.borrow().plugin_values(&engine.manifest.id);
        let revision = app.files.borrow().revision(&engine.manifest.id);
        Self {
            version: engine.manifest.version.clone(),
            dir: engine.dir.clone(),
            values: Value::Object(values).to_string(),
            revision,
        }
    }
}

enum ModelList {
    /// The plugin lists them now, in this attempt; another one may begin
    /// meanwhile, see [`Models::begin_listing`].
    Listing(Key, u64),
    Listed(Key, Listed),
    Failed(Key, String),
}

impl ModelList {
    fn key(&self) -> &Key {
        match self {
            ModelList::Listing(key, _) | ModelList::Listed(key, _) | ModelList::Failed(key, _) => {
                key
            }
        }
    }
}

/// An engine's models, as its plugin listed them.
struct Listed {
    models: Vec<ModelInfo>,
    /// A cloud engine without its API key.
    needs_key: bool,
}

/// A model that is downloaded for files.
struct Download {
    engine: String,
    model: String,
    /// The fraction received, or `None` while the archive is unpacked.
    progress: Option<f64>,
    /// Ends the plugin process, for Cancel, once it runs.
    stopper: Option<Stopper>,
    cancelled: bool,
}

#[derive(Default)]
pub(in crate::app) struct Models {
    lists: HashMap<String, ModelList>,
    /// Counts the lists begun, so that only the newest one counts.
    attempts: u64,
    download: Option<Download>,
    /// Why the last download failed: engine, model and the reason.
    failed: Option<(String, String, String)>,
}

/// What the page shows about the model files use with an engine of their
/// own.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// The plugin lists the engine's models.
    Listing,
    /// They could not be listed.
    Unlisted(String),
    /// The engine lists no model.
    NoModel,
    Model {
        model: ModelInfo,
        state: ModelState,
        /// Why the model cannot be downloaded now: the managed settings do
        /// not let it, or Dictation downloads another model of the engine.
        refused: Option<String>,
        /// Why its last download failed.
        failed: Option<String>,
        /// The download shown is Dictation's, which files cannot cancel.
        dictation: bool,
    },
}

impl Models {
    /// The engine's models as listed last.
    pub(in crate::app) fn of(&self, engine: &str) -> Option<&[ModelInfo]> {
        match self.lists.get(engine) {
            Some(ModelList::Listed(_, listed)) => Some(&listed.models),
            _ => None,
        }
    }

    /// Whether `engine` has a model for which `fits` holds, as listed last
    /// with `key`; `None` while its models are not listed, could not be, or
    /// were listed by a plugin or with settings that have changed since.
    fn has(&self, engine: &str, key: &Key, fits: impl Fn(&ModelInfo) -> bool) -> Option<bool> {
        match self.lists.get(engine)? {
            ModelList::Listed(listed_with, listed) if listed_with == key => {
                Some(listed.models.iter().any(fits))
            }
            _ => None,
        }
    }

    /// The models of `engine` as a plugin of its own listed them with
    /// `key`, elsewhere than here, unless a list begun here may know more,
    /// or one made here with the same key is there: that one also follows
    /// the downloads, and it may have been made after this one. True when
    /// they count.
    fn listed_elsewhere(&mut self, engine: &str, key: Key, models: Vec<ModelInfo>) -> bool {
        match self.lists.get(engine) {
            Some(ModelList::Listing(..)) => return false,
            Some(ModelList::Listed(listed_with, _)) if *listed_with == key => return false,
            _ => {}
        }
        let listed = Listed {
            models,
            needs_key: false,
        };
        self.lists
            .insert(engine.to_owned(), ModelList::Listed(key, listed));
        true
    }

    /// A list of the models of `engine` begins with `key`, in place of
    /// any other. Returns the attempt, for [`Models::finish_listing`].
    fn begin_listing(&mut self, engine: &str, key: Key) -> u64 {
        self.attempts += 1;
        self.lists
            .insert(engine.to_owned(), ModelList::Listing(key, self.attempts));
        self.attempts
    }

    /// The list of `attempt` is done. It counts only if no other one began
    /// since, which may see what this one missed, such as a model that was
    /// downloaded meanwhile. True when it counts.
    fn finish_listing(
        &mut self,
        engine: &str,
        attempt: u64,
        listed: Result<Listed, String>,
    ) -> bool {
        let key = match self.lists.get(engine) {
            Some(ModelList::Listing(key, current)) if *current == attempt => key.clone(),
            _ => return false,
        };
        let list = match listed {
            Ok(listed) => ModelList::Listed(key, listed),
            Err(error) => ModelList::Failed(key, error),
        };
        self.lists.insert(engine.to_owned(), list);
        true
    }

    /// `model` of `engine` was downloaded elsewhere. True when the list
    /// that runs must begin again, as it may have looked before.
    fn downloaded(&mut self, engine: &str, model: &str) -> bool {
        match self.lists.get_mut(engine) {
            Some(ModelList::Listed(_, listed)) => {
                for listed in listed.models.iter_mut().filter(|m| m.id == model) {
                    listed.installed = true;
                }
                false
            }
            Some(ModelList::Listing(..)) => true,
            _ => false,
        }
    }

    fn downloading(&self, engine: &str, model: &str) -> Option<Option<f64>> {
        self.download
            .as_ref()
            .filter(|d| d.engine == engine && d.model == model)
            .map(|d| d.progress)
    }

    /// Whether a model of the engine `engine` downloads for files now.
    fn downloads(&self, engine: &str) -> bool {
        self.download.as_ref().is_some_and(|d| d.engine == engine)
    }
}

/// How a download for files of a model of an engine stands beside
/// Dictation's download.
#[derive(Clone, Debug, PartialEq)]
enum Beside {
    /// Dictation downloads no model of the engine.
    Free,
    /// Dictation downloads this model; its state shows instead of a second
    /// download, which would write the same files.
    Same(ModelState),
    /// Dictation downloads another model of the engine; this one waits.
    Waits,
}

/// How a download of `model` of `engine` stands beside `dictation`, the
/// engine and the model Dictation downloads, and its state.
fn beside(
    dictation: Option<(&str, Option<&str>, &ModelState)>,
    engine: &str,
    model: &str,
) -> Beside {
    match dictation {
        Some((downloading, same, state)) if downloading == engine => {
            if same == Some(model) {
                Beside::Same(state.clone())
            } else {
                Beside::Waits
            }
        }
        _ => Beside::Free,
    }
}

/// The engine whose model Dictation downloads now, the model if it is the
/// one chosen there, and the download's state.
fn dictation_download(app: &App) -> Option<(String, Option<String>, ModelState)> {
    let setup = app.setup.borrow();
    let state = setup.state();
    if !matches!(state, ModelState::Downloading(_)) {
        return None;
    }
    // The download runs in the engine's plugin, which goes on running when
    // another engine is chosen meanwhile.
    let (engine, _) = setup.running()?;
    let model = setup
        .engine()
        .filter(|chosen| chosen.manifest.id == engine.manifest.id)
        .and(setup.current_model())
        .map(|model| model.id.clone());
    Some((engine.manifest.id.clone(), model, state.clone()))
}

/// How a download of `model` of `engine` for files stands beside
/// Dictation's download now.
fn beside_dictation(app: &App, engine: &str, model: &str) -> Beside {
    let dictation = dictation_download(app);
    beside(
        dictation
            .as_ref()
            .map(|(engine, model, state)| (engine.as_str(), model.as_deref(), state)),
        engine,
        model,
    )
}

/// Why Dictation cannot download a model of `engine` now: a model of it
/// downloads for files.
pub(in crate::app) fn download_refusal(app: &App, engine: &InstalledPlugin) -> Option<String> {
    let downloads = app.files.borrow().models.downloads(&engine.manifest.id);
    downloads.then(|| {
        tr_with(
            "File Transcription is downloading a {engine} model. Try again when it is done.",
            &[("engine", &engine.manifest.name)],
        )
    })
}

/// Lists the engine's models, unless the list is there and still holds.
pub(in crate::app) fn ensure_listed(app: &Rc<App>, engine: &InstalledPlugin) {
    let key = Key::of(app, engine);
    let id = &engine.manifest.id;
    if app
        .files
        .borrow()
        .models
        .lists
        .get(id)
        .is_some_and(|listing| *listing.key() == key)
    {
        return;
    }
    let attempt = app.files.borrow_mut().models.begin_listing(id, key);
    glib::spawn_future_local(list(Rc::clone(app), engine.clone(), attempt));
}

/// Lists the models again, as after a failure.
pub(in crate::app) fn list_again(app: &Rc<App>, engine: &InstalledPlugin) {
    app.files
        .borrow_mut()
        .models
        .lists
        .remove(&engine.manifest.id);
    ensure_listed(app, engine);
}

async fn list(app: Rc<App>, engine: InstalledPlugin, attempt: u64) {
    let listed = list_models(&app, &engine).await;
    let counts = app
        .files
        .borrow_mut()
        .models
        .finish_listing(&engine.manifest.id, attempt, listed);
    if counts {
        super::refresh(&app);
        // Appearance offers a local engine to preview with only once it has
        // a downloaded model.
        super::super::appearance::models_listed(&app);
    }
}

/// Whether `engine` has a model for which `fits` holds, as its plugin
/// listed them last, with the settings it has now, for files or for the
/// live preview; `None` while that is not known.
pub(in crate::app) fn has_model(
    app: &App,
    engine: &InstalledPlugin,
    fits: impl Fn(&ModelInfo) -> bool,
) -> Option<bool> {
    let key = Key::of(app, engine);
    app.files
        .borrow()
        .models
        .has(&engine.manifest.id, &key, fits)
}

/// The live preview started `engine` in a plugin of its own, which listed
/// `models` with the managed settings applied: the list keeps them, so
/// that a preview engine without a downloaded model does not start again
/// for each dictation.
pub(in crate::app) fn listed_for_preview(
    app: &App,
    engine: &InstalledPlugin,
    models: &[ModelInfo],
) {
    let key = Key::of(app, engine);
    let counts =
        app.files
            .borrow_mut()
            .models
            .listed_elsewhere(&engine.manifest.id, key, models.to_vec());
    if counts {
        super::refresh(app);
        super::super::appearance::models_listed(app);
    }
}

async fn list_models(app: &App, engine: &InstalledPlugin) -> Result<Listed, String> {
    let (process, mut models) = start(engine).await?;
    // The settings may bring the models, as the server profiles do, and
    // then they count, as when Dictation or the live preview starts the
    // engine. A cloud engine says whether it has its key, which only it
    // reads from the keyring.
    let mut needs_key = false;
    if process.takes_settings() {
        let plugin: Plugin = Arc::new(Mutex::new(process));
        let configured = configure_plugin(app, engine, Arc::clone(&plugin), None).await;
        stop(plugin);
        let configured = configured.map_err(error_text)?;
        needs_key = is_cloud(engine) && !configured.configured;
        if let Some(listed) = configured.models {
            models = listed;
        }
    } else {
        stop(Arc::new(Mutex::new(process)));
    }
    managed_models(app, engine, &mut models)?;
    Ok(Listed { models, needs_key })
}

/// The cloud engine `engine` said it has no API key, as it was removed
/// after its models were listed: the page asks for it until the key or the
/// engine's settings change.
pub(in crate::app) fn needs_key(app: &App, engine: &InstalledPlugin) {
    if !is_cloud(engine) {
        return;
    }
    let mut files = app.files.borrow_mut();
    if let Some(ModelList::Listed(_, listed)) = files.models.lists.get_mut(&engine.manifest.id) {
        listed.needs_key = true;
    }
}

/// Dictation downloaded `model` of `engine`: the files' list has it, also
/// once Dictation uses another engine, so that the page does not offer to
/// download it again.
pub(in crate::app) fn downloaded_for_dictation(
    app: &Rc<App>,
    engine: &InstalledPlugin,
    model: &str,
) {
    let again = app
        .files
        .borrow_mut()
        .models
        .downloaded(&engine.manifest.id, model);
    if again {
        list_again(app, engine);
    }
}

/// Starts the engine's plugin in the background, with the models it lists.
async fn start(engine: &InstalledPlugin) -> Result<(PluginProcess, Vec<ModelInfo>), String> {
    let engine = engine.clone();
    gio::spawn_blocking(move || {
        let data = tw_platform::plugin_data_dir(&engine.manifest.id).map_err(|e| e.to_string())?;
        let (process, info) =
            PluginProcess::start_in_background(&engine, &data, env!("CARGO_PKG_VERSION"))
                .map_err(|e| e.to_string())?;
        let listed = models(&info, process.spoken_languages()).unwrap_or_default();
        Ok((process, listed))
    })
    .await
    .unwrap_or_else(|_| Err(tr("The plugin host crashed.")))
}

/// Stopping waits for the process to exit, so it happens off the main
/// thread.
fn stop(plugin: Plugin) {
    drop(gio::spawn_blocking(move || drop(plugin)));
}

fn error_text(error: CallError) -> String {
    super::error_text(error)
}

/// What the page shows about `model` of `engine`, one of `models`.
pub(in crate::app) fn status(app: &App, engine: &InstalledPlugin, model: Option<usize>) -> Status {
    let files = app.files.borrow();
    let id = &engine.manifest.id;
    let (models, needs_key) = match files.models.lists.get(id) {
        None | Some(ModelList::Listing(..)) => return Status::Listing,
        Some(ModelList::Failed(_, error)) => return Status::Unlisted(error.clone()),
        Some(ModelList::Listed(_, listed)) => (&listed.models, listed.needs_key),
    };
    let Some(model) = model.and_then(|index| models.get(index)) else {
        return Status::NoModel;
    };
    let beside = beside_dictation(app, id, &model.id);
    // Dictation may have downloaded it since the list was made.
    let installed = model.installed || {
        let setup = app.setup.borrow();
        setup.engine().is_some_and(|e| e.manifest.id == *id)
            && setup
                .models()
                .iter()
                .any(|m| m.id == model.id && m.installed)
    };
    let (state, dictation) = if needs_key {
        (ModelState::NeedsKey, false)
    } else if let Some(progress) = files.models.downloading(id, &model.id) {
        (ModelState::Downloading(progress), false)
    } else if let Beside::Same(state) = &beside {
        (state.clone(), true)
    } else if installed {
        (ModelState::Ready, false)
    } else {
        (ModelState::NotDownloaded, false)
    };
    let not_downloaded = state == ModelState::NotDownloaded;
    let failed = files
        .models
        .failed
        .as_ref()
        .filter(|(e, m, _)| not_downloaded && e == id && *m == model.id)
        .map(|(_, _, error)| error.clone());
    let refused = app
        .restrictions()
        .model_downloads()
        .map(|r| r.text())
        .or_else(|| {
            (beside == Beside::Waits).then(|| {
                tr_with(
                    "Dictation is downloading a {engine} model. Download this one when it is done.",
                    &[("engine", &engine.manifest.name)],
                )
            })
        })
        .filter(|_| not_downloaded);
    Status::Model {
        model: model.clone(),
        state,
        refused,
        failed,
        dictation,
    }
}

/// Downloads `model` of `engine` for files, unless a download runs, here
/// or of the engine's models for Dictation.
pub(in crate::app) fn download(app: &Rc<App>, engine: &InstalledPlugin, model: &ModelInfo) {
    if app.restrictions().model_downloads().is_some()
        || beside_dictation(app, &engine.manifest.id, &model.id) != Beside::Free
    {
        return;
    }
    {
        let mut files = app.files.borrow_mut();
        if files.models.download.is_some() {
            return;
        }
        files.models.failed = None;
        files.models.download = Some(Download {
            engine: engine.manifest.id.clone(),
            model: model.id.clone(),
            progress: Some(0.0),
            stopper: None,
            cancelled: false,
        });
    }
    super::refresh(app);
    glib::spawn_future_local(run_download(Rc::clone(app), engine.clone(), model.clone()));
}

/// Cancel: ends the download's plugin process. The plugin starts again from
/// the beginning next time.
pub(in crate::app) fn cancel_download(app: &App) {
    let mut files = app.files.borrow_mut();
    if let Some(download) = files.models.download.as_mut() {
        download.cancelled = true;
        if let Some(stopper) = &download.stopper {
            stopper.stop();
        }
    }
}

async fn run_download(app: Rc<App>, engine: InstalledPlugin, model: ModelInfo) {
    let outcome = fetch(&app, &engine, &model).await;
    let cancelled = {
        let mut files = app.files.borrow_mut();
        let cancelled = files.models.download.take().is_some_and(|d| d.cancelled);
        if let Err(error) = &outcome
            && !cancelled
        {
            files.models.failed = Some((
                engine.manifest.id.clone(),
                model.id.clone(),
                tr_with("The download failed: {error}", &[("error", error)]),
            ));
        }
        cancelled
    };
    // The plugin says which models are on the disk now, also after a Cancel
    // that came as the download ended.
    list_again(&app, &engine);
    if outcome.is_ok() && !cancelled {
        // Dictation's list of the engine's models has it too, so it does
        // not download the model again.
        app.request(crate::engine_setup::Request::ModelDownloaded {
            engine: engine.manifest.id.clone(),
            model: model.id.clone(),
        });
        app.notice(&tr_with(
            "{model} is downloaded.",
            &[("model", &model.label())],
        ));
    }
    super::refresh(&app);
    super::watch::wake(&app);
}

async fn fetch(app: &Rc<App>, engine: &InstalledPlugin, model: &ModelInfo) -> Result<(), String> {
    let (process, _) = start(engine).await?;
    let attached = {
        let mut files = app.files.borrow_mut();
        match files.models.download.as_mut() {
            Some(download) if !download.cancelled => {
                download.stopper = Some(process.stopper());
                true
            }
            _ => false,
        }
    };
    let plugin: Plugin = Arc::new(Mutex::new(process));
    if !attached {
        stop(plugin);
        return Err(tr("Cancelled"));
    }
    let (progress, fractions) = async_channel::unbounded::<Option<f64>>();
    let source = Source::new(Some(engine), Some(model));
    let id = model.id.clone();
    let calling = Arc::clone(&plugin);
    let downloading = gio::spawn_blocking(move || -> Result<Value, CallError> {
        let mut process = calling.lock().map_err(|_| CallError::Lost)?;
        process
            .call(
                "models.download",
                json!({"modelId": id, "force": true}),
                &mut |method, params| {
                    if method != "models.progress" {
                        return;
                    }
                    let fraction = if params["unpacking"].as_bool() == Some(true) {
                        None
                    } else {
                        let received = params["receivedBytes"].as_f64().unwrap_or(0.0);
                        let total = params["totalBytes"].as_f64().unwrap_or(1.0).max(1.0);
                        Some((received / total).clamp(0.0, 1.0))
                    };
                    let _ = progress.try_send(fraction);
                },
            )
            .map_err(|e| CallError::from_plugin(e, &source))
    });
    let mut shown = None;
    while let Ok(fraction) = fractions.recv().await {
        // The page changes only when the whole percent does.
        let percent = fraction.map(crate::catalog::job::percent);
        if percent == shown {
            continue;
        }
        shown = percent;
        if let Some(download) = app.files.borrow_mut().models.download.as_mut() {
            download.progress = fraction;
        }
        super::refresh(app);
    }
    let done = downloading.await.unwrap_or(Err(CallError::Lost));
    stop(plugin);
    done.map(drop).map_err(error_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHISPER: &str = "com.typewhisper.whisper-cpp";

    fn key() -> Key {
        Key {
            version: "1.0.0".into(),
            dir: "whisper-cpp".into(),
            values: "{}".into(),
            revision: 0,
        }
    }

    fn listed(installed: bool) -> Listed {
        Listed {
            models: vec![ModelInfo {
                id: "base".into(),
                name: "Base".into(),
                english_only: false,
                recommended: false,
                size_bytes: 0,
                installed,
                languages: Default::default(),
                streams: false,
            }],
            needs_key: false,
        }
    }

    fn installed(models: &Models) -> Option<bool> {
        models.of(WHISPER).map(|models| models[0].installed)
    }

    #[test]
    fn only_the_newest_list_counts() {
        let mut models = Models::default();
        // A list begins while a download runs, and another once it is
        // done, with the same settings.
        let older = models.begin_listing(WHISPER, key());
        let newer = models.begin_listing(WHISPER, key());
        assert!(models.finish_listing(WHISPER, newer, Ok(listed(true))));
        // The older one ends last and does not take the newer one's place.
        assert!(!models.finish_listing(WHISPER, older, Ok(listed(false))));
        assert_eq!(installed(&models), Some(true));

        // Also not while a third one runs.
        let older = models.begin_listing(WHISPER, key());
        let newer = models.begin_listing(WHISPER, key());
        assert!(!models.finish_listing(WHISPER, older, Err("gone".into())));
        assert_eq!(installed(&models), None);
        assert!(models.finish_listing(WHISPER, newer, Ok(listed(false))));
        assert_eq!(installed(&models), Some(false));
    }

    #[test]
    fn a_list_from_other_settings_says_nothing_about_the_models() {
        let mut models = Models::default();
        let attempt = models.begin_listing(WHISPER, key());
        models.finish_listing(WHISPER, attempt, Ok(listed(false)));
        let installed = |model: &ModelInfo| model.installed;
        assert_eq!(models.has(WHISPER, &key(), installed), Some(false));
        // The plugin was updated, or its settings changed, since.
        let newer = Key {
            revision: 1,
            ..key()
        };
        assert_eq!(models.has(WHISPER, &newer, installed), None);
    }

    #[test]
    fn a_list_of_the_preview_does_not_replace_one_made_here() {
        let mut models = Models::default();
        // The preview's plugin listed its models before files listed them
        // and a model was downloaded; it is done only after that.
        let attempt = models.begin_listing(WHISPER, key());
        models.finish_listing(WHISPER, attempt, Ok(listed(true)));
        assert!(!models.listed_elsewhere(WHISPER, key(), listed(false).models));
        assert_eq!(installed(&models), Some(true));
        // With other settings, or where files have no list, it counts.
        let newer = Key {
            revision: 1,
            ..key()
        };
        assert!(models.listed_elsewhere(WHISPER, newer, listed(false).models));
        assert_eq!(installed(&models), Some(false));
    }

    #[test]
    fn a_model_dictation_downloaded_is_installed_for_files() {
        let mut models = Models::default();
        let attempt = models.begin_listing(WHISPER, key());
        models.finish_listing(WHISPER, attempt, Ok(listed(false)));
        assert!(!models.downloaded(WHISPER, "small"));
        assert_eq!(installed(&models), Some(false));
        assert!(!models.downloaded(WHISPER, "base"));
        assert_eq!(installed(&models), Some(true));
        // Another engine's list stays.
        assert!(!models.downloaded("com.typewhisper.parakeet", "base"));

        // A list that runs may have looked before the download: it begins
        // again.
        let mut models = Models::default();
        models.begin_listing(WHISPER, key());
        assert!(models.downloaded(WHISPER, "base"));
    }

    #[test]
    fn one_model_of_an_engine_downloads_at_a_time() {
        let downloading = ModelState::Downloading(Some(0.4));
        let dictation = Some((WHISPER, Some("base"), &downloading));
        // Dictation's progress shows for its model.
        assert_eq!(
            beside(dictation, WHISPER, "base"),
            Beside::Same(downloading.clone())
        );
        // Another model of the engine waits, also when Dictation chose
        // another engine meanwhile.
        assert_eq!(beside(dictation, WHISPER, "small"), Beside::Waits);
        assert_eq!(
            beside(Some((WHISPER, None, &downloading)), WHISPER, "base"),
            Beside::Waits
        );
        // Other engines, and no download, do not wait.
        assert_eq!(
            beside(dictation, "com.typewhisper.parakeet", "base"),
            Beside::Free
        );
        assert_eq!(beside(None, WHISPER, "base"), Beside::Free);

        // A download for files holds back Dictation's of the same engine.
        let mut models = Models::default();
        assert!(!models.downloads(WHISPER));
        models.download = Some(Download {
            engine: WHISPER.to_owned(),
            model: "small".to_owned(),
            progress: Some(0.1),
            stopper: None,
            cancelled: false,
        });
        assert!(models.downloads(WHISPER));
        assert!(!models.downloads("com.typewhisper.parakeet"));
    }
}
