//! The setup of the transcription engine as one flow: finding the engines,
//! starting the chosen one's plugin, giving it its settings, and loading or
//! downloading its model.
//!
//! The window and the dictation only send requests. [`EngineSetup`] keeps what
//! was asked for and what the plugin has, and picks the one step that brings
//! the two together; the app carries the step out and reports its outcome.
//! Only one step runs at a time, so an outcome always belongs to the engine and
//! model it was asked for, and requests that come in meanwhile only change what
//! is asked for: of quick choices, the last one counts. No step starts while a
//! dictation runs; what was asked for meanwhile follows when it ends.
//!
//! The state machine knows nothing of GTK or of plugin processes, so the tests
//! replay the flows with numbers for plugins.

use serde_json::Value;
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_host::InstalledPlugin;
use tw_plugin_protocol::SpokenLanguages;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum ModelState {
    /// The plugin has not answered yet.
    #[default]
    Searching,
    /// The plugin is missing or did not start.
    Unavailable(String),
    NotDownloaded,
    /// The fraction received, or `None` while the archive is unpacked.
    Downloading(Option<f64>),
    Loading,
    Ready,
    /// A cloud engine has no API key yet.
    NeedsKey,
    /// Downloading or loading failed; the download can be repeated.
    Failed(String),
    /// The plugin process died while setting up the model. The button starts a
    /// new one; there is no automatic restart, so a model that crashes the
    /// plugin on every load cannot cause a loop.
    Lost,
}

impl ModelState {
    /// Nothing is under way; the state waits for the user or a dictation.
    fn is_settled(&self) -> bool {
        !matches!(
            self,
            ModelState::Searching | ModelState::Downloading(_) | ModelState::Loading
        )
    }
}

/// A model as the plugin lists it in `initialize`.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    /// Knows only English, like Whisper's `.en` models.
    pub english_only: bool,
    pub recommended: bool,
    pub size_bytes: u64,
    pub installed: bool,
    /// What the model does with spoken languages: those of its plugin,
    /// `plugin`, unless it lists its own.
    pub languages: SpokenLanguages,
}

impl ModelInfo {
    /// A model in the list of a plugin that does `plugin` with spoken languages.
    pub fn from_json(value: &Value, plugin: &SpokenLanguages) -> Option<Self> {
        Some(Self {
            id: value["id"].as_str()?.to_owned(),
            name: value["name"].as_str()?.to_owned(),
            english_only: value["englishOnly"].as_bool().unwrap_or(false),
            recommended: value["recommended"].as_bool().unwrap_or(false),
            size_bytes: value["sizeBytes"].as_u64().unwrap_or(0),
            installed: value["installed"].as_bool().unwrap_or(false),
            languages: plugin.for_model(value),
        })
    }

    /// The name shown in the window.
    pub fn label(&self) -> String {
        if self.english_only {
            tr_with("{model} (English)", &[("model", &self.name)])
        } else {
            self.name.clone()
        }
    }
}

/// The model to use: the saved one if the engine has it, else the recommended
/// one if it is downloaded, else any downloaded one, else the recommended one.
pub fn pick_model(models: &[ModelInfo], saved: Option<&str>) -> Option<usize> {
    let find = |wanted: &dyn Fn(&ModelInfo) -> bool| models.iter().position(wanted);
    find(&|m| Some(m.id.as_str()) == saved)
        .or_else(|| find(&|m| m.recommended && m.installed))
        .or_else(|| find(&|m| m.installed))
        .or_else(|| find(&|m| m.recommended))
        .or_else(|| (!models.is_empty()).then_some(0))
}

#[derive(Debug, PartialEq)]
pub enum CallError {
    /// The plugin or the recording reported an error; the process is fine.
    Failed(String),
    /// A cloud engine has no API key.
    NeedsKey,
    /// The plugin process died, stopped answering, panicked a worker or no
    /// longer answers in order.
    Lost,
}

/// What the button of the model row does. It shows only in some states.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModelAction {
    Download,
    /// A cloud engine has nothing to download; its setup is repeated.
    TryAgain,
    /// Starts a new plugin process after one died.
    Restart,
}

/// What the window and the dictation ask of the setup.
#[derive(Debug)]
pub enum Request {
    FindEngines,
    /// Starts the chosen engine, once the desktop portals have answered.
    Start,
    /// The engine with this ID.
    ChooseEngine(String),
    /// A model of those an engine lists. [`EngineSetup::choose_model`] makes it.
    ChooseModel {
        engine: String,
        model: String,
    },
    /// The model row's button, with the action it offered and the engine and
    /// model it was about when it was pressed. [`EngineSetup::press_button`]
    /// makes it.
    ModelButton {
        action: ModelAction,
        engine: String,
        model: Option<String>,
    },
    /// Saves the API key of the engine with this ID, or removes it with `None`.
    SaveKey {
        engine: String,
        key: Option<String>,
    },
    /// The settings of the engine with this ID changed, such as the server
    /// profiles.
    SettingsChanged(String),
    /// The dictation that [`EngineSetup::begin_dictation`] counted is over.
    DictationEnded(Ending),
    /// The plugin with this [`EngineSetup::plugin_id`] died outside a
    /// dictation, such as in the transcription of one that was cancelled.
    PluginLost(u64),
}

/// How a dictation ended, as far as the engine is concerned.
#[derive(Debug)]
pub enum Ending {
    /// With text, with an error that leaves the engine as it is, or
    /// cancelled. A cancelled transcription may still run in the plugin;
    /// the next call waits for it.
    Done,
    /// The engine had no API key.
    NeedsKey,
    /// The plugin process died; a new one starts.
    Lost,
}

pub enum Input<P> {
    Request(Request),
    /// Download progress of the step with this generation: the fraction
    /// received, or `None` while the archive is unpacked.
    Progress(u64, Option<f64>),
    /// The outcome of the step with this generation.
    Done(u64, Outcome<P>),
}

/// One step for the app to carry out. Its outcome comes back as
/// [`Input::Done`] with the step's generation.
#[derive(Debug)]
pub enum Step<P> {
    FindEngines,
    /// Starts the engine's plugin.
    Start(InstalledPlugin),
    /// Reads the engine's secrets and gives the plugin its settings. `model`
    /// is the one chosen, which names a server in errors.
    Configure {
        engine: InstalledPlugin,
        plugin: P,
        model: Option<ModelInfo>,
    },
    Load {
        engine: InstalledPlugin,
        plugin: P,
        model: ModelInfo,
    },
    Download {
        engine: InstalledPlugin,
        plugin: P,
        model: ModelInfo,
    },
    /// Saves an API key in the keyring, or removes it with `None`.
    SaveKey {
        engine: String,
        key: Option<String>,
    },
}

#[derive(Debug)]
pub enum Outcome<P> {
    /// The engines, or why there are none.
    Found(Result<Found, String>),
    Started(Result<Started<P>, String>),
    Configured(Result<Configured, CallError>),
    Loaded(Result<(), CallError>),
    Downloaded(Result<(), CallError>),
    /// The text of a failure.
    KeySaved(Result<(), String>),
}

#[derive(Debug)]
pub struct Found {
    /// The default engine first.
    pub engines: Vec<InstalledPlugin>,
    /// The ID of the engine chosen last time.
    pub saved: Option<String>,
}

#[derive(Debug)]
pub struct Started<P> {
    pub plugin: P,
    /// The models, as the plugin listed them in `initialize`.
    pub models: Vec<ModelInfo>,
    pub takes_settings: bool,
    /// The model chosen last time.
    pub saved_model: Option<String>,
}

#[derive(Debug)]
pub struct Configured {
    /// The plugin has what it needs, such as an API key.
    pub configured: bool,
    /// The models, when the settings bring them, as server profiles do.
    pub models: Option<Vec<ModelInfo>>,
    /// The model saved as chosen, read once the plugin has answered, so that
    /// a choice made meanwhile counts.
    pub saved_model: Option<String>,
}

/// What the app does after a request or an outcome.
#[derive(Debug)]
pub enum Effect<P> {
    /// Carry out the step and report its outcome with the generation.
    Run(u64, Step<P>),
    /// Stops a plugin process. Stopping waits for the process to exit, so it
    /// happens off the main thread.
    Stop(P),
    /// The engines are known.
    EnginesFound,
    /// The lists of engines or models, or the choice in them, changed.
    Pickers,
    /// The engine's plugin starts. A cloud engine reads its key from the
    /// keyring as it starts, so its page does not read the key again.
    EngineStarting(InstalledPlugin),
    /// The user chose this engine; it is saved for the next start.
    SaveEngine(String),
    /// The user chose this model. A cloud engine, `plugin_engine`, also keeps
    /// it in its own settings, as its macOS plugin does.
    SaveModel {
        model: String,
        plugin_engine: Option<InstalledPlugin>,
    },
    /// The key of the engine with this ID went into the keyring, or out of it
    /// with `None`.
    KeySaved { engine: String, key: Option<String> },
    /// Why a key could not be saved.
    KeyFailed(String),
}

/// The plugin that runs, and what it has.
struct Plugin<P> {
    /// Tells this process apart from earlier ones of the same engine.
    id: u64,
    /// An index into `engines`.
    engine: usize,
    handle: P,
    takes_settings: bool,
    /// The settings revision the plugin has; `None` before its first settings.
    configured: Option<u64>,
    /// The model it has loaded.
    loaded: Option<String>,
}

/// How often the user has asked for something, when a step started.
#[derive(Clone, Debug, Default, PartialEq)]
struct Want {
    /// Any choice, setting, saved key or press of the model button.
    asked: u64,
    /// Requests that may start a plugin again: another engine, the model
    /// button and a saved key.
    restarts: u64,
}

/// A failure that waits for the user. It holds until the user asks for
/// something new, so the same failing step is not repeated on its own.
struct Halt {
    state: ModelState,
    want: Want,
    /// The plugin died or did not start. Only a request that may start it
    /// again ends the halt, so a model that crashes the plugin on every load
    /// cannot cause a loop.
    no_plugin: bool,
}

impl Halt {
    fn holds(&self, want: &Want) -> bool {
        if self.no_plugin {
            self.want.restarts == want.restarts
        } else {
            self.want == *want
        }
    }
}

struct Running {
    generation: u64,
    kind: Kind,
    /// What was asked for when the step started; a failure holds only while
    /// nothing new is asked for.
    want: Want,
}

enum Kind {
    Find,
    /// The engine, an index into `engines`.
    Start(usize),
    /// The settings revision the plugin gets.
    Configure(u64),
    Load(String),
    Download(String),
    /// The engine's ID and the key.
    SaveKey(String, Option<String>),
}

pub struct EngineSetup<P> {
    /// The transcription plugins, the default engine first.
    engines: Vec<InstalledPlugin>,
    find_asked: bool,
    /// The engines have been looked for.
    searched: bool,
    /// The app is ready for a plugin.
    started: bool,
    /// The chosen engine, an index into `engines`.
    engine: Option<usize>,
    plugin: Option<Plugin<P>>,
    /// The models of the plugin that runs or ran last, as it listed them.
    models: Vec<ModelInfo>,
    /// The engine that listed `models`, an index into `engines`.
    models_engine: Option<usize>,
    /// The chosen model, an index into `models`.
    model_index: Option<usize>,
    /// The engine that ran last takes settings, such as an API key.
    takes_settings: bool,
    model: ModelState,
    /// Counts changes of the settings of the chosen engine or of the running
    /// plugin's engine. The plugin gets its settings again until it has the
    /// latest.
    revision: u64,
    want: Want,
    /// The model to download, as the button asked.
    download: Option<String>,
    /// Keys to save, one for each engine, in the order asked.
    keys: Vec<(String, Option<String>)>,
    halt: Option<Halt>,
    step: Option<Running>,
    generation: u64,
    /// The ID of the last plugin process that started.
    plugin_ids: u64,
    /// What was asked for when the dictation that runs began. Only one runs:
    /// the next one waits until the end of the last one has come through, so
    /// that a plugin that died in it is replaced first.
    dictation: Option<Want>,
}

impl<P: Clone> Default for EngineSetup<P> {
    fn default() -> Self {
        Self {
            engines: Vec::new(),
            find_asked: false,
            searched: false,
            started: false,
            engine: None,
            plugin: None,
            models: Vec::new(),
            models_engine: None,
            model_index: None,
            takes_settings: false,
            model: ModelState::Searching,
            revision: 0,
            want: Want::default(),
            download: None,
            keys: Vec::new(),
            halt: None,
            step: None,
            generation: 0,
            plugin_ids: 0,
            dictation: None,
        }
    }
}

impl<P: Clone> EngineSetup<P> {
    pub fn engines(&self) -> &[InstalledPlugin] {
        &self.engines
    }

    /// The chosen engine.
    pub fn engine(&self) -> Option<&InstalledPlugin> {
        self.engine.and_then(|i| self.engines.get(i))
    }

    pub fn engine_index(&self) -> Option<usize> {
        self.engine
    }

    pub fn models(&self) -> &[ModelInfo] {
        &self.models
    }

    pub fn model_index(&self) -> Option<usize> {
        self.model_index
    }

    /// The chosen model.
    pub fn current_model(&self) -> Option<&ModelInfo> {
        self.model_index.and_then(|i| self.models.get(i))
    }

    pub fn state(&self) -> &ModelState {
        &self.model
    }

    /// The plugin that runs.
    pub fn plugin(&self) -> Option<&P> {
        self.plugin.as_ref().map(|p| &p.handle)
    }

    /// The ID of the plugin that runs, for [`Request::PluginLost`].
    pub fn plugin_id(&self) -> Option<u64> {
        self.plugin.as_ref().map(|p| p.id)
    }

    /// What the model row's button offers, if it shows.
    pub fn button(&self) -> Option<ModelAction> {
        match self.model {
            ModelState::Lost => Some(ModelAction::Restart),
            ModelState::NotDownloaded | ModelState::Failed(_) if self.takes_settings => {
                Some(ModelAction::TryAgain)
            }
            ModelState::NotDownloaded | ModelState::Failed(_) => Some(ModelAction::Download),
            _ => None,
        }
    }

    /// The request for the model at `index` of the list the window shows. It
    /// names the engine of that list, so that it cannot reach another engine.
    pub fn choose_model(&self, index: usize) -> Option<Request> {
        let engine = self.models_engine.and_then(|i| self.engines.get(i))?;
        Some(Request::ChooseModel {
            engine: engine.manifest.id.clone(),
            model: self.models.get(index)?.id.clone(),
        })
    }

    /// The request for a press of the model row's button, about the engine
    /// and model it shows now.
    pub fn press_button(&self) -> Option<Request> {
        Some(Request::ModelButton {
            action: self.button()?,
            engine: self.engine_id()?.to_owned(),
            model: self.current_model().map(|m| m.id.clone()),
        })
    }

    /// Nothing runs or waits, so the window can take another engine, model or
    /// key.
    pub fn settled(&self) -> bool {
        self.step.is_none()
            && self.dictation.is_none()
            && self.keys.is_empty()
            && self.model.is_settled()
    }

    /// The plugin that runs is the chosen engine's, has its latest settings
    /// and has the chosen model loaded.
    fn choice_ready(&self) -> bool {
        let Some(plugin) = &self.plugin else {
            return false;
        };
        Some(plugin.engine) == self.engine
            && (!plugin.takes_settings || plugin.configured == Some(self.revision))
            && plugin.loaded.is_some()
            && plugin.loaded.as_deref() == self.current_model().map(|m| m.id.as_str())
    }

    /// A dictation can use the plugin: it is ready with the chosen engine and
    /// model, no step uses it and no other dictation runs. Saving a key leaves
    /// the plugin alone.
    pub fn can_dictate(&self) -> bool {
        self.model == ModelState::Ready
            && self.dictation.is_none()
            && self.choice_ready()
            && self
                .step
                .as_ref()
                .is_none_or(|s| matches!(s.kind, Kind::SaveKey(..)))
    }

    /// A dictation runs, or its end has not come through yet.
    pub fn dictating(&self) -> bool {
        self.dictation.is_some()
    }

    /// Counts a dictation that starts, after [`Self::can_dictate`] allowed
    /// it; no step starts until it has ended with [`Request::DictationEnded`].
    pub fn begin_dictation(&mut self) {
        self.dictation = Some(self.want.clone());
    }

    /// Applies a request or an outcome and returns what the app does next,
    /// at most one new step among it.
    pub fn handle(&mut self, input: Input<P>) -> Vec<Effect<P>> {
        let mut effects = Vec::new();
        match input {
            Input::Request(request) => self.request(request, &mut effects),
            Input::Progress(generation, progress) => {
                let downloading = self.step.as_ref().is_some_and(|s| {
                    s.generation == generation && matches!(s.kind, Kind::Download(_))
                });
                if downloading {
                    self.model = ModelState::Downloading(progress);
                }
            }
            Input::Done(generation, outcome) => self.done(generation, outcome, &mut effects),
        }
        self.advance(&mut effects);
        // A choice that waits for a step or a dictation is not ready yet, and
        // the window must not show the last one as ready for it.
        if self.model == ModelState::Ready && !self.choice_ready() {
            let same_engine = self
                .plugin
                .as_ref()
                .is_some_and(|p| Some(p.engine) == self.engine);
            self.model = if same_engine {
                ModelState::Loading
            } else {
                ModelState::Searching
            };
        }
        effects
    }

    fn engine_id(&self) -> Option<&str> {
        self.engine().map(|e| e.manifest.id.as_str())
    }

    fn request(&mut self, request: Request, effects: &mut Vec<Effect<P>>) {
        match request {
            Request::FindEngines => self.find_asked = true,
            Request::Start => self.started = true,
            Request::ChooseEngine(id) => {
                let Some(index) = self.engines.iter().position(|e| e.manifest.id == id) else {
                    // The picker shows something the setup does not know.
                    return effects.push(Effect::Pickers);
                };
                if self.engine != Some(index) {
                    self.engine = Some(index);
                    self.want.asked += 1;
                    self.want.restarts += 1;
                    effects.push(Effect::SaveEngine(id));
                }
            }
            Request::ChooseModel { engine, model: id } => {
                // A choice from the list of an engine that is no longer the
                // chosen one would land in the wrong engine's settings.
                let current_list =
                    self.models_engine == self.engine && self.engine_id() == Some(engine.as_str());
                let index = self.models.iter().position(|m| m.id == id);
                let Some(index) = index.filter(|_| current_list) else {
                    return effects.push(Effect::Pickers);
                };
                if self.model_index != Some(index) {
                    self.model_index = Some(index);
                    self.want.asked += 1;
                    let plugin_engine = self.engine().filter(|_| self.takes_settings).cloned();
                    effects.push(Effect::SaveModel {
                        model: id,
                        plugin_engine,
                    });
                }
            }
            Request::ModelButton {
                action,
                engine,
                model,
            } => {
                // The state, the engine or the model changed since the button
                // was pressed.
                let unchanged = self.button() == Some(action)
                    && self.engine_id() == Some(engine.as_str())
                    && self.current_model().map(|m| &m.id) == model.as_ref();
                if !unchanged {
                    return;
                }
                self.want.asked += 1;
                self.want.restarts += 1;
                let model = self.current_model().cloned();
                match action {
                    ModelAction::Restart => {}
                    ModelAction::Download => self.download = model.map(|m| m.id),
                    ModelAction::TryAgain => {
                        // A cloud engine fails mostly at its settings, for
                        // example when the keyring stayed locked, so trying
                        // again starts there.
                        self.revision += 1;
                        self.download = model.filter(|m| !m.installed).map(|m| m.id);
                    }
                }
            }
            Request::SaveKey { engine, key } => {
                self.keys.retain(|(e, _)| *e != engine);
                self.keys.push((engine, key));
            }
            Request::SettingsChanged(engine) => self.settings_changed(&engine, false),
            Request::DictationEnded(ending) => {
                let Some(want) = self.dictation.take() else {
                    return;
                };
                match ending {
                    Ending::Done => {}
                    // Held only until the user asks for something new, which
                    // may have happened during the dictation.
                    Ending::NeedsKey => {
                        self.halt = Some(Halt {
                            state: ModelState::NeedsKey,
                            want,
                            no_plugin: false,
                        });
                    }
                    // The process is gone or in an unknown state. A new one
                    // starts and loads the model again.
                    Ending::Lost => {
                        self.stop_plugin(effects);
                        self.halt = None;
                        self.model = ModelState::Searching;
                    }
                }
            }
            Request::PluginLost(id) => {
                // A dictation or step that uses the plugin finds out itself
                // and reports it, and a later process is not affected.
                let ours = self.plugin.as_ref().is_some_and(|p| p.id == id);
                if ours && self.dictation.is_none() && self.step.is_none() {
                    self.stop_plugin(effects);
                    self.halt = None;
                    self.model = ModelState::Searching;
                }
            }
        }
    }

    fn done(&mut self, generation: u64, outcome: Outcome<P>, effects: &mut Vec<Effect<P>>) {
        let Some(step) = self.step.take_if(|s| s.generation == generation) else {
            // Not the outcome of the step that runs. The app runs one step at
            // a time, so this does not happen, but a plugin in it must stop.
            if let Outcome::Started(Ok(started)) = outcome {
                effects.push(Effect::Stop(started.plugin));
            }
            return;
        };
        match (step.kind, outcome) {
            (Kind::Find, Outcome::Found(found)) => {
                self.searched = true;
                match found {
                    Ok(found) => {
                        // A saved engine that is no longer installed leaves the
                        // choice saved, in case it comes back, and dictation
                        // uses the default engine meanwhile.
                        let saved = found
                            .saved
                            .and_then(|id| found.engines.iter().position(|e| e.manifest.id == id));
                        self.engine = saved.or((!found.engines.is_empty()).then_some(0));
                        self.engines = found.engines;
                        effects.push(Effect::EnginesFound);
                        effects.push(Effect::Pickers);
                    }
                    Err(error) => self.model = ModelState::Unavailable(error),
                }
            }
            (Kind::Start(engine), Outcome::Started(started)) => match started {
                Ok(started) => {
                    self.plugin_ids += 1;
                    self.plugin = Some(Plugin {
                        id: self.plugin_ids,
                        engine,
                        handle: started.plugin,
                        takes_settings: started.takes_settings,
                        configured: None,
                        loaded: None,
                    });
                    self.takes_settings = started.takes_settings;
                    self.model_index = pick_model(&started.models, started.saved_model.as_deref());
                    self.models = started.models;
                    self.models_engine = Some(engine);
                    effects.push(Effect::Pickers);
                }
                Err(error) => {
                    self.halt = Some(Halt {
                        state: ModelState::Unavailable(error),
                        want: step.want,
                        no_plugin: true,
                    });
                }
            },
            (Kind::Configure(revision), Outcome::Configured(configured)) => match configured {
                Ok(answer) => {
                    if let Some(plugin) = self.plugin.as_mut() {
                        plugin.configured = Some(revision);
                        // The model is loaded again with the new settings.
                        plugin.loaded = None;
                    }
                    if let Some(models) = answer.models {
                        self.model_index = pick_model(&models, answer.saved_model.as_deref());
                        self.models = models;
                        effects.push(Effect::Pickers);
                    }
                    if !answer.configured {
                        self.halt = Some(Halt {
                            state: ModelState::NeedsKey,
                            want: step.want,
                            no_plugin: false,
                        });
                    }
                }
                Err(error) => self.fail(error, step.want, effects),
            },
            (Kind::Load(id), Outcome::Loaded(loaded)) => match loaded {
                Ok(()) => {
                    if let Some(plugin) = self.plugin.as_mut() {
                        plugin.loaded = Some(id);
                    }
                }
                Err(error) => self.fail(error, step.want, effects),
            },
            (Kind::Download(id), Outcome::Downloaded(downloaded)) => match downloaded {
                Ok(()) => {
                    if let Some(model) = self.models.iter_mut().find(|m| m.id == id) {
                        model.installed = true;
                    }
                }
                Err(error) => self.fail(error, step.want, effects),
            },
            (Kind::SaveKey(engine, key), Outcome::KeySaved(saved)) => match saved {
                Ok(()) => {
                    // The key belongs to the engine it was entered for; only
                    // that engine's plugin hears of it.
                    self.settings_changed(&engine, true);
                    effects.push(Effect::KeySaved { engine, key });
                }
                Err(error) => effects.push(Effect::KeyFailed(error)),
            },
            // The outcome of another kind of step; this does not happen.
            (_, Outcome::Started(Ok(started))) => effects.push(Effect::Stop(started.plugin)),
            _ => {}
        }
    }

    /// The settings of the engine with this ID changed, or its key. The plugin
    /// that runs gets them again if it is that engine's, even while another
    /// engine is chosen, as the choice may come back to it before the plugin
    /// stops. Only a change of the chosen engine counts as asked for, and with
    /// `restarts` it also starts a plugin that died or did not start.
    fn settings_changed(&mut self, engine: &str, restarts: bool) {
        let chosen = self.engine_id() == Some(engine);
        let running = self
            .plugin
            .as_ref()
            .and_then(|p| self.engines.get(p.engine))
            .is_some_and(|e| e.manifest.id == engine);
        if chosen || running {
            self.revision += 1;
        }
        if chosen {
            self.want.asked += 1;
            if restarts {
                self.want.restarts += 1;
            }
        }
    }

    /// Holds the setup at a failed step until the user asks for something new.
    fn fail(&mut self, error: CallError, want: Want, effects: &mut Vec<Effect<P>>) {
        let (state, no_plugin) = match error {
            CallError::Failed(error) => (ModelState::Failed(error), false),
            CallError::NeedsKey => (ModelState::NeedsKey, false),
            CallError::Lost => {
                self.stop_plugin(effects);
                (ModelState::Lost, true)
            }
        };
        self.halt = Some(Halt {
            state,
            want,
            no_plugin,
        });
    }

    fn stop_plugin(&mut self, effects: &mut Vec<Effect<P>>) {
        if let Some(plugin) = self.plugin.take() {
            effects.push(Effect::Stop(plugin.handle));
        }
    }

    fn run(&mut self, kind: Kind, step: Step<P>, effects: &mut Vec<Effect<P>>) {
        self.generation += 1;
        self.step = Some(Running {
            generation: self.generation,
            kind,
            want: self.want.clone(),
        });
        effects.push(Effect::Run(self.generation, step));
    }

    /// Starts the next step, if one is due, and sets the state the window
    /// shows. Keys come first, as they belong to an engine and not to the
    /// plugin that runs; then the chosen engine's plugin, its settings and its
    /// model, in that order.
    fn advance(&mut self, effects: &mut Vec<Effect<P>>) {
        if self.step.is_some() || self.dictation.is_some() {
            return;
        }
        if self.find_asked && !self.searched {
            self.find_asked = false;
            return self.run(Kind::Find, Step::FindEngines, effects);
        }
        if !self.keys.is_empty() {
            let (engine, key) = self.keys.remove(0);
            let step = Step::SaveKey {
                engine: engine.clone(),
                key: key.clone(),
            };
            return self.run(Kind::SaveKey(engine, key), step, effects);
        }
        if !self.started {
            return;
        }
        let Some(index) = self.engine else {
            return;
        };
        if self.plugin.as_ref().is_some_and(|p| p.engine != index) {
            self.stop_plugin(effects);
            self.models.clear();
            self.models_engine = None;
            self.model_index = None;
            effects.push(Effect::Pickers);
        }
        if let Some(halt) = &self.halt {
            if halt.holds(&self.want) {
                self.model = halt.state.clone();
                return;
            }
            self.halt = None;
        }
        let engine = self.engines[index].clone();
        if self.plugin.is_none() {
            return self.start(index, engine, effects);
        }
        let model = self.current_model().cloned();
        let revision = self.revision;
        let Some(plugin) = self.plugin.as_mut() else {
            return;
        };
        let handle = plugin.handle.clone();
        if plugin.takes_settings && plugin.configured != Some(revision) {
            // Which model the plugin has is open until it loads one with the
            // new settings.
            plugin.loaded = None;
            // The first settings after a start are part of starting.
            if self.model != ModelState::Searching {
                self.model = ModelState::Loading;
            }
            let step = Step::Configure {
                engine,
                plugin: handle,
                model,
            };
            return self.run(Kind::Configure(revision), step, effects);
        }
        let Some(model) = model else {
            self.model = ModelState::Unavailable(tr("No model loaded"));
            return;
        };
        if self.download.take().as_ref() == Some(&model.id) {
            // The download replaces the files of a model that may be loaded.
            plugin.loaded = None;
            self.model = ModelState::Downloading(Some(0.0));
            let kind = Kind::Download(model.id.clone());
            let step = Step::Download {
                engine,
                plugin: handle,
                model,
            };
            return self.run(kind, step, effects);
        }
        if !model.installed {
            self.model = ModelState::NotDownloaded;
            return;
        }
        if plugin.loaded.as_ref() != Some(&model.id) {
            // A load that fails may leave the plugin without any model.
            plugin.loaded = None;
            self.model = ModelState::Loading;
            let kind = Kind::Load(model.id.clone());
            let step = Step::Load {
                engine,
                plugin: handle,
                model,
            };
            return self.run(kind, step, effects);
        }
        self.model = ModelState::Ready;
    }

    fn start(&mut self, index: usize, engine: InstalledPlugin, effects: &mut Vec<Effect<P>>) {
        self.models.clear();
        self.models_engine = None;
        self.model_index = None;
        self.download = None;
        self.model = ModelState::Searching;
        effects.push(Effect::Pickers);
        effects.push(Effect::EngineStarting(engine.clone()));
        self.run(Kind::Start(index), Step::Start(engine), effects);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PARAKEET: &str = "com.typewhisper.parakeet";
    const WHISPER: &str = "com.typewhisper.whisper-cpp";
    const GROQ: &str = "com.typewhisper.groq";
    const SERVER: &str = "com.typewhisper.openai-compatible";

    fn plugin(id: &str, locality: &str) -> InstalledPlugin {
        let manifest = json!({
            "id": id, "name": id, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin",
            "categories": ["transcription"], "locality": locality,
            "architectures": ["x64", "arm64"]
        });
        InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: id.into(),
            is_system: false,
        }
    }

    fn model(id: &str, installed: bool) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            name: id.into(),
            english_only: false,
            recommended: false,
            size_bytes: 1,
            installed,
            languages: SpokenLanguages::default(),
        }
    }

    fn step_name(step: &Step<u32>) -> String {
        match step {
            Step::FindEngines => "find".into(),
            Step::Start(engine) => format!("start {}", engine.manifest.id),
            Step::Configure { engine, plugin, .. } => {
                format!("configure {} in {plugin}", engine.manifest.id)
            }
            Step::Load { plugin, model, .. } => format!("load {} in {plugin}", model.id),
            Step::Download { plugin, model, .. } => {
                format!("download {} in {plugin}", model.id)
            }
            Step::SaveKey { engine, key } => format!("save {key:?} for {engine}"),
        }
    }

    /// Drives the machine as the app does, with numbers for plugins, and
    /// checks that at most one step runs at a time.
    struct Test {
        setup: EngineSetup<u32>,
        running: Option<u64>,
        plugins: u32,
        /// The model saved as chosen, as the app's settings keep it.
        saved_model: Option<String>,
    }

    impl Test {
        fn new() -> Self {
            let mut test = Self {
                setup: EngineSetup::default(),
                running: None,
                plugins: 0,
                saved_model: None,
            };
            assert_eq!(test.ask(Request::FindEngines), ["find"]);
            test
        }

        /// The engines are found and the app is ready; `saved` is the engine
        /// chosen last time.
        fn found(saved: &str) -> Self {
            let mut test = Self::new();
            let engines = vec![
                plugin(PARAKEET, "local"),
                plugin(GROQ, "cloud"),
                plugin(SERVER, "configurable"),
                plugin(WHISPER, "local"),
            ];
            let found = Found {
                engines,
                saved: Some(saved.into()),
            };
            assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
            assert_eq!(test.ask(Request::Start), [format!("start {saved}")]);
            test
        }

        /// Whisper, ready with `tiny` in plugin 1; `small` is downloaded too,
        /// `base` is not.
        fn whisper() -> Self {
            let mut test = Self::found(WHISPER);
            let models = vec![
                model("tiny", true),
                model("small", true),
                model("base", false),
            ];
            assert_eq!(test.started(models, false, "tiny"), ["load tiny in 1"]);
            assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
            assert_eq!(*test.setup.state(), ModelState::Ready);
            test
        }

        /// A cloud engine, ready with `turbo` in plugin 1.
        fn groq() -> Self {
            let mut test = Self::found(GROQ);
            let models = vec![model("turbo", true), model("large", true)];
            assert_eq!(
                test.started(models, true, "turbo"),
                [format!("configure {GROQ} in 1")]
            );
            assert_eq!(*test.setup.state(), ModelState::Searching);
            assert_eq!(test.configured(true, None), ["load turbo in 1"]);
            assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
            assert_eq!(*test.setup.state(), ModelState::Ready);
            test
        }

        /// The OpenAI-compatible engine, ready with the `local` profile in
        /// plugin 1.
        fn server() -> Self {
            let mut test = Self::found(SERVER);
            assert_eq!(
                test.started(vec![], true, "local"),
                [format!("configure {SERVER} in 1")]
            );
            let profiles = vec![model("local", true), model("cloud", true)];
            assert_eq!(test.configured(true, Some(profiles)), ["load local in 1"]);
            assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
            test
        }

        fn handle(&mut self, input: Input<u32>) -> Vec<String> {
            let mut log = Vec::new();
            for effect in self.setup.handle(input) {
                match effect {
                    Effect::Run(generation, step) => {
                        assert!(
                            self.running.is_none(),
                            "{} while a step runs",
                            step_name(&step)
                        );
                        self.running = Some(generation);
                        log.push(step_name(&step));
                    }
                    Effect::Stop(plugin) => log.push(format!("stop {plugin}")),
                    Effect::SaveEngine(id) => log.push(format!("save engine {id}")),
                    Effect::SaveModel { model, .. } => {
                        log.push(format!("save model {model}"));
                        self.saved_model = Some(model);
                    }
                    Effect::KeySaved { engine, key } => {
                        log.push(format!("saved {key:?} for {engine}"));
                    }
                    Effect::KeyFailed(error) => log.push(format!("key failed: {error}")),
                    Effect::EnginesFound | Effect::Pickers | Effect::EngineStarting(_) => {}
                }
            }
            log
        }

        fn ask(&mut self, request: Request) -> Vec<String> {
            self.handle(Input::Request(request))
        }

        fn finish(&mut self, outcome: Outcome<u32>) -> Vec<String> {
            let generation = self.running.take().expect("a step runs");
            self.handle(Input::Done(generation, outcome))
        }

        fn started(
            &mut self,
            models: Vec<ModelInfo>,
            takes_settings: bool,
            saved: &str,
        ) -> Vec<String> {
            self.plugins += 1;
            self.finish(Outcome::Started(Ok(Started {
                plugin: self.plugins,
                models,
                takes_settings,
                saved_model: Some(saved.into()),
            })))
        }

        fn configured(&mut self, configured: bool, models: Option<Vec<ModelInfo>>) -> Vec<String> {
            let saved_model = self.saved_model.clone();
            self.finish(Outcome::Configured(Ok(Configured {
                configured,
                models,
                saved_model,
            })))
        }

        fn choose_engine(&mut self, id: &str) -> Vec<String> {
            self.ask(Request::ChooseEngine(id.into()))
        }

        /// Chooses a model as the window does, from the list it shows.
        fn choose_model(&mut self, id: &str) -> Vec<String> {
            let engine = self
                .setup
                .models_engine
                .and_then(|i| self.setup.engines.get(i))
                .map(|e| e.manifest.id.clone())
                .unwrap_or_default();
            self.ask(Request::ChooseModel {
                engine,
                model: id.into(),
            })
        }

        /// Presses the model row's button, which offered `action`, as the
        /// window does.
        fn press(&mut self, action: ModelAction) -> Vec<String> {
            let request = Request::ModelButton {
                action,
                engine: self.setup.engine_id().unwrap_or_default().to_owned(),
                model: self.model_id().map(str::to_owned),
            };
            self.ask(request)
        }

        fn model_id(&self) -> Option<&str> {
            self.setup.current_model().map(|m| m.id.as_str())
        }
    }

    #[test]
    fn starts_the_saved_engine_once_the_app_is_ready() {
        let mut test = Test::new();
        let found = Found {
            engines: vec![plugin(PARAKEET, "local"), plugin(GROQ, "cloud")],
            saved: Some("com.example.uninstalled".into()),
        };
        assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
        // A choice before the portals have answered waits for them.
        assert_eq!(test.choose_engine(GROQ), [format!("save engine {GROQ}")]);
        assert!(!test.setup.settled());
        assert_eq!(test.ask(Request::Start), [format!("start {GROQ}")]);
    }

    #[test]
    fn shows_why_there_is_no_engine() {
        let mut test = Test::new();
        let missing = Outcome::Found(Err("The Parakeet plugin is not installed.".into()));
        assert!(test.finish(missing).is_empty());
        assert!(test.ask(Request::Start).is_empty());
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable("The Parakeet plugin is not installed.".into())
        );
        assert!(test.setup.settled());
    }

    #[test]
    fn only_the_last_engine_choice_counts() {
        let mut test = Test::whisper();
        assert_eq!(
            test.choose_engine(GROQ),
            [
                format!("save engine {GROQ}"),
                "stop 1".into(),
                format!("start {GROQ}")
            ]
        );
        assert_eq!(*test.setup.state(), ModelState::Searching);
        assert!(test.setup.models().is_empty());
        // Two more choices while Groq starts: only the last one runs next.
        assert_eq!(
            test.choose_engine(WHISPER),
            [format!("save engine {WHISPER}")]
        );
        assert_eq!(
            test.choose_engine(PARAKEET),
            [format!("save engine {PARAKEET}")]
        );
        let groq_models = vec![model("turbo", true)];
        assert_eq!(
            test.started(groq_models, true, "turbo"),
            ["stop 2".to_owned(), format!("start {PARAKEET}")]
        );
        assert!(test.setup.models().is_empty());
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["load v3 in 3"]
        );
    }

    #[test]
    fn a_model_chosen_during_a_load_is_loaded_next() {
        let mut test = Test::whisper();
        assert_eq!(
            test.choose_model("small"),
            ["save model small", "load small in 1"]
        );
        assert!(!test.setup.settled());
        assert_eq!(test.choose_model("tiny"), ["save model tiny"]);
        // The load of `small` ends, but `tiny` is what is asked for now.
        assert_eq!(test.finish(Outcome::Loaded(Ok(()))), ["load tiny in 1"]);
        assert_eq!(*test.setup.state(), ModelState::Loading);
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Ready);

        // The failure of a model that is no longer chosen is not shown.
        test.choose_model("small");
        test.choose_model("tiny");
        let failed = Outcome::Loaded(Err(CallError::Failed("bad file".into())));
        assert_eq!(test.finish(failed), ["load tiny in 1"]);
        assert_eq!(*test.setup.state(), ModelState::Loading);
    }

    #[test]
    fn a_failure_waits_until_the_user_asks_again() {
        let mut test = Test::whisper();
        test.choose_model("small");
        let failed = Outcome::Loaded(Err(CallError::Failed("bad file".into())));
        assert!(test.finish(failed).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Failed("bad file".into()));
        assert!(test.setup.settled());
        // Nothing new is asked for: no step runs on its own.
        assert!(test.ask(Request::SettingsChanged(GROQ.into())).is_empty());
        assert!(test.choose_model("small").is_empty());
        // The button downloads the model again.
        assert_eq!(test.setup.button(), Some(ModelAction::Download));
        assert_eq!(test.press(ModelAction::Download), ["download small in 1"]);
    }

    #[test]
    fn a_download_runs_once_and_late_progress_is_ignored() {
        let mut test = Test::whisper();
        assert_eq!(test.choose_model("base"), ["save model base"]);
        assert_eq!(*test.setup.state(), ModelState::NotDownloaded);
        assert_eq!(test.press(ModelAction::Download), ["download base in 1"]);
        let generation = test.running.unwrap();
        // A second press, which reached the setup after the first.
        assert!(test.press(ModelAction::Download).is_empty());
        test.handle(Input::Progress(generation, Some(0.5)));
        assert_eq!(*test.setup.state(), ModelState::Downloading(Some(0.5)));
        test.handle(Input::Progress(generation, None));
        assert_eq!(*test.setup.state(), ModelState::Downloading(None));
        assert_eq!(test.finish(Outcome::Downloaded(Ok(()))), ["load base in 1"]);
        // Progress of the finished download does not change the state.
        test.handle(Input::Progress(generation, Some(1.0)));
        assert_eq!(*test.setup.state(), ModelState::Loading);
        assert!(test.setup.models()[2].installed);
    }

    #[test]
    fn a_model_chosen_during_a_download_is_set_up_after_it() {
        let mut test = Test::whisper();
        test.choose_model("base");
        test.press(ModelAction::Download);
        assert_eq!(test.choose_model("small"), ["save model small"]);
        // The download failed, but that model is no longer the one chosen.
        let failed = Outcome::Downloaded(Err(CallError::Failed("disk full".into())));
        assert_eq!(test.finish(failed), ["load small in 1"]);
        assert!(!test.setup.models()[2].installed);
    }

    #[test]
    fn the_key_goes_to_the_engine_it_was_entered_for() {
        let mut test = Test::groq();
        let save = Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        };
        assert_eq!(
            test.ask(save),
            [format!("save Some(\"gsk_new\") for {GROQ}")]
        );
        // The keyring waits for its unlock dialog, and the engine changes.
        assert!(!test.setup.settled());
        assert_eq!(
            test.choose_engine(PARAKEET),
            [format!("save engine {PARAKEET}")]
        );
        assert_eq!(
            test.finish(Outcome::KeySaved(Ok(()))),
            [
                format!("saved Some(\"gsk_new\") for {GROQ}"),
                "stop 1".into(),
                format!("start {PARAKEET}")
            ]
        );
    }

    #[test]
    fn a_saved_key_reaches_the_running_plugin() {
        let mut test = Test::found(GROQ);
        test.started(vec![model("turbo", true)], true, "turbo");
        assert!(test.configured(false, None).is_empty());
        assert_eq!(*test.setup.state(), ModelState::NeedsKey);
        assert!(test.setup.settled());
        let save = Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        };
        test.ask(save);
        assert_eq!(
            test.finish(Outcome::KeySaved(Ok(()))),
            [
                format!("saved Some(\"gsk_new\") for {GROQ}"),
                format!("configure {GROQ} in 1")
            ]
        );
        assert_eq!(*test.setup.state(), ModelState::Loading);
        assert_eq!(test.configured(true, None), ["load turbo in 1"]);
    }

    #[test]
    fn a_key_that_cannot_be_saved_changes_nothing() {
        let mut test = Test::groq();
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: None,
        });
        let failed = Outcome::KeySaved(Err("The keyring is locked.".into()));
        assert_eq!(test.finish(failed), ["key failed: The keyring is locked."]);
        assert_eq!(*test.setup.state(), ModelState::Ready);
    }

    #[test]
    fn a_failed_keyring_read_is_tried_again() {
        let mut test = Test::found(GROQ);
        test.started(
            vec![model("turbo", true), model("large", true)],
            true,
            "turbo",
        );
        let locked = Outcome::Configured(Err(CallError::Failed(
            "The keyring could not be read".into(),
        )));
        assert!(test.finish(locked).is_empty());
        assert_eq!(test.setup.button(), Some(ModelAction::TryAgain));
        // Another model goes to the plugin only once it has its key.
        assert_eq!(
            test.choose_model("large"),
            [
                "save model large".to_owned(),
                format!("configure {GROQ} in 1")
            ]
        );
        assert_eq!(*test.setup.state(), ModelState::Loading);
        let locked = Outcome::Configured(Err(CallError::Failed(
            "The keyring could not be read".into(),
        )));
        assert!(test.finish(locked).is_empty());
        assert_eq!(
            test.press(ModelAction::TryAgain),
            [format!("configure {GROQ} in 1")]
        );
        assert_eq!(test.configured(true, None), ["load large in 1"]);
    }

    #[test]
    fn changes_during_a_dictation_follow_when_it_ends() {
        let mut test = Test::server();
        assert!(test.setup.can_dictate());
        test.setup.begin_dictation();
        assert!(!test.setup.settled());
        assert!(test.ask(Request::SettingsChanged(SERVER.into())).is_empty());
        assert_eq!(test.choose_model("cloud"), ["save model cloud"]);
        // The plugin keeps what it has until the dictation ends, but that is
        // no longer what the window shows.
        assert_eq!(*test.setup.state(), ModelState::Loading);
        // Each way a dictation ends lets the change through.
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Done)),
            [format!("configure {SERVER} in 1")]
        );
        let profiles = vec![model("local", true), model("cloud", true)];
        assert_eq!(test.configured(true, Some(profiles)), ["load cloud in 1"]);
        test.finish(Outcome::Loaded(Ok(())));

        // The dictation failed for want of a key, but a key was saved meanwhile.
        let mut test = Test::groq();
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        test.setup.begin_dictation();
        assert_eq!(test.finish(Outcome::KeySaved(Ok(()))).len(), 1);
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::NeedsKey)),
            [format!("configure {GROQ} in 1")]
        );

        // The plugin died in the dictation: a new one starts with the change.
        let mut test = Test::server();
        test.setup.begin_dictation();
        test.ask(Request::SettingsChanged(SERVER.into()));
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Lost)),
            ["stop 1".to_owned(), format!("start {SERVER}")]
        );
        assert_eq!(
            test.started(vec![], true, "local"),
            [format!("configure {SERVER} in 2")]
        );
    }

    #[test]
    fn a_cancelled_dictation_ends_at_once_and_its_late_text_ends_nothing() {
        use crate::hotkeys::Runs;
        let mut test = Test::whisper();
        let mut runs = Runs::default();
        let cancelled = runs.begin();
        test.setup.begin_dictation();
        // A model chosen during the dictation waits for its end.
        assert_eq!(test.choose_model("small"), ["save model small"]);
        // The cancel ends the dictation for the setup right away, while the
        // plugin may still transcribe.
        assert!(runs.cancel());
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Done)),
            ["load small in 1"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert!(test.setup.can_dictate());

        let next = runs.begin();
        test.setup.begin_dictation();
        // The cancelled text comes back during the next dictation: it is
        // dropped and ends nothing.
        assert!(!runs.finish(cancelled));
        assert!(test.setup.dictating());
        assert!(runs.finish(next));
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        assert!(!test.setup.dictating());
        assert!(test.setup.can_dictate());
    }

    #[test]
    fn a_dictation_without_a_key_waits_for_one() {
        let mut test = Test::groq();
        test.setup.begin_dictation();
        assert!(
            test.ask(Request::DictationEnded(Ending::NeedsKey))
                .is_empty()
        );
        assert_eq!(*test.setup.state(), ModelState::NeedsKey);
        assert!(!test.setup.can_dictate());
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        assert_eq!(
            test.finish(Outcome::KeySaved(Ok(()))),
            [
                format!("saved Some(\"gsk_new\") for {GROQ}"),
                format!("configure {GROQ} in 1")
            ]
        );
    }

    #[test]
    fn a_dictation_can_overlap_only_a_saved_key() {
        let mut test = Test::whisper();
        test.choose_model("small");
        assert!(!test.setup.can_dictate());
        test.finish(Outcome::Loaded(Ok(())));
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        assert!(test.setup.can_dictate());
        test.setup.begin_dictation();
        // The next dictation waits until the end of this one came through.
        assert!(!test.setup.can_dictate());
        assert!(test.setup.dictating());
        test.finish(Outcome::KeySaved(Ok(())));
        test.choose_model("tiny");
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Done)),
            ["load tiny in 1"]
        );
        assert!(!test.setup.dictating());
    }

    #[test]
    fn a_plugin_lost_in_a_dictation_is_replaced_before_the_next_one() {
        let mut test = Test::whisper();
        test.setup.begin_dictation();
        // The dictation is over in the app, but its end has not come through.
        assert!(!test.setup.can_dictate());
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Lost)),
            ["stop 1".to_owned(), format!("start {WHISPER}")]
        );
        assert!(!test.setup.can_dictate());
        assert_eq!(
            test.started(vec![model("tiny", true)], false, "tiny"),
            ["load tiny in 2"]
        );
        test.finish(Outcome::Loaded(Ok(())));
        assert!(test.setup.can_dictate());
    }

    #[test]
    fn a_plugin_lost_after_a_cancelled_dictation_is_replaced() {
        let mut test = Test::whisper();
        let id = test.setup.plugin_id().unwrap();
        test.setup.begin_dictation();
        // The cancel ended the dictation; the plugin died in its transcription.
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        assert_eq!(
            test.ask(Request::PluginLost(id)),
            ["stop 1".to_owned(), format!("start {WHISPER}")]
        );
        test.started(vec![model("tiny", true)], false, "tiny");
        test.finish(Outcome::Loaded(Ok(())));
        // The report about the old process does not touch the new one.
        assert!(test.ask(Request::PluginLost(id)).is_empty());
        assert!(test.setup.can_dictate());
        // A dictation that uses the plugin reports its loss itself.
        let id = test.setup.plugin_id().unwrap();
        test.setup.begin_dictation();
        assert!(test.ask(Request::PluginLost(id)).is_empty());
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Lost)),
            ["stop 2".to_owned(), format!("start {WHISPER}")]
        );
    }

    #[test]
    fn a_choice_during_a_key_save_is_not_shown_as_ready() {
        // Another engine: Groq's plugin still runs while its key is saved.
        let mut test = Test::groq();
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        assert!(test.setup.can_dictate());
        test.choose_engine(PARAKEET);
        assert_eq!(*test.setup.state(), ModelState::Searching);
        assert!(!test.setup.can_dictate());

        // Another model of the same engine.
        let mut test = Test::whisper();
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        test.choose_model("small");
        assert_eq!(*test.setup.state(), ModelState::Loading);
        assert!(!test.setup.can_dictate());
        assert_eq!(
            test.finish(Outcome::KeySaved(Ok(()))),
            [
                format!("saved Some(\"gsk_new\") for {GROQ}"),
                "load small in 1".into()
            ]
        );
    }

    #[test]
    fn a_model_from_another_engines_list_is_ignored() {
        let mut test = Test::groq();
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        test.choose_engine(SERVER);
        // The window still lists Groq's models until the server engine starts;
        // its `large` must not become the server engine's profile.
        let stale = test.setup.choose_model(1).unwrap();
        assert!(test.ask(stale).is_empty());
        assert_eq!(test.saved_model, None);
        assert_eq!(test.model_id(), Some("turbo"));
    }

    #[test]
    fn a_press_about_another_model_is_ignored() {
        let mut test = Test::whisper();
        test.choose_model("small");
        let failed = Outcome::Loaded(Err(CallError::Failed("bad file".into())));
        test.finish(failed);
        // The button offers to download `small` again when it is pressed, but
        // `base`, which offers a download too, is chosen before the press counts.
        let press = test.setup.press_button().unwrap();
        test.choose_model("base");
        assert_eq!(*test.setup.state(), ModelState::NotDownloaded);
        assert!(test.ask(press).is_empty());
        assert_eq!(*test.setup.state(), ModelState::NotDownloaded);
        assert_eq!(test.press(ModelAction::Download), ["download base in 1"]);
    }

    #[test]
    fn a_profile_changed_while_another_engine_is_chosen_reaches_the_plugin() {
        let mut test = Test::server();
        assert_eq!(
            test.ask(Request::SettingsChanged(SERVER.into())),
            [format!("configure {SERVER} in 1")]
        );
        test.choose_engine(WHISPER);
        // The profiles change, then the choice comes back before the plugin
        // stopped: it gets the changed profiles too.
        assert!(test.ask(Request::SettingsChanged(SERVER.into())).is_empty());
        test.choose_engine(SERVER);
        let profiles = vec![model("local", true), model("cloud", true)];
        assert_eq!(
            test.configured(true, Some(profiles)),
            [format!("configure {SERVER} in 1")]
        );
    }

    #[test]
    fn a_reconfiguration_never_overlaps_another_step() {
        let mut test = Test::server();
        assert_eq!(
            test.ask(Request::SettingsChanged(SERVER.into())),
            [format!("configure {SERVER} in 1")]
        );
        assert_eq!(*test.setup.state(), ModelState::Loading);
        // A profile is deleted, which changes the settings twice.
        assert!(test.ask(Request::SettingsChanged(SERVER.into())).is_empty());
        assert!(test.ask(Request::SettingsChanged(SERVER.into())).is_empty());
        let profiles = vec![model("local", true)];
        assert_eq!(
            test.configured(true, Some(profiles.clone())),
            [format!("configure {SERVER} in 1")]
        );
        // The engine changes before the plugin has answered: its profiles do
        // not end up among the new engine's models, nor its load in that plugin.
        assert_eq!(
            test.choose_engine(WHISPER),
            [format!("save engine {WHISPER}")]
        );
        assert_eq!(
            test.configured(true, Some(profiles)),
            ["stop 1".to_owned(), format!("start {WHISPER}")]
        );
        assert!(test.setup.models().is_empty());
        assert_eq!(
            test.started(vec![model("tiny", true)], false, "tiny"),
            ["load tiny in 2"]
        );
    }

    #[test]
    fn a_removed_profile_hands_the_choice_on() {
        let mut test = Test::server();
        assert_eq!(
            test.choose_model("cloud"),
            ["save model cloud", "load cloud in 1"]
        );
        test.finish(Outcome::Loaded(Ok(())));
        test.ask(Request::SettingsChanged(SERVER.into()));
        let profiles = vec![model("local", true)];
        assert_eq!(test.configured(true, Some(profiles)), ["load local in 1"]);
        assert_eq!(test.model_id(), Some("local"));
    }

    #[test]
    fn an_unconfigured_server_loads_another_profile() {
        let mut test = Test::found(SERVER);
        test.started(vec![], true, "empty");
        let profiles = vec![model("empty", true), model("local", true)];
        assert!(test.configured(false, Some(profiles)).is_empty());
        assert_eq!(*test.setup.state(), ModelState::NeedsKey);
        assert_eq!(
            test.choose_model("local"),
            ["save model local", "load local in 1"]
        );
    }

    #[test]
    fn a_plugin_lost_during_setup_waits_for_the_restart() {
        let mut test = Test::whisper();
        test.choose_model("small");
        assert_eq!(
            test.finish(Outcome::Loaded(Err(CallError::Lost))),
            ["stop 1"]
        );
        assert_eq!(*test.setup.state(), ModelState::Lost);
        assert!(test.setup.plugin().is_none());
        // Neither another model nor a setting starts it again.
        assert_eq!(test.choose_model("tiny"), ["save model tiny"]);
        assert!(
            test.ask(Request::SettingsChanged(WHISPER.into()))
                .is_empty()
        );
        assert_eq!(*test.setup.state(), ModelState::Lost);
        assert_eq!(
            test.press(ModelAction::Restart),
            [format!("start {WHISPER}")]
        );
        assert!(test.press(ModelAction::Restart).is_empty());
    }

    #[test]
    fn a_plugin_lost_while_configured_can_be_left_for_another_engine() {
        let mut test = Test::groq();
        assert_eq!(
            test.ask(Request::SettingsChanged(GROQ.into())),
            [format!("configure {GROQ} in 1")]
        );
        assert_eq!(
            test.finish(Outcome::Configured(Err(CallError::Lost))),
            ["stop 1"]
        );
        assert_eq!(*test.setup.state(), ModelState::Lost);
        assert_eq!(
            test.choose_engine(PARAKEET),
            [
                format!("save engine {PARAKEET}"),
                format!("start {PARAKEET}")
            ]
        );
    }

    #[test]
    fn a_plugin_that_does_not_start_waits_for_another_engine() {
        let mut test = Test::found(WHISPER);
        assert!(
            test.finish(Outcome::Started(Err("no such file".into())))
                .is_empty()
        );
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable("no such file".into())
        );
        assert_eq!(test.setup.button(), None);
        assert_eq!(
            test.choose_engine(PARAKEET),
            [
                format!("save engine {PARAKEET}"),
                format!("start {PARAKEET}")
            ]
        );
        assert!(
            test.finish(Outcome::Started(Err("no such file".into())))
                .is_empty()
        );
        assert_eq!(
            test.choose_engine(WHISPER),
            [format!("save engine {WHISPER}"), format!("start {WHISPER}")]
        );
    }

    #[test]
    fn a_late_outcome_is_ignored() {
        let mut test = Test::found(WHISPER);
        let generation = test.running.unwrap();
        let late = Outcome::Started(Ok(Started {
            plugin: 9,
            models: vec![model("tiny", true)],
            takes_settings: false,
            saved_model: None,
        }));
        assert_eq!(test.handle(Input::Done(generation + 1, late)), ["stop 9"]);
        assert_eq!(*test.setup.state(), ModelState::Searching);
        assert_eq!(
            test.started(vec![model("tiny", true)], false, "tiny"),
            ["load tiny in 1"]
        );
    }

    #[test]
    fn a_choice_the_setup_does_not_know_is_ignored() {
        let mut test = Test::whisper();
        assert!(test.choose_model("gone").is_empty());
        assert!(test.choose_engine("com.example.gone").is_empty());
        assert_eq!(test.model_id(), Some("tiny"));
        assert_eq!(*test.setup.state(), ModelState::Ready);
    }

    #[test]
    fn picks_the_saved_then_a_downloaded_then_the_recommended_model() {
        let recommended = |id: &str, installed| ModelInfo {
            recommended: true,
            ..model(id, installed)
        };
        let models = [
            model("tiny", true),
            recommended("base", false),
            model("small", true),
        ];
        assert_eq!(pick_model(&models, Some("small")), Some(2));
        // A model of another engine, or none saved.
        assert_eq!(pick_model(&models, Some("parakeet")), Some(0));
        assert_eq!(pick_model(&models, None), Some(0));

        let fresh = [model("tiny", false), recommended("base", false)];
        assert_eq!(pick_model(&fresh, None), Some(1));
        let ready = [model("tiny", true), recommended("base", true)];
        assert_eq!(pick_model(&ready, None), Some(1));
        assert_eq!(pick_model(&[model("only", false)], None), Some(0));
        assert_eq!(pick_model(&[], Some("base")), None);
    }

    #[test]
    fn reads_the_models_of_both_plugins() {
        let plugin = SpokenLanguages::from_json(&json!({
            "supportedLanguages": ["de", "en"], "acceptsLanguageHints": true,
            "supportsTranslation": true
        }));
        let whisper = ModelInfo::from_json(
            &json!({
                "id": "base.en", "name": "Base", "englishOnly": true,
                "recommended": false, "sizeBytes": 147_964_211, "installed": false,
                "supportedLanguages": ["en"], "supportsTranslation": false
            }),
            &plugin,
        )
        .unwrap();
        assert!(whisper.english_only);
        assert_eq!(whisper.label(), "Base (English)");
        assert_eq!(
            whisper.languages.supported_languages,
            Some(vec!["en".to_owned()])
        );
        assert!(!whisper.languages.supports_translation);
        assert!(whisper.languages.accepts_language_hints);
        // An older Parakeet's answer has no flags and names its languages in words.
        let parakeet = ModelInfo::from_json(
            &json!({
                "id": "parakeet-tdt-0.6b-v3-int8", "name": "NVIDIA Parakeet TDT 0.6B v3",
                "languages": "25 European languages", "sizeBytes": 487_211_443, "installed": true
            }),
            &SpokenLanguages::default(),
        )
        .unwrap();
        assert!(parakeet.installed && !parakeet.english_only && !parakeet.recommended);
        assert_eq!(parakeet.languages, SpokenLanguages::default());
        assert!(ModelInfo::from_json(&json!({"id": "x"}), &plugin).is_none());
    }
}
