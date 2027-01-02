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
//! As on macOS, a local engine's model is unloaded once it has not been used
//! for a while, see [`AutoUnload`]: its plugin stops, and the next dictation
//! starts it again and loads the model while the user speaks. Those steps are
//! the only ones that run during a dictation.
//!
//! An engine whose plugin the user switched off stays in the list, so that
//! the steps under way keep their engine, but it is not offered or started.
//! As on macOS, switching off the chosen engine hands dictation to another
//! one, here the first that is on.
//!
//! The state machine knows nothing of GTK or of plugin processes, so the tests
//! replay the flows with numbers for plugins.

use std::time::Duration;

use serde_json::Value;
use tw_platform::i18n::{n_, tr, tr_with};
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
    /// A local engine's model is not loaded and its plugin does not run, to
    /// free the memory, until the next dictation loads it again.
    Unloaded,
}

impl ModelState {
    /// Nothing is under way; the state waits for the user or a dictation.
    pub(crate) fn is_settled(&self) -> bool {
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
    /// Takes the audio while the user speaks, see the plugin protocol's
    /// section Streaming.
    pub streams: bool,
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
            streams: value["streaming"].as_bool().unwrap_or(false),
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

    /// The name next to those of other engines: "Base" becomes "OpenAI Whisper
    /// Base" and "Parakeet Ultra 0.6B" stays, as it names its engine, NVIDIA
    /// Parakeet, already.
    pub fn title(&self, engine: &str) -> String {
        let label = self.label();
        let names = |name: &str| {
            label
                .strip_prefix(name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
        };
        if names(engine) || engine.split_whitespace().next_back().is_some_and(names) {
            label
        } else {
            format!("{engine} {label}")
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

/// When a local engine's model is unloaded after its last use, the macOS
/// app's "Auto-unload model" with its values in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoUnload {
    Never,
    /// Right after each use.
    Immediately,
    /// After this many seconds without use.
    After(u32),
}

impl AutoUnload {
    /// The choices in the order of the macOS picker.
    pub const ALL: [AutoUnload; 7] = [
        AutoUnload::Never,
        AutoUnload::Immediately,
        AutoUnload::After(120),
        AutoUnload::After(300),
        AutoUnload::After(600),
        AutoUnload::After(1800),
        AutoUnload::After(3600),
    ];
    /// Ten minutes, as on macOS.
    pub const DEFAULT: AutoUnload = AutoUnload::After(600);

    /// The saved value: 0 for never, -1 for right after each use, otherwise
    /// seconds. A value the picker does not offer gives the default, as on
    /// Windows.
    pub fn from_value(value: Option<i64>) -> Self {
        Self::ALL
            .into_iter()
            .find(|choice| Some(choice.value()) == value)
            .unwrap_or(Self::DEFAULT)
    }

    pub fn value(self) -> i64 {
        match self {
            AutoUnload::Never => 0,
            AutoUnload::Immediately => -1,
            AutoUnload::After(seconds) => i64::from(seconds),
        }
    }

    /// How long a loaded model waits after its last use, or `None` while it
    /// stays loaded. Right after a use means 100 ms, as on macOS, once the
    /// dictation has let go of the plugin.
    pub fn delay(self) -> Option<Duration> {
        match self {
            AutoUnload::Never => None,
            AutoUnload::Immediately => Some(Duration::from_millis(100)),
            AutoUnload::After(seconds) => Some(Duration::from_secs(seconds.into())),
        }
    }

    pub fn title(self) -> String {
        match self {
            AutoUnload::Never => tr("Never"),
            AutoUnload::Immediately => tr("Immediate"),
            AutoUnload::After(120) => tr("After 2 minutes"),
            AutoUnload::After(300) => tr("After 5 minutes"),
            AutoUnload::After(600) => tr("After 10 minutes"),
            AutoUnload::After(1800) => tr("After 30 minutes"),
            AutoUnload::After(3600) => tr("After 1 hour"),
            AutoUnload::After(seconds) => seconds.to_string(),
        }
    }
}

/// A local engine's model that is loaded and not in use, for the timer that
/// unloads it. Another use or another plugin process gives another value, so
/// a timer that was armed before them unloads nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Idle {
    plugin: u64,
    uses: u64,
}

/// The plugin for the dictation that runs, see [`EngineSetup::dictation_plugin`].
#[derive(Debug, PartialEq)]
pub enum ForDictation<P> {
    /// No dictation runs, or its end has come through.
    None,
    /// The dictation began while the model was unloaded, and it is still
    /// loading.
    Loading,
    /// The plugin, with the ID that [`Request::PluginLost`] names, has the
    /// dictation's engine and model.
    Ready { plugin: P, id: u64 },
    /// The model could not be loaded again; the state says why.
    Failed(ModelState),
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
    /// Looks for the engines, at the start and again after a plugin was
    /// installed, updated or removed.
    FindEngines,
    /// Starts the chosen engine once the engines are found. The app asks for
    /// it at startup along with the search, as the engine needs none of the
    /// desktop portals. With `defer_load`, a local engine's model waits for
    /// the first dictation, as the macOS app loads models at its start only
    /// when they never unload.
    Start { defer_load: bool },
    /// The engine with this ID.
    ChooseEngine(String),
    /// The user switched the plugin of the engine with this ID on or off.
    SetEngineEnabled { engine: String, enabled: bool },
    /// A model of those an engine lists. [`EngineSetup::choose_model`] makes it.
    ChooseModel { engine: String, model: String },
    /// The model row's button, with the action it offered and the engine and
    /// model it was about when it was pressed. [`EngineSetup::press_button`]
    /// makes it.
    ModelButton {
        action: ModelAction,
        engine: String,
        model: Option<String>,
    },
    /// Saves the API key of the engine with this ID, or removes it with `None`.
    SaveKey { engine: String, key: Option<String> },
    /// The settings of the engine with this ID changed, such as the server
    /// profiles.
    SettingsChanged(String),
    /// A model of the engine with this ID was downloaded for files. It is
    /// not downloaded again here, and it loads if it is the one chosen.
    ModelDownloaded { engine: String, model: String },
    /// The dictation that [`EngineSetup::begin_dictation`] counted is over.
    DictationEnded(Ending),
    /// The plugin with this ID, from [`ForDictation::Ready`], died outside a
    /// dictation, such as in the transcription of one that was cancelled.
    PluginLost(u64),
    /// The model of [`EngineSetup::idle`] was not used for the time the user
    /// chose; it is unloaded if nothing has used it since.
    Unload(Idle),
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

#[derive(Debug, Default)]
pub struct Found {
    /// The default engine first.
    pub engines: Vec<InstalledPlugin>,
    /// The ID of the engine chosen last time, or the one the managed
    /// settings enforce or recommend.
    pub saved: Option<String>,
    /// The IDs of the engines that are not offered: those whose plugins the
    /// user switched off, and those the managed settings refuse.
    pub disabled: Vec<String>,
    /// Take `saved` even when another engine runs and stays on, as when the
    /// managed settings start or stop enforcing an engine.
    pub reselect: bool,
    /// Start the chosen engine again even when its files stayed, so it
    /// lists and picks its models anew, as when the managed settings
    /// enforce another model of the engine that runs or stop enforcing one.
    pub restart: bool,
    /// Why no engine is offered when the managed settings refuse them all,
    /// in place of the hint to switch one on.
    pub no_engine: Option<String>,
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
    /// The chosen engine was gone after a search again, and this one took
    /// its place; it is saved for the next start, unless the user's saved
    /// engine is still installed or a recommendation waits. The user did
    /// not ask.
    ReplaceEngine(String),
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

/// A dictation, from its start until its end comes through.
struct Dictation {
    /// What was asked for when it began.
    want: Want,
    /// The engine and model it began with while they were unloaded, until
    /// they are loaded again.
    reload: Option<Reload>,
}

struct Reload {
    /// An index into `engines`.
    engine: usize,
    model: String,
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
    /// Whether the user has each engine's plugin on, by index into `engines`.
    /// Only those that are on are offered and started.
    enabled: Vec<bool>,
    /// The ID of the engine saved as chosen, for the next start.
    saved: Option<String>,
    /// Why no engine is offered, when the managed settings refuse them all.
    no_engine: Option<String>,
    /// The engines are to be looked for, at the start or again after a
    /// plugin was installed, updated or removed. The search waits for the
    /// dictation and the step that run.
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
    /// The dictation that runs. Only one runs: the next one waits until the
    /// end of the last one has come through, so that a plugin that died in it
    /// is replaced first.
    dictation: Option<Dictation>,
    /// Counts the dictations that began, so that the wait before an unload
    /// starts again after each.
    uses: u64,
    /// The chosen engine's model was unloaded when this was asked for. It
    /// stays unloaded until a dictation or a new request needs it.
    parked: Option<Want>,
    /// Set by [`Request::Start`]: the first model to load waits for a
    /// dictation, unless the user asks for something before.
    defer_load: bool,
    /// A dictation that began with the model unloaded ended before it was
    /// loaded again, with this asked for when it began. The next dictation
    /// waits for the same load, see [`Self::joins_reload`].
    joinable: Option<Want>,
}

impl<P: Clone> Default for EngineSetup<P> {
    fn default() -> Self {
        Self {
            engines: Vec::new(),
            enabled: Vec::new(),
            saved: None,
            no_engine: None,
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
            uses: 0,
            parked: None,
            defer_load: false,
            joinable: None,
        }
    }
}

impl<P: Clone> EngineSetup<P> {
    /// Every engine, also those whose plugins are off.
    pub fn engines(&self) -> &[InstalledPlugin] {
        &self.engines
    }

    /// The engines to choose from: those whose plugins are on.
    pub fn offered(&self) -> impl Iterator<Item = &InstalledPlugin> {
        self.engines
            .iter()
            .zip(&self.enabled)
            .filter_map(|(engine, enabled)| enabled.then_some(engine))
    }

    /// The chosen engine's position among [`Self::offered`].
    pub fn offered_index(&self) -> Option<usize> {
        let engine = self.engine.filter(|&i| self.enabled[i])?;
        Some(self.enabled[..engine].iter().filter(|on| **on).count())
    }

    /// The engine that takes over when the user switches off the plugin of
    /// the engine with the ID `disabling`, if it is the chosen one: the first
    /// other engine that is on, as at a start without a saved engine.
    pub fn replacement(&self, disabling: &str) -> Option<&InstalledPlugin> {
        self.offered().find(|e| e.manifest.id != disabling)
    }

    /// The saved engine if it is on, otherwise the first that is on.
    fn preferred(&self) -> Option<usize> {
        let on = |i: &usize| self.enabled[*i];
        self.saved
            .as_ref()
            .and_then(|id| self.engines.iter().position(|e| &e.manifest.id == id))
            .filter(on)
            .or_else(|| (0..self.engines.len()).find(on))
    }

    /// The chosen engine.
    pub fn engine(&self) -> Option<&InstalledPlugin> {
        self.engine.and_then(|i| self.engines.get(i))
    }

    pub fn models(&self) -> &[ModelInfo] {
        &self.models
    }

    /// The engine of the plugin that runs, which a dictation uses, and the
    /// model it has loaded, if any.
    pub fn running(&self) -> Option<(&InstalledPlugin, Option<&str>)> {
        let plugin = self.plugin.as_ref()?;
        Some((self.engines.get(plugin.engine)?, plugin.loaded.as_deref()))
    }

    pub fn model_index(&self) -> Option<usize> {
        self.model_index
    }

    /// Whether the engine that ran last takes settings, such as an API key,
    /// and keeps its model in them.
    pub fn takes_settings(&self) -> bool {
        self.takes_settings
    }

    /// The chosen model.
    pub fn current_model(&self) -> Option<&ModelInfo> {
        self.model_index.and_then(|i| self.models.get(i))
    }

    pub fn state(&self) -> &ModelState {
        &self.model
    }

    /// The plugin that runs. A dictation gets it from
    /// [`Self::dictation_plugin`].
    #[cfg(test)]
    fn plugin(&self) -> Option<&P> {
        self.plugin.as_ref().map(|p| &p.handle)
    }

    /// The ID of the plugin that runs.
    #[cfg(test)]
    fn plugin_id(&self) -> Option<u64> {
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
    /// model, or they are unloaded and load again for it, no step uses the
    /// plugin and no other dictation runs. Saving a key leaves the plugin
    /// alone.
    pub fn can_dictate(&self) -> bool {
        if self.dictation.is_some() {
            return false;
        }
        if self.joins_reload() {
            return true;
        }
        let usable = match self.model {
            ModelState::Ready => self.choice_ready(),
            ModelState::Unloaded => self.parked(),
            _ => false,
        };
        usable
            && self
                .step
                .as_ref()
                .is_none_or(|s| matches!(s.kind, Kind::SaveKey(..)))
    }

    /// The chosen engine and model are set up, loaded or unloaded to load
    /// again, whether a dictation runs or not. File Transcription starts a
    /// plugin of its own with them.
    pub fn is_set_up(&self) -> bool {
        match self.model {
            ModelState::Ready => self.choice_ready(),
            ModelState::Unloaded => self.parked(),
            _ => false,
        }
    }

    /// The model that the last dictation began to load again is still
    /// loading, and nothing was asked for since, as when that dictation was
    /// cancelled or too short. As on macOS, the next one waits for the same
    /// load instead of being turned away.
    fn joins_reload(&self) -> bool {
        self.joinable.as_ref() == Some(&self.want)
            && self.step.as_ref().is_some_and(|s| {
                matches!(s.kind, Kind::Start(_) | Kind::Configure(_) | Kind::Load(_))
            })
    }

    /// A dictation runs, or its end has not come through yet.
    pub fn dictating(&self) -> bool {
        self.dictation.is_some()
    }

    /// Counts a dictation that starts, after [`Self::can_dictate`] allowed
    /// it; no step starts until it has ended with [`Request::DictationEnded`].
    /// An unloaded model loads again right away, so that the load runs while
    /// the user speaks, as on macOS; the effects start it.
    pub fn begin_dictation(&mut self) -> Vec<Effect<P>> {
        self.uses += 1;
        self.defer_load = false;
        let joins = self.joins_reload();
        self.joinable = None;
        let reload = if self.parked.take().is_some() || joins {
            self.engine
                .zip(self.current_model())
                .map(|(engine, model)| Reload {
                    engine,
                    model: model.id.clone(),
                })
        } else {
            None
        };
        self.dictation = Some(Dictation {
            want: self.want.clone(),
            reload,
        });
        let mut effects = Vec::new();
        self.advance(&mut effects);
        effects
    }

    /// The plugin the dictation that runs transcribes with, once it has the
    /// engine and model the dictation began with.
    pub fn dictation_plugin(&self) -> ForDictation<P> {
        let Some(dictation) = &self.dictation else {
            return ForDictation::None;
        };
        if dictation.reload.is_some() && self.step.is_some() {
            return ForDictation::Loading;
        }
        // A reload that is no longer under way and not done has failed.
        match &self.plugin {
            Some(plugin) if dictation.reload.is_none() => ForDictation::Ready {
                plugin: plugin.handle.clone(),
                id: plugin.id,
            },
            _ => ForDictation::Failed(self.model.clone()),
        }
    }

    /// The local engine's model that is loaded and not in use, if any. The
    /// app unloads it with [`Request::Unload`] once the user's
    /// [`AutoUnload`] time has passed; a cloud engine has nothing to unload.
    pub fn idle(&self) -> Option<Idle> {
        let plugin = self.plugin.as_ref()?;
        let local = self.engines.get(plugin.engine).is_some_and(is_local);
        let unused = self.model == ModelState::Ready
            && self.choice_ready()
            && self.step.is_none()
            && self.dictation.is_none();
        (local && unused).then_some(Idle {
            plugin: plugin.id,
            uses: self.uses,
        })
    }

    /// The model was unloaded, and nothing was asked for since.
    fn parked(&self) -> bool {
        self.parked.as_ref() == Some(&self.want)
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
        // Once no step runs, there is no load left to join.
        if self.step.is_none() {
            self.joinable = None;
        }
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
            Request::Start { defer_load } => {
                self.started = true;
                self.defer_load = defer_load;
            }
            Request::ChooseEngine(id) => {
                let index = self.engines.iter().position(|e| e.manifest.id == id);
                let Some(index) = index.filter(|&i| self.enabled[i]) else {
                    // The picker shows something the setup does not know, or
                    // an engine that was switched off meanwhile.
                    return effects.push(Effect::Pickers);
                };
                if self.engine != Some(index) {
                    self.engine = Some(index);
                    self.want.asked += 1;
                    self.want.restarts += 1;
                    self.saved = Some(id.clone());
                    effects.push(Effect::SaveEngine(id));
                }
            }
            Request::SetEngineEnabled { engine, enabled } => {
                let Some(index) = self.engines.iter().position(|e| e.manifest.id == engine) else {
                    return;
                };
                if self.enabled[index] == enabled {
                    return;
                }
                self.enabled[index] = enabled;
                effects.push(Effect::Pickers);
                if enabled && self.engine.is_none() {
                    // The first engine that is on again: as at a start.
                    self.engine = self.preferred();
                } else if !enabled && self.engine == Some(index) {
                    // As on macOS, another engine takes over, and it is
                    // saved: the first that is on, see `replacement`.
                    self.engine = self.enabled.iter().position(|on| *on);
                    if let Some(id) = self.engine_id().map(str::to_owned) {
                        self.saved = Some(id.clone());
                        effects.push(Effect::SaveEngine(id));
                    }
                } else {
                    return;
                }
                self.want.asked += 1;
                self.want.restarts += 1;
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
            Request::ModelDownloaded { engine, model } => {
                let listed = self
                    .models_engine
                    .and_then(|index| self.engines.get(index))
                    .is_some_and(|e| e.manifest.id == engine);
                let Some(downloaded) = self
                    .models
                    .iter_mut()
                    .filter(|_| listed)
                    .find(|m| m.id == model && !m.installed)
                else {
                    return;
                };
                downloaded.installed = true;
                // A failed download of the chosen model, as when files
                // downloaded the engine's models, no longer holds.
                if self.current_model().is_some_and(|m| m.id == model) {
                    self.want.asked += 1;
                }
            }
            Request::DictationEnded(ending) => {
                let Some(Dictation { want, reload }) = self.dictation.take() else {
                    return;
                };
                if reload.is_some() {
                    self.joinable = Some(want.clone());
                }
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
            Request::Unload(idle) => {
                if self.idle() == Some(idle) {
                    self.park(effects);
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
            (Kind::Find, Outcome::Found(found)) => self.found(found, effects),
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

    /// The engines are found, at the start or again after a plugin was
    /// installed, updated or removed. A saved engine that is not installed
    /// or is switched off leaves the choice saved, in case it comes back,
    /// and dictation uses the default engine meanwhile.
    ///
    /// A search again keeps the chosen engine, and the plugin that runs
    /// while its files stay as they were. One whose files changed or went
    /// stops, and its engine starts again from the new files. When the
    /// chosen engine went, the first engine that is on takes over and is
    /// saved, as when its plugin is switched off.
    fn found(&mut self, found: Result<Found, String>, effects: &mut Vec<Effect<P>>) {
        let again = std::mem::replace(&mut self.searched, true);
        // Every plugin gets its page, also without an engine.
        effects.push(Effect::EnginesFound);
        let (found, error) = match found {
            Ok(found) => (found, None),
            Err(error) => {
                let none = Found {
                    engines: Vec::new(),
                    saved: self.saved.clone(),
                    disabled: Vec::new(),
                    ..Default::default()
                };
                (none, Some(error))
            }
        };
        let before = std::mem::take(&mut self.engines);
        let chosen = self.engine.map(|i| before[i].manifest.id.clone());
        // Where an engine of before is now, if its plugin stayed as it was.
        let same = |index: usize| {
            let old = &before[index];
            found.engines.iter().position(|new| {
                new.manifest.id == old.manifest.id
                    && new.dir == old.dir
                    && new.manifest.version == old.manifest.version
            })
        };
        let plugin = self.plugin.as_ref().map(|p| same(p.engine));
        let models = self.models_engine.map(same);
        let chosen_same = self.engine.and_then(same);
        self.enabled = found
            .engines
            .iter()
            .map(|e| !found.disabled.contains(&e.manifest.id))
            .collect();
        self.engines = found.engines;
        self.saved = found.saved;
        self.no_engine = found.no_engine;
        let mut stopped = false;
        // A restart treats the plugin that runs as one whose files changed.
        let restart = again && found.restart;
        match plugin {
            Some(Some(index)) if !restart => {
                if let Some(plugin) = self.plugin.as_mut() {
                    plugin.engine = index;
                }
            }
            Some(_) => {
                self.stop_plugin(effects);
                stopped = true;
            }
            None => {}
        }
        match models {
            Some(Some(index)) if !restart => self.models_engine = Some(index),
            // The new plugin lists its models anew.
            Some(_) => {
                self.models.clear();
                self.models_engine = None;
                self.model_index = None;
            }
            None => {}
        }
        // A search again keeps the chosen engine while it is there and on,
        // also when it was never saved and a new plugin comes before it.
        let kept = chosen
            .as_ref()
            .filter(|_| again && !found.reselect)
            .and_then(|id| self.engines.iter().position(|e| &e.manifest.id == id))
            .filter(|&index| self.enabled[index]);
        self.engine = kept.or_else(|| self.preferred());
        if again {
            let now = self.engine_id().map(str::to_owned);
            let gone = chosen
                .as_ref()
                .is_some_and(|id| !self.engines.iter().any(|e| &e.manifest.id == id));
            if gone && let Some(id) = &now {
                self.saved = Some(id.clone());
                effects.push(Effect::ReplaceEngine(id.clone()));
            }
            // Another engine, or new files of the same one: a failure or an
            // unloaded model of the old one holds no longer.
            let changed = now != chosen || (now.is_some() && self.engine != chosen_same);
            if changed || stopped || restart {
                self.want.asked += 1;
                self.want.restarts += 1;
            }
        }
        if let Some(error) = error {
            self.model = ModelState::Unavailable(error);
        }
        effects.push(Effect::Pickers);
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

    /// Unloads the chosen engine's model by stopping its plugin, which frees
    /// all of its memory. The lists stay for the pickers, and the next
    /// dictation or request starts the plugin again.
    fn park(&mut self, effects: &mut Vec<Effect<P>>) {
        self.stop_plugin(effects);
        self.parked = Some(self.want.clone());
        self.model = ModelState::Unloaded;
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
        if self.step.is_some() {
            return;
        }
        if let Some(dictation) = &self.dictation {
            if let Some(reload) = &dictation.reload {
                let reload = (reload.engine, reload.model.clone());
                self.reload(reload, effects);
            }
            return;
        }
        if self.find_asked {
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
            // Every engine is switched off. One that runs stops, and the
            // models of the last one go, also when it was unloaded.
            self.stop_plugin(effects);
            if self.models_engine.is_some() || !self.models.is_empty() {
                self.models.clear();
                self.models_engine = None;
                self.model_index = None;
                effects.push(Effect::Pickers);
            }
            self.parked = None;
            if !self.engines.is_empty() {
                let reason = self.no_engine.clone();
                self.model = ModelState::Unavailable(reason.unwrap_or_else(|| tr(ALL_DISABLED)));
            }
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
        if self.parked() {
            self.model = ModelState::Unloaded;
            return;
        }
        self.parked = None;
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
            // Only the first load decides, and only while nothing was asked.
            let defer = std::mem::take(&mut self.defer_load)
                && self.want == Want::default()
                && is_local(&engine);
            if defer {
                return self.park(effects);
            }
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

    /// The plugin with the ID `id`, from [`ForDictation::Ready`], died while
    /// the dictation that runs recorded, before its transcription began. A
    /// new one starts with the engine and model the dictation has, and the
    /// dictation waits for it as for a model that loads again; the effects
    /// start it. Only once: a dictation that already waits for its model, or
    /// a later process, is left alone.
    pub fn restart_for_dictation(&mut self, id: u64) -> Vec<Effect<P>> {
        let mut effects = Vec::new();
        let Some(plugin) = self.plugin.as_ref().filter(|p| p.id == id) else {
            return effects;
        };
        let Some(model) = plugin
            .loaded
            .clone()
            .or_else(|| self.current_model().map(|m| m.id.clone()))
        else {
            return effects;
        };
        let engine = plugin.engine;
        let Some(dictation) = self.dictation.as_mut().filter(|d| d.reload.is_none()) else {
            return effects;
        };
        dictation.reload = Some(Reload { engine, model });
        self.stop_plugin(&mut effects);
        self.halt = None;
        self.model = ModelState::Searching;
        self.advance(&mut effects);
        effects
    }

    /// Sets up again the engine and model a dictation began with while they
    /// were unloaded, whatever was chosen since; a new choice follows when
    /// the dictation ends. A failed step ends it, and the dictation hears of
    /// it through [`Self::dictation_plugin`].
    fn reload(&mut self, (index, id): (usize, String), effects: &mut Vec<Effect<P>>) {
        if let Some(halt) = &self.halt {
            self.model = halt.state.clone();
            return;
        }
        let engine = self.engines[index].clone();
        let revision = self.revision;
        let model = self.models.iter().find(|m| m.id == id).cloned();
        let Some(plugin) = self.plugin.as_mut() else {
            // The lists stay as they are until the plugin lists its models.
            self.model = ModelState::Loading;
            return self.run(Kind::Start(index), Step::Start(engine), effects);
        };
        let handle = plugin.handle.clone();
        if plugin.takes_settings && plugin.configured != Some(revision) {
            plugin.loaded = None;
            let step = Step::Configure {
                engine,
                plugin: handle,
                model,
            };
            return self.run(Kind::Configure(revision), step, effects);
        }
        // The plugin that started again no longer lists the model as
        // downloaded.
        let Some(model) = model.filter(|m| m.installed) else {
            self.model = ModelState::NotDownloaded;
            return;
        };
        if plugin.loaded.as_ref() != Some(&model.id) {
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
        // Loaded: the dictation can transcribe, and later changes wait for
        // its end.
        if let Some(dictation) = self.dictation.as_mut() {
            dictation.reload = None;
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

/// Why there is no engine although engines are installed.
const ALL_DISABLED: &str =
    n_("All installed speech engines are disabled. Enable one on its plugin page.");

/// The engine runs on this computer and has a model to unload. A cloud
/// engine or a server of the user's choice has none.
fn is_local(engine: &InstalledPlugin) -> bool {
    engine.manifest.locality == "local"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tw_plugin_host::Origin;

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
            origin: Origin::Catalog,
            incompatible: None,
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
            streams: false,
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
            let mut test = Self::engines(saved);
            assert_eq!(test.start(false), [format!("start {saved}")]);
            test
        }

        /// The engines are found, but the app is not ready yet.
        fn engines(saved: &str) -> Self {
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
                disabled: vec![],
                ..Default::default()
            };
            assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
            test
        }

        /// Parakeet, ready with `v3` in plugin 1.
        fn parakeet() -> Self {
            let mut test = Self::found(PARAKEET);
            let models = vec![model("v3", true)];
            assert_eq!(test.started(models, false, "v3"), ["load v3 in 1"]);
            assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
            assert_eq!(*test.setup.state(), ModelState::Ready);
            test
        }

        /// Whisper as in [`Self::whisper`], with its model unloaded: plugin 1
        /// has stopped.
        fn unloaded_whisper() -> Self {
            let mut test = Self::whisper();
            assert_eq!(test.unload(), ["stop 1"]);
            assert_eq!(*test.setup.state(), ModelState::Unloaded);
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
            let effects = self.setup.handle(input);
            self.log(effects)
        }

        fn log(&mut self, effects: Vec<Effect<u32>>) -> Vec<String> {
            let mut log = Vec::new();
            for effect in effects {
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
                    Effect::ReplaceEngine(id) => log.push(format!("replace engine {id}")),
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

        fn start(&mut self, defer_load: bool) -> Vec<String> {
            self.ask(Request::Start { defer_load })
        }

        /// A dictation begins, as the app counts it.
        fn dictate(&mut self) -> Vec<String> {
            assert!(self.setup.can_dictate());
            let effects = self.setup.begin_dictation();
            self.log(effects)
        }

        /// The plugin `id` died while the dictation recorded.
        fn restart(&mut self, id: u64) -> Vec<String> {
            let effects = self.setup.restart_for_dictation(id);
            self.log(effects)
        }

        /// The unload timer of the idle model fires.
        fn unload(&mut self) -> Vec<String> {
            let idle = self.setup.idle().expect("an idle model");
            self.ask(Request::Unload(idle))
        }

        /// The plugin for the dictation, by number.
        fn dictation_plugin(&self) -> ForDictation<u32> {
            self.setup.dictation_plugin()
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

        /// Switches the plugin of an engine on or off, as its page does.
        fn enable(&mut self, id: &str, enabled: bool) -> Vec<String> {
            self.ask(Request::SetEngineEnabled {
                engine: id.into(),
                enabled,
            })
        }

        /// The engines the pickers offer.
        fn offered(&self) -> Vec<&str> {
            self.setup
                .offered()
                .map(|e| e.manifest.id.as_str())
                .collect()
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
            disabled: vec![],
            ..Default::default()
        };
        assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
        // A choice before the app asks for the start waits for it.
        assert_eq!(test.choose_engine(GROQ), [format!("save engine {GROQ}")]);
        assert!(!test.setup.settled());
        assert_eq!(test.start(false), [format!("start {GROQ}")]);
    }

    #[test]
    fn starts_as_soon_as_the_engines_are_found() {
        // As the app asks: the start comes with the search, while the
        // desktop may still wait for the user to add the hotkeys.
        let mut test = Test::new();
        assert!(test.start(false).is_empty());
        let found = Found {
            engines: vec![plugin(PARAKEET, "local"), plugin(GROQ, "cloud")],
            saved: None,
            disabled: vec![],
            ..Default::default()
        };
        assert_eq!(
            test.finish(Outcome::Found(Ok(found))),
            [format!("start {PARAKEET}")]
        );
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["load v3 in 1"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert!(test.setup.can_dictate());
    }

    #[test]
    fn shows_why_there_is_no_engine() {
        let mut test = Test::new();
        let missing = Outcome::Found(Err("The Parakeet plugin is not installed.".into()));
        assert!(test.finish(missing).is_empty());
        assert!(test.start(false).is_empty());
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable("The Parakeet plugin is not installed.".into())
        );
        assert!(test.setup.settled());
    }

    #[test]
    fn switching_off_the_chosen_engine_hands_dictation_to_the_first_other() {
        let mut test = Test::whisper();
        assert_eq!(
            test.setup
                .replacement(WHISPER)
                .map(|e| e.manifest.id.as_str()),
            Some(PARAKEET)
        );
        assert_eq!(
            test.enable(WHISPER, false),
            [
                format!("save engine {PARAKEET}"),
                "stop 1".into(),
                format!("start {PARAKEET}")
            ]
        );
        assert_eq!(test.offered(), [PARAKEET, GROQ, SERVER]);
        assert_eq!(test.setup.offered_index(), Some(0));
        // The picker cannot choose it while it is off.
        assert!(test.choose_engine(WHISPER).is_empty());
        assert_eq!(test.setup.engine_id(), Some(PARAKEET));
        // Switched on again, it is offered, and Parakeet stays.
        assert!(test.enable(WHISPER, true).is_empty());
        assert_eq!(test.offered(), [PARAKEET, GROQ, SERVER, WHISPER]);
        assert_eq!(test.setup.engine_id(), Some(PARAKEET));
    }

    #[test]
    fn switching_another_engine_leaves_the_chosen_one_alone() {
        let mut test = Test::whisper();
        assert!(test.enable(GROQ, false).is_empty());
        assert!(test.enable(GROQ, false).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Ready);
        assert!(test.setup.can_dictate());
        assert_eq!(test.setup.offered_index(), Some(2));
        assert!(test.enable(GROQ, true).is_empty());
        assert_eq!(test.setup.offered_index(), Some(3));
        assert!(test.enable("com.example.unknown", false).is_empty());
    }

    #[test]
    fn has_no_engine_while_every_engine_is_off() {
        let mut test = Test::parakeet();
        for id in [GROQ, SERVER, WHISPER] {
            assert!(test.enable(id, false).is_empty());
        }
        assert!(test.setup.replacement(PARAKEET).is_none());
        assert_eq!(test.enable(PARAKEET, false), ["stop 1"]);
        assert!(test.setup.engine().is_none());
        assert!(test.setup.models().is_empty());
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable(ALL_DISABLED.into())
        );
        assert!(test.setup.settled());
        assert!(!test.setup.can_dictate());
        assert_eq!(test.setup.offered_index(), None);

        // The first engine switched on again takes over, unsaved, as at a
        // start; Parakeet stays the saved one.
        assert_eq!(test.enable(WHISPER, true), [format!("start {WHISPER}")]);
        assert!(test.enable(PARAKEET, true).is_empty());
        assert_eq!(test.setup.engine_id(), Some(WHISPER));
    }

    #[test]
    fn starts_with_the_first_engine_on_when_the_saved_one_is_off() {
        let mut test = Test::new();
        let found = Found {
            engines: vec![plugin(PARAKEET, "local"), plugin(WHISPER, "local")],
            saved: Some(WHISPER.into()),
            disabled: vec![WHISPER.into()],
            ..Default::default()
        };
        assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
        assert_eq!(test.start(false), [format!("start {PARAKEET}")]);
        assert_eq!(test.offered(), [PARAKEET]);

        let mut test = Test::new();
        let found = Found {
            engines: vec![plugin(PARAKEET, "local")],
            saved: None,
            disabled: vec![PARAKEET.into()],
            ..Default::default()
        };
        assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
        assert!(test.start(false).is_empty());
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable(ALL_DISABLED.into())
        );
        // The saved engine takes over when it is switched on.
        assert_eq!(test.enable(PARAKEET, true), [format!("start {PARAKEET}")]);
    }

    #[test]
    fn a_dictation_keeps_the_engine_it_began_with_when_it_is_switched_off() {
        let mut test = Test::whisper();
        assert!(test.dictate().is_empty());
        assert_eq!(
            test.enable(WHISPER, false),
            [format!("save engine {PARAKEET}")]
        );
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 1, id: 1 }
        );
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Done)),
            ["stop 1".to_owned(), format!("start {PARAKEET}")]
        );
    }

    #[test]
    fn an_engine_switched_off_during_a_step_stops_after_it() {
        let mut test = Test::whisper();
        assert_eq!(test.choose_model("base"), ["save model base"]);
        assert_eq!(*test.setup.state(), ModelState::NotDownloaded);
        assert_eq!(test.press(ModelAction::Download), ["download base in 1"]);
        assert_eq!(
            test.enable(WHISPER, false),
            [format!("save engine {PARAKEET}")]
        );
        assert_eq!(
            test.finish(Outcome::Downloaded(Ok(()))),
            ["stop 1".to_owned(), format!("start {PARAKEET}")]
        );
    }

    #[test]
    fn the_last_engine_switched_off_while_unloaded_leaves_no_model() {
        let mut test = Test::unloaded_whisper();
        for id in [PARAKEET, GROQ, SERVER] {
            assert!(test.enable(id, false).is_empty());
        }
        assert!(test.enable(WHISPER, false).is_empty());
        assert!(test.setup.models().is_empty());
        assert!(test.setup.current_model().is_none());
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable(ALL_DISABLED.into())
        );
    }

    #[test]
    fn an_unloaded_engine_switched_off_starts_the_next() {
        let mut test = Test::unloaded_whisper();
        assert_eq!(
            test.enable(WHISPER, false),
            [
                format!("save engine {PARAKEET}"),
                format!("start {PARAKEET}")
            ]
        );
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
    fn a_recommendation_is_saved_once_its_model_is_loaded() {
        use crate::managed::{Restrictions, recommendation_saves};
        use tw_platform::policy::{Reading, validate};
        use tw_platform::settings::Settings;

        let recommend = |engine: &str, model: &str| {
            let policy = json!({"Recommended": {
                "TranscriptionProviderId": engine,
                "TranscriptionModelId": model,
            }});
            let serde_json::Value::Object(object) = policy else {
                unreachable!()
            };
            Restrictions::new(&validate(Reading::Object(object, Vec::new())))
        };
        let ready = |policy: &Restrictions, test: &Test, settings: &Settings| {
            policy
                .ready_recommendation(&test.setup, settings)
                .map(|(engine, model)| format!("{} {}", engine.manifest.id, model.id))
        };
        // Settings that cannot be written, as on a full disk.
        let blocker =
            std::env::temp_dir().join(format!("tw-setup-recommend-{}", std::process::id()));
        std::fs::write(&blocker, "").unwrap();
        let settings = || Settings::load_from(blocker.join("settings.json"));

        // A cloud engine: not before its key is saved and its model loaded.
        let groq = recommend(GROQ, "large");
        let mut stored = settings();
        let mut test = Test::found(GROQ);
        assert_eq!(ready(&groq, &test, &stored), None);
        let models = vec![model("turbo", true), model("large", true)];
        test.started(models, true, "large");
        assert!(test.configured(false, None).is_empty());
        assert_eq!(*test.setup.state(), ModelState::NeedsKey);
        assert_eq!(ready(&groq, &test, &stored), None);
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        test.finish(Outcome::KeySaved(Ok(())));
        assert_eq!(test.configured(true, None), ["load large in 1"]);
        assert_eq!(ready(&groq, &test, &stored), None);
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(ready(&groq, &test, &stored), Some(format!("{GROQ} large")));
        // Only once, also when the settings cannot be written.
        assert!(
            stored
                .set_values(recommendation_saves(GROQ, "large"))
                .is_err()
        );
        assert_eq!(ready(&groq, &test, &stored), None);

        // A local model that is not downloaded: once the user downloaded it
        // and it loaded.
        let whisper = recommend(WHISPER, "base");
        let stored = settings();
        let mut test = Test::found(WHISPER);
        let models = vec![model("tiny", true), model("base", false)];
        assert!(test.started(models, false, "base").is_empty());
        assert_eq!(*test.setup.state(), ModelState::NotDownloaded);
        assert_eq!(ready(&whisper, &test, &stored), None);
        assert_eq!(test.press(ModelAction::Download), ["download base in 1"]);
        assert_eq!(test.finish(Outcome::Downloaded(Ok(()))), ["load base in 1"]);
        assert_eq!(ready(&whisper, &test, &stored), None);
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(
            ready(&whisper, &test, &stored),
            Some(format!("{WHISPER} base"))
        );
        // Another model that loaded is not the recommendation.
        assert_eq!(
            test.choose_model("tiny"),
            ["save model tiny", "load tiny in 1"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(ready(&whisper, &test, &stored), None);
        std::fs::remove_file(blocker).unwrap();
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
    fn a_model_downloaded_for_files_loads_without_a_second_download() {
        let downloaded = |engine: &str, model: &str| Request::ModelDownloaded {
            engine: engine.to_owned(),
            model: model.to_owned(),
        };
        let mut test = Test::whisper();
        // Another engine's model, or a model that is not chosen, changes
        // nothing that runs.
        assert!(test.ask(downloaded(GROQ, "base")).is_empty());
        assert!(!test.setup.models()[2].installed);
        assert!(test.ask(downloaded(WHISPER, "base")).is_empty());
        assert!(test.setup.models()[2].installed);
        assert_eq!(*test.setup.state(), ModelState::Ready);
        assert_eq!(
            test.choose_model("base"),
            ["save model base", "load base in 1"]
        );

        // The chosen model, also after Dictation's own download of it
        // failed while files downloaded it.
        let mut test = Test::whisper();
        assert_eq!(test.choose_model("base"), ["save model base"]);
        assert_eq!(test.press(ModelAction::Download), ["download base in 1"]);
        let refused = Outcome::Downloaded(Err(CallError::Failed("files".into())));
        assert!(test.finish(refused).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Failed("files".into()));
        assert_eq!(test.ask(downloaded(WHISPER, "base")), ["load base in 1"]);
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Ready);
        // Once more changes nothing.
        assert!(test.ask(downloaded(WHISPER, "base")).is_empty());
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
    fn a_plugin_that_died_while_the_user_spoke_starts_again_for_the_dictation() {
        let mut test = Test::whisper();
        let id = test.setup.plugin_id().unwrap();
        test.setup.begin_dictation();
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 1, id }
        );
        // The transcription found the process gone before it began.
        assert_eq!(
            test.restart(id),
            ["stop 1".to_owned(), format!("start {WHISPER}")]
        );
        assert_eq!(test.dictation_plugin(), ForDictation::Loading);
        // Asking again, or about the old process, starts nothing more.
        assert!(test.restart(id).is_empty());
        assert_eq!(
            test.started(whisper_models(), false, "tiny"),
            ["load tiny in 2"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 2, id: 2 }
        );
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        assert!(test.setup.can_dictate());
        // Without a dictation, it is no restart for one.
        assert!(test.restart(2).is_empty());
        assert!(test.setup.can_dictate());
    }

    fn whisper_models() -> Vec<ModelInfo> {
        vec![
            model("tiny", true),
            model("small", true),
            model("base", false),
        ]
    }

    #[test]
    fn an_idle_local_model_unloads_and_loads_again_for_the_next_dictation() {
        let mut test = Test::whisper();
        let idle = test.setup.idle().expect("idle once loaded");
        assert_eq!(test.ask(Request::Unload(idle)), ["stop 1"]);
        assert_eq!(*test.setup.state(), ModelState::Unloaded);
        assert!(test.setup.settled());
        assert!(test.setup.plugin().is_none());
        assert!(test.setup.idle().is_none());
        // The pickers keep the models and the choice.
        assert_eq!(test.setup.models().len(), 3);
        assert_eq!(test.model_id(), Some("tiny"));
        // Neither the old timer nor news of the stopped plugin change it.
        assert!(test.ask(Request::Unload(idle)).is_empty());
        assert!(test.ask(Request::PluginLost(1)).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Unloaded);

        // A dictation can start at once; the model loads while it records.
        assert_eq!(test.dictate(), [format!("start {WHISPER}")]);
        assert_eq!(test.dictation_plugin(), ForDictation::Loading);
        assert_eq!(*test.setup.state(), ModelState::Loading);
        assert!(!test.setup.can_dictate());
        assert_eq!(
            test.started(whisper_models(), false, "tiny"),
            ["load tiny in 2"]
        );
        assert_eq!(test.dictation_plugin(), ForDictation::Loading);
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 2, id: 2 }
        );
        assert_eq!(*test.setup.state(), ModelState::Ready);
        // In use until the dictation ends.
        assert!(test.setup.idle().is_none());
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        assert_eq!(test.dictation_plugin(), ForDictation::None);
        assert!(test.setup.can_dictate());
        assert!(test.setup.idle().is_some());
    }

    #[test]
    fn a_dictation_restarts_the_wait_before_an_unload() {
        let mut test = Test::whisper();
        let before = test.setup.idle().unwrap();
        assert!(test.dictate().is_empty());
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 1, id: 1 }
        );
        assert!(test.setup.idle().is_none());
        // A timer that fires during the dictation unloads nothing.
        assert!(test.ask(Request::Unload(before)).is_empty());
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        // Nor does it after the dictation, which started the wait again.
        let after = test.setup.idle().unwrap();
        assert_ne!(before, after);
        assert!(test.ask(Request::Unload(before)).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Ready);
        assert_eq!(test.ask(Request::Unload(after)), ["stop 1"]);
    }

    #[test]
    fn unloading_after_each_dictation_loads_the_model_for_each() {
        // "Immediate": the app unloads the model as soon as it is idle.
        let mut test = Test::unloaded_whisper();
        for plugin in 2..5 {
            assert_eq!(test.dictate(), [format!("start {WHISPER}")]);
            assert_eq!(
                test.started(whisper_models(), false, "tiny"),
                [format!("load tiny in {plugin}")]
            );
            test.finish(Outcome::Loaded(Ok(())));
            assert_eq!(
                test.dictation_plugin(),
                ForDictation::Ready {
                    plugin,
                    id: u64::from(plugin)
                }
            );
            test.ask(Request::DictationEnded(Ending::Done));
            assert_eq!(test.unload(), [format!("stop {plugin}")]);
        }
    }

    #[test]
    fn a_cloud_engine_or_server_has_nothing_to_unload() {
        let test = Test::groq();
        assert!(test.setup.can_dictate());
        assert!(test.setup.idle().is_none());
        let test = Test::server();
        assert!(test.setup.can_dictate());
        assert!(test.setup.idle().is_none());
        let test = Test::parakeet();
        assert!(test.setup.idle().is_some());
    }

    #[test]
    fn a_choice_while_unloaded_loads_at_once() {
        // Another model of the same engine starts the plugin and loads it,
        // as on macOS.
        let mut test = Test::unloaded_whisper();
        assert_eq!(
            test.choose_model("small"),
            ["save model small".to_owned(), format!("start {WHISPER}")]
        );
        assert_eq!(*test.setup.state(), ModelState::Searching);
        assert_eq!(
            test.started(whisper_models(), false, "small"),
            ["load small in 2"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Ready);
        assert_eq!(test.model_id(), Some("small"));

        // Another engine.
        let mut test = Test::unloaded_whisper();
        assert_eq!(
            test.choose_engine(PARAKEET),
            [
                format!("save engine {PARAKEET}"),
                format!("start {PARAKEET}")
            ]
        );
        assert!(test.setup.models().is_empty());
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["load v3 in 2"]
        );
    }

    #[test]
    fn a_choice_during_a_reload_follows_when_the_dictation_ends() {
        // The dictation keeps the model it began with.
        let mut test = Test::unloaded_whisper();
        assert_eq!(test.dictate(), [format!("start {WHISPER}")]);
        assert_eq!(test.choose_model("small"), ["save model small"]);
        assert_eq!(
            test.started(whisper_models(), false, "small"),
            ["load tiny in 2"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 2, id: 2 }
        );
        // The window shows `small`, which is not loaded yet.
        assert_eq!(*test.setup.state(), ModelState::Loading);
        assert!(test.setup.idle().is_none());
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Done)),
            ["load small in 2"]
        );

        // And the engine it began with.
        let mut test = Test::unloaded_whisper();
        assert_eq!(test.dictate(), [format!("start {WHISPER}")]);
        assert_eq!(test.choose_engine(GROQ), [format!("save engine {GROQ}")]);
        assert_eq!(
            test.started(whisper_models(), false, "tiny"),
            ["load tiny in 2"]
        );
        test.finish(Outcome::Loaded(Ok(())));
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 2, id: 2 }
        );
        assert_eq!(*test.setup.state(), ModelState::Searching);
        assert_eq!(
            test.ask(Request::DictationEnded(Ending::Done)),
            ["stop 2".to_owned(), format!("start {GROQ}")]
        );
    }

    #[test]
    fn a_failed_reload_fails_the_dictation_and_waits_for_the_user() {
        let mut test = Test::unloaded_whisper();
        test.dictate();
        test.started(whisper_models(), false, "tiny");
        let failed = Outcome::Loaded(Err(CallError::Failed("bad file".into())));
        assert!(test.finish(failed).is_empty());
        let state = ModelState::Failed("bad file".into());
        assert_eq!(test.dictation_plugin(), ForDictation::Failed(state.clone()));
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        assert_eq!(*test.setup.state(), state);
        assert!(!test.setup.can_dictate());
        assert_eq!(test.press(ModelAction::Download), ["download tiny in 2"]);

        // The plugin crashes while it loads the model again: no restart on
        // its own.
        let mut test = Test::unloaded_whisper();
        test.dictate();
        test.started(whisper_models(), false, "tiny");
        assert_eq!(
            test.finish(Outcome::Loaded(Err(CallError::Lost))),
            ["stop 2"]
        );
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Failed(ModelState::Lost)
        );
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        assert_eq!(test.setup.button(), Some(ModelAction::Restart));

        // The plugin no longer lists the model as downloaded.
        let mut test = Test::unloaded_whisper();
        test.dictate();
        let models = vec![model("tiny", false), model("small", true)];
        assert!(test.started(models, false, "tiny").is_empty());
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Failed(ModelState::NotDownloaded)
        );
        test.ask(Request::DictationEnded(Ending::Done));
        assert_eq!(*test.setup.state(), ModelState::NotDownloaded);
    }

    #[test]
    fn a_cancelled_reload_still_loads_the_model() {
        let mut test = Test::unloaded_whisper();
        test.dictate();
        // Cancelled while the plugin starts: the dictation ends at once.
        assert!(test.ask(Request::DictationEnded(Ending::Done)).is_empty());
        assert_eq!(test.dictation_plugin(), ForDictation::None);
        assert_eq!(
            test.started(whisper_models(), false, "tiny"),
            ["load tiny in 2"]
        );
        test.finish(Outcome::Loaded(Ok(())));
        assert_eq!(*test.setup.state(), ModelState::Ready);
        // It unloads again after the next wait.
        assert_eq!(test.unload(), ["stop 2"]);
    }

    #[test]
    fn the_next_dictation_waits_for_a_reload_the_last_one_left() {
        // Too short: the dictation ends while the plugin starts again.
        let mut test = Test::unloaded_whisper();
        test.dictate();
        test.ask(Request::DictationEnded(Ending::Done));
        assert_eq!(*test.setup.state(), ModelState::Loading);
        assert!(test.setup.can_dictate());
        assert!(test.dictate().is_empty());
        assert_eq!(test.dictation_plugin(), ForDictation::Loading);
        assert_eq!(
            test.started(whisper_models(), false, "tiny"),
            ["load tiny in 2"]
        );
        // Again while the model loads.
        test.ask(Request::DictationEnded(Ending::Done));
        assert!(test.setup.can_dictate());
        test.dictate();
        test.finish(Outcome::Loaded(Ok(())));
        assert_eq!(
            test.dictation_plugin(),
            ForDictation::Ready { plugin: 2, id: 2 }
        );
        test.ask(Request::DictationEnded(Ending::Done));
        assert!(test.setup.can_dictate());

        // A choice since then is loaded first, as any choice is.
        let mut test = Test::unloaded_whisper();
        test.dictate();
        test.ask(Request::DictationEnded(Ending::Done));
        test.choose_model("small");
        assert!(!test.setup.can_dictate());
        assert_eq!(
            test.started(whisper_models(), false, "small"),
            ["load small in 2"]
        );
        assert!(!test.setup.can_dictate());

        // Nor does a later load count, once the reload is done.
        let mut test = Test::unloaded_whisper();
        test.dictate();
        test.ask(Request::DictationEnded(Ending::Done));
        test.started(whisper_models(), false, "tiny");
        test.finish(Outcome::Loaded(Ok(())));
        test.choose_model("small");
        test.choose_model("tiny");
        assert!(!test.setup.can_dictate());
    }

    #[test]
    fn a_reload_waits_for_a_key_that_is_saved() {
        let mut test = Test::unloaded_whisper();
        test.ask(Request::SaveKey {
            engine: GROQ.into(),
            key: Some("gsk_new".into()),
        });
        assert!(test.dictate().is_empty());
        assert_eq!(test.dictation_plugin(), ForDictation::Loading);
        assert_eq!(
            test.finish(Outcome::KeySaved(Ok(()))),
            [
                format!("saved Some(\"gsk_new\") for {GROQ}"),
                format!("start {WHISPER}")
            ]
        );
    }

    #[test]
    fn the_first_load_waits_for_a_dictation_when_models_unload() {
        // As on macOS, the model loads with the first dictation.
        let mut test = Test::engines(PARAKEET);
        assert_eq!(test.start(true), [format!("start {PARAKEET}")]);
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["stop 1"]
        );
        assert_eq!(*test.setup.state(), ModelState::Unloaded);
        assert!(test.setup.can_dictate());
        assert_eq!(test.dictate(), [format!("start {PARAKEET}")]);
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["load v3 in 2"]
        );

        // A model that is not downloaded waits for its download, and then
        // loads, as the user asked for it.
        let mut test = Test::engines(WHISPER);
        test.start(true);
        let models = vec![model("tiny", false)];
        assert!(test.started(models, false, "tiny").is_empty());
        assert_eq!(*test.setup.state(), ModelState::NotDownloaded);
        assert_eq!(test.press(ModelAction::Download), ["download tiny in 1"]);
        assert_eq!(test.finish(Outcome::Downloaded(Ok(()))), ["load tiny in 1"]);

        // An engine the user chooses while the first one starts loads.
        let mut test = Test::engines(WHISPER);
        test.start(true);
        test.choose_engine(PARAKEET);
        assert_eq!(
            test.started(whisper_models(), false, "tiny"),
            ["stop 1".to_owned(), format!("start {PARAKEET}")]
        );
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["load v3 in 2"]
        );

        // A cloud engine has nothing to unload and loads its model.
        let mut test = Test::engines(GROQ);
        test.start(true);
        test.started(vec![model("turbo", true)], true, "turbo");
        assert_eq!(test.configured(true, None), ["load turbo in 1"]);
    }

    #[test]
    fn auto_unload_uses_the_mac_values() {
        assert_eq!(AutoUnload::from_value(None), AutoUnload::After(600));
        assert_eq!(AutoUnload::from_value(Some(0)), AutoUnload::Never);
        assert_eq!(AutoUnload::from_value(Some(-1)), AutoUnload::Immediately);
        assert_eq!(AutoUnload::from_value(Some(1800)), AutoUnload::After(1800));
        // A value the picker does not offer.
        assert_eq!(AutoUnload::from_value(Some(42)), AutoUnload::DEFAULT);
        for choice in AutoUnload::ALL {
            assert_eq!(AutoUnload::from_value(Some(choice.value())), choice);
        }
        assert_eq!(AutoUnload::Never.delay(), None);
        assert_eq!(
            AutoUnload::Immediately.delay(),
            Some(Duration::from_millis(100))
        );
        assert_eq!(
            AutoUnload::After(120).delay(),
            Some(Duration::from_secs(120))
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
    fn a_new_default_model_leaves_users_with_theirs() {
        // Parakeet recommends Ultra, or v3 once that is downloaded.
        let parakeet = |ultra: bool, v3: bool| {
            [
                ModelInfo {
                    recommended: !v3,
                    ..model("ultra", ultra)
                },
                ModelInfo {
                    recommended: v3,
                    ..model("v3", v3)
                },
            ]
        };
        let (ultra, v3) = (Some(0), Some(1));
        // A new user gets Ultra.
        assert_eq!(pick_model(&parakeet(false, false), None), ultra);
        assert_eq!(pick_model(&parakeet(true, false), None), ultra);
        // Who has downloaded or chosen v3 keeps it.
        assert_eq!(pick_model(&parakeet(false, true), None), v3);
        assert_eq!(pick_model(&parakeet(true, true), None), v3);
        assert_eq!(pick_model(&parakeet(false, false), Some("v3")), v3);
        assert_eq!(pick_model(&parakeet(true, false), Some("v3")), v3);
        // And who has chosen Ultra keeps that.
        assert_eq!(pick_model(&parakeet(true, true), Some("ultra")), ultra);
    }

    #[test]
    fn a_title_names_the_engine_once() {
        let title = |engine: &str, name: &str| {
            ModelInfo {
                name: name.to_owned(),
                ..model("id", true)
            }
            .title(engine)
        };
        assert_eq!(title("OpenAI Whisper", "Base"), "OpenAI Whisper Base");
        assert_eq!(
            title("NVIDIA Parakeet", "NVIDIA Parakeet TDT 0.6B v3"),
            "NVIDIA Parakeet TDT 0.6B v3"
        );
        assert_eq!(
            title("NVIDIA Parakeet", "Parakeet Ultra 0.6B"),
            "Parakeet Ultra 0.6B"
        );
        assert_eq!(title("Groq", "Groqish"), "Groq Groqish");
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

    /// The engines of [`Test::engines`] with `change` applied, as a search
    /// again finds them after a plugin was installed, updated or removed.
    fn search_again(
        test: &mut Test,
        saved: &str,
        change: impl FnOnce(&mut Vec<InstalledPlugin>),
    ) -> Vec<String> {
        let mut engines = vec![
            plugin(PARAKEET, "local"),
            plugin(GROQ, "cloud"),
            plugin(SERVER, "configurable"),
            plugin(WHISPER, "local"),
        ];
        change(&mut engines);
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        test.finish(Outcome::Found(Ok(Found {
            engines,
            saved: Some(saved.into()),
            disabled: vec![],
            ..Default::default()
        })))
    }

    #[test]
    fn an_enforced_engine_takes_over_and_hands_back_without_saving() {
        let mut test = Test::parakeet();
        let engines = || {
            vec![
                plugin(PARAKEET, "local"),
                plugin(GROQ, "cloud"),
                plugin(SERVER, "configurable"),
                plugin(WHISPER, "local"),
            ]
        };
        // The managed settings enforce Whisper: every other engine is off.
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        let log = test.finish(Outcome::Found(Ok(Found {
            engines: engines(),
            saved: Some(WHISPER.into()),
            disabled: vec![PARAKEET.into(), GROQ.into(), SERVER.into()],
            reselect: true,
            restart: true,
            no_engine: None,
        })));
        assert_eq!(log, ["stop 1".to_owned(), format!("start {WHISPER}")]);
        assert_eq!(test.offered(), [WHISPER]);
        assert_eq!(
            test.started(vec![model("tiny", true)], false, "tiny"),
            ["load tiny in 2"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        // Without them, the saved engine comes back although Whisper is on.
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        let log = test.finish(Outcome::Found(Ok(Found {
            engines: engines(),
            saved: Some(PARAKEET.into()),
            disabled: vec![],
            reselect: true,
            restart: true,
            no_engine: None,
        })));
        assert_eq!(log, ["stop 2".to_owned(), format!("start {PARAKEET}")]);
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["load v3 in 3"]
        );
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Ready);
        // A search again without a reselect keeps the engine that runs.
        let log = search_again(&mut test, WHISPER, |_| {});
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(test.setup.engine_id(), Some(PARAKEET));
    }

    #[test]
    fn a_policy_for_another_model_of_the_engine_that_runs_starts_it_again() {
        // Whisper runs `tiny`, and the managed settings now enforce `small`.
        let mut test = Test::whisper();
        let engines = || {
            vec![
                plugin(PARAKEET, "local"),
                plugin(GROQ, "cloud"),
                plugin(SERVER, "configurable"),
                plugin(WHISPER, "local"),
            ]
        };
        let enforced = || Found {
            engines: engines(),
            saved: Some(WHISPER.into()),
            disabled: vec![PARAKEET.into(), GROQ.into(), SERVER.into()],
            reselect: true,
            restart: true,
            no_engine: None,
        };
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        let log = test.finish(Outcome::Found(Ok(enforced())));
        assert_eq!(log, ["stop 1".to_owned(), format!("start {WHISPER}")]);
        // The plugin lists only the enforced model now and picks it.
        assert!(test.setup.models().is_empty());
        assert_eq!(
            test.started(vec![model("small", true)], false, "small"),
            ["load small in 2"]
        );
        // A failure under the old policy holds no longer once it changes.
        let failed = Outcome::Loaded(Err(CallError::Failed("bad file".into())));
        assert!(test.finish(failed).is_empty());
        assert_eq!(*test.setup.state(), ModelState::Failed("bad file".into()));
        // Without the policy, the user's model comes back from the full list.
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        let log = test.finish(Outcome::Found(Ok(Found {
            engines: engines(),
            saved: Some(WHISPER.into()),
            disabled: vec![],
            reselect: true,
            restart: true,
            no_engine: None,
        })));
        assert_eq!(log, ["stop 2".to_owned(), format!("start {WHISPER}")]);
        let models = vec![
            model("tiny", true),
            model("small", true),
            model("base", false),
        ];
        assert_eq!(test.started(models, false, "tiny"), ["load tiny in 3"]);
        assert!(test.finish(Outcome::Loaded(Ok(()))).is_empty());
        assert_eq!(test.setup.models().len(), 3);
        assert_eq!(*test.setup.state(), ModelState::Ready);
        // A change of other managed settings keeps the plugin that runs.
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        let log = test.finish(Outcome::Found(Ok(Found {
            engines: engines(),
            saved: Some(WHISPER.into()),
            reselect: true,
            ..Default::default()
        })));
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(*test.setup.state(), ModelState::Ready);
    }

    #[test]
    fn says_why_the_managed_settings_leave_no_engine() {
        let mut test = Test::new();
        let found = Found {
            engines: vec![plugin(PARAKEET, "local")],
            saved: None,
            disabled: vec![PARAKEET.into()],
            no_engine: Some("Not allowed".into()),
            ..Default::default()
        };
        assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
        assert!(test.start(false).is_empty());
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable("Not allowed".into())
        );
    }

    /// A newer version of a plugin, as an update leaves it.
    fn updated(id: &str, locality: &str) -> InstalledPlugin {
        let mut plugin = plugin(id, locality);
        plugin.manifest.version = "0.1.1".into();
        plugin
    }

    #[test]
    fn a_new_plugin_leaves_the_running_engine_alone() {
        let mut test = Test::parakeet();
        let log = search_again(&mut test, PARAKEET, |engines| {
            engines.insert(0, plugin("com.example.new", "cloud"));
        });
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(*test.setup.state(), ModelState::Ready);
        assert!(test.setup.can_dictate());
        assert_eq!(test.offered().len(), 5);
        assert_eq!(test.setup.engine_id(), Some(PARAKEET));
        // The plugin that runs moved in the list and is still the engine's.
        assert_eq!(
            test.choose_engine(GROQ),
            [
                format!("save engine {GROQ}"),
                "stop 1".into(),
                format!("start {GROQ}")
            ]
        );
    }

    #[test]
    fn a_new_plugin_does_not_take_over_an_engine_never_saved() {
        // Groq is the only engine, chosen as the default and never saved.
        let mut test = Test::new();
        let found = Found {
            engines: vec![plugin(GROQ, "cloud")],
            saved: None,
            disabled: vec![],
            ..Default::default()
        };
        assert!(test.finish(Outcome::Found(Ok(found))).is_empty());
        assert_eq!(test.start(false), [format!("start {GROQ}")]);
        test.started(vec![model("turbo", true)], false, "turbo");
        test.finish(Outcome::Loaded(Ok(())));
        assert_eq!(*test.setup.state(), ModelState::Ready);
        // Parakeet comes in, first in the list, as the default engine.
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        let log = test.finish(Outcome::Found(Ok(Found {
            engines: vec![plugin(PARAKEET, "local"), plugin(GROQ, "cloud")],
            saved: None,
            disabled: vec![],
            ..Default::default()
        })));
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(test.setup.engine_id(), Some(GROQ));
        assert!(test.setup.can_dictate());
        // A fresh start would take the default engine, as before.
        let mut fresh = Test::new();
        fresh.finish(Outcome::Found(Ok(Found {
            engines: vec![plugin(PARAKEET, "local"), plugin(GROQ, "cloud")],
            saved: None,
            disabled: vec![],
            ..Default::default()
        })));
        assert_eq!(fresh.setup.engine_id(), Some(PARAKEET));
    }

    #[test]
    fn an_update_restarts_the_engines_plugin() {
        let mut test = Test::parakeet();
        let log = search_again(&mut test, PARAKEET, |engines| {
            engines[0] = updated(PARAKEET, "local");
        });
        assert_eq!(log, ["stop 1".to_owned(), format!("start {PARAKEET}")]);
        // The new plugin lists its models, and the chosen one loads again.
        assert_eq!(
            test.started(vec![model("v3", true)], false, "v3"),
            ["load v3 in 2"]
        );
    }

    #[test]
    fn an_update_of_another_plugin_leaves_the_engine_alone() {
        let mut test = Test::parakeet();
        let log = search_again(&mut test, PARAKEET, |engines| {
            engines[1] = updated(GROQ, "cloud");
        });
        assert!(log.is_empty(), "{log:?}");
        assert!(test.setup.can_dictate());
    }

    #[test]
    fn an_update_of_an_unloaded_engine_starts_its_new_plugin() {
        let mut test = Test::unloaded_whisper();
        let log = search_again(&mut test, WHISPER, |engines| {
            engines[3] = updated(WHISPER, "local");
        });
        assert_eq!(log, [format!("start {WHISPER}")]);
        // An unrelated change leaves an unloaded model unloaded.
        let mut test = Test::unloaded_whisper();
        let log = search_again(&mut test, WHISPER, |engines| {
            engines[1] = updated(GROQ, "cloud");
        });
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(*test.setup.state(), ModelState::Unloaded);
    }

    #[test]
    fn an_update_ends_a_failed_start() {
        let mut test = Test::found(GROQ);
        assert!(
            test.finish(Outcome::Started(Err("crashed".into())))
                .is_empty()
        );
        assert_eq!(
            *test.setup.state(),
            ModelState::Unavailable("crashed".into())
        );
        // Another plugin does not end it.
        let log = search_again(&mut test, GROQ, |engines| {
            engines[3] = updated(WHISPER, "local");
        });
        assert!(log.is_empty(), "{log:?}");
        let log = search_again(&mut test, GROQ, |engines| {
            engines[1] = updated(GROQ, "cloud");
        });
        assert_eq!(log, [format!("start {GROQ}")]);
    }

    #[test]
    fn removing_the_engine_hands_over_to_the_first_and_saves_it() {
        let mut test = Test::whisper();
        let log = search_again(&mut test, WHISPER, |engines| {
            engines.retain(|e| e.manifest.id != WHISPER);
        });
        // The user did not choose it, see `Effect::ReplaceEngine`.
        assert_eq!(
            log,
            [
                "stop 1".to_owned(),
                format!("replace engine {PARAKEET}"),
                format!("start {PARAKEET}")
            ]
        );
        assert_eq!(test.offered(), [PARAKEET, GROQ, SERVER]);
    }

    #[test]
    fn removing_the_last_engine_leaves_none_until_one_comes() {
        let mut test = Test::groq();
        assert_eq!(test.ask(Request::FindEngines), ["find"]);
        let none = "No speech engine is installed.";
        let log = test.finish(Outcome::Found(Err(none.into())));
        assert_eq!(log, ["stop 1"]);
        assert_eq!(*test.setup.state(), ModelState::Unavailable(none.into()));
        assert!(test.offered().is_empty());
        assert!(!test.setup.can_dictate());
        let log = search_again(&mut test, GROQ, |engines| engines.truncate(1));
        assert_eq!(log, [format!("start {PARAKEET}")]);
    }

    #[test]
    fn a_search_waits_for_the_dictation_and_the_step() {
        let mut test = Test::parakeet();
        assert!(test.dictate().is_empty());
        assert!(test.ask(Request::FindEngines).is_empty());
        assert_eq!(test.ask(Request::DictationEnded(Ending::Done)), ["find"]);
        let mut test = Test::found(PARAKEET);
        assert!(test.ask(Request::FindEngines).is_empty());
        assert_eq!(test.started(vec![model("v3", true)], false, "v3"), ["find"]);
        let log = search_again_found(&mut test, PARAKEET);
        assert_eq!(log, ["load v3 in 1"]);
    }

    /// Answers a search that already runs with the engines of [`Test::engines`].
    fn search_again_found(test: &mut Test, saved: &str) -> Vec<String> {
        let engines = vec![
            plugin(PARAKEET, "local"),
            plugin(GROQ, "cloud"),
            plugin(SERVER, "configurable"),
            plugin(WHISPER, "local"),
        ];
        test.finish(Outcome::Found(Ok(Found {
            engines,
            saved: Some(saved.into()),
            disabled: vec![],
            ..Default::default()
        })))
    }
}
