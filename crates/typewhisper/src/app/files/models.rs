//! The models of the engine chosen for files, and their downloads.
//!
//! An engine other than Dictation's does not run while files wait, so its
//! models are not known from Dictation. A plugin process of its own lists
//! them in the background and stops; another one downloads a model and
//! stops. Neither touches the engine of Dictation. A list is made again
//! when the plugin is updated or its settings change, as server profiles
//! bring the OpenAI-compatible engine's models.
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
    App, CallError, Plugin, Source, configure_plugin, is_server_engine, managed_models, models,
};
use crate::engine_setup::{ModelInfo, ModelState};

/// What a list of models was made with: the plugin, which an update
/// replaces, and its settings.
#[derive(Clone, Debug, PartialEq)]
struct Key {
    version: String,
    dir: PathBuf,
    values: String,
}

impl Key {
    fn of(app: &App, engine: &InstalledPlugin) -> Self {
        let values = app.settings.borrow().plugin_values(&engine.manifest.id);
        Self {
            version: engine.manifest.version.clone(),
            dir: engine.dir.clone(),
            values: Value::Object(values).to_string(),
        }
    }
}

enum ModelList {
    /// The plugin lists them now.
    Listing(Key),
    Listed(Key, Vec<ModelInfo>),
    Failed(Key, String),
}

impl ModelList {
    fn key(&self) -> &Key {
        match self {
            ModelList::Listing(key) | ModelList::Listed(key, _) | ModelList::Failed(key, _) => key,
        }
    }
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
            Some(ModelList::Listed(_, models)) => Some(models),
            _ => None,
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
    app.files
        .borrow_mut()
        .models
        .lists
        .insert(id.clone(), ModelList::Listing(key.clone()));
    glib::spawn_future_local(list(Rc::clone(app), engine.clone(), key));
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

async fn list(app: Rc<App>, engine: InstalledPlugin, key: Key) {
    let listed = list_models(&app, &engine).await;
    {
        let mut files = app.files.borrow_mut();
        let lists = &mut files.models.lists;
        // A newer list was asked for meanwhile.
        if lists.get(&engine.manifest.id).map(ModelList::key) != Some(&key) {
            return;
        }
        let listing = match listed {
            Ok(models) => ModelList::Listed(key, models),
            Err(error) => ModelList::Failed(key, error),
        };
        lists.insert(engine.manifest.id.clone(), listing);
    }
    super::refresh(&app);
}

async fn list_models(app: &App, engine: &InstalledPlugin) -> Result<Vec<ModelInfo>, String> {
    let (process, mut listed) = start(engine).await?;
    // Only the server profiles need the settings for the list; cloud
    // engines list their models without the key, which spares the keyring.
    if process.takes_settings() && is_server_engine(engine) {
        let plugin: Plugin = Arc::new(Mutex::new(process));
        let configured = configure_plugin(app, engine, Arc::clone(&plugin), None).await;
        stop(plugin);
        if let Some(models) = configured.map_err(error_text)?.models {
            listed = models;
        }
    } else {
        stop(Arc::new(Mutex::new(process)));
    }
    managed_models(app, engine, &mut listed)?;
    Ok(listed)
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
    let models = match files.models.lists.get(id) {
        None | Some(ModelList::Listing(_)) => return Status::Listing,
        Some(ModelList::Failed(_, error)) => return Status::Unlisted(error.clone()),
        Some(ModelList::Listed(_, models)) => models,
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
    let (state, dictation) = if let Some(progress) = files.models.downloading(id, &model.id) {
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
    if outcome.is_ok() && !cancelled {
        // The plugin says which models are on the disk now.
        list_again(&app, &engine);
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
