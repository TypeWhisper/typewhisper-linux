//! What the managed settings of `tw_platform::policy` mean for the app: which
//! plugins, engines, language models and downloads they refuse, the engine
//! and model and the language model they enforce or recommend, Launch at
//! Login, and what Advanced › Managed Settings lists. The rules and texts are
//! those of the macOS app.

use tw_platform::i18n::{tr, tr_with};
use tw_platform::policy::{self, Definition, OnLinux, Snapshot, Status, Value};
use tw_platform::settings::{self, Settings};
use tw_plugin_host::InstalledPlugin;
use tw_plugin_protocol::TranscriptionOptions;

use crate::engine_setup::{EngineSetup, ModelInfo, ModelState};

/// What a locked control says.
pub fn managed_text() -> String {
    tr("Managed by your organization.")
}

/// Whether the user chose an engine, and whether the recommended engine and
/// model were applied.
pub fn recommendation_state(settings: &Settings) -> (bool, bool) {
    (
        settings.string(settings::SELECTED_ENGINE).is_some(),
        settings.bool(
            settings::MANAGED_TRANSCRIPTION_RECOMMENDATION_APPLIED,
            false,
        ),
    )
}

/// What saving the recommended `engine` and `model` as the user's choice
/// writes, with the mark that the recommendation was applied, so it applies
/// once. The settings keep the values also when writing them fails, so a
/// recommendation that cannot be saved is tried once per session, not at
/// every change of the engine setup.
pub fn recommendation_saves(engine: &str, model: &str) -> Vec<(&'static str, serde_json::Value)> {
    vec![
        (settings::SELECTED_ENGINE, engine.into()),
        (settings::SELECTED_MODEL, model.into()),
        (
            settings::MANAGED_TRANSCRIPTION_RECOMMENDATION_APPLIED,
            true.into(),
        ),
    ]
}

/// Why something managed is refused for now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The file cannot be read, or the key that governs it is invalid.
    Blocked,
    /// `AllowedPlugins`.
    Plugin,
    /// `AllowedTranscriptionProviders`.
    Provider,
    /// `AllowCloudTranscription`.
    CloudAudio,
    /// `AllowCloudTextProcessing`.
    CloudText,
    PluginDownloads,
    ModelDownloads,
    /// The enforced engine is another one.
    Managed,
    /// The enforced engine is not installed.
    ProviderMissing,
    /// The user switched the enforced engine's plugin off.
    ProviderOff,
    /// The enforced engine does not list the enforced model.
    ModelMissing,
    /// `AllowedLlmProviders`, or a language model other than the enforced
    /// one.
    LlmProvider,
    /// The plugin of the enforced language model is not installed.
    LlmProviderMissing,
    /// The user switched the plugin of the enforced language model off.
    LlmProviderOff,
    /// The enforced language model names none of its plugin's providers.
    LlmProviderUnnamed,
    /// The enforced provider does not list the enforced model.
    LlmModelMissing,
}

impl Refusal {
    /// Every refusal, so that a refusal's text can be told from other
    /// reasons.
    pub const ALL: [Refusal; 16] = [
        Refusal::Blocked,
        Refusal::Plugin,
        Refusal::Provider,
        Refusal::CloudAudio,
        Refusal::CloudText,
        Refusal::PluginDownloads,
        Refusal::ModelDownloads,
        Refusal::Managed,
        Refusal::ProviderMissing,
        Refusal::ProviderOff,
        Refusal::ModelMissing,
        Refusal::LlmProvider,
        Refusal::LlmProviderMissing,
        Refusal::LlmProviderOff,
        Refusal::LlmProviderUnnamed,
        Refusal::LlmModelMissing,
    ];

    pub fn text(self) -> String {
        match self {
            Refusal::Blocked => tr("This waits until your organization's settings can be applied."),
            Refusal::Plugin => tr("Your organization does not allow this plugin."),
            Refusal::Provider => {
                tr("Your organization does not allow this transcription provider.")
            }
            Refusal::CloudAudio => tr(
                "Your organization does not allow audio to be transcribed outside this computer.",
            ),
            Refusal::CloudText => {
                tr("Your organization does not allow text to be processed outside this computer.")
            }
            Refusal::PluginDownloads => tr("Your organization does not allow plugin downloads."),
            Refusal::ModelDownloads => tr("Your organization does not allow model downloads."),
            Refusal::Managed => managed_text(),
            Refusal::ProviderMissing => {
                tr("The transcription provider your organization requires is not installed.")
            }
            Refusal::ProviderOff => {
                tr("The transcription provider your organization requires is turned off.")
            }
            Refusal::ModelMissing => tr(
                "The transcription model your organization requires is not offered by this provider.",
            ),
            Refusal::LlmProvider => {
                tr("Your organization does not allow this language model provider.")
            }
            Refusal::LlmProviderMissing => {
                tr("The language model provider your organization requires is not installed.")
            }
            Refusal::LlmProviderOff => {
                tr("The language model provider your organization requires is turned off.")
            }
            Refusal::LlmProviderUnnamed => tr(
                "Your organization's language model provider does not name one of this plugin's providers.",
            ),
            Refusal::LlmModelMissing => {
                tr("The language model your organization requires is not offered by this provider.")
            }
        }
    }
}

/// An engine and a model, as a policy names them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair {
    pub provider: String,
    pub model: String,
}

impl Pair {
    pub fn names_engine(&self, id: &str) -> bool {
        self.provider.eq_ignore_ascii_case(id)
    }

    /// Whether the engine's model with this ID is the one the pair names,
    /// in any letter case, as on macOS and Windows. A model whose ID adds
    /// `-int8` is the same model, quantized: Parakeet is
    /// `parakeet-tdt-0.6b-v3-int8` here and `parakeet-tdt-0.6b-v3` on macOS,
    /// so one policy names it on both.
    pub fn names_model(&self, id: &str) -> bool {
        const QUANTIZED: &str = "-int8";
        let without = id
            .len()
            .checked_sub(QUANTIZED.len())
            .and_then(|at| Some((id.get(..at)?, id.get(at..)?)))
            .filter(|(_, suffix)| suffix.eq_ignore_ascii_case(QUANTIZED))
            .map(|(model, _)| model);
        id.eq_ignore_ascii_case(&self.model)
            || without.is_some_and(|model| model.eq_ignore_ascii_case(&self.model))
    }

    /// The model the pair names among the `models` of the engine `engine`.
    pub fn pick<'a>(&self, engine: &str, models: &'a [ModelInfo]) -> Option<&'a ModelInfo> {
        if !self.names_engine(engine) {
            return None;
        }
        models.iter().find(|m| self.names_model(&m.id))
    }

    /// For a language model: the plugin ID, and the provider for
    /// `<plugin ID>:<provider ID>`, as macOS splits `LlmProviderId`.
    pub fn components(&self) -> (&str, Option<&str>) {
        match self.provider.split_once(':') {
            Some((plugin, provider)) => (plugin, Some(provider).filter(|p| !p.is_empty())),
            None => (&self.provider, None),
        }
    }
}

/// What the managed settings of one snapshot allow.
#[derive(Clone, Debug, PartialEq)]
pub struct Restrictions {
    allows_cloud_transcription: bool,
    allows_cloud_text: bool,
    /// `None` leaves the list open; an empty list allows nothing.
    allowed_transcription_providers: Option<Vec<String>>,
    allowed_llm_providers: Option<Vec<String>>,
    allowed_plugins: Option<Vec<String>>,
    allows_plugin_downloads: bool,
    allows_model_downloads: bool,
    /// The keys whose settings wait, see [`Snapshot::is_blocked`].
    blocked: Vec<&'static str>,
    enforced: Option<Pair>,
    /// The enforced pair is incomplete or invalid, or the file unreadable.
    pair_blocked: bool,
    recommended: Option<Pair>,
    /// The language model enforced for every workflow.
    llm_enforced: Option<Pair>,
    /// The enforced language model pair is incomplete or invalid, or the
    /// file unreadable.
    llm_pair_blocked: bool,
    llm_recommended: Option<Pair>,
}

impl Default for Restrictions {
    fn default() -> Self {
        Self::new(&Snapshot::default())
    }
}

const GOVERNED: &[&str] = &[
    policy::ALLOW_CLOUD_TRANSCRIPTION,
    policy::ALLOW_CLOUD_TEXT_PROCESSING,
    policy::ALLOWED_TRANSCRIPTION_PROVIDERS,
    policy::ALLOWED_LLM_PROVIDERS,
    policy::ALLOWED_PLUGINS,
    policy::ALLOW_PLUGIN_DOWNLOADS,
    policy::ALLOW_MODEL_DOWNLOADS,
];

impl Restrictions {
    pub fn new(snapshot: &Snapshot) -> Self {
        let allows = |key| {
            snapshot
                .enforced(key)
                .and_then(Value::boolean)
                .unwrap_or(true)
        };
        let list = |key| {
            snapshot
                .enforced(key)
                .and_then(Value::list)
                .map(<[String]>::to_vec)
        };
        let pair_of = |values: &std::collections::BTreeMap<String, Value>, (provider, model)| {
            let text = |key| values.get(key).and_then(Value::text).map(str::to_owned);
            Some(Pair {
                provider: text(provider)?,
                model: text(model)?,
            })
        };
        let pair = |values| {
            pair_of(
                values,
                (
                    policy::TRANSCRIPTION_PROVIDER_ID,
                    policy::TRANSCRIPTION_MODEL_ID,
                ),
            )
        };
        let llm = |values| pair_of(values, (policy::LLM_PROVIDER_ID, policy::LLM_MODEL_ID));
        Self {
            allows_cloud_transcription: allows(policy::ALLOW_CLOUD_TRANSCRIPTION),
            allows_cloud_text: allows(policy::ALLOW_CLOUD_TEXT_PROCESSING),
            allowed_transcription_providers: list(policy::ALLOWED_TRANSCRIPTION_PROVIDERS),
            allowed_llm_providers: list(policy::ALLOWED_LLM_PROVIDERS),
            allowed_plugins: list(policy::ALLOWED_PLUGINS),
            allows_plugin_downloads: allows(policy::ALLOW_PLUGIN_DOWNLOADS),
            allows_model_downloads: allows(policy::ALLOW_MODEL_DOWNLOADS),
            blocked: GOVERNED
                .iter()
                .copied()
                .filter(|key| snapshot.is_blocked(key))
                .collect(),
            enforced: pair(&snapshot.enforced),
            pair_blocked: snapshot.is_blocked(policy::TRANSCRIPTION_PROVIDER_ID)
                || snapshot.is_blocked(policy::TRANSCRIPTION_MODEL_ID),
            recommended: pair(&snapshot.recommended),
            llm_enforced: llm(&snapshot.enforced),
            llm_pair_blocked: snapshot.is_blocked(policy::LLM_PROVIDER_ID)
                || snapshot.is_blocked(policy::LLM_MODEL_ID),
            llm_recommended: llm(&snapshot.recommended),
        }
    }

    fn blocks(&self, key: &str) -> bool {
        self.blocked.contains(&key)
    }

    /// Whether these restrictions offer, enforce or recommend other engines
    /// than `other` does. The download keys and the language model keys
    /// alone change none.
    pub fn engines_differ(&self, other: &Self) -> bool {
        let engines = |r: &Self| Self {
            allows_plugin_downloads: true,
            allows_model_downloads: true,
            allowed_llm_providers: None,
            blocked: r
                .blocked
                .iter()
                .copied()
                .filter(|key| {
                    ![
                        policy::ALLOW_PLUGIN_DOWNLOADS,
                        policy::ALLOW_MODEL_DOWNLOADS,
                        policy::ALLOWED_LLM_PROVIDERS,
                    ]
                    .contains(key)
                })
                .collect(),
            llm_enforced: None,
            llm_pair_blocked: false,
            llm_recommended: None,
            ..r.clone()
        };
        engines(self) != engines(other)
    }

    /// Whether the engine and model these restrictions enforce, or
    /// recommend while that waits (see [`Self::waiting_recommendation`]),
    /// differ from those of `other`, so the engine that runs has to list and
    /// pick its models again. A recommendation that can no longer apply
    /// changes nothing.
    pub fn pairs_differ(&self, other: &Self, engine_chosen: bool, applied: bool) -> bool {
        self.enforced() != other.enforced()
            || self.locks_engine() != other.locks_engine()
            || self.waiting_recommendation(engine_chosen, applied)
                != other.waiting_recommendation(engine_chosen, applied)
    }

    /// The engine and model enforced for every dictation.
    pub fn enforced(&self) -> Option<&Pair> {
        self.enforced.as_ref().filter(|_| !self.pair_blocked)
    }

    /// The engine and model of a user who has not chosen one.
    pub fn recommended(&self) -> Option<&Pair> {
        self.recommended.as_ref()
    }

    /// The recommended engine and model while they wait to be applied: as
    /// on macOS, once, for a user who has not chosen an engine
    /// (`engine_chosen`), and not next to an enforced pair. They apply with
    /// their model downloaded, see [`Self::recommended_model`].
    pub fn waiting_recommendation(&self, engine_chosen: bool, applied: bool) -> Option<&Pair> {
        self.recommended()
            .filter(|_| !self.locks_engine() && !engine_chosen && !applied)
    }

    /// The model of the waiting recommendation among the `models` of the
    /// engine `engine`, once it is downloaded.
    pub fn recommended_model<'a>(
        &self,
        engine: &str,
        models: &'a [ModelInfo],
        engine_chosen: bool,
        applied: bool,
    ) -> Option<&'a ModelInfo> {
        self.waiting_recommendation(engine_chosen, applied)?
            .pick(engine, models)
            .filter(|m| m.installed)
    }

    /// Whether the engine `engine`, set up with its `model` loaded, is the
    /// waiting recommendation, which is then saved as the user's choice. As
    /// on macOS it waits for its model to be downloaded and its engine set
    /// up, such as a cloud engine with its key; here also for the model to
    /// load, so a model that does not load is not saved.
    pub fn recommendation_ready(
        &self,
        engine: &InstalledPlugin,
        model: &str,
        engine_chosen: bool,
        applied: bool,
    ) -> bool {
        let manifest = &engine.manifest;
        self.waiting_recommendation(engine_chosen, applied)
            .is_some_and(|pair| pair.names_engine(&manifest.id) && pair.names_model(model))
            && self
                .audio(
                    &manifest.id,
                    &manifest.locality,
                    &manifest.categories,
                    Some(model),
                )
                .is_none()
    }

    /// The engine and model of `setup` to save as the user's choice: the
    /// waiting recommendation, once the engine is set up and has loaded the
    /// model, see [`Self::recommendation_ready`]. `settings` tell whether
    /// the user chose an engine and whether the recommendation was applied.
    pub fn ready_recommendation<'a, P: Clone>(
        &self,
        setup: &'a EngineSetup<P>,
        settings: &Settings,
    ) -> Option<(&'a InstalledPlugin, &'a ModelInfo)> {
        let loaded = *setup.state() == ModelState::Ready && setup.is_set_up();
        let (engine, model) = setup
            .engine()
            .zip(setup.current_model())
            .filter(|_| loaded)?;
        let (chosen, applied) = recommendation_state(settings);
        self.recommendation_ready(engine, &model.id, chosen, applied)
            .then_some((engine, model))
    }

    /// Whether the engine and model are the policy's, so the pickers are
    /// locked and nothing the setup picks is saved as the user's choice.
    pub fn locks_engine(&self) -> bool {
        self.enforced.is_some() || self.pair_blocked
    }

    /// Why a plugin may not run or be installed at all: `AllowedPlugins`, or
    /// every function it has is refused by a cloud key while it does not
    /// run locally.
    pub fn plugin(&self, id: &str, locality: &str, categories: &[String]) -> Option<Refusal> {
        if let Some(refusal) = self.plugin_list(id) {
            return Some(refusal);
        }
        if locality == "local" || categories.is_empty() {
            return None;
        }
        let refusals: Vec<Option<Refusal>> = categories
            .iter()
            .map(|category| {
                if category == "transcription" {
                    self.cloud_audio(locality)
                } else {
                    self.cloud_text(locality)
                }
            })
            .collect();
        if refusals.iter().all(Option::is_some) {
            refusals[0]
        } else {
            None
        }
    }

    /// Why audio may not go to this plugin's engine: the lists and the
    /// cloud key, without the enforced pair. Engines are named by plugin
    /// ID; `<plugin ID>:<provider ID>` names a single provider of a plugin
    /// on macOS, which Linux does not tell apart, so it allows nothing here.
    pub fn transcription(&self, id: &str, locality: &str) -> Option<Refusal> {
        if let Some(refusal) = self.plugin_list(id) {
            return Some(refusal);
        }
        if self.blocks(policy::ALLOWED_TRANSCRIPTION_PROVIDERS) {
            return Some(Refusal::Blocked);
        }
        if let Some(allowed) = &self.allowed_transcription_providers
            && !allowed.iter().any(|entry| entry.eq_ignore_ascii_case(id))
        {
            return Some(Refusal::Provider);
        }
        self.cloud_audio(locality)
    }

    /// Why text may not go to this plugin: its plugin, and the cloud key
    /// for text while it does not run locally. As `textRefusal` on macOS.
    pub fn text(&self, id: &str, locality: &str, categories: &[String]) -> Option<Refusal> {
        self.plugin(id, locality, categories)
            .or_else(|| self.cloud_text(locality))
    }

    /// Why text may not go to the language model provider `provider` of
    /// this plugin: [`Self::text`], and `AllowedLlmProviders`. As
    /// `llmRefusal` on macOS, for a plugin that may run. Without the
    /// enforced pair, which takes the place of a workflow's choice.
    pub fn llm(
        &self,
        id: &str,
        provider: &str,
        locality: &str,
        categories: &[String],
    ) -> Option<Refusal> {
        self.plugin(id, locality, categories)
            .or_else(|| self.llm_list(id, Some(provider)))
            .or_else(|| self.cloud_text(locality))
    }

    /// Why none of this plugin's language models may get text, for its
    /// page: [`Self::text`], or `AllowedLlmProviders` names neither the
    /// plugin nor one of its providers.
    pub fn llm_plugin(&self, id: &str, locality: &str, categories: &[String]) -> Option<Refusal> {
        self.plugin(id, locality, categories)
            .or_else(|| self.llm_list(id, None))
            .or_else(|| self.cloud_text(locality))
    }

    /// Why a workflow's text may not go to the language model provider
    /// `provider` of this plugin right before it is sent: [`Self::llm`],
    /// and a blocked pair refuses every request. An enforced pair lets text
    /// go only to the provider and model it resolves to among the providers
    /// listed, which the app checks, as macOS checks a request against the
    /// resolved pair and not against its text.
    pub fn llm_request(
        &self,
        id: &str,
        provider: &str,
        locality: &str,
        categories: &[String],
    ) -> Option<Refusal> {
        if self.llm_pair_blocked {
            return Some(Refusal::Blocked);
        }
        self.llm(id, provider, locality, categories)
    }

    /// The language model enforced for every workflow, and why it cannot be
    /// applied: a blocked pair.
    pub fn llm_pair(&self) -> Option<Result<&Pair, Refusal>> {
        if self.llm_pair_blocked {
            return Some(Err(Refusal::Blocked));
        }
        self.llm_enforced.as_ref().map(Ok)
    }

    /// The language model of a user who has not chosen a default one.
    pub fn llm_recommended(&self) -> Option<&Pair> {
        self.llm_recommended.as_ref()
    }

    /// Whether the language model is the policy's, so the pickers of
    /// workflows are locked. They keep the user's choices, which count
    /// again once the pair is gone, as on macOS.
    pub fn locks_llm(&self) -> bool {
        self.llm_enforced.is_some() || self.llm_pair_blocked
    }

    /// Why an engine is not offered: [`Self::transcription`], and with an
    /// enforced pair every other engine.
    pub fn engine(&self, id: &str, locality: &str) -> Option<Refusal> {
        if self.pair_blocked {
            return Some(Refusal::Blocked);
        }
        if let Some(pair) = &self.enforced
            && !pair.names_engine(id)
        {
            return Some(Refusal::Managed);
        }
        self.transcription(id, locality)
    }

    /// Why audio may not go to this engine's `model` now: its plugin, the
    /// lists, the cloud key and the enforced pair, also any other model of
    /// the enforced engine, or a model that is not known (`None`). macOS
    /// puts the enforced model in place of any other at every transcription.
    /// As there, this is checked where audio is sent, so a change applies to
    /// a dictation or a batch of files that already runs.
    pub fn audio(
        &self,
        id: &str,
        locality: &str,
        categories: &[String],
        model: Option<&str>,
    ) -> Option<Refusal> {
        self.plugin(id, locality, categories)
            .or_else(|| self.engine(id, locality))
            .or_else(|| {
                let pair = self.enforced()?;
                (!model.is_some_and(|model| pair.names_model(model))).then_some(Refusal::Managed)
            })
    }

    /// Why a request for audio is refused before the audio is sent:
    /// [`Self::audio`] once the engine has a model. While the engine starts,
    /// and after a restart, it has none yet; then only the plugin and the
    /// engine count, so the request waits for the model or hears that it
    /// loads. [`Self::audio`] checks the model right before the audio goes
    /// to the engine.
    pub fn audio_so_far(
        &self,
        id: &str,
        locality: &str,
        categories: &[String],
        model: Option<&str>,
    ) -> Option<Refusal> {
        match model {
            Some(_) => self.audio(id, locality, categories, model),
            None => self
                .plugin(id, locality, categories)
                .or_else(|| self.engine(id, locality)),
        }
    }

    /// `options` as they may go with audio to an engine of this locality:
    /// without the dictionary terms where the cloud key for text keeps text
    /// on the computer and the engine does not run on it. The terms are
    /// text, so `AllowCloudTextProcessing` decides, not
    /// `AllowCloudTranscription`. As `allowsPromptText` on macOS, which
    /// leaves out the prompt and the term hints.
    pub fn sendable_options(
        &self,
        locality: &str,
        mut options: TranscriptionOptions,
    ) -> TranscriptionOptions {
        if self.cloud_text(locality).is_some() {
            options.prompt = None;
        }
        options
    }

    /// What a dictation may send to `running`, the engine that runs and the
    /// model it has loaded, checked right before its audio goes: why
    /// [`Self::audio`] refuses it, else `options` as
    /// [`Self::sendable_options`] leaves them for the engine. Without an
    /// engine that runs, nothing is refused and the engine counts as not
    /// local. Recovered recordings and the API's transcriptions go the same
    /// way.
    pub fn dictation_options(
        &self,
        running: Option<(&InstalledPlugin, Option<&str>)>,
        options: TranscriptionOptions,
    ) -> Result<TranscriptionOptions, Refusal> {
        let Some((engine, model)) = running else {
            return Ok(self.sendable_options("", options));
        };
        let manifest = &engine.manifest;
        match self.audio(
            &manifest.id,
            &manifest.locality,
            &manifest.categories,
            model,
        ) {
            Some(refusal) => Err(refusal),
            None => Ok(self.sendable_options(&manifest.locality, options)),
        }
    }

    /// Why the enforced pair cannot be used, from what is installed: each
    /// engine's ID, locality and whether the user has its plugin on. The
    /// model is checked once the engine lists its models, see
    /// [`Self::model_problem`].
    pub fn pair_problem<'a>(
        &self,
        engines: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    ) -> Option<Refusal> {
        if self.pair_blocked {
            return Some(Refusal::Blocked);
        }
        let pair = self.enforced.as_ref()?;
        let Some((id, locality, on)) = engines.into_iter().find(|(id, ..)| pair.names_engine(id))
        else {
            return Some(Refusal::ProviderMissing);
        };
        if let Some(refusal) = self.transcription(id, locality) {
            return Some(refusal);
        }
        (!on).then_some(Refusal::ProviderOff)
    }

    /// Whether the enforced engine, once started, lacks the enforced model.
    pub fn model_problem<'a>(
        &self,
        engine: &str,
        models: impl IntoIterator<Item = &'a str>,
    ) -> Option<Refusal> {
        let pair = self.enforced()?;
        let mut models = models.into_iter().peekable();
        // Before the plugin listed its models there is nothing to tell.
        models.peek()?;
        (pair.names_engine(engine) && !models.any(|m| pair.names_model(m)))
            .then_some(Refusal::ModelMissing)
    }

    pub fn plugin_downloads(&self) -> Option<Refusal> {
        if self.blocks(policy::ALLOW_PLUGIN_DOWNLOADS) {
            Some(Refusal::Blocked)
        } else {
            (!self.allows_plugin_downloads).then_some(Refusal::PluginDownloads)
        }
    }

    pub fn model_downloads(&self) -> Option<Refusal> {
        if self.blocks(policy::ALLOW_MODEL_DOWNLOADS) {
            Some(Refusal::Blocked)
        } else {
            (!self.allows_model_downloads).then_some(Refusal::ModelDownloads)
        }
    }

    /// `AllowedLlmProviders`, as on macOS: an entry names a plugin, which
    /// covers each of its providers, or one provider as
    /// `<plugin ID>:<provider ID>`, in any letter case. Without `provider`,
    /// whether an entry names the plugin or one of its providers.
    fn llm_list(&self, id: &str, provider: Option<&str>) -> Option<Refusal> {
        if self.blocks(policy::ALLOWED_LLM_PROVIDERS) {
            return Some(Refusal::Blocked);
        }
        let allowed = self.allowed_llm_providers.as_ref()?;
        let names = |entry: &str| {
            if entry.eq_ignore_ascii_case(id) {
                return true;
            }
            let Some((plugin, named)) = entry.split_once(':') else {
                return false;
            };
            plugin.eq_ignore_ascii_case(id)
                && match provider {
                    Some(provider) => named.eq_ignore_ascii_case(provider),
                    None => !named.is_empty(),
                }
        };
        (!allowed.iter().any(|entry| names(entry))).then_some(Refusal::LlmProvider)
    }

    fn plugin_list(&self, id: &str) -> Option<Refusal> {
        if self.blocks(policy::ALLOWED_PLUGINS) {
            return Some(Refusal::Blocked);
        }
        let allowed = self.allowed_plugins.as_ref()?;
        (!allowed.iter().any(|entry| entry.eq_ignore_ascii_case(id))).then_some(Refusal::Plugin)
    }

    /// Cloud, configurable and unknown localities are all refused: only
    /// `local` is known to stay on the computer.
    fn cloud_audio(&self, locality: &str) -> Option<Refusal> {
        if self.blocks(policy::ALLOW_CLOUD_TRANSCRIPTION) {
            return Some(Refusal::Blocked);
        }
        (!self.allows_cloud_transcription && locality != "local").then_some(Refusal::CloudAudio)
    }

    fn cloud_text(&self, locality: &str) -> Option<Refusal> {
        if self.blocks(policy::ALLOW_CLOUD_TEXT_PROCESSING) {
            return Some(Refusal::Blocked);
        }
        (!self.allows_cloud_text && locality != "local").then_some(Refusal::CloudText)
    }
}

/// What Launch at Login does under a policy, as on macOS: an enforced value
/// locks the switch and sets it, after the state before is kept; once the
/// value is gone, that state comes back. A recommendation applies once, to
/// a user who has neither chosen nor finished setup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LaunchPlan {
    pub locked: bool,
    /// The state to set.
    pub set: Option<bool>,
    /// Keep this as the state before enforcement.
    pub retain: Option<bool>,
    /// The kept state is restored; forget it once that worked.
    pub restores: bool,
    /// Note that the recommendation was applied.
    pub recommendation_applied: bool,
}

/// What the app knows about Launch at Login, for [`launch_plan`].
#[derive(Clone, Copy, Debug, Default)]
pub struct LaunchState {
    /// TypeWhisper starts at login now.
    pub current: bool,
    /// The state kept before enforcement, `managedLaunchAtLoginRetainedState`.
    pub retained: Option<bool>,
    /// The user switched it, `launchAtLoginUserChoice`.
    pub user_chose: bool,
    /// `setupWizardCompleted`.
    pub setup_completed: bool,
    /// `managedLaunchAtLoginRecommendationApplied`.
    pub recommendation_applied: bool,
}

pub fn launch_plan(snapshot: &Snapshot, state: LaunchState) -> LaunchPlan {
    let key = policy::LAUNCH_AT_LOGIN;
    let enforced = snapshot.enforced(key).and_then(Value::boolean);
    let mut plan = LaunchPlan {
        locked: snapshot.is_blocked(key) || enforced.is_some(),
        ..LaunchPlan::default()
    };
    if snapshot.is_blocked(key) {
        return plan;
    }
    if let Some(enforced) = enforced {
        // Kept before anything changes, so a failed change can still be undone.
        if state.retained.is_none() {
            plan.retain = Some(state.current);
        }
        plan.set = Some(enforced);
        return plan;
    }
    if let Some(retained) = state.retained {
        plan.set = Some(retained);
        plan.restores = true;
        return plan;
    }
    let recommended = snapshot.recommended(key).and_then(Value::boolean);
    if let Some(recommended) = recommended
        && !state.setup_completed
        && !state.user_chose
        && !state.recommendation_applied
    {
        plan.recommendation_applied = true;
        plan.set = Some(recommended);
    }
    plan
}

/// `SkipOnboardingWhenReady`, as on macOS: only an enforced `true` that can
/// be read keeps the setup wizard closed while the app can dictate.
pub fn skips_onboarding_when_ready(snapshot: &Snapshot) -> bool {
    let key = policy::SKIP_ONBOARDING_WHEN_READY;
    !snapshot.is_blocked(key) && snapshot.enforced(key).and_then(Value::boolean) == Some(true)
}

/// `SuppressOptionalPrompts`, as on macOS and Windows: enforced or
/// recommended, as no setting of the user's competes with it, it hides
/// prompts the app does not need, such as Home's hint on commercial terms.
/// An enforced value that is invalid hides them as well, as on Windows.
/// While the file cannot be read, the values read before it apply.
pub fn suppresses_optional_prompts(snapshot: &Snapshot) -> bool {
    let key = policy::SUPPRESS_OPTIONAL_PROMPTS;
    snapshot.invalid_enforced.contains(key)
        || snapshot
            .enforced(key)
            .or_else(|| snapshot.recommended(key))
            .and_then(Value::boolean)
            == Some(true)
}

/// One line of Managed Settings: a key, where it is set and its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub name: &'static str,
    pub scope: String,
    pub value: String,
    pub invalid: bool,
}

/// Managed Settings shows while anything is managed or reported, so the
/// Advanced page of an unmanaged computer stays short.
pub fn is_visible(snapshot: &Snapshot) -> bool {
    snapshot.is_managed() || !snapshot.issues.is_empty() || snapshot.status == Status::Unreadable
}

pub fn summary(snapshot: &Snapshot) -> String {
    if snapshot.status == Status::Unreadable {
        tr(
            "The managed settings could not be read. Managed features wait until they can be read again.",
        )
    } else if snapshot.is_managed() {
        tr("Your organization manages these settings on this computer.")
    } else {
        tr("No settings are managed on this computer.")
    }
}

/// A line for each enforced, invalid enforced and recommended value, in the
/// order of the documentation.
pub fn rows(snapshot: &Snapshot) -> Vec<Row> {
    let mut rows = Vec::new();
    for definition in policy::DEFINITIONS {
        let name = definition.name;
        if let Some(value) = snapshot.enforced(name) {
            rows.push(Row {
                name,
                scope: tr("Enforced"),
                value: display(value, definition),
                invalid: false,
            });
        } else if snapshot.invalid_enforced.contains(name) {
            rows.push(Row {
                name,
                scope: tr("Enforced"),
                value: tr("Invalid value; the setting stays blocked"),
                invalid: true,
            });
        }
        if let Some(value) = snapshot.recommended(name) {
            rows.push(Row {
                name,
                scope: tr("Recommended"),
                value: display(value, definition),
                invalid: false,
            });
        }
    }
    rows
}

/// The findings in the file, then the keys the Linux app does not use.
/// Technical English for administrators, as on macOS.
pub fn problems(snapshot: &Snapshot) -> Vec<String> {
    let mut problems: Vec<String> = snapshot.issues.iter().map(|i| i.message.clone()).collect();
    for definition in policy::DEFINITIONS {
        let name = definition.name;
        let set = snapshot.enforced(name).is_some()
            || snapshot.recommended(name).is_some()
            || snapshot.invalid_enforced.contains(name);
        match definition.on_linux {
            _ if !set => {}
            OnLinux::Applies => {}
            OnLinux::NotYet => problems.push(format!(
                "{name} has no effect yet: TypeWhisper for Linux does not have the feature it controls."
            )),
            OnLinux::Never => {
                problems.push(format!("{name} does not apply to TypeWhisper for Linux and is ignored."))
            }
        }
    }
    problems
}

fn display(value: &Value, definition: &Definition) -> String {
    if definition.sensitive {
        return "••••••".to_owned();
    }
    match value {
        Value::Boolean(true) => tr("On"),
        Value::Boolean(false) => tr("Off"),
        Value::Enumeration(number) => match (definition.name, number) {
            (policy::UPDATE_MODE, 0) => tr("External"),
            (policy::UPDATE_MODE, 1) => tr("Check only"),
            (policy::UPDATE_MODE, 2) => tr("User-initiated"),
            (policy::UPDATE_CHANNEL, 0) => tr("Stable"),
            (policy::UPDATE_CHANNEL, 1) => tr("Daily"),
            (policy::UPDATE_CHANNEL, 2) => tr("Release Candidate"),
            _ => number.to_string(),
        },
        Value::Text(text) => text.clone(),
        Value::List(items) if items.is_empty() => tr("None"),
        Value::List(items) => items.join(", "),
    }
}

/// "Last checked 14:05:12".
pub fn last_checked(time: &str) -> String {
    tr_with("Last checked {time}", &[("time", time)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value as Json, json};
    use tw_platform::policy::{Reading, validate};

    fn snapshot(value: Json) -> Snapshot {
        let Json::Object(object) = value else {
            panic!("not an object");
        };
        validate(Reading::Object(object, Vec::new()))
    }

    fn restrictions(value: Json) -> Restrictions {
        Restrictions::new(&snapshot(value))
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn all_lists_every_refusal_once() {
        // A new refusal fails to build here until it is in `ALL`.
        let place = |refusal| match refusal {
            Refusal::Blocked => 0,
            Refusal::Plugin => 1,
            Refusal::Provider => 2,
            Refusal::CloudAudio => 3,
            Refusal::CloudText => 4,
            Refusal::PluginDownloads => 5,
            Refusal::ModelDownloads => 6,
            Refusal::Managed => 7,
            Refusal::ProviderMissing => 8,
            Refusal::ProviderOff => 9,
            Refusal::ModelMissing => 10,
            Refusal::LlmProvider => 11,
            Refusal::LlmProviderMissing => 12,
            Refusal::LlmProviderOff => 13,
            Refusal::LlmProviderUnnamed => 14,
            Refusal::LlmModelMissing => 15,
        };
        for (index, refusal) in Refusal::ALL.into_iter().enumerate() {
            assert_eq!(place(refusal), index);
        }
    }

    #[test]
    fn an_unmanaged_computer_allows_everything() {
        let r = Restrictions::default();
        assert_eq!(
            r.plugin(
                "com.typewhisper.groq",
                "cloud",
                &strings(&["transcription"])
            ),
            None
        );
        assert_eq!(r.engine("com.typewhisper.groq", "cloud"), None);
        assert_eq!(r.plugin_downloads(), None);
        assert_eq!(r.model_downloads(), None);
        assert!(!r.locks_engine());
        assert_eq!(r.pair_problem([]), None);
    }

    #[test]
    fn local_only_refuses_cloud_and_configurable_engines() {
        let r = restrictions(json!({"AllowCloudTranscription": false}));
        let transcription = strings(&["transcription"]);
        assert_eq!(r.engine("com.typewhisper.parakeet", "local"), None);
        assert_eq!(
            r.engine("com.typewhisper.groq", "cloud"),
            Some(Refusal::CloudAudio)
        );
        assert_eq!(r.engine("x", "configurable"), Some(Refusal::CloudAudio));
        assert_eq!(r.engine("x", ""), Some(Refusal::CloudAudio));
        // Groq does nothing else, so it is refused as a whole.
        assert_eq!(
            r.plugin("com.typewhisper.groq", "cloud", &transcription),
            Some(Refusal::CloudAudio)
        );
        // OpenAI Compatible also offers language models, which stay allowed.
        let both = strings(&["transcription", "llm"]);
        assert_eq!(
            r.plugin("com.typewhisper.openai-compatible", "configurable", &both),
            None
        );
        let r = restrictions(
            json!({"AllowCloudTranscription": false, "AllowCloudTextProcessing": false}),
        );
        assert_eq!(
            r.plugin("com.typewhisper.openai-compatible", "configurable", &both),
            Some(Refusal::CloudAudio)
        );
    }

    #[test]
    fn the_cloud_language_model_plugins_are_refused_by_their_manifests() {
        let manifest =
            |json: &str| serde_json::from_str::<tw_plugin_protocol::Manifest>(json).unwrap();
        let claude = manifest(include_str!("../../../plugins/claude/manifest.json"));
        let cerebras = manifest(include_str!("../../../plugins/cerebras/manifest.json"));
        let groq = manifest(include_str!("../../../plugins/groq/manifest.json"));
        let openai = manifest(include_str!("../../../plugins/openai/manifest.json"));
        let gemini = manifest(include_str!("../../../plugins/gemini/manifest.json"));
        let mistral = manifest(include_str!("../../../plugins/mistral/manifest.json"));
        let openrouter = manifest(include_str!("../../../plugins/openrouter/manifest.json"));
        let xai = manifest(include_str!("../../../plugins/xai/manifest.json"));
        let compatible = manifest(include_str!(
            "../../../plugins/openai-compatible/manifest.json"
        ));
        let transcribing = [&groq, &openai, &gemini, &mistral, &openrouter, &xai];
        let all = [
            &claude,
            &cerebras,
            &groq,
            &openai,
            &gemini,
            &mistral,
            &openrouter,
            &xai,
            &compatible,
        ];
        let text = |r: &Restrictions, m: &tw_plugin_protocol::Manifest| {
            r.text(&m.id, &m.locality, &m.categories)
        };
        let plugin = |r: &Restrictions, m: &tw_plugin_protocol::Manifest| {
            r.plugin(&m.id, &m.locality, &m.categories)
        };
        let open = Restrictions::default();
        for m in all {
            assert_eq!(text(&open, m), None, "{}", m.id);
        }
        // Without cloud text, no text goes to any of them, as to OpenAI
        // Compatible.
        let r = restrictions(json!({"AllowCloudTextProcessing": false}));
        for m in all {
            assert_eq!(text(&r, m), Some(Refusal::CloudText), "{}", m.id);
        }
        // Claude and Cerebras do nothing else, so they are refused as a
        // whole; the others and OpenAI Compatible still transcribe.
        assert_eq!(plugin(&r, &claude), Some(Refusal::CloudText));
        assert_eq!(plugin(&r, &cerebras), Some(Refusal::CloudText));
        for m in transcribing {
            assert_eq!(plugin(&r, m), None, "{}", m.id);
        }
        assert_eq!(plugin(&r, &compatible), None);
        // A list of plugins without them refuses them.
        let listed = restrictions(json!({"AllowedPlugins": ["com.typewhisper.parakeet"]}));
        for m in all {
            assert_eq!(text(&listed, m), Some(Refusal::Plugin), "{}", m.id);
            assert_eq!(plugin(&listed, m), Some(Refusal::Plugin), "{}", m.id);
        }
        let claude_only = restrictions(json!({"AllowedPlugins": ["com.typewhisper.claude"]}));
        assert_eq!(text(&claude_only, &claude), None);
        assert_eq!(text(&claude_only, &groq), Some(Refusal::Plugin));
    }

    #[test]
    fn text_goes_only_to_plugins_on_the_computer_without_cloud_text() {
        let llm = strings(&["llm"]);
        let both = strings(&["transcription", "llm"]);
        let compatible = "com.typewhisper.openai-compatible";
        let open = Restrictions::default();
        assert_eq!(open.text(compatible, "configurable", &both), None);
        let r = restrictions(json!({"AllowCloudTextProcessing": false}));
        assert_eq!(r.text("local.llm", "local", &llm), None);
        // As on macOS, only `local` counts as on the computer.
        assert_eq!(
            r.text(compatible, "configurable", &both),
            Some(Refusal::CloudText)
        );
        assert_eq!(r.text("cloud.llm", "cloud", &llm), Some(Refusal::CloudText));
        // Its engine still runs.
        assert_eq!(r.plugin(compatible, "configurable", &both), None);
        assert_eq!(r.engine(compatible, "configurable"), None);
        // A value that cannot be read refuses until it can, also locally.
        let broken = restrictions(json!({"AllowCloudTextProcessing": "no"}));
        assert_eq!(
            broken.text("local.llm", "local", &llm),
            Some(Refusal::Blocked)
        );
        let listed = restrictions(json!({"AllowedPlugins": ["com.typewhisper.parakeet"]}));
        assert_eq!(
            listed.text(compatible, "configurable", &both),
            Some(Refusal::Plugin)
        );
    }

    #[test]
    fn audio_is_refused_where_it_is_sent() {
        let transcription = strings(&["transcription"]);
        let open = Restrictions::default();
        assert_eq!(
            open.audio("com.typewhisper.groq", "cloud", &transcription, None),
            None
        );
        let local = restrictions(json!({"AllowCloudTranscription": false}));
        assert_eq!(
            local.audio(
                "com.typewhisper.groq",
                "cloud",
                &transcription,
                Some("whisper-large-v3")
            ),
            Some(Refusal::CloudAudio)
        );
        assert_eq!(
            local.audio("com.typewhisper.parakeet", "local", &transcription, None),
            None
        );
        // Another enforced engine, a plugin outside the list, a file that
        // cannot be read.
        let enforced = restrictions(json!({
            "TranscriptionProviderId": "com.typewhisper.parakeet",
            "TranscriptionModelId": "parakeet-tdt-0.6b-v3",
        }));
        assert_eq!(
            enforced.audio("com.typewhisper.groq", "cloud", &transcription, None),
            Some(Refusal::Managed)
        );
        let listed = restrictions(json!({"AllowedPlugins": ["com.typewhisper.parakeet"]}));
        assert_eq!(
            listed.audio("com.typewhisper.whisper-cpp", "local", &transcription, None),
            Some(Refusal::Plugin)
        );
        let unreadable = Restrictions::new(&validate(Reading::Unreadable("x".to_owned())));
        assert_eq!(
            unreadable.audio("com.typewhisper.parakeet", "local", &transcription, None),
            Some(Refusal::Blocked)
        );
    }

    #[test]
    fn dictionary_terms_stay_on_the_computer_without_cloud_text() {
        let asked = TranscriptionOptions {
            language: Some("de".to_owned()),
            translate: true,
            prompt: Some("TypeWhisper, Parakeet".to_owned()),
            ..TranscriptionOptions::default()
        };
        let sent = |r: &Restrictions, locality: &str| r.sendable_options(locality, asked.clone());
        let without_terms = TranscriptionOptions {
            prompt: None,
            ..asked.clone()
        };
        let open = Restrictions::default();
        for locality in ["local", "cloud", "configurable", ""] {
            assert_eq!(sent(&open, locality), asked, "{locality}");
        }
        let text = restrictions(json!({"AllowCloudTextProcessing": false}));
        assert_eq!(sent(&text, "local"), asked);
        // As on macOS, only `local` counts as on the computer. The audio
        // still goes, with the language and the task.
        for locality in ["cloud", "configurable", ""] {
            assert_eq!(sent(&text, locality), without_terms, "{locality}");
        }
        assert_eq!(text.engine("com.typewhisper.groq", "cloud"), None);
        // Only the cloud key for text decides.
        let audio = restrictions(json!({"AllowCloudTranscription": false}));
        assert_eq!(sent(&audio, "cloud"), asked);
        // A value that cannot be read keeps them until it can, also locally.
        let broken = restrictions(json!({"AllowCloudTextProcessing": "no"}));
        assert_eq!(sent(&broken, "local"), without_terms);
        let unreadable = Restrictions::new(&validate(Reading::Unreadable("x".to_owned())));
        assert_eq!(sent(&unreadable, "local"), without_terms);
    }

    #[test]
    fn a_dictation_sends_the_terms_only_where_text_may_go() {
        let asked = TranscriptionOptions {
            language: Some("en".to_owned()),
            prompt: Some("TypeWhisper".to_owned()),
            ..TranscriptionOptions::default()
        };
        let without_terms = TranscriptionOptions {
            prompt: None,
            ..asked.clone()
        };
        let groq = engine("com.typewhisper.groq", "cloud");
        let whisper = engine("com.typewhisper.whisper-cpp", "local");
        let cloud = Some((&groq, Some("whisper-large-v3")));
        let local = Some((&whisper, Some("small")));
        // Dictations, recovered recordings and the API's transcriptions
        // send the terms only to an engine that may get text.
        let text = restrictions(json!({"AllowCloudTextProcessing": false}));
        assert_eq!(
            text.dictation_options(cloud, asked.clone()),
            Ok(without_terms.clone())
        );
        assert_eq!(
            text.dictation_options(local, asked.clone()),
            Ok(asked.clone())
        );
        // Without an engine that runs, it is not known to be local.
        assert_eq!(
            text.dictation_options(None, asked.clone()),
            Ok(without_terms)
        );
        let open = Restrictions::default();
        assert_eq!(
            open.dictation_options(cloud, asked.clone()),
            Ok(asked.clone())
        );
        // Where the audio may not go, nothing goes.
        let audio = restrictions(json!({"AllowCloudTranscription": false}));
        assert_eq!(
            audio.dictation_options(cloud, asked.clone()),
            Err(Refusal::CloudAudio)
        );
        assert_eq!(
            audio.dictation_options(local, asked.clone()),
            Ok(asked.clone())
        );
        let enforced = restrictions(json!({
            "TranscriptionProviderId": "com.typewhisper.whisper-cpp",
            "TranscriptionModelId": "small",
        }));
        let tiny = Some((&whisper, Some("tiny")));
        assert_eq!(
            enforced.dictation_options(tiny, asked.clone()),
            Err(Refusal::Managed)
        );
    }

    #[test]
    fn audio_goes_only_to_the_enforced_model_of_the_enforced_engine() {
        let transcription = strings(&["transcription"]);
        let whisper = "com.typewhisper.whisper-cpp";
        let enforced = restrictions(json!({
            "TranscriptionProviderId": whisper,
            "TranscriptionModelId": "small",
        }));
        let audio = |model| enforced.audio(whisper, "local", &transcription, model);
        assert_eq!(audio(Some("small")), None);
        assert_eq!(audio(Some("SMALL")), None);
        // A batch or a dictation that began with another model of the same
        // engine sends nothing more.
        assert_eq!(audio(Some("tiny")), Some(Refusal::Managed));
        assert_eq!(audio(None), Some(Refusal::Managed));
        // Without an enforced pair, any model goes.
        let open = Restrictions::default();
        assert_eq!(
            open.audio(whisper, "local", &transcription, Some("tiny")),
            None
        );
        let recommended = restrictions(json!({"Recommended": {
            "TranscriptionProviderId": whisper,
            "TranscriptionModelId": "small",
        }}));
        assert_eq!(
            recommended.audio(whisper, "local", &transcription, Some("tiny")),
            None
        );
    }

    #[test]
    fn a_request_waits_for_the_model_of_the_enforced_engine() {
        let transcription = strings(&["transcription"]);
        let whisper = "com.typewhisper.whisper-cpp";
        let enforced = restrictions(json!({
            "TranscriptionProviderId": whisper,
            "TranscriptionModelId": "small",
        }));
        let so_far =
            |id, locality, model| enforced.audio_so_far(id, locality, &transcription, model);
        // While the engine starts or after a restart, no model is known yet:
        // the request waits or hears that the model loads.
        assert_eq!(so_far(whisper, "local", None), None);
        assert_eq!(so_far(whisper, "local", Some("small")), None);
        // Another model loaded, or another engine, is refused at once.
        assert_eq!(
            so_far(whisper, "local", Some("tiny")),
            Some(Refusal::Managed)
        );
        assert_eq!(
            so_far("com.typewhisper.parakeet", "local", None),
            Some(Refusal::Managed)
        );
        let local = restrictions(json!({"AllowCloudTranscription": false}));
        assert_eq!(
            local.audio_so_far("com.typewhisper.groq", "cloud", &transcription, None),
            Some(Refusal::CloudAudio)
        );
        // Right before the audio is sent, a model has to be known.
        assert_eq!(
            enforced.audio(whisper, "local", &transcription, None),
            Some(Refusal::Managed)
        );
    }

    #[test]
    fn lists_allow_by_plugin_id_in_any_letter_case() {
        let r = restrictions(json!({
            "AllowedPlugins": ["com.typewhisper.Parakeet", "com.typewhisper.groq"],
            "AllowedTranscriptionProviders": ["COM.TYPEWHISPER.PARAKEET", "com.typewhisper.groq:groq"],
        }));
        let transcription = strings(&["transcription"]);
        assert_eq!(
            r.plugin("com.typewhisper.parakeet", "local", &transcription),
            None
        );
        assert_eq!(
            r.plugin("com.typewhisper.whisper-cpp", "local", &transcription),
            Some(Refusal::Plugin)
        );
        assert_eq!(r.engine("com.typewhisper.parakeet", "local"), None);
        // Allowed as a plugin, but its engine is only named with a provider.
        assert_eq!(
            r.engine("com.typewhisper.groq", "cloud"),
            Some(Refusal::Provider)
        );
        assert_eq!(
            r.engine("com.typewhisper.whisper-cpp", "local"),
            Some(Refusal::Plugin)
        );
        // An empty list allows nothing.
        let r = restrictions(json!({"AllowedTranscriptionProviders": []}));
        assert_eq!(
            r.engine("com.typewhisper.parakeet", "local"),
            Some(Refusal::Provider)
        );
    }

    #[test]
    fn an_invalid_key_blocks_what_it_governs() {
        let r = restrictions(
            json!({"AllowedPlugins": "com.typewhisper.parakeet", "AllowModelDownloads": 1}),
        );
        assert_eq!(
            r.plugin(
                "com.typewhisper.parakeet",
                "local",
                &strings(&["transcription"])
            ),
            Some(Refusal::Blocked)
        );
        assert_eq!(r.model_downloads(), Some(Refusal::Blocked));
        assert_eq!(r.plugin_downloads(), None);
        let unreadable = validate(Reading::Unreadable("x".to_owned()));
        let r = Restrictions::new(&unreadable);
        assert_eq!(
            r.engine("com.typewhisper.parakeet", "local"),
            Some(Refusal::Blocked)
        );
        assert_eq!(r.plugin_downloads(), Some(Refusal::Blocked));
        assert!(r.locks_engine());
    }

    #[test]
    fn downloads_can_be_refused() {
        let r = restrictions(json!({"AllowPluginDownloads": false, "AllowModelDownloads": false}));
        assert_eq!(r.plugin_downloads(), Some(Refusal::PluginDownloads));
        assert_eq!(r.model_downloads(), Some(Refusal::ModelDownloads));
    }

    #[test]
    fn an_enforced_pair_is_the_only_engine() {
        let r = restrictions(json!({
            "TranscriptionProviderId": "com.typewhisper.Parakeet",
            "TranscriptionModelId": "parakeet-tdt-0.6b-v3",
        }));
        assert!(r.locks_engine());
        assert_eq!(r.engine("com.typewhisper.parakeet", "local"), None);
        assert_eq!(
            r.engine("com.typewhisper.whisper-cpp", "local"),
            Some(Refusal::Managed)
        );
        let installed = [
            ("com.typewhisper.parakeet", "local", true),
            ("com.typewhisper.whisper-cpp", "local", true),
        ];
        assert_eq!(r.pair_problem(installed), None);
        // The int8 model here is the macOS model.
        let pair = r.enforced().unwrap();
        assert!(pair.names_model("parakeet-tdt-0.6b-v3-int8"));
        assert!(pair.names_model("parakeet-tdt-0.6b-v3"));
        assert!(!pair.names_model("parakeet-tdt-0.6b-v2-int8"));
        assert!(!pair.names_model("parakeet-ultra-int8"));
        // Letter case does not count, also in the suffix.
        assert!(pair.names_model("Parakeet-TDT-0.6b-v3-INT8"));
        assert!(pair.names_model("PARAKEET-TDT-0.6B-V3"));
        assert!(!pair.names_model("-int8"));
        assert!(!pair.names_model("int8"));
        assert!(
            Pair {
                provider: "com.typewhisper.whisper-cpp".to_owned(),
                model: "Large-V3-Turbo".to_owned(),
            }
            .names_model("large-v3-turbo")
        );
        assert_eq!(
            r.model_problem("com.typewhisper.parakeet", ["parakeet-tdt-0.6b-v3-int8"]),
            None
        );
        assert_eq!(
            r.model_problem("com.typewhisper.parakeet", ["other"]),
            Some(Refusal::ModelMissing)
        );
        assert_eq!(r.model_problem("com.typewhisper.parakeet", []), None);
    }

    #[test]
    fn an_unusable_pair_says_why_and_never_falls_back() {
        let pair = json!({
            "TranscriptionProviderId": "com.typewhisper.groq",
            "TranscriptionModelId": "whisper-large-v3",
        });
        let r = restrictions(pair.clone());
        assert_eq!(
            r.pair_problem([("com.typewhisper.parakeet", "local", true)]),
            Some(Refusal::ProviderMissing)
        );
        assert_eq!(
            r.pair_problem([("com.typewhisper.groq", "cloud", false)]),
            Some(Refusal::ProviderOff)
        );
        let mut local = pair;
        local["AllowCloudTranscription"] = json!(false);
        let r = restrictions(local);
        assert_eq!(
            r.pair_problem([("com.typewhisper.groq", "cloud", true)]),
            Some(Refusal::CloudAudio)
        );
        assert_eq!(
            r.engine("com.typewhisper.groq", "cloud"),
            Some(Refusal::CloudAudio)
        );
        assert_eq!(
            r.engine("com.typewhisper.parakeet", "local"),
            Some(Refusal::Managed)
        );
        // Half a pair blocks dictation.
        let r = restrictions(json!({"TranscriptionProviderId": "com.typewhisper.groq"}));
        assert!(r.enforced().is_none());
        assert!(r.locks_engine());
        assert_eq!(r.pair_problem([]), Some(Refusal::Blocked));
        assert_eq!(
            r.engine("com.typewhisper.groq", "cloud"),
            Some(Refusal::Blocked)
        );
    }

    #[test]
    fn only_engine_keys_change_the_engines() {
        let base = restrictions(json!({"AllowPluginDownloads": true}));
        let downloads =
            restrictions(json!({"AllowPluginDownloads": false, "AllowModelDownloads": "x"}));
        // A user who never chose an engine, before any recommendation.
        let differ = |a: &Restrictions, b: &Restrictions| a.pairs_differ(b, false, false);
        assert!(!base.engines_differ(&downloads));
        assert!(!differ(&base, &downloads));
        let cloud = restrictions(json!({"AllowCloudTranscription": false}));
        assert!(base.engines_differ(&cloud));
        assert!(!differ(&base, &cloud));
        let pair = |model: &str| {
            restrictions(json!({
                "TranscriptionProviderId": "com.typewhisper.whisper-cpp",
                "TranscriptionModelId": model,
            }))
        };
        assert!(base.engines_differ(&pair("tiny")));
        assert!(differ(&pair("tiny"), &pair("small")));
        assert!(differ(&pair("tiny"), &base));
        assert!(!differ(&pair("tiny"), &pair("tiny")));
        let recommended = |model: &str| {
            restrictions(json!({"Recommended": {
                "TranscriptionProviderId": "com.typewhisper.whisper-cpp",
                "TranscriptionModelId": model,
            }}))
        };
        assert!(differ(&base, &recommended("base")));
        assert!(differ(&recommended("base"), &recommended("small")));
        // Once the user chose an engine, or the recommendation applied, a
        // new one cannot apply, and the engine that runs stays.
        for (chosen, applied) in [(true, false), (false, true)] {
            assert!(!base.pairs_differ(&recommended("base"), chosen, applied));
            assert!(!recommended("base").pairs_differ(&recommended("small"), chosen, applied));
            assert!(pair("tiny").pairs_differ(&recommended("base"), chosen, applied));
        }
        let half = restrictions(json!({"TranscriptionProviderId": "com.typewhisper.groq"}));
        assert!(differ(&base, &half));
    }

    #[test]
    fn a_recommended_pair_locks_nothing() {
        let r = restrictions(json!({"Recommended": {
            "TranscriptionProviderId": "com.typewhisper.whisper-cpp",
            "TranscriptionModelId": "base",
        }}));
        assert!(!r.locks_engine());
        assert_eq!(r.engine("com.typewhisper.parakeet", "local"), None);
        assert_eq!(
            r.recommended(),
            Some(&Pair {
                provider: "com.typewhisper.whisper-cpp".to_owned(),
                model: "base".to_owned()
            })
        );
    }

    #[test]
    fn a_recommended_pair_applies_once_with_its_model_downloaded() {
        let pair = json!({
            "TranscriptionProviderId": "com.typewhisper.groq",
            "TranscriptionModelId": "whisper-large-v3",
        });
        let r = restrictions(json!({"Recommended": pair}));
        let groq = "com.typewhisper.groq";
        let model = |id: &str, installed| ModelInfo {
            id: id.to_owned(),
            name: id.to_owned(),
            english_only: false,
            recommended: false,
            size_bytes: 1,
            installed,
            languages: tw_plugin_protocol::SpokenLanguages::default(),
            streams: false,
        };
        let models = [
            model("whisper-large-v3-turbo", true),
            model("Whisper-Large-V3", true),
        ];
        let picked = |r: &Restrictions, chosen, applied| {
            r.recommended_model(groq, &models, chosen, applied)
                .map(|m| m.id.as_str())
        };
        assert_eq!(picked(&r, false, false), Some("Whisper-Large-V3"));
        assert!(r.waiting_recommendation(false, false).is_some());
        // A user who chose Groq keeps their model, even with none saved.
        assert_eq!(picked(&r, true, false), None);
        assert_eq!(r.waiting_recommendation(true, false), None);
        // It applies once.
        assert_eq!(picked(&r, false, true), None);
        assert_eq!(r.waiting_recommendation(false, true), None);
        // It waits for its model to be downloaded, and names one engine.
        let missing = [model("whisper-large-v3", false)];
        assert_eq!(r.recommended_model(groq, &missing, false, false), None);
        assert_eq!(
            r.recommended_model("com.typewhisper.openai", &models, false, false),
            None
        );
        // An enforced pair leaves no room for it.
        let enforced = restrictions(json!({
            "TranscriptionProviderId": "com.typewhisper.whisper-cpp",
            "TranscriptionModelId": "base",
            "Recommended": pair,
        }));
        assert_eq!(enforced.waiting_recommendation(false, false), None);
        assert_eq!(picked(&enforced, false, false), None);
    }

    fn engine(id: &str, locality: &str) -> InstalledPlugin {
        let manifest = json!({
            "id": id, "name": id, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin",
            "categories": ["transcription"], "locality": locality,
            "architectures": ["x64", "arm64"]
        });
        InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: id.into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        }
    }

    #[test]
    fn only_the_recommended_engine_and_model_are_saved() {
        let pair = json!({
            "TranscriptionProviderId": "com.typewhisper.groq",
            "TranscriptionModelId": "whisper-large-v3",
        });
        let r = restrictions(json!({"Recommended": pair}));
        let groq = engine("com.typewhisper.groq", "cloud");
        assert!(r.recommendation_ready(&groq, "Whisper-Large-V3", false, false));
        // Another model or engine that loaded is not the recommendation.
        assert!(!r.recommendation_ready(&groq, "whisper-large-v3-turbo", false, false));
        let whisper = engine("com.typewhisper.whisper-cpp", "local");
        assert!(!r.recommendation_ready(&whisper, "whisper-large-v3", false, false));
        // Not after the user chose an engine, and only once.
        assert!(!r.recommendation_ready(&groq, "whisper-large-v3", true, false));
        assert!(!r.recommendation_ready(&groq, "whisper-large-v3", false, true));
        // Not while the managed settings refuse the engine.
        let refused = restrictions(json!({
            "AllowCloudTranscription": false,
            "Recommended": pair,
        }));
        assert!(!refused.recommendation_ready(&groq, "whisper-large-v3", false, false));
    }

    fn state(current: bool) -> LaunchState {
        LaunchState {
            current,
            ..LaunchState::default()
        }
    }

    #[test]
    fn enforced_launch_at_login_keeps_the_state_before_and_restores_it() {
        let on = snapshot(json!({"LaunchAtLogin": true}));
        let plan = launch_plan(&on, state(false));
        assert_eq!(
            plan,
            LaunchPlan {
                locked: true,
                set: Some(true),
                retain: Some(false),
                ..LaunchPlan::default()
            }
        );
        // The kept state is not overwritten by a later start.
        let kept = LaunchState {
            current: true,
            retained: Some(false),
            ..LaunchState::default()
        };
        assert_eq!(launch_plan(&on, kept).retain, None);
        // Without the value, the kept state comes back.
        let plan = launch_plan(&Snapshot::default(), kept);
        assert_eq!(
            plan,
            LaunchPlan {
                set: Some(false),
                restores: true,
                ..LaunchPlan::default()
            }
        );
        assert_eq!(
            launch_plan(&Snapshot::default(), state(true)),
            LaunchPlan::default()
        );
    }

    #[test]
    fn an_unreadable_policy_locks_launch_at_login_and_changes_nothing() {
        let blocked = snapshot(json!({"LaunchAtLogin": "yes"}));
        assert_eq!(
            launch_plan(&blocked, state(true)),
            LaunchPlan {
                locked: true,
                ..LaunchPlan::default()
            }
        );
    }

    #[test]
    fn a_recommendation_applies_once_to_a_user_who_never_chose() {
        let recommended = snapshot(json!({"Recommended": {"LaunchAtLogin": true}}));
        let plan = launch_plan(&recommended, state(false));
        assert_eq!(
            plan,
            LaunchPlan {
                set: Some(true),
                recommendation_applied: true,
                ..LaunchPlan::default()
            }
        );
        for state in [
            LaunchState {
                user_chose: true,
                ..LaunchState::default()
            },
            LaunchState {
                setup_completed: true,
                ..LaunchState::default()
            },
            LaunchState {
                recommendation_applied: true,
                ..LaunchState::default()
            },
        ] {
            assert_eq!(launch_plan(&recommended, state), LaunchPlan::default());
        }
    }

    #[test]
    fn lists_values_and_the_keys_linux_does_not_use() {
        let s = snapshot(json!({
            "AllowCloudTranscription": false,
            "UpdateMode": 0,
            "ManagedLicenseKey": "secret",
            "AllowModelDownloads": "no",
            "AllowedPlugins": [],
            "AllowAPIKeySync": false,
            "Recommended": {"LaunchAtLogin": true, "SuppressOptionalPrompts": true},
        }));
        let rows = rows(&s);
        let shown: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|r| (r.name, r.scope.as_str(), r.value.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("AllowedPlugins", "Enforced", "None"),
                ("AllowCloudTranscription", "Enforced", "Off"),
                (
                    "AllowModelDownloads",
                    "Enforced",
                    "Invalid value; the setting stays blocked"
                ),
                ("UpdateMode", "Enforced", "External"),
                ("LaunchAtLogin", "Recommended", "On"),
                ("SuppressOptionalPrompts", "Recommended", "On"),
                ("AllowAPIKeySync", "Enforced", "Off"),
                ("ManagedLicenseKey", "Enforced", "••••••"),
            ]
        );
        assert!(rows[2].invalid);
        assert_eq!(
            problems(&s),
            [
                "AllowModelDownloads must be a Boolean (true or false).",
                "UpdateMode does not apply to TypeWhisper for Linux and is ignored.",
                "AllowAPIKeySync has no effect yet: TypeWhisper for Linux does not have the feature it controls.",
                "ManagedLicenseKey does not apply to TypeWhisper for Linux and is ignored.",
            ]
        );
        assert!(is_visible(&s));
        assert!(!is_visible(&Snapshot::default()));
        assert_eq!(
            summary(&Snapshot::default()),
            "No settings are managed on this computer."
        );
    }

    #[test]
    fn the_wizard_and_optional_prompts_follow_their_keys_as_on_macos() {
        let skips = |value| skips_onboarding_when_ready(&snapshot(value));
        assert!(skips(json!({"SkipOnboardingWhenReady": true})));
        assert!(!skips(json!({"SkipOnboardingWhenReady": false})));
        assert!(!skips(json!({"SkipOnboardingWhenReady": "yes"})));
        assert!(!skips(json!({})));
        // Only enforced, as on macOS and Windows.
        assert!(!skips(
            json!({"Recommended": {"SkipOnboardingWhenReady": true}})
        ));
        let suppresses = |value| suppresses_optional_prompts(&snapshot(value));
        assert!(suppresses(json!({"SuppressOptionalPrompts": true})));
        assert!(suppresses(
            json!({"Recommended": {"SuppressOptionalPrompts": true}})
        ));
        assert!(!suppresses(json!({
            "SuppressOptionalPrompts": false,
            "Recommended": {"SuppressOptionalPrompts": true},
        })));
        // An invalid enforced value hides them, as on Windows.
        assert!(suppresses(json!({"SuppressOptionalPrompts": "yes"})));
        assert!(!suppresses(json!({})));
    }

    #[test]
    fn a_language_model_pair_names_a_plugin_or_one_of_its_providers() {
        let pair = |provider: &str| Pair {
            provider: provider.to_owned(),
            model: "m".to_owned(),
        };
        assert_eq!(
            pair("com.typewhisper.claude").components(),
            ("com.typewhisper.claude", None)
        );
        assert_eq!(
            pair("com.typewhisper.openai-compatible:p1").components(),
            ("com.typewhisper.openai-compatible", Some("p1"))
        );
        assert_eq!(
            pair("com.typewhisper.claude:").components(),
            ("com.typewhisper.claude", None)
        );
        assert_eq!(
            pair("com.typewhisper.openai-compatible:LM Studio").components(),
            ("com.typewhisper.openai-compatible", Some("LM Studio"))
        );
    }

    #[test]
    fn allowed_language_models_are_named_by_plugin_or_by_provider() {
        let llm = strings(&["llm"]);
        let both = strings(&["transcription", "llm"]);
        let claude = "com.typewhisper.claude";
        let groq = "com.typewhisper.groq";
        let compatible = "com.typewhisper.openai-compatible";
        let open = Restrictions::default();
        assert_eq!(open.llm(claude, "Claude", "cloud", &llm), None);
        // A plugin's ID covers each of its providers, in any letter case.
        let r = restrictions(json!({"AllowedLlmProviders": ["COM.TYPEWHISPER.CLAUDE"]}));
        assert_eq!(r.llm(claude, "Claude", "cloud", &llm), None);
        assert_eq!(
            r.llm(groq, "Groq", "cloud", &both),
            Some(Refusal::LlmProvider)
        );
        assert_eq!(
            r.llm(compatible, "p1", "configurable", &both),
            Some(Refusal::LlmProvider)
        );
        // `<plugin ID>:<provider ID>` names one provider, such as a server
        // profile.
        let r =
            restrictions(json!({"AllowedLlmProviders": ["com.typewhisper.openai-compatible:P1"]}));
        assert_eq!(r.llm(compatible, "p1", "configurable", &both), None);
        assert_eq!(
            r.llm(compatible, "p2", "configurable", &both),
            Some(Refusal::LlmProvider)
        );
        assert_eq!(r.llm_plugin(compatible, "configurable", &both), None);
        assert_eq!(
            r.llm_plugin(claude, "cloud", &llm),
            Some(Refusal::LlmProvider)
        );
        // The plugin still runs and transcribes; only its language models
        // are refused.
        assert_eq!(r.plugin(groq, "cloud", &both), None);
        assert_eq!(r.engine(groq, "cloud"), None);
        assert_eq!(r.plugin(claude, "cloud", &llm), None);
        // A provider's name alone names nothing, as on macOS.
        let r = restrictions(json!({"AllowedLlmProviders": ["Claude"]}));
        assert_eq!(
            r.llm(claude, "Claude", "cloud", &llm),
            Some(Refusal::LlmProvider)
        );
        // An empty list allows none; an invalid one waits.
        let none = restrictions(json!({"AllowedLlmProviders": []}));
        assert_eq!(
            none.llm(claude, "Claude", "cloud", &llm),
            Some(Refusal::LlmProvider)
        );
        let broken = restrictions(json!({"AllowedLlmProviders": "com.typewhisper.claude"}));
        assert_eq!(
            broken.llm(claude, "Claude", "cloud", &llm),
            Some(Refusal::Blocked)
        );
        assert_eq!(broken.engine(groq, "cloud"), None);
        // The plugin list and the cloud key still count.
        let r = restrictions(json!({
            "AllowedLlmProviders": [claude],
            "AllowedPlugins": ["com.typewhisper.parakeet"],
        }));
        assert_eq!(
            r.llm(claude, "Claude", "cloud", &llm),
            Some(Refusal::Plugin)
        );
        let r = restrictions(json!({
            "AllowedLlmProviders": [compatible],
            "AllowCloudTextProcessing": false,
        }));
        assert_eq!(
            r.llm(compatible, "p1", "configurable", &both),
            Some(Refusal::CloudText)
        );
    }

    #[test]
    fn an_enforced_language_model_locks_the_choice() {
        let llm = strings(&["llm"]);
        let both = strings(&["transcription", "llm"]);
        let claude = "com.typewhisper.claude";
        let r = restrictions(json!({
            "LlmProviderId": claude,
            "LlmModelId": "claude-sonnet-4-6",
        }));
        assert!(r.locks_llm());
        assert!(matches!(r.llm_pair(), Some(Ok(pair)) if pair.model == "claude-sonnet-4-6"));
        // Other providers stay offered; the pair takes their place, and the
        // app holds each request to the pair as it resolves.
        assert_eq!(r.llm("com.typewhisper.groq", "Groq", "cloud", &both), None);
        assert_eq!(
            r.llm_request("com.typewhisper.groq", "Groq", "cloud", &both),
            None
        );
        // The engine is not the pair's.
        assert!(!r.locks_engine());
        assert!(!r.engines_differ(&Restrictions::default()));
        // The pair does not get past the other keys.
        let r = restrictions(json!({
            "LlmProviderId": claude,
            "LlmModelId": "claude-sonnet-4-6",
            "AllowCloudTextProcessing": false,
        }));
        assert_eq!(
            r.llm_request(claude, "Claude", "cloud", &llm),
            Some(Refusal::CloudText)
        );
    }

    #[test]
    fn an_incomplete_language_model_pair_refuses_every_request() {
        let both = strings(&["transcription", "llm"]);
        for broken in [
            json!({"LlmProviderId": "com.typewhisper.groq"}),
            json!({"LlmProviderId": "com.typewhisper.groq", "LlmModelId": 1}),
        ] {
            let r = restrictions(broken);
            assert!(r.locks_llm());
            assert_eq!(r.llm_pair(), Some(Err(Refusal::Blocked)));
            assert_eq!(
                r.llm_request("com.typewhisper.groq", "Groq", "cloud", &both),
                Some(Refusal::Blocked)
            );
        }
        let unreadable = Restrictions::new(&validate(Reading::Unreadable("x".to_owned())));
        assert_eq!(
            unreadable.llm_request("local.llm", "L", "local", &strings(&["llm"])),
            Some(Refusal::Blocked)
        );
    }

    #[test]
    fn a_recommended_language_model_locks_nothing() {
        let r = restrictions(json!({"Recommended": {
            "LlmProviderId": "com.typewhisper.groq",
            "LlmModelId": "llama-3.3-70b-versatile",
        }}));
        assert!(!r.locks_llm());
        assert_eq!(r.llm_pair(), None);
        assert_eq!(
            r.llm_recommended().map(|p| p.provider.as_str()),
            Some("com.typewhisper.groq")
        );
        assert_eq!(
            r.llm_request(
                "com.typewhisper.claude",
                "Claude",
                "cloud",
                &strings(&["llm"])
            ),
            None
        );
    }
}
