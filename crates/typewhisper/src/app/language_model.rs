//! The language models of the plugins, for workflows: the providers they
//! offer, under the IDs the macOS app uses, and their requests.
//!
//! Each plugin with language models runs in a process of its own, apart from
//! transcription. It gets its settings and keys before every request, so a
//! changed server profile counts at once, and answers with its providers.
//!
//! As on macOS, the providers that the managed settings do not let text go
//! to, see `AllowCloudTextProcessing` and `AllowedLlmProviders`, are not
//! offered, and a request to one is refused right before it would be sent.
//! An enforced language model, `LlmProviderId` and `LlmModelId`, takes the
//! place of every workflow's choice, without falling back to another.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use gtk::{gio, glib};
use serde_json::{Value, json};
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::secrets::SecretError;
use tw_plugin_host::{InstalledPlugin, PluginError, PluginProcess};
use tw_plugin_protocol::{
    LLM_PROCESS, LlmModel, LlmProvider, LlmRequest, Manifest, PluginSettings, Temperature,
    error_kind,
};
use tw_workflows::ModelChoice;

use super::{App, secret_store};
use crate::managed::{Pair, Refusal, Restrictions};

/// The category of plugins with language models.
const CATEGORY: &str = "llm";
/// Why a workflow without a provider of its own finds none.
pub(super) const NO_PROVIDER: &str = n_(
    "No language model is set up. Add an API key on the page of a plugin with language \
     models, such as Claude or Groq, or a server profile with a language model on the OpenAI \
     Compatible page.",
);
/// How long a provider's request may take when it names no timeout.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
/// Time beyond the provider's own timeout, to start the plugin and for it to
/// report a slow server itself.
const PLUGIN_MARGIN: Duration = Duration::from_secs(10);
/// How long providers listed while a plugin did not answer are kept before
/// the plugins are asked again.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// How often the providers are listed again when a change makes the list
/// out of date while it is made.
const LIST_ATTEMPTS: usize = 3;
/// Why a request that is no longer wanted stops. Its caller drops it without
/// showing this.
const NOT_WANTED: &str = "The request is no longer wanted.";
/// Why a run that waits for its plugin stops when the plugin's settings,
/// profiles or keys changed meanwhile, or the plugin was found again in
/// another version. Its request starts over with the plugin and settings
/// of the moment, so no text goes out with superseded ones. Once the
/// request went out, a change no longer stops the run. Not shown.
const CHANGED: &str = "The plugin or its settings changed.";
/// Why a run stops whose provider or model is no longer the one the
/// enforced language model resolves to, such as after the managed settings
/// enforced another: a request that has not gone out starts over, as
/// [`CHANGED`], and goes where a new one would. Once it went out, its answer
/// is not used, as macOS refuses a request to another than the enforced
/// pair. Not shown.
const OTHER_PAIR: &str = "The enforced language model changed.";

/// Counts the plugins' answers that list their providers. Each is counted
/// while its plugin's process is held, so per plugin the count follows the
/// order the answers were given in.
static ANSWERS: AtomicU64 = AtomicU64::new(0);

/// A plugin's answer that lists its providers, and its count in
/// [`ANSWERS`]; 0 for a run that gave the plugin nothing.
#[derive(Debug, Default, PartialEq)]
struct Observation {
    listing: Value,
    order: u64,
}

/// A provider with the plugin that offers it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Provider {
    pub plugin_id: String,
    pub info: LlmProvider,
}

/// A plugin's process and its answer to `initialize`, which lists the
/// providers of a plugin that takes no settings.
struct Started<P = PluginProcess> {
    process: P,
    initialized: Value,
}

/// What a run asks of a plugin's process, so that a test can stand in for
/// it.
trait Talk {
    /// As [`PluginProcess::takes_settings`].
    fn takes_settings(&self) -> bool;
    /// As [`PluginProcess::configure`].
    fn configure(&mut self, settings: &PluginSettings) -> Result<Value, PluginError>;
    /// Writes the request and waits for its answer, at most `limit`.
    fn call(&mut self, method: &str, params: Value, limit: Duration) -> Result<Value, PluginError>;
}

impl Talk for PluginProcess {
    fn takes_settings(&self) -> bool {
        PluginProcess::takes_settings(self)
    }

    fn configure(&mut self, settings: &PluginSettings) -> Result<Value, PluginError> {
        PluginProcess::configure(self, settings)
    }

    fn call(&mut self, method: &str, params: Value, limit: Duration) -> Result<Value, PluginError> {
        self.call_with_limit(method, params, limit, &mut |_, _| {})
    }
}

type Slot = Arc<Mutex<Option<Started>>>;
/// A plugin's secrets, by entry name.
type Keys = BTreeMap<String, String>;

/// What a run got from its plugin: the answer to the settings, and the
/// answer to its request or why there is none. A request that fails keeps
/// the answer to the settings, which may say why, such as a provider that
/// is no longer ready.
type Ran = (Observation, Result<Value, PluginError>);

/// Whether a run may still touch its plugin, and whether its request went
/// out.
#[derive(Debug, Default)]
struct Gate {
    /// Why the run may no longer touch its plugin, once a change turned the
    /// plugin off or refused it while the run waited for it. `None` while
    /// it may.
    why: Option<String>,
    /// Whether the request was written to the plugin. Its answer is then
    /// made with the settings of that moment, and sending the text again
    /// would send it twice, so new settings or another version of the
    /// plugin no longer make the request start over.
    sent: bool,
}

impl Gate {
    /// Notes why the run may not go on. The first reason counts, and one
    /// that would make a request start over no longer does once the
    /// request went out.
    fn refuse(&mut self, why: String) {
        if self.sent && why == CHANGED {
            return;
        }
        let why = match why.as_str() {
            OTHER_PAIR if self.sent => Refusal::LlmProvider.text(),
            OTHER_PAIR => CHANGED.to_owned(),
            _ => why,
        };
        self.why.get_or_insert(why);
    }

    /// Notes that the request goes out now, when the run may still go on.
    /// False when it may not.
    fn send(&mut self) -> bool {
        self.sent = self.why.is_none();
        self.sent
    }
}

/// The gate of a run, which a change closes while the run waits for its
/// plugin.
type Refused = Arc<Mutex<Gate>>;

/// What a plugin runs for, which decides whether it still may.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    /// Listing its providers: the plugin is enabled, runs here and the
    /// managed settings do not refuse it.
    List,
    /// A workflow's text: the managed settings also let text go to it, and
    /// to the provider and model of its [`Target`].
    Text,
}

/// The provider and model a workflow's text goes to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    provider: String,
    /// `None` leaves it to the provider.
    model: Option<String>,
}

/// Whether a workflow's request is still wanted, such as a dictation that
/// was not cancelled. Asked on the main thread.
pub(super) type Wanted = Rc<dyn Fn() -> bool>;

/// A run that waits for its plugin.
struct Waiting {
    plugin_id: String,
    /// The plugin as it was installed when the run was held.
    installed: InstalledPlugin,
    /// What it runs for.
    purpose: Purpose,
    /// For a workflow's text: its provider and model.
    target: Option<Target>,
    /// Where a change or a cancel says why it may not go on.
    run: Weak<Mutex<Gate>>,
    /// For a workflow's text: whether it is still wanted.
    wanted: Option<Wanted>,
}

#[derive(Default)]
pub(super) struct LanguageModels {
    /// The providers as the plugins last listed them, or `None` before the
    /// first answer and after a change.
    providers: Option<Vec<Provider>>,
    /// When a plugin could not list its providers, such as one that timed
    /// out: after [`RETRY_AFTER`], the plugins are asked again.
    incomplete: Option<Instant>,
    /// Each plugin's process, by plugin ID, started on first use.
    processes: HashMap<String, Slot>,
    /// Counts the changes, so that an answer to an older list does not
    /// overwrite a newer one.
    generation: u64,
    /// The runs that wait for their plugin, by plugin ID.
    waiting: Vec<Waiting>,
    /// Counts each plugin's changes of settings, profiles and keys, by
    /// plugin ID, so that settings read while one changed are read again.
    revisions: HashMap<String, u64>,
    /// The count of the newest answer kept in `providers`, by plugin ID, so
    /// that an older answer published later does not replace it.
    observed: HashMap<String, u64>,
    /// The keys each plugin got last, by plugin ID, which a list gives it
    /// again while the keyring is locked.
    keys: HashMap<String, Keys>,
    refreshes: Refreshes,
}

/// Whether a refresh runs, and whether another was asked for meanwhile, so
/// that pages opened together ask the plugins once, and once more after a
/// change during the list.
#[derive(Default)]
struct Refreshes {
    running: bool,
    again: bool,
}

impl Refreshes {
    /// A refresh is asked for. True when it starts; while one runs, that one
    /// lists once more when it is done.
    fn start(&mut self) -> bool {
        if self.running {
            self.again = true;
            false
        } else {
            self.running = true;
            true
        }
    }

    /// The running refresh listed the providers. True when it lists once
    /// more, as another was asked for meanwhile.
    fn next(&mut self) -> bool {
        if std::mem::take(&mut self.again) {
            true
        } else {
            self.running = false;
            false
        }
    }
}

/// Why a workflow's request got no text: the reason in the app's language,
/// and its kind, which the local API answers with a status of its own, as
/// on macOS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Failure {
    pub why: String,
    pub kind: FailureKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FailureKind {
    /// The managed settings do not let the text go to a language model.
    Refused,
    /// No language model can take it: none is set up, or the one the
    /// workflow chose is gone or turned off.
    Unavailable,
    /// The language model failed, or the request is no longer wanted.
    Failed,
}

impl Failure {
    /// The failure for `why`, a reason [`attempt`] gave, which is
    /// `unavailable` when it says that no language model can take the
    /// request. Every refusal of the managed settings reaches it as the
    /// refusal's own text.
    pub(super) fn new(why: String, unavailable: bool) -> Self {
        let kind = if Refusal::ALL.iter().any(|refusal| refusal.text() == why) {
            FailureKind::Refused
        } else if unavailable || why == turned_off() {
            FailureKind::Unavailable
        } else {
            FailureKind::Failed
        };
        Self { why, kind }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// A workflow's request.
pub(super) struct Request {
    /// The provider, model and effort the workflow chose; `None` for the
    /// default language model. Without a provider, the model and effort
    /// are not sent, see [`model_and_effort`].
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub temperature: Option<Temperature>,
    pub system_prompt: String,
    pub user_text: String,
}

/// Whether `plugin` offers language models to workflows.
pub(super) fn offers_models(plugin: &InstalledPlugin) -> bool {
    plugin.manifest.categories.iter().any(|c| c == CATEGORY)
}

/// The enabled plugins with language models that run here, also those the
/// managed settings refuse.
fn llm_plugins(app: &App) -> Vec<InstalledPlugin> {
    let settings = app.settings.borrow();
    app.state
        .borrow()
        .plugins
        .iter()
        .filter(|p| offers_models(p))
        .filter(|p| p.is_compatible() && settings.plugin_enabled(&p.manifest.id))
        .cloned()
        .collect()
}

/// The enabled plugins with language models that may run: the managed
/// settings do not refuse them as a whole.
fn plugins(app: &App) -> Vec<InstalledPlugin> {
    let mut plugins = llm_plugins(app);
    plugins.retain(|p| app.plugin_refusal(&p.manifest.id).is_none());
    plugins
}

/// The plugins, their settings or their profiles changed: the providers are
/// asked for again when next needed, and plugins that went are stopped.
pub(super) fn changed(app: &Rc<App>) {
    // First, so that a run that waits for its plugin and gets it once a
    // process below stops does not start it again or give it settings, keys
    // or text when it may no longer, such as after the managed settings
    // changed.
    let mut waiting = std::mem::take(&mut app.language_models.borrow_mut().waiting);
    refuse_waiting(&mut waiting, |run| {
        after_change(
            &run.installed,
            eligible(app, &run.plugin_id, run.purpose, run.target.as_ref()),
        )
    });
    app.language_models.borrow_mut().waiting = waiting;
    let ids: Vec<String> = plugins(app).into_iter().map(|p| p.manifest.id).collect();
    let gone: Vec<Slot> = {
        let mut models = app.language_models.borrow_mut();
        models.providers = None;
        models.incomplete = None;
        models.observed.clear();
        models.generation += 1;
        models.keys.retain(|id, _| ids.contains(id));
        let (keep, gone) = std::mem::take(&mut models.processes)
            .into_iter()
            .partition(|(id, _)| ids.contains(id));
        models.processes = keep;
        gone.into_values().collect()
    };
    stop(gone);
    super::workflows::providers_changed(app);
}

/// Why a run that waits for the plugin `held` may not go on after a change,
/// given the plugin with its ID as it may run now, `current`. A plugin found
/// again in another version or place makes the request start over with it.
fn after_change(
    held: &InstalledPlugin,
    current: Result<InstalledPlugin, String>,
) -> Option<String> {
    match current {
        Err(why) => Some(why),
        Ok(current) if !super::same_plugin(held, &current) => Some(CHANGED.to_owned()),
        Ok(_) => None,
    }
}

/// A request may no longer be wanted, such as after a dictation was
/// cancelled: a workflow's run that still waits for its plugin, maybe
/// behind a slow request, stops before its text goes out.
pub(super) fn cancelled(app: &App) {
    let mut waiting = std::mem::take(&mut app.language_models.borrow_mut().waiting);
    stop_unwanted(&mut waiting);
    app.language_models.borrow_mut().waiting = waiting;
}

/// Stops each waiting run whose request is no longer wanted.
fn stop_unwanted(waiting: &mut Vec<Waiting>) {
    refuse_waiting(waiting, |run| {
        run.wanted
            .as_ref()
            .is_some_and(|wanted| !wanted())
            .then(|| NOT_WANTED.to_owned())
    });
}

/// The settings, server profiles or keys of the plugin with the ID `plugin`
/// changed: when it offers language models, they may be ready now, or no
/// longer. A run that waits for the plugin with the settings it read before
/// starts over, so that its text goes out only with the plugin's current
/// settings. Runs for other plugins go on.
pub(super) fn settings_changed(app: &Rc<App>, plugin: &str) {
    if !offered_by(&app.state.borrow().plugins, plugin) {
        return;
    }
    {
        let mut models = app.language_models.borrow_mut();
        *models.revisions.entry(plugin.to_owned()).or_default() += 1;
        stop_for_new_settings(&mut models.waiting, plugin);
    }
    changed(app);
}

/// A plugin's API key was saved or removed: the keys it got last no longer
/// count, and its language models may be ready now, or no longer.
pub(super) fn keys_changed(app: &Rc<App>, plugin_id: &str) {
    app.language_models.borrow_mut().keys.remove(plugin_id);
    settings_changed(app, plugin_id);
}

/// Stops each waiting run for the plugin `plugin`, whose settings changed,
/// so that it starts over.
fn stop_for_new_settings(waiting: &mut Vec<Waiting>, plugin: &str) {
    refuse_waiting(waiting, |run| {
        (run.plugin_id == plugin).then(|| CHANGED.to_owned())
    });
}

/// Counts the changes of the settings of the plugin with the ID `plugin`.
fn settings_revision(app: &App, plugin: &str) -> u64 {
    app.language_models
        .borrow()
        .revisions
        .get(plugin)
        .copied()
        .unwrap_or_default()
}

/// Whether the plugin with the ID `id` among `plugins` offers language
/// models.
fn offered_by(plugins: &[InstalledPlugin], id: &str) -> bool {
    plugins
        .iter()
        .any(|p| p.manifest.id == id && offers_models(p))
}

/// Says in each waiting run for which `refusal` names a reason why it may
/// not go on, and forgets the runs that are done. A run keeps the first
/// reason it got, see [`Gate::refuse`].
fn refuse_waiting(waiting: &mut Vec<Waiting>, refusal: impl Fn(&Waiting) -> Option<String>) {
    waiting.retain(|waiting| {
        let Some(run) = waiting.run.upgrade() else {
            return false;
        };
        if let Some(why) = refusal(waiting) {
            run.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .refuse(why);
        }
        true
    });
}

/// Whether a run may still touch its plugin: no change refused it.
fn still_allowed(refused: &Refused) -> bool {
    refused.lock().is_ok_and(|gate| gate.why.is_none())
}

/// Whether a run's request may go out now, which the gate then notes, so
/// that a change from now on keeps the request's answer.
fn send_now(refused: &Refused) -> bool {
    refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send()
}

/// Why the run of `refused` stopped, which its gate forgets.
fn take_gate(refused: &Refused) -> Option<String> {
    refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .why
        .take()
}

/// Counts the changes to the plugins, their settings and the managed
/// settings, so that a result can tell it is from before one.
pub(super) fn generation(app: &App) -> u64 {
    app.language_models.borrow().generation
}

/// Ends plugin processes off the main thread, which waits for a request
/// that runs and gives each a moment to quit.
fn stop(slots: Vec<Slot>) {
    if !slots.is_empty() {
        std::thread::spawn(move || {
            for slot in slots {
                drop(slot.lock().map(|mut process| process.take()));
            }
        });
    }
}

/// The plugins were found again, maybe in new versions: each starts anew.
/// The runs that wait for a plugin that went learn it before its process
/// stops.
pub(super) fn plugins_found(app: &Rc<App>) {
    let all = std::mem::take(&mut app.language_models.borrow_mut().processes);
    changed(app);
    stop(all.into_values().collect());
}

/// The providers as last listed, also those the managed settings refuse.
fn listed_providers(app: &App) -> Option<Vec<Provider>> {
    app.language_models.borrow().providers.clone()
}

/// Whether the plugins are to be asked for their providers: they were not
/// yet, or a while ago one of them did not answer.
pub(super) fn out_of_date(app: &App) -> bool {
    let models = app.language_models.borrow();
    models.providers.is_none()
        || models
            .incomplete
            .is_some_and(|since| since.elapsed() >= RETRY_AFTER)
}

/// Why the managed settings do not let text go to `provider`, such as
/// `AllowCloudTextProcessing` for one whose plugin is not local, or
/// `AllowedLlmProviders`.
fn refusal(app: &App, provider: &Provider) -> Option<Refusal> {
    let plugins = &app.state.borrow().plugins;
    let manifest = &plugins
        .iter()
        .find(|p| p.manifest.id == provider.plugin_id)?
        .manifest;
    app.restrictions().llm(
        &manifest.id,
        &provider.info.id,
        &manifest.locality,
        &manifest.categories,
    )
}

/// The providers as last listed that the managed settings offer, without
/// asking the plugins.
pub(super) fn known_providers(app: &App) -> Option<Vec<Provider>> {
    let mut providers = listed_providers(app)?;
    providers.retain(|p| refusal(app, p).is_none());
    Some(providers)
}

/// The language models the managed settings offer a request, asked for
/// when they are not known, as [`providers`] asks for them: see
/// [`offered`].
pub(super) async fn offered_providers(app: &Rc<App>) -> Vec<Provider> {
    let providers = providers(app).await;
    let enforced = enforced_among(app, Some(&providers));
    offered(providers, enforced, |p| refusal(app, p))
}

/// The providers among `providers`, as listed, that a request may use, as
/// Workflows offers them: those `refused` names no reason against, with
/// their models. Under the enforced language model `enforced`, which takes
/// the place of every request's choice, only its provider with its model,
/// and none while it cannot be used, as every request then gets its
/// reason. A provider that lists no models takes the enforced one as
/// named.
fn offered(
    providers: Vec<Provider>,
    enforced: Option<Result<(Provider, String), Refusal>>,
    refused: impl Fn(&Provider) -> Option<Refusal>,
) -> Vec<Provider> {
    match enforced {
        Some(Ok((mut provider, model))) => {
            let listed = provider.info.models.iter().find(|m| m.id == model).cloned();
            provider.info.models = vec![listed.unwrap_or_else(|| LlmModel::new(&model, &model))];
            vec![provider]
        }
        Some(Err(_)) => Vec::new(),
        None => providers
            .into_iter()
            .filter(|p| refused(p).is_none())
            .collect(),
    }
}

/// Whether the managed settings refuse the language models of a plugin
/// that offers some, or one of its providers: why, for Workflows.
pub(super) fn managed_refusal(app: &App) -> Option<Refusal> {
    let restrictions = app.restrictions();
    llm_plugins(app)
        .iter()
        .find_map(|plugin| {
            let m = &plugin.manifest;
            restrictions.llm_plugin(&m.id, &m.locality, &m.categories)
        })
        .or_else(|| {
            listed_providers(app)?
                .iter()
                .find_map(|provider| refusal(app, provider))
        })
}

/// Whether the managed settings lock the language model of workflows: they
/// enforce one, or its pair waits until it can be applied.
pub(super) fn locked(app: &App) -> bool {
    app.restrictions().locks_llm()
}

/// The provider and model of the enforced language model, or why it cannot
/// be used: [`pair_choice`] for the app's plugins and the providers as
/// last listed. `None` without an enforced pair, and while the providers it
/// needs are not known yet.
pub(super) fn enforced(app: &App) -> Option<Result<(Provider, String), Refusal>> {
    enforced_among(app, listed_providers(app).as_deref())
}

/// The enforced language model among `providers`, as [`enforced`].
fn enforced_among(
    app: &App,
    providers: Option<&[Provider]>,
) -> Option<Result<(Provider, String), Refusal>> {
    let restrictions = app.restrictions();
    let pair = restrictions.llm_pair()?;
    pair_of(app, &restrictions, pair, providers)
}

/// The provider and model of the recommended language model among the
/// providers as last listed, or why it cannot be used. `None` without a
/// recommendation, and while the providers are not known yet.
pub(super) fn recommended(app: &App) -> Option<Result<(Provider, String), Refusal>> {
    let restrictions = app.restrictions();
    let pair = restrictions.llm_recommended()?;
    pair_of(
        app,
        &restrictions,
        Ok(pair),
        listed_providers(app).as_deref(),
    )
}

/// [`pair_choice`] for the app's plugins.
fn pair_of(
    app: &App,
    restrictions: &Restrictions,
    pair: Result<&Pair, Refusal>,
    providers: Option<&[Provider]>,
) -> Option<Result<(Provider, String), Refusal>> {
    let settings = app.settings.borrow();
    pair_choice(
        restrictions,
        pair,
        &app.state.borrow().plugins,
        |p| p.is_compatible() && settings.plugin_enabled(&p.manifest.id),
        providers,
    )
}

/// The provider and model the pair `pair`, enforced or recommended, names,
/// as macOS resolves `LlmProviderId` and `LlmModelId`, or why it cannot be
/// used. A blocked pair (`Err` in `pair`) waits. The pair names a plugin of
/// `installed`, which `enabled` says the user has on, and one of its
/// providers in `providers`, as listed, also those refused: by
/// `<plugin ID>:<provider ID>`, where the provider is its ID or its name,
/// or by the plugin's ID when it has one provider. The model is one the
/// provider lists, in any letter case, which comes back in its spelling;
/// a provider that lists none takes it as named. `None` when it takes
/// `providers`, which are not known yet.
fn pair_choice(
    restrictions: &Restrictions,
    pair: Result<&Pair, Refusal>,
    installed: &[InstalledPlugin],
    enabled: impl Fn(&InstalledPlugin) -> bool,
    providers: Option<&[Provider]>,
) -> Option<Result<(Provider, String), Refusal>> {
    let pair = match pair {
        Ok(pair) => pair,
        Err(refusal) => return Some(Err(refusal)),
    };
    let (plugin_id, named) = pair.components();
    let Some(plugin) = installed
        .iter()
        .find(|p| p.manifest.id.eq_ignore_ascii_case(plugin_id))
    else {
        return Some(Err(Refusal::LlmProviderMissing));
    };
    let m = &plugin.manifest;
    if let Some(refusal) = restrictions.plugin(&m.id, &m.locality, &m.categories) {
        return Some(Err(refusal));
    }
    if !enabled(plugin) {
        return Some(Err(Refusal::LlmProviderOff));
    }
    let own: Vec<&Provider> = providers?.iter().filter(|p| p.plugin_id == m.id).collect();
    let provider = match named {
        Some(named) => own.iter().find(|p| {
            p.info.id.eq_ignore_ascii_case(named) || p.info.name.eq_ignore_ascii_case(named)
        }),
        None => own.first().filter(|_| own.len() == 1),
    };
    let Some(provider) = provider else {
        return Some(Err(Refusal::LlmProviderUnnamed));
    };
    if let Some(refusal) = restrictions.llm(&m.id, &provider.info.id, &m.locality, &m.categories) {
        return Some(Err(refusal));
    }
    let models = &provider.info.models;
    let model = if models.is_empty() {
        Some(pair.model.clone())
    } else {
        models
            .iter()
            .find(|model| model.id.eq_ignore_ascii_case(&pair.model))
            .map(|model| model.id.clone())
    };
    Some(
        model
            .map(|model| ((*provider).clone(), model))
            .ok_or(Refusal::LlmModelMissing),
    )
}

/// Why the managed settings refuse the provider a workflow names by `id`
/// when it is not offered: a provider they refuse, else a plugin they
/// refuse as a whole, which is never asked for its providers. As macOS
/// remembers the IDs of a refused plugin's providers, such a plugin is
/// found by its ID, its name, which is the ID of the provider of Claude,
/// Cerebras and Groq, or for OpenAI Compatible the ID of a server profile.
pub(super) fn chosen_refusal(app: &App, id: &str) -> Option<Refusal> {
    if let Some(refusal) = listed_providers(app)
        .as_deref()
        .and_then(|providers| find(providers, id))
        .and_then(|provider| refusal(app, provider))
    {
        return Some(refusal);
    }
    let profiles: Vec<String> = app
        .state
        .borrow()
        .server_profiles
        .as_ref()
        .map(|profiles| profiles.ids())
        .unwrap_or_default();
    named_by_refused(&llm_plugins(app), &profiles, id, |plugin| {
        app.plugin_refusal(&plugin.manifest.id)
    })
}

/// Why `refused` refuses the plugin among `plugins` that a workflow's
/// provider `id` names: by the plugin's ID or name, or, for OpenAI
/// Compatible, by one of its server `profiles`, in any letter case.
fn named_by_refused(
    plugins: &[InstalledPlugin],
    profiles: &[String],
    id: &str,
    refused: impl Fn(&InstalledPlugin) -> Option<Refusal>,
) -> Option<Refusal> {
    plugins
        .iter()
        .filter(|plugin| {
            let m = &plugin.manifest;
            m.id.eq_ignore_ascii_case(id)
                || m.name.eq_ignore_ascii_case(id)
                || (m.id == tw_openai_compatible::PLUGIN_ID
                    && profiles
                        .iter()
                        .any(|profile| profile.eq_ignore_ascii_case(id)))
        })
        .find_map(refused)
}

/// Asks the plugins for their providers again, without unlocking the
/// keyring, as a page that shows them opens: a plugin may have fetched its
/// models since it last answered. Tells the pages when they changed. While
/// a refresh runs, another only makes it list once more.
pub(super) fn refresh(app: &Rc<App>) {
    if !app.language_models.borrow_mut().refreshes.start() {
        return;
    }
    let app = Rc::clone(app);
    glib::spawn_future_local(async move {
        loop {
            let before = known_providers(&app);
            relist(&app, false).await;
            let after = known_providers(&app);
            // A list that a change made out of date is not kept, and the
            // change has told the pages.
            if after.is_some() && after != before {
                super::workflows::providers_changed(&app);
            }
            if !app.language_models.borrow_mut().refreshes.next() {
                break;
            }
        }
    });
}

/// The providers of all plugins, also those the managed settings refuse,
/// asked for when they are not known, or again a while after a plugin did
/// not answer.
pub(super) async fn providers(app: &Rc<App>) -> Vec<Provider> {
    if !out_of_date(app)
        && let Some(providers) = listed_providers(app)
    {
        return providers;
    }
    relist(app, false).await.0
}

/// Asks every plugin for its providers; with `keys`, after reading their keys
/// from the keyring, so that providers that need a key know whether they
/// have one. A list that a change made out of date while it was made is made
/// again, so that a workflow picks from the plugins and settings of the
/// moment. Also returns why the keyring could not be read for a cloud
/// service, which may be why none is ready.
async fn relist(app: &Rc<App>, keys: bool) -> (Vec<Provider>, Option<String>) {
    let mut providers = Vec::new();
    let mut keyring = None;
    for _ in 0..LIST_ATTEMPTS {
        let generation = app.language_models.borrow().generation;
        // Answers counted after this are newer than the list.
        let began = ANSWERS.load(Ordering::Relaxed);
        let found = list(app.as_ref(), generation, keys).await;
        keyring = keyring.or_else(|| found.keyring.clone());
        let failed = found.failed();
        let kept = {
            let mut models = app.language_models.borrow_mut();
            let models = &mut *models;
            if models.generation == generation {
                providers = merge_listing(
                    models.providers.as_deref(),
                    &mut models.observed,
                    found,
                    began,
                );
                models.providers = Some(providers.clone());
                models.incomplete = failed.then(Instant::now);
                true
            } else {
                providers = found.providers();
                false
            }
        };
        if kept {
            // Before a request that asked for the list picks its language
            // model.
            super::workflows::providers_listed(app);
            break;
        }
    }
    (providers, keyring)
}

/// Whether the answer of the plugin `plugin` counted `order` in [`ANSWERS`]
/// is newer than the one kept, as counted in `newest`, which it then is.
fn newer(newest: &mut HashMap<String, u64>, plugin: &str, order: u64) -> bool {
    let kept = newest.entry(plugin.to_owned()).or_default();
    if order <= *kept {
        return false;
    }
    *kept = order;
    true
}

/// The new list of providers, made of each plugin's answer in `found`, to
/// put in place of `known`. A plugin that answered a request after it
/// answered the list keeps its newer providers from `known`. So does a
/// plugin that did not answer the list, when a request it answered after
/// the list began, counted after `began` in [`ANSWERS`], is kept. Each
/// plugin keeps its place in the order the plugins were asked, also one
/// that listed no providers, so that Automatic picks in that order.
fn merge_listing(
    known: Option<&[Provider]>,
    newest: &mut HashMap<String, u64>,
    found: Found,
    began: u64,
) -> Vec<Provider> {
    let kept = |plugin: &str| {
        known
            .into_iter()
            .flatten()
            .filter(|p| p.plugin_id == plugin)
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut merged = Vec::new();
    for (plugin, answered) in found.plugins {
        match answered {
            Answered::Listed(providers, order) if order == 0 || newer(newest, &plugin, order) => {
                merged.extend(providers);
            }
            Answered::Listed(..) => merged.extend(kept(&plugin)),
            Answered::Failed if newest.get(&plugin).is_some_and(|&kept| kept > began) => {
                merged.extend(kept(&plugin));
            }
            Answered::Failed => {}
        }
    }
    merged
}

/// What listing the providers needs of the app, so that a test can stand
/// in for it.
trait Listing {
    /// Counts the changes, as [`generation`].
    fn generation(&self) -> u64;
    /// The plugins to ask, as [`plugins`].
    fn plugins(&self) -> Vec<InstalledPlugin>;
    /// The plugin with the ID `id` as it is now, held for listing, as
    /// [`hold`].
    fn hold(&self, id: &str) -> Result<(InstalledPlugin, Refused), String>;
    /// The plugin's settings, as [`plugin_settings`]: with `keys`, after
    /// reading its keys from the keyring, which may ask to unlock it and
    /// fails when it stays locked; else with the keys it got last while the
    /// keyring is locked. Reading them may wait.
    async fn settings(
        &self,
        plugin: &InstalledPlugin,
        keys: bool,
    ) -> Result<PluginSettings, SecretError>;
    /// Gives the plugin its settings unless `refused` stops it first, and
    /// returns the answer that lists its providers.
    async fn configure(
        &self,
        plugin: &InstalledPlugin,
        settings: PluginSettings,
        refused: Refused,
    ) -> Result<Observation, PluginError>;
}

impl Listing for App {
    fn generation(&self) -> u64 {
        generation(self)
    }

    fn plugins(&self) -> Vec<InstalledPlugin> {
        plugins(self)
    }

    fn hold(&self, id: &str) -> Result<(InstalledPlugin, Refused), String> {
        hold(self, id, Purpose::List, None, None)
    }

    async fn settings(
        &self,
        plugin: &InstalledPlugin,
        keys: bool,
    ) -> Result<PluginSettings, SecretError> {
        plugin_settings(self, plugin, keys).await
    }

    async fn configure(
        &self,
        plugin: &InstalledPlugin,
        settings: PluginSettings,
        refused: Refused,
    ) -> Result<Observation, PluginError> {
        run(self, plugin, settings, None, refused)
            .await
            .map(|(configured, _)| configured)
    }
}

/// What a plugin answered when [`list`] asked it for its providers.
#[derive(Debug)]
enum Answered {
    /// Its providers, and its answer as counted in [`ANSWERS`]; 0 for a run
    /// that gave the plugin nothing.
    Listed(Vec<Provider>, u64),
    /// It did not answer.
    Failed,
}

/// What [`list`] found: each plugin's answer, in the order they were asked,
/// and why the keyring could not be read for a cloud service.
#[derive(Debug, Default)]
struct Found {
    plugins: Vec<(String, Answered)>,
    keyring: Option<String>,
}

impl Found {
    /// Whether a plugin did not answer.
    fn failed(&self) -> bool {
        self.plugins
            .iter()
            .any(|(_, answered)| matches!(answered, Answered::Failed))
    }

    /// The providers as the plugins listed them.
    fn providers(self) -> Vec<Provider> {
        self.plugins
            .into_iter()
            .flat_map(|(_, answered)| match answered {
                Answered::Listed(providers, _) => providers,
                Answered::Failed => Vec::new(),
            })
            .collect()
    }
}

/// Asks each plugin for its providers; with `keys`, after reading its keys
/// from the keyring. Stops early once a change makes the list out of date,
/// so that a plugin turned off meanwhile is not started.
async fn list(app: &impl Listing, generation: u64, keys: bool) -> Found {
    let mut found = Found::default();
    // The keyring's first error. After it, as when the user dismissed the
    // prompt, the plugins get the keys they got last and do not ask again.
    let mut failed: Option<String> = None;
    for plugin in app.plugins() {
        if app.generation() != generation {
            break;
        }
        let settings = match app.settings(&plugin, keys && failed.is_none()).await {
            Ok(settings) => settings,
            Err(error) => {
                eprintln!(
                    "typewhisper: the keys of {} could not be read: {error}",
                    plugin.manifest.id
                );
                failed = Some(error.to_string());
                app.settings(&plugin, false).await.unwrap_or_default()
            }
        };
        if let Some(error) = &failed {
            found.keyring = found
                .keyring
                .or_else(|| keyring_failure(&plugin.manifest, error));
        }
        // Right before the plugin is started or gets its settings and keys:
        // while they were read, the plugin may have been turned off, removed
        // or updated, and the managed settings may have changed. Then the
        // list is out of date and made again.
        if app.generation() != generation {
            break;
        }
        let Ok((plugin, refused)) = app.hold(&plugin.manifest.id) else {
            continue;
        };
        let answered = match app.configure(&plugin, settings, refused).await {
            Ok(answer) => Answered::Listed(listed(&plugin, &answer.listing), answer.order),
            Err(error) => {
                eprintln!(
                    "typewhisper: {} lists no language models: {error}",
                    plugin.manifest.name
                );
                Answered::Failed
            }
        };
        found.plugins.push((plugin.manifest.id.clone(), answered));
    }
    found
}

fn listed(plugin: &InstalledPlugin, answer: &Value) -> Vec<Provider> {
    LlmProvider::list(answer)
        .into_iter()
        .map(|info| Provider {
            plugin_id: plugin.manifest.id.clone(),
            info,
        })
        .collect()
}

/// The provider a saved choice names: by the provider's ID, as macOS saves
/// it, else by the plugin's ID, as Windows saves it.
pub(super) fn find<'a>(providers: &'a [Provider], id: &str) -> Option<&'a Provider> {
    providers
        .iter()
        .find(|p| p.info.id == id)
        .or_else(|| providers.iter().find(|p| p.plugin_id == id))
}

/// Whether two saved choices name the same provider, which macOS saves by
/// the provider's ID and Windows by the plugin's.
pub(super) fn same(providers: &[Provider], a: &str, b: &str) -> bool {
    a == b
        || matches!(
            (find(providers, a), find(providers, b)),
            (Some(a), Some(b)) if std::ptr::eq(a, b)
        )
}

/// The providers as a picker lists them, each with the ID to save and its
/// name. One that a `saved` ID names by its plugin's ID keeps that ID, the
/// first that does, so an unchanged choice is saved as it was; a saved ID
/// that names none comes last, as not available.
pub(super) fn choices(providers: &[Provider], saved: &[&str]) -> Vec<(String, String)> {
    let mut listed: Vec<(String, String)> = providers
        .iter()
        .map(|p| {
            let id = saved
                .iter()
                .find(|id| find(providers, id).is_some_and(|named| std::ptr::eq(named, p)))
                .map_or_else(|| p.info.id.clone(), |id| (*id).to_owned());
            (id, p.info.name.clone())
        })
        .collect();
    for id in saved {
        if find(providers, id).is_none() && !listed.iter().any(|(listed, _)| listed == id) {
            let name = tr_with("{provider} (not available)", &[("provider", id)]);
            listed.push(((*id).to_owned(), name));
        }
    }
    listed
}

/// The provider a saved choice `id` names among `providers`, as listed, also
/// those the managed settings refuse, when they offer it, or why not:
/// `refused` tells why they refuse a provider. As [`find`] looks, by the
/// provider's ID, as macOS saves it, the first provider with that ID; when
/// they refuse it, that is the answer, as macOS asks them about that
/// provider before it looks among those they offer, so another plugin's
/// provider with the same ID never takes its place. Else by the plugin's
/// ID, as Windows saves it, the first of the plugin's providers that they
/// offer, else the refusal of the first. `Err(None)` when it names none.
fn named<'a>(
    providers: &'a [Provider],
    id: &str,
    refused: &impl Fn(&Provider) -> Option<Refusal>,
) -> Result<&'a Provider, Option<Refusal>> {
    if let Some(provider) = providers.iter().find(|p| p.info.id == id) {
        return refused(provider).map_or(Ok(provider), |refusal| Err(Some(refusal)));
    }
    let own = || providers.iter().filter(|p| p.plugin_id == id);
    own()
        .find(|p| refused(p).is_none())
        .ok_or_else(|| own().find_map(refused))
}

/// The provider a workflow uses among `providers`, as listed, also those
/// the managed settings refuse; `refused` tells why they refuse one. Its
/// own choice, `chosen`, else the default language model, `default`, each
/// as [`named`] finds it, else the first offered provider that is ready,
/// as macOS falls back to its default provider. A choice is the provider's
/// ID as macOS saves it, or the plugin's ID as Windows saves it. The
/// workflow's own choice that they refuse is refused. A default that they
/// refuse counts as gone, so it falls back to the first offered provider
/// that is ready; without one, its refusal is the reason, else that of any
/// refused provider, also when the default is gone.
pub(super) fn choose(
    providers: &[Provider],
    chosen: Option<&str>,
    default: Option<&str>,
    refused: impl Fn(&Provider) -> Option<Refusal>,
) -> Result<Provider, Option<Refusal>> {
    if let Some(id) = chosen {
        return named(providers, id, &refused).cloned();
    }
    let default = default.map(|id| named(providers, id, &refused));
    if let Some(Ok(provider)) = default {
        return Ok(provider.clone());
    }
    if let Some(provider) = providers
        .iter()
        .find(|p| p.info.ready && refused(p).is_none())
    {
        return Ok(provider.clone());
    }
    Err(default
        .and_then(Result::err)
        .flatten()
        .or_else(|| providers.iter().find_map(&refused)))
}

/// The provider, model and effort a workflow's request uses among
/// `providers`: the provider as [`choose`] picks it for the workflow's own
/// choice `chosen` and the default language model `default`, and the model
/// and effort as [`model_and_effort`] takes them from the workflow's `own`
/// or from the default.
pub(super) fn pick(
    providers: &[Provider],
    chosen: Option<&str>,
    own: (Option<String>, Option<String>),
    default: Option<&ModelChoice>,
    refused: impl Fn(&Provider) -> Option<Refusal>,
) -> Result<(Provider, Option<String>, Option<String>), Option<Refusal>> {
    let default_id = default.map(|d| d.provider_id.as_str());
    let provider = choose(providers, chosen, default_id, refused)?;
    let (model, effort) = model_and_effort(providers, chosen, own, default.cloned(), &provider);
    Ok((provider, model, effort))
}

/// The provider and model a request of a workflow without a language model
/// of its own would use with `default` as the default language model, among
/// the providers as last listed, as [`pick`] picks them. `None` while the
/// providers are not known, and when it would use none.
pub(super) fn picked_by_default(
    app: &App,
    default: &ModelChoice,
) -> Option<(Provider, Option<String>)> {
    let providers = listed_providers(app)?;
    pick(&providers, None, (None, None), Some(default), |p| {
        refusal(app, p)
    })
    .ok()
    .map(|(provider, model, _)| (provider, model))
}

/// Why the managed settings leave none of the enabled plugins with language
/// models, `plugins`, to list its providers: the reason `refused` names for
/// the first, when it names one for each. `None` without such plugins or
/// when one may list its providers.
fn all_refused(
    plugins: &[InstalledPlugin],
    refused: impl Fn(&InstalledPlugin) -> Option<Refusal>,
) -> Option<Refusal> {
    let mut refusals = plugins.iter().map(refused);
    let first = refusals.next()??;
    refusals.all(|refusal| refusal.is_some()).then_some(first)
}

/// The effort a request sends: one its model takes, as the macOS app sends
/// none when a model's picker has no efforts. A model the provider does not
/// list keeps its effort, which its plugin leaves out if the model does not
/// take it.
fn effort_for(
    provider: &LlmProvider,
    model: Option<&str>,
    effort: Option<String>,
) -> Option<String> {
    effort.filter(|e| {
        provider
            .efforts_for(model)
            .is_none_or(|efforts| efforts.iter().any(|c| &c.id == e))
    })
}

/// The settings and keys the plugin gets before each request: those of the
/// server profiles for OpenAI Compatible, else its saved settings and the
/// keys in the keyring. Without `keys`, as for listing the providers, the
/// keyring is neither opened nor unlocked, so showing a page never asks for
/// its password; the keys the plugin got last count while it is locked.
/// Fails only with `keys`, when the keyring stays locked or cannot be read.
async fn plugin_settings(
    app: &App,
    plugin: &InstalledPlugin,
    keys: bool,
) -> Result<PluginSettings, SecretError> {
    let id = &plugin.manifest.id;
    let profiles = app.state.borrow().server_profiles.clone();
    if let Some(profiles) = profiles.filter(|_| id == tw_openai_compatible::PLUGIN_ID) {
        if keys {
            profiles.load_keys().await;
        }
        return Ok(profiles.plugin_settings());
    }
    let read = if keys {
        Some(secret_store(app).await?.load_all(id).await?)
    } else {
        let store = app.state.borrow().secrets.clone();
        match store {
            Some(store) => store
                .load_all_if_unlocked(id)
                .await
                .unwrap_or_else(|error| {
                    eprintln!("typewhisper: the keys of {id} could not be read: {error}");
                    None
                }),
            None => None,
        }
    };
    let secrets = keys_to_give(&mut app.language_models.borrow_mut().keys, id, read);
    Ok(PluginSettings {
        values: app.settings.borrow().plugin_values(id),
        secrets: secrets.unwrap_or_default(),
    })
}

/// The keys a plugin gets: those just `read` from the keyring, which are
/// kept, else those it got last. `None` when there are neither, as the
/// keyring was never read while open and unlocked.
fn keys_to_give(last: &mut HashMap<String, Keys>, id: &str, read: Option<Keys>) -> Option<Keys> {
    match read {
        Some(keys) => {
            last.insert(id.to_owned(), keys.clone());
            Some(keys)
        }
        None => last.get(id).cloned(),
    }
}

/// Whether the keys of a plugin that text may go to were never read, as the
/// keyring was not open or stayed locked whenever the providers were
/// listed: a provider that needs a key may have one without knowing it.
fn keys_unread(app: &App) -> bool {
    let mut plugins = plugins(app);
    plugins.retain(|p| {
        p.manifest.id != tw_openai_compatible::PLUGIN_ID && app.text_refusal(p).is_none()
    });
    if plugins.is_empty() {
        return false;
    }
    if app.state.borrow().secrets.is_none() {
        return true;
    }
    let models = app.language_models.borrow();
    plugins
        .iter()
        .any(|p| !models.keys.contains_key(&p.manifest.id))
}

/// The plugin's settings without its keys, when the keyring failed.
fn without_keys(app: &App, plugin: &InstalledPlugin, error: &SecretError) -> PluginSettings {
    eprintln!(
        "typewhisper: the keys of {} could not be read: {error}",
        plugin.manifest.id
    );
    PluginSettings {
        values: app.settings.borrow().plugin_values(&plugin.manifest.id),
        secrets: Default::default(),
    }
}

/// The answer that lists a plugin's providers: to its settings, or to
/// `initialize` for a plugin that takes no settings.
fn listing(takes_settings: bool, configured: Value, initialized: &Value) -> Value {
    if takes_settings {
        configured
    } else {
        initialized.clone()
    }
}

/// Why a request's plugin may not run: it was turned off or removed.
fn turned_off() -> String {
    tr("The plugin of the language model is turned off or no longer installed.")
}

/// The plugin with the ID `id` among the enabled plugins that run here, when
/// `refused` names no reason of the managed settings against it, such as
/// for the plugin or its text. Why not, in the app's language.
fn may_use(
    enabled: Vec<InstalledPlugin>,
    id: &str,
    refused: impl Fn(&InstalledPlugin) -> Option<Refusal>,
) -> Result<InstalledPlugin, String> {
    let Some(plugin) = enabled.into_iter().find(|p| p.manifest.id == id) else {
        return Err(turned_off());
    };
    match refused(&plugin) {
        Some(refusal) => Err(refusal.text()),
        None => Ok(plugin),
    }
}

/// The plugin with the ID `id` as it is now, when it may run for `purpose`,
/// and for a workflow's text for its `target`: [`may_use`] for the app's
/// plugins and managed settings of the moment, and [`enforced_allows`] for
/// the enforced language model as it resolves now. Why not, in the app's
/// language, or [`CHANGED`] or [`OTHER_PAIR`] when the request is to start
/// over.
fn eligible(
    app: &App,
    id: &str,
    purpose: Purpose,
    target: Option<&Target>,
) -> Result<InstalledPlugin, String> {
    let restrictions = app.restrictions();
    let plugin = may_use(llm_plugins(app), id, |plugin| match (purpose, target) {
        (Purpose::List, _) => app.plugin_refusal(&plugin.manifest.id),
        (Purpose::Text, None) => app.text_refusal(plugin),
        (Purpose::Text, Some(target)) => {
            let m = &plugin.manifest;
            restrictions.llm_request(&m.id, &target.provider, &m.locality, &m.categories)
        }
    })?;
    if let (Purpose::Text, Some(target)) = (purpose, target)
        && restrictions.llm_pair().is_some()
    {
        enforced_allows(enforced(app), &plugin.manifest.id, target)?;
    }
    Ok(plugin)
}

/// Whether the enforced language model, as it resolves now (`enforced`, see
/// [`pair_choice`]), lets a workflow's text go to `target`, a provider of
/// the plugin `plugin_id`. As macOS checks a request against the resolved
/// pair, and not against its text: only its provider and model may get
/// the text, and a pair that cannot be used refuses with its reason, such
/// as one that names a plugin with two providers. Another provider or
/// model makes the request start over, [`OTHER_PAIR`], and so do providers
/// that are not known, as after a change, [`CHANGED`], so that the request
/// is held to the rules a new one is. Only while a pair is enforced.
fn enforced_allows(
    enforced: Option<Result<(Provider, String), Refusal>>,
    plugin_id: &str,
    target: &Target,
) -> Result<(), String> {
    match enforced {
        Some(Ok((provider, model)))
            if provider.plugin_id == plugin_id
                && provider.info.id == target.provider
                && target.model.as_deref() == Some(model.as_str()) =>
        {
            Ok(())
        }
        Some(Ok(_)) => Err(OTHER_PAIR.to_owned()),
        Some(Err(refusal)) => Err(refusal.text()),
        None => Err(CHANGED.to_owned()),
    }
}

/// The plugin with the ID `id` as it is now, held for a run for `purpose`
/// when it is [`eligible`]. Checked after the last wait before the run, so
/// that a plugin turned off or refused meanwhile is not used. A change
/// that refuses the plugin while the run still waits for it stops the run
/// before it touches the plugin, and so does a [`cancelled`] request that
/// `wanted` no longer wants.
fn hold(
    app: &App,
    id: &str,
    purpose: Purpose,
    target: Option<Target>,
    wanted: Option<Wanted>,
) -> Result<(InstalledPlugin, Refused), String> {
    let plugin = eligible(app, id, purpose, target.as_ref())?;
    let refused = Refused::default();
    let mut models = app.language_models.borrow_mut();
    // Runs that are done are forgotten.
    models
        .waiting
        .retain(|waiting| waiting.run.strong_count() > 0);
    models.waiting.push(Waiting {
        plugin_id: id.to_owned(),
        installed: plugin.clone(),
        purpose,
        target,
        run: Arc::downgrade(&refused),
        wanted,
    });
    Ok((plugin, refused))
}

fn slot(app: &App, plugin_id: &str) -> Slot {
    Arc::clone(
        app.language_models
            .borrow_mut()
            .processes
            .entry(plugin_id.to_owned())
            .or_default(),
    )
}

/// Gives the plugin its `settings` and, with `call`, sends it a request off
/// the main thread. Returns the answer to the settings and to the request,
/// or why the plugin did not take its settings. A run that `refused` stops
/// by the time the plugin is free does not start the plugin or give it
/// anything, and both answers are `null`, the first counted 0. A request
/// it stops while the plugin gets its settings is not sent, and its answer
/// is `null`.
async fn run(
    app: &App,
    plugin: &InstalledPlugin,
    settings: PluginSettings,
    call: Option<(&'static str, Value, Duration)>,
    refused: Refused,
) -> Result<Ran, PluginError> {
    let slot = slot(app, &plugin.manifest.id);
    let installed = plugin.clone();
    gio::spawn_blocking(move || {
        let start = || {
            let data = tw_platform::plugin_data_dir(&installed.manifest.id)?;
            let (process, initialized) =
                PluginProcess::start(&installed, &data, env!("CARGO_PKG_VERSION"))?;
            Ok(Started {
                process,
                initialized,
            })
        };
        run_in(&slot, start, &settings, call, &refused)
    })
    .await
    .unwrap_or_else(|_| Err(PluginError::Protocol("the plugin host crashed".into())))
}

/// What [`run`] does off the main thread: waits for the plugin's `slot`,
/// which a request that runs holds, then starts the plugin when it does not
/// run, gives it its `settings` and sends `call`, unless `refused` stops the
/// run first.
fn run_in<P: Talk>(
    slot: &Mutex<Option<Started<P>>>,
    start: impl FnOnce() -> Result<Started<P>, PluginError>,
    settings: &PluginSettings,
    call: Option<(&str, Value, Duration)>,
    refused: &Refused,
) -> Result<Ran, PluginError> {
    let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let result = (|| -> Result<Ran, PluginError> {
        // While this waited for the plugin, such as for a request that ran,
        // a change may have turned it off or refused it, or the request may
        // have been cancelled.
        if !still_allowed(refused) {
            return Ok((Observation::default(), Ok(Value::Null)));
        }
        if slot.is_none() {
            *slot = Some(start()?);
            // Right before the plugin gets its settings and keys: while it
            // started, a change may have refused it, or the request may
            // have been cancelled. The process stays for the next run, and
            // a change that turned the plugin off stops it.
            if !still_allowed(refused) {
                return Ok((Observation::default(), Ok(Value::Null)));
            }
        }
        let started = slot.as_mut().expect("started above");
        let process = &mut started.process;
        let configured = Observation {
            listing: listing(
                process.takes_settings(),
                process.configure(settings)?,
                &started.initialized,
            ),
            // While the plugin is held, so in the order it answered.
            order: ANSWERS.fetch_add(1, Ordering::Relaxed) + 1,
        };
        let answer = match call {
            // Right before the text goes out: while the plugin got its
            // settings, a change may have refused it, or the request may
            // have been cancelled. Nothing waits between this and writing
            // the request, and from here on new settings keep the answer
            // instead of sending the text again.
            Some((method, params, limit)) if send_now(refused) => {
                process.call(method, params, limit)
            }
            _ => Ok(Value::Null),
        };
        Ok((configured, answer))
    })();
    let error = match &result {
        Err(error) | Ok((_, Err(error))) => Some(error),
        Ok((_, Ok(_))) => None,
    };
    if matches!(
        error,
        Some(PluginError::Io(_) | PluginError::Protocol(_) | PluginError::TimedOut(_))
    ) {
        // A new process for the next request.
        *slot = None;
    }
    result
}

/// Sends a workflow's request to its provider. Returns the model's text, or
/// why there is none, in the app's language. `wanted` says whether the
/// request is still wanted, such as a dictation that was not cancelled. It
/// is asked after each wait and, while the request waits for its plugin,
/// whenever a request is [`cancelled`]. Once it says no, no text goes out.
pub(super) async fn process(
    app: &Rc<App>,
    request: Request,
    wanted: Wanted,
) -> Result<String, Failure> {
    loop {
        match attempt(app, &request, &wanted).await {
            Ok(text) => return Ok(text),
            Err(Stop::Failed(why)) => return Err(Failure::new(why, false)),
            Err(Stop::Unavailable(why)) => return Err(Failure::new(why, true)),
            // The plugin's settings changed before the text went out: the
            // request starts over with the providers and settings of the
            // moment.
            Err(Stop::StartOver) => {}
        }
    }
}

/// Why [`attempt`] ends without the model's text.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    /// Why there is no text, in the app's language.
    Failed(String),
    /// Why no language model can take the request, in the app's language.
    Unavailable(String),
    /// The plugin's settings changed before the text went out.
    StartOver,
}

impl From<String> for Stop {
    fn from(why: String) -> Self {
        Self::Failed(why)
    }
}

/// Why a run may not go on: it starts over for [`CHANGED`] and
/// [`OTHER_PAIR`], and fails for any other reason.
fn stop_for(why: String) -> Stop {
    if why == CHANGED || why == OTHER_PAIR {
        Stop::StartOver
    } else {
        Stop::Failed(why)
    }
}

/// What the gate of a run that ended says: nothing when it stayed open.
fn gate_result(why: Option<String>) -> Result<(), Stop> {
    why.map_or(Ok(()), |why| Err(stop_for(why)))
}

/// One go of [`process`].
async fn attempt(app: &Rc<App>, request: &Request, wanted: &Wanted) -> Result<String, Stop> {
    let mut providers = providers(app).await;
    // Before the keyring may ask to be unlocked.
    if !wanted() {
        return Err(NOT_WANTED.to_owned().into());
    }
    // As on macOS, an enforced language model takes the place of the
    // workflow's choice and of the default, without falling back to
    // another, and one that cannot be used is the reason. It sends no
    // effort, which leaves it to the provider.
    let (provider, model, effort) = match enforced_among(app, Some(&providers)) {
        Some(Err(refusal)) => return Err(refusal.text().into()),
        Some(Ok((provider, model))) => (provider, Some(model), None),
        None => choose_for(app, request, &mut providers, wanted).await?,
    };
    let effort = effort_for(&provider.info, model.as_deref(), effort);
    let target = Target {
        provider: provider.info.id.clone(),
        model: model.clone(),
    };
    let plugin =
        eligible(app, &provider.plugin_id, Purpose::Text, Some(&target)).map_err(stop_for)?;
    let llm = LlmRequest {
        provider_id: provider.info.id.clone(),
        model,
        system_prompt: request.system_prompt.clone(),
        user_text: request.user_text.clone(),
        temperature: request.temperature.filter(|_| provider.info.temperature),
        effort,
    };
    let params = serde_json::to_value(&llm).unwrap_or_else(|_| json!({}));
    let timeout = provider
        .info
        .timeout_seconds
        .map_or(DEFAULT_TIMEOUT, |s| Duration::from_secs(u64::from(s)));
    let name = provider.info.name.clone();
    let revision = settings_revision(app, &plugin.manifest.id);
    let settings = match plugin_settings(app, &plugin, true).await {
        Ok(settings) => settings,
        Err(error) => match keyring_failure(&plugin.manifest, &error) {
            Some(reason) => return Err(reason.into()),
            None => without_keys(app, &plugin, &error),
        },
    };
    // Right before the plugin gets its settings, keys and text, as for
    // audio: while the keyring opened, the dictation may have been
    // cancelled, the plugin may have been turned off, removed or updated,
    // and the managed settings may have changed.
    if !wanted() {
        return Err(NOT_WANTED.to_owned().into());
    }
    // Settings, profiles or keys saved while they were read: read again.
    if settings_revision(app, &plugin.manifest.id) != revision {
        return Err(Stop::StartOver);
    }
    // `run` may still wait for the plugin, such as while it lists its
    // providers or runs another request. A change meanwhile that refuses
    // the plugin, or a cancel, keeps the settings, keys and text here, and
    // new settings make the request start over. Once the text went out,
    // new settings keep the answer, so the text goes out once.
    let (held, refused) = hold(
        app,
        &plugin.manifest.id,
        Purpose::Text,
        Some(target),
        Some(Rc::clone(wanted)),
    )
    .map_err(stop_for)?;
    let plugin = as_listed(plugin, held)?;
    let generation = app.language_models.borrow().generation;
    let call = (LLM_PROCESS, params, timeout + PLUGIN_MARGIN);
    let result = run(app, &plugin, settings, Some(call), Arc::clone(&refused)).await;
    gate_result(take_gate(&refused))?;
    // The plugin's answer to its settings counts also when the request
    // then fails, such as for a provider that is no longer ready.
    let answer = result.and_then(|(configured, answer)| {
        remember(app, &plugin, &configured, generation);
        answer
    });
    match answer {
        Ok(answer) => {
            let text = answer["text"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if text.is_empty() {
                Err(tr_with("{engine} answered without any text.", &[("engine", &name)]).into())
            } else {
                Ok(text)
            }
        }
        Err(error) => Err(explain(&error, &name, &plugin.manifest).into()),
    }
}

/// The provider, model and effort of a workflow's `request` without an
/// enforced language model: its own choice, else the default, else the
/// first that is ready, among `providers`, which the keyring may list anew
/// while the request is `wanted`. A provider the managed settings refuse
/// names their reason.
async fn choose_for(
    app: &Rc<App>,
    request: &Request,
    providers: &mut Vec<Provider>,
    wanted: &Wanted,
) -> Result<(Provider, Option<String>, Option<String>), Stop> {
    // The providers were listed, maybe a while ago, and the default may
    // have changed since: the recommended language model becomes the
    // default one first, if it is still to.
    super::workflows::providers_listed(app);
    let mut default = super::workflows::default_model(app);
    let chosen = request.provider_id.as_deref();
    let choice = |providers: &[Provider], default: Option<&ModelChoice>| {
        let own = (request.model.clone(), request.effort.clone());
        pick(providers, chosen, own, default, |p| refusal(app, p))
    };
    let mut found = choice(providers, default.as_ref());
    // Listed without the keyring, a provider that needs a key does not know
    // it has one; the first that is ready may be one of them. The keyring
    // may ask to be unlocked, once.
    let mut keyring = None;
    if found.is_err() && chosen.is_none() && keys_unread(app) {
        (*providers, keyring) = relist(app, true).await;
        if !wanted() {
            return Err(NOT_WANTED.to_owned().into());
        }
        // With its key, the recommended language model's provider may be
        // ready now, and the list made it the default one.
        default = super::workflows::default_model(app);
        found = choice(providers, default.as_ref());
    }
    let default_id = default.as_ref().map(|d| d.provider_id.as_str());
    let found = match found {
        Ok(found) => found,
        Err(Some(refusal)) => return Err(refusal.text().into()),
        Err(None) => {
            return Err(Stop::Unavailable(match chosen {
                // A plugin the managed settings refuse as a whole lists no
                // providers; its reason counts.
                Some(id) => match chosen_refusal(app, id) {
                    Some(refusal) => refusal.text(),
                    None => tr_with(
                        "The language model “{provider}” is not available. Choose another one for the workflow.",
                        &[("provider", id)],
                    ),
                },
                // The managed settings may leave no plugin to list any, or
                // refuse the default's.
                None => match all_refused(&llm_plugins(app), |plugin| {
                    app.plugin_refusal(&plugin.manifest.id)
                })
                .or_else(|| default_id.and_then(|id| chosen_refusal(app, id)))
                {
                    Some(refusal) => refusal.text(),
                    None => keyring.unwrap_or_else(|| tr(NO_PROVIDER)),
                },
            }));
        }
    };
    Ok(found)
}

/// The plugin a request was made for, `listed`, whose providers named its
/// provider, model and timeout, as [`hold`] held it, `held`. A plugin found
/// again in another version or place while the keyring opened has no run
/// waiting for it that a change could stop, so the request starts over
/// here, and the new version never gets what the old one listed.
fn as_listed(listed: InstalledPlugin, held: InstalledPlugin) -> Result<InstalledPlugin, Stop> {
    if super::same_plugin(&listed, &held) {
        Ok(held)
    } else {
        Err(Stop::StartOver)
    }
}

/// The model and effort a request names for `provider`: the workflow's own,
/// `chosen`, when it chose a provider. Without one, as macOS goes down its
/// list of default language models, the workflow's own count for nothing:
/// the default language model's model and effort when it is `provider`,
/// also when it names the provider by its plugin's ID among `providers` as
/// Windows saves it, and none, which leaves them to the provider, for
/// another.
fn model_and_effort(
    providers: &[Provider],
    chosen: Option<&str>,
    own: (Option<String>, Option<String>),
    default: Option<ModelChoice>,
    provider: &Provider,
) -> (Option<String>, Option<String>) {
    match (chosen, default) {
        (Some(_), _) => own,
        (None, Some(default))
            if find(providers, &default.provider_id).is_some_and(|p| {
                p.plugin_id == provider.plugin_id && p.info.id == provider.info.id
            }) =>
        {
            (default.model_id, default.effort_id)
        }
        (None, _) => (None, None),
    }
}

/// Why a request stops when the keyring failed for `plugin`: a cloud
/// service's key is in the keyring, so a keyring that stays locked or fails
/// is the reason it has none. Other plugins go on without keys.
fn keyring_failure(plugin: &Manifest, error: &dyn Display) -> Option<String> {
    (plugin.locality == "cloud").then(|| {
        tr_with(
            "The keyring could not be read: {error}",
            &[("error", &error.to_string())],
        )
    })
}

/// Keeps the providers a plugin listed with its settings, which may have
/// changed since they were last asked for. A request that began before a
/// change, `generation`, keeps nothing, as its answer is out of date, and
/// neither does an answer older than the one kept for the plugin.
fn remember(app: &Rc<App>, plugin: &InstalledPlugin, configured: &Observation, generation: u64) {
    let fresh = listed(plugin, &configured.listing);
    let changed = {
        let mut models = app.language_models.borrow_mut();
        if models.generation != generation {
            return;
        }
        let models = &mut *models;
        let Some(providers) = models.providers.as_mut() else {
            return;
        };
        if !newer(&mut models.observed, &plugin.manifest.id, configured.order) {
            return;
        }
        replace_providers(providers, &plugin.manifest.id, fresh)
    };
    if changed {
        super::workflows::providers_changed(app);
    }
}

/// Puts `fresh` in place of the providers of the plugin `plugin_id`, where
/// the first of them was, so that Automatic keeps picking in the same
/// order. False when nothing changed.
fn replace_providers(providers: &mut Vec<Provider>, plugin_id: &str, fresh: Vec<Provider>) -> bool {
    let before: Vec<&LlmProvider> = providers
        .iter()
        .filter(|p| p.plugin_id == plugin_id)
        .map(|p| &p.info)
        .collect();
    let after: Vec<&LlmProvider> = fresh.iter().map(|p| &p.info).collect();
    if before == after {
        return false;
    }
    let at = providers
        .iter()
        .position(|p| p.plugin_id == plugin_id)
        .unwrap_or(providers.len());
    providers.retain(|p| p.plugin_id != plugin_id);
    let at = at.min(providers.len());
    providers.splice(at..at, fresh);
    true
}

/// Why a request failed, in the app's language. A provider of a server
/// profile misses a model; a cloud service's misses its API key.
fn explain(error: &PluginError, provider: &str, plugin: &Manifest) -> String {
    match error {
        PluginError::Plugin {
            kind: Some(kind), ..
        } if kind == error_kind::NOT_CONFIGURED && plugin.locality == "cloud" => tr_with(
            "{provider} needs an API key. Add it on the {plugin} page.",
            &[("provider", provider), ("plugin", &plugin.name)],
        ),
        PluginError::Plugin {
            kind: Some(kind), ..
        } if kind == error_kind::KEY_WITHOUT_WORKSPACE => tr(
            "This API key isn't assigned to a workspace. In the Claude Console, create a key in \
             a workspace such as Default.",
        ),
        PluginError::Plugin {
            kind: Some(kind), ..
        } if kind == error_kind::NOT_CONFIGURED => tr_with(
            "“{provider}” has no language model. Choose one for the workflow or in the server profile.",
            &[("provider", provider)],
        ),
        // A language model gets text, not a recording.
        PluginError::Plugin {
            kind: Some(kind), ..
        } if kind == error_kind::REQUEST_TOO_LARGE => tr_with(
            "The text is too long for {provider}.",
            &[("provider", provider)],
        ),
        PluginError::Plugin { .. } => crate::cloud::explain(error, provider),
        PluginError::TimedOut(_) => {
            tr_with("{engine} timed out. Try again.", &[("engine", provider)])
        }
        other => tr_with(
            "The {plugin} plugin stopped: {error}",
            &[("plugin", &plugin.name), ("error", &other.to_string())],
        ),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::{Cell, RefCell};

    use tw_platform::secrets::SecretStore;

    use super::*;

    fn provider(id: &str, ready: bool) -> Provider {
        Provider {
            plugin_id: "plugin".to_owned(),
            info: LlmProvider {
                id: id.to_owned(),
                name: id.to_owned(),
                models: Vec::new(),
                default_model: None,
                efforts: Vec::new(),
                default_effort: None,
                temperature: true,
                ready,
                timeout_seconds: None,
            },
        }
    }

    #[test]
    fn a_failure_tells_refusals_and_a_missing_model_from_other_errors() {
        let kind = |why: String, unavailable| Failure::new(why, unavailable).kind;
        for refusal in Refusal::ALL {
            assert_eq!(kind(refusal.text(), false), FailureKind::Refused);
            // A refusal is the reason also where no model is left.
            assert_eq!(kind(refusal.text(), true), FailureKind::Refused);
        }
        assert_eq!(kind(turned_off(), false), FailureKind::Unavailable);
        assert_eq!(
            kind("No language model is set up.".into(), true),
            FailureKind::Unavailable
        );
        assert_eq!(
            kind("HTTP 500: overloaded".into(), false),
            FailureKind::Failed
        );
    }

    #[test]
    fn resolves_the_workflow_choice_then_the_default_then_a_ready_provider() {
        let providers = [
            provider("a", false),
            provider("b", true),
            provider("c", true),
        ];
        let id = |providers: &[Provider], chosen, default| {
            choose(providers, chosen, default, |_| None)
                .ok()
                .map(|p| p.info.id)
        };
        assert_eq!(id(&providers, Some("c"), Some("b")), Some("c".into()));
        assert_eq!(id(&providers, Some("gone"), Some("b")), None);
        assert_eq!(id(&providers, None, Some("a")), Some("a".into()));
        assert_eq!(id(&providers, None, Some("gone")), Some("b".into()));
        assert_eq!(id(&providers, None, None), Some("b".into()));
        assert_eq!(id(&[provider("a", false)], None, None), None);
        // Windows saves the plugin's ID.
        assert_eq!(id(&providers, Some("plugin"), None), Some("a".into()));
    }

    #[test]
    fn a_refused_provider_is_not_replaced_by_another_plugins_with_its_id() {
        // Two plugins list a provider with the same ID. A saved choice names
        // the first one listed, as on macOS.
        let first = of_plugin("shared", "com.example.first");
        let second = of_plugin("shared", "com.example.second");
        let local = of_plugin("local", "com.example.local");
        let refused =
            |p: &Provider| (p.plugin_id == "com.example.first").then_some(Refusal::LlmProvider);
        let picked = |providers: &[Provider], chosen, default| {
            choose(providers, chosen, default, refused).map(|p| (p.plugin_id, p.info.id))
        };
        let ids = |p: &Provider| (p.plugin_id.clone(), p.info.id.clone());
        let providers = [first.clone(), local.clone(), second.clone()];
        // The workflow's own choice is refused, and its text does not go to
        // the second plugin with the model and effort it chose.
        assert_eq!(
            picked(&providers, Some("shared"), None),
            Err(Some(Refusal::LlmProvider))
        );
        // A refused default counts as gone: the first offered provider that
        // is ready, not the second plugin's because of the ID.
        assert_eq!(picked(&providers, None, Some("shared")), Ok(ids(&local)));
        // When that is the second plugin's, it gets neither the default's
        // model nor its effort.
        let both = [first.clone(), second.clone()];
        assert_eq!(picked(&both, None, Some("shared")), Ok(ids(&second)));
        let default = ModelChoice {
            id: "1".into(),
            provider_id: "shared".into(),
            model_id: Some("first-model".into()),
            effort_id: Some("high".into()),
        };
        assert_eq!(
            model_and_effort(&both, None, (None, None), Some(default), &second),
            (None, None)
        );
        // Without the first, the ID names the second.
        assert_eq!(
            picked(&[local, second.clone()], Some("shared"), None),
            Ok(ids(&second))
        );
        // Offered, the first one is used.
        assert_eq!(
            choose(&both, Some("shared"), None, |_| None).map(|p| ids(&p)),
            Ok(ids(&first))
        );
    }

    fn choice(id: &str) -> tw_plugin_protocol::LlmChoice {
        tw_plugin_protocol::LlmChoice {
            id: id.to_owned(),
            name: id.to_owned(),
        }
    }

    pub(in crate::app) fn of_plugin(id: &str, plugin_id: &str) -> Provider {
        Provider {
            plugin_id: plugin_id.to_owned(),
            ..provider(id, true)
        }
    }

    #[test]
    fn keeps_the_effort_of_a_model_the_provider_does_not_list() {
        let mut claude = provider("Claude", true).info;
        claude.default_model = Some("claude-opus-4-8".into());
        claude.models = vec![
            tw_plugin_protocol::LlmModel {
                efforts: Some(vec![choice("low"), choice("high")]),
                ..tw_plugin_protocol::LlmModel::new("claude-opus-4-8", "Claude Opus 4.8")
            },
            tw_plugin_protocol::LlmModel {
                efforts: Some(Vec::new()),
                ..tw_plugin_protocol::LlmModel::new("claude-haiku-4-5", "Claude Haiku 4.5")
            },
        ];
        let effort =
            |model: Option<&str>, effort: &str| effort_for(&claude, model, Some(effort.into()));
        // A workflow from a Mac backup, before the plugin fetched the list
        // with this model: the plugin decides.
        assert_eq!(
            effort(Some("claude-opus-5-5"), "low").as_deref(),
            Some("low")
        );
        // A listed model keeps only an effort it takes.
        assert_eq!(
            effort(Some("claude-opus-4-8"), "low").as_deref(),
            Some("low")
        );
        assert_eq!(effort(Some("claude-opus-4-8"), "max"), None);
        assert_eq!(effort(Some("claude-haiku-4-5"), "low"), None);
        // Without a model, the default model's.
        assert_eq!(effort(None, "high").as_deref(), Some("high"));
        assert_eq!(effort_for(&claude, Some("claude-opus-5-5"), None), None);
    }

    #[test]
    fn finds_and_lists_a_provider_by_the_plugin_id_that_windows_saves() {
        let providers = [
            of_plugin("Claude", "com.typewhisper.claude"),
            of_plugin("Groq", "com.typewhisper.groq"),
        ];
        let id = |p: Option<&Provider>| p.map(|p| p.info.id.clone());
        assert_eq!(id(find(&providers, "Groq")), Some("Groq".into()));
        assert_eq!(
            id(find(&providers, "com.typewhisper.claude")),
            Some("Claude".into())
        );
        assert_eq!(id(find(&providers, "Gone")), None);
        assert!(same(&providers, "Claude", "com.typewhisper.claude"));
        assert!(same(&providers, "Gone", "Gone"));
        assert!(!same(&providers, "Claude", "Groq"));
        assert!(!same(&providers, "Gone", "Claude"));
        let pair = |id: &str, name: &str| (id.to_owned(), name.to_owned());
        assert_eq!(
            choices(&providers, &[]),
            [pair("Claude", "Claude"), pair("Groq", "Groq")]
        );
        // The pickers show the provider under the saved ID, so a workflow
        // saved again unchanged keeps it, also while another one is chosen.
        let windows = [
            pair("com.typewhisper.claude", "Claude"),
            pair("Groq", "Groq"),
        ];
        assert_eq!(choices(&providers, &["com.typewhisper.claude"]), windows);
        assert_eq!(
            choices(&providers, &["com.typewhisper.claude", "Groq"]),
            windows
        );
        let gone = choices(&providers, &["Gone"]);
        assert_eq!(gone.len(), 3);
        assert_eq!(gone[2].0, "Gone");
        assert_eq!(gone[2].1, "Gone (not available)");
        // A workflow's provider that is gone stays listed while it chooses
        // another one, once.
        assert_eq!(choices(&providers, &["Gone", "Groq", "Gone"]).len(), 3);
    }

    #[test]
    fn a_refused_provider_chosen_by_its_plugin_id_says_why() {
        let providers = [of_plugin("Claude", "com.typewhisper.claude")];
        let refused =
            |p: &Provider| (p.plugin_id == "com.typewhisper.claude").then_some(Refusal::CloudText);
        assert_eq!(
            choose(&providers, Some("com.typewhisper.claude"), None, refused).map(|p| p.info.id),
            Err(Some(Refusal::CloudText))
        );
        assert_eq!(
            choose(&providers, None, Some("com.typewhisper.claude"), refused).map(|p| p.info.id),
            Err(Some(Refusal::CloudText))
        );
        assert_eq!(
            choose(&providers, Some("com.typewhisper.claude"), None, |_| None).map(|p| p.info.id),
            Ok("Claude".to_owned())
        );
    }

    fn restrictions(policy: Value) -> Restrictions {
        let Value::Object(object) = policy else {
            panic!("not an object");
        };
        Restrictions::new(&tw_platform::policy::validate(
            tw_platform::policy::Reading::Object(object, Vec::new()),
        ))
    }

    fn with_models(mut provider: Provider, name: &str, models: &[&str]) -> Provider {
        provider.info.name = name.to_owned();
        provider.info.models = models
            .iter()
            .map(|id| tw_plugin_protocol::LlmModel::new(*id, *id))
            .collect();
        provider
    }

    const CLAUDE: &str = "com.typewhisper.claude";
    const COMPATIBLE: &str = "com.typewhisper.openai-compatible";

    /// Claude, and OpenAI Compatible with two server profiles.
    fn pair_setup() -> (Vec<InstalledPlugin>, Vec<Provider>) {
        let mut compatible = installed(COMPATIBLE);
        compatible.manifest.categories = vec!["transcription".to_owned(), "llm".to_owned()];
        compatible.manifest.locality = "configurable".to_owned();
        let plugins = vec![installed(CLAUDE), compatible];
        let providers = vec![
            with_models(
                of_plugin("Claude", CLAUDE),
                "Claude",
                &["claude-sonnet-4-6", "claude-opus-5"],
            ),
            with_models(of_plugin("p1", COMPATIBLE), "LM Studio", &[]),
            with_models(of_plugin("p2", COMPATIBLE), "Ollama", &["gemma"]),
        ];
        (plugins, providers)
    }

    /// The provider ID and model the pair resolves to, as `pair_choice`.
    fn resolved(
        r: &Restrictions,
        provider: &str,
        model: &str,
        enabled: bool,
        listed: bool,
    ) -> Option<Result<(String, String), Refusal>> {
        let (plugins, providers) = pair_setup();
        let pair = Pair {
            provider: provider.to_owned(),
            model: model.to_owned(),
        };
        pair_choice(
            r,
            Ok(&pair),
            &plugins,
            |_| enabled,
            listed.then_some(providers.as_slice()),
        )
        .map(|found| found.map(|(p, model)| (p.info.id, model)))
    }

    #[test]
    fn an_enforced_language_model_names_a_provider_and_one_of_its_models() {
        let open = Restrictions::default();
        let ok = |id: &str, model: &str| Some(Ok((id.to_owned(), model.to_owned())));
        // By the plugin's ID, which has one provider, and a model in any
        // letter case, which comes back as the provider lists it.
        assert_eq!(
            resolved(&open, CLAUDE, "Claude-Opus-5", true, true),
            ok("Claude", "claude-opus-5")
        );
        assert_eq!(
            resolved(
                &open,
                "COM.TYPEWHISPER.CLAUDE:claude",
                "claude-opus-5",
                true,
                true
            ),
            ok("Claude", "claude-opus-5")
        );
        assert_eq!(
            resolved(&open, CLAUDE, "claude-gone", true, true),
            Some(Err(Refusal::LlmModelMissing))
        );
        // A server profile, by its ID or name; one that lists no models
        // takes the model as named.
        assert_eq!(
            resolved(
                &open,
                "com.typewhisper.openai-compatible:p1",
                "any",
                true,
                true
            ),
            ok("p1", "any")
        );
        assert_eq!(
            resolved(
                &open,
                "com.typewhisper.openai-compatible:ollama",
                "GEMMA",
                true,
                true
            ),
            ok("p2", "gemma")
        );
        // The plugin alone names none of two profiles.
        assert_eq!(
            resolved(&open, COMPATIBLE, "gemma", true, true),
            Some(Err(Refusal::LlmProviderUnnamed))
        );
        assert_eq!(
            resolved(
                &open,
                "com.typewhisper.openai-compatible:p3",
                "gemma",
                true,
                true
            ),
            Some(Err(Refusal::LlmProviderUnnamed))
        );
        assert_eq!(
            resolved(&open, "com.example.gone", "m", true, true),
            Some(Err(Refusal::LlmProviderMissing))
        );
        assert_eq!(
            resolved(&open, CLAUDE, "claude-opus-5", false, true),
            Some(Err(Refusal::LlmProviderOff))
        );
        // Before the providers are listed, only what needs none is known.
        assert_eq!(resolved(&open, CLAUDE, "claude-opus-5", true, false), None);
        assert_eq!(
            resolved(&open, "com.example.gone", "m", true, false),
            Some(Err(Refusal::LlmProviderMissing))
        );
    }

    #[test]
    fn an_enforced_language_model_that_other_keys_refuse_says_why() {
        let refused = |policy: Value, provider: &str| {
            resolved(&restrictions(policy), provider, "claude-opus-5", true, true)
        };
        assert_eq!(
            refused(json!({"AllowedPlugins": [COMPATIBLE]}), CLAUDE),
            Some(Err(Refusal::Plugin))
        );
        // Claude only processes text, so it is refused as a whole.
        assert_eq!(
            refused(json!({"AllowCloudTextProcessing": false}), CLAUDE),
            Some(Err(Refusal::CloudText))
        );
        assert_eq!(
            refused(
                json!({"AllowedLlmProviders": ["com.typewhisper.openai-compatible:p1"]}),
                CLAUDE
            ),
            Some(Err(Refusal::LlmProvider))
        );
        let pair = Pair {
            provider: CLAUDE.to_owned(),
            model: "claude-opus-5".to_owned(),
        };
        let (plugins, providers) = pair_setup();
        assert_eq!(
            pair_choice(
                &Restrictions::default(),
                Err::<&Pair, _>(Refusal::Blocked),
                &plugins,
                |_| true,
                Some(&providers),
            )
            .map(|found| found.map(|(p, _)| p.info.id)),
            Some(Err(Refusal::Blocked))
        );
        assert!(
            pair_choice(
                &Restrictions::default(),
                Ok(&pair),
                &plugins,
                |_| true,
                Some(&providers)
            )
            .is_some_and(|found| found.is_ok())
        );
    }

    #[test]
    fn a_workflow_naming_a_plugin_refused_as_a_whole_hears_why() {
        let mut claude = installed(CLAUDE);
        claude.manifest.name = "Claude".to_owned();
        let mut compatible = installed(COMPATIBLE);
        compatible.manifest.name = "OpenAI Compatible".to_owned();
        let plugins = [claude, compatible, installed("com.example.allowed")];
        let profiles = ["P1".to_owned()];
        let refused = |plugin: &InstalledPlugin| {
            (plugin.manifest.id != "com.example.allowed").then_some(Refusal::Plugin)
        };
        let why = |id: &str| named_by_refused(&plugins, &profiles, id, refused);
        // By the provider's ID as macOS saves it, which is Claude's name,
        // or by the plugin's ID as Windows saves it.
        assert_eq!(why("Claude"), Some(Refusal::Plugin));
        assert_eq!(why("claude"), Some(Refusal::Plugin));
        assert_eq!(why(CLAUDE), Some(Refusal::Plugin));
        // A server profile of OpenAI Compatible.
        assert_eq!(why("p1"), Some(Refusal::Plugin));
        assert_eq!(why("p2"), None);
        // A plugin that may run is no reason; it is merely not set up.
        assert_eq!(why("com.example.allowed"), None);
        assert_eq!(why("Groq"), None);
    }

    #[test]
    fn a_refused_server_profile_leaves_the_others_offered() {
        let providers = [of_plugin("p1", COMPATIBLE), of_plugin("p2", COMPATIBLE)];
        let refused = |p: &Provider| (p.info.id == "p2").then_some(Refusal::LlmProvider);
        let id = |chosen: Result<Provider, Option<Refusal>>| chosen.map(|p| p.info.id);
        assert_eq!(
            id(choose(&providers, Some("p2"), None, refused)),
            Err(Some(Refusal::LlmProvider))
        );
        assert_eq!(
            id(choose(&providers, Some("p1"), None, refused)),
            Ok("p1".into())
        );
        // A refused default falls back to another profile.
        assert_eq!(
            id(choose(&providers, None, Some("p2"), refused)),
            Ok("p1".into())
        );
        // By the plugin's ID, the first one that is offered.
        assert_eq!(
            id(choose(&providers, Some(COMPATIBLE), None, refused)),
            Ok("p1".into())
        );
    }

    /// Why the managed settings `r` refuse text for a provider of
    /// [`pair_setup`], as [`refusal`] asks them.
    fn llm_refusal(
        r: &Restrictions,
        plugins: &[InstalledPlugin],
        provider: &Provider,
    ) -> Option<Refusal> {
        let m = &plugins
            .iter()
            .find(|p| p.manifest.id == provider.plugin_id)?
            .manifest;
        r.llm(&m.id, &provider.info.id, &m.locality, &m.categories)
    }

    #[test]
    fn every_refusal_of_the_language_model_policy_is_a_refusal_for_the_api() {
        let refused = |why: String, unavailable| Failure::new(why, unavailable).kind;
        // A provider that `AllowedLlmProviders` leaves out, which a request
        // or a workflow chose by its ID or its plugin's.
        let (plugins, providers) = pair_setup();
        let r = restrictions(json!({
            "AllowedLlmProviders": ["com.typewhisper.openai-compatible:p2"]
        }));
        let policy = |p: &Provider| llm_refusal(&r, &plugins, p);
        let chosen = |id| choose(&providers, Some(id), None, policy).map(|p| p.info.id);
        assert_eq!(chosen("p2"), Ok("p2".into()));
        for id in ["p1", "Claude", CLAUDE] {
            assert_eq!(chosen(id), Err(Some(Refusal::LlmProvider)));
        }
        // That one, an enforced language model that cannot be used, and a
        // request that went out before another one was enforced: each is
        // a refusal, also where no language model is left.
        for refusal in [
            Refusal::LlmProvider,
            Refusal::LlmProviderMissing,
            Refusal::LlmProviderOff,
            Refusal::LlmProviderUnnamed,
            Refusal::LlmModelMissing,
            Refusal::Blocked,
        ] {
            assert_eq!(refused(refusal.text(), false), FailureKind::Refused);
            assert_eq!(refused(refusal.text(), true), FailureKind::Refused);
        }
        assert_eq!(refused(tr(NO_PROVIDER), true), FailureKind::Unavailable);
    }

    #[test]
    fn the_api_lists_only_the_language_models_the_policy_offers() {
        let (plugins, providers) = pair_setup();
        let listed = |policy: Value, pair: Option<(&str, &str)>| {
            let r = restrictions(policy);
            let enforced = pair.and_then(|(provider, model)| {
                let pair = Pair {
                    provider: provider.to_owned(),
                    model: model.to_owned(),
                };
                pair_choice(&r, Ok(&pair), &plugins, |_| true, Some(&providers))
            });
            offered(providers.clone(), enforced, |p| {
                llm_refusal(&r, &plugins, p)
            })
            .into_iter()
            .map(|p| {
                let models: Vec<String> = p.info.models.into_iter().map(|m| m.id).collect();
                (p.info.id, models)
            })
            .collect::<Vec<_>>()
        };
        let entry = |id: &str, models: &[&str]| {
            let models: Vec<String> = models.iter().map(|m| (*m).to_owned()).collect();
            (id.to_owned(), models)
        };
        let p2 = entry("p2", &["gemma"]);
        assert_eq!(
            listed(json!({}), None),
            vec![
                entry("Claude", &["claude-sonnet-4-6", "claude-opus-5"]),
                entry("p1", &[]),
                p2.clone(),
            ]
        );
        // An allow list, by a server profile or by the plugin.
        let only_p2 = json!({"AllowedLlmProviders": ["com.typewhisper.openai-compatible:p2"]});
        assert_eq!(listed(only_p2.clone(), None), vec![p2.clone()]);
        assert_eq!(
            listed(json!({"AllowedLlmProviders": [COMPATIBLE]}), None),
            vec![entry("p1", &[]), p2.clone()]
        );
        // An enforced language model takes every request's place: only its
        // provider and model, which a provider without models takes as
        // named.
        assert_eq!(
            listed(json!({}), Some((CLAUDE, "Claude-Opus-5"))),
            vec![entry("Claude", &["claude-opus-5"])]
        );
        assert_eq!(
            listed(
                json!({}),
                Some(("com.typewhisper.openai-compatible:p1", "any"))
            ),
            vec![entry("p1", &["any"])]
        );
        assert_eq!(
            listed(
                only_p2.clone(),
                Some(("com.typewhisper.openai-compatible:Ollama", "gemma"))
            ),
            vec![p2]
        );
        // One that cannot be used leaves none: OpenAI Compatible alone with
        // two profiles, or a provider that the allow list refuses.
        assert_eq!(listed(json!({}), Some((COMPATIBLE, "gemma"))), vec![]);
        assert_eq!(listed(only_p2, Some((CLAUDE, "claude-opus-5"))), vec![]);
    }

    fn target(provider: &str, model: Option<&str>) -> Target {
        Target {
            provider: provider.to_owned(),
            model: model.map(str::to_owned),
        }
    }

    #[test]
    fn a_request_goes_only_where_the_enforced_language_model_resolves_to() {
        let (plugins, providers) = pair_setup();
        let enforced = |provider: &str, model: &str, listed: bool| {
            let pair = Pair {
                provider: provider.to_owned(),
                model: model.to_owned(),
            };
            pair_choice(
                &Restrictions::default(),
                Ok(&pair),
                &plugins,
                |_| true,
                listed.then_some(providers.as_slice()),
            )
        };
        let ollama = "com.typewhisper.openai-compatible:Ollama";
        let p2 = target("p2", Some("gemma"));
        // The profile the pair names by its name, with the model as the
        // provider lists it.
        assert_eq!(
            enforced_allows(enforced(ollama, "GEMMA", true), COMPATIBLE, &p2),
            Ok(())
        );
        // Another profile, another model, or none: the request starts
        // over and goes where a new one would.
        let other = Err(OTHER_PAIR.to_owned());
        assert_eq!(
            enforced_allows(
                enforced("com.typewhisper.openai-compatible:p1", "gemma", true),
                COMPATIBLE,
                &p2
            ),
            other
        );
        assert_eq!(
            enforced_allows(
                enforced(ollama, "gemma", true),
                COMPATIBLE,
                &target("p2", Some("llama"))
            ),
            other
        );
        assert_eq!(
            enforced_allows(
                enforced(ollama, "gemma", true),
                COMPATIBLE,
                &target("p2", None)
            ),
            other
        );
        // The plugin alone, which has two profiles: its ID names p2 too,
        // but the pair names none of them, so the request is refused as a
        // new one is.
        assert_eq!(
            enforced_allows(enforced(COMPATIBLE, "gemma", true), COMPATIBLE, &p2),
            Err(Refusal::LlmProviderUnnamed.text())
        );
        // Before the providers are listed again, as after a change, the
        // request starts over.
        assert_eq!(
            enforced_allows(enforced(ollama, "gemma", false), COMPATIBLE, &p2),
            Err(CHANGED.to_owned())
        );
    }

    #[test]
    fn a_waiting_request_is_held_to_the_enforced_language_model_as_it_resolves() {
        let (plugins, providers) = pair_setup();
        // The managed settings change to enforce the pair `provider` and
        // gemma while a request for the profile p2 waits for its plugin.
        let enforce = |provider: &str| {
            let pair = Pair {
                provider: provider.to_owned(),
                model: "gemma".to_owned(),
            };
            let plugins = plugins.clone();
            let providers = providers.clone();
            move |runs: &mut Vec<Waiting>| {
                for run in runs.iter_mut() {
                    run.plugin_id = COMPATIBLE.to_owned();
                    run.target = Some(target("p2", Some("gemma")));
                }
                refuse_waiting(runs, |run| {
                    let resolved = pair_choice(
                        &Restrictions::default(),
                        Ok(&pair),
                        &plugins,
                        |_| true,
                        Some(&providers),
                    );
                    enforced_allows(resolved, &run.plugin_id, run.target.as_ref()?).err()
                });
            }
        };
        let gate = |change: &dyn Fn(&mut Vec<Waiting>)| {
            let refused = Refused::default();
            let mut runs = vec![waiting("cloud", Purpose::Text, &refused, None)];
            change(&mut runs);
            gate_result(take_gate(&refused))
        };
        let p2 = "com.typewhisper.openai-compatible:p2";
        // Still the pair's provider and model: the text goes out.
        let send = enforce(p2);
        assert_eq!(send_behind_a_slow_request(|_, runs| send(runs)).len(), 2);
        assert_eq!(gate(&send), Ok(()));
        // OpenAI Compatible alone, with two profiles: the plugin gets
        // neither settings nor text, and the request fails for the reason
        // a new one gets.
        let unnamed = enforce(COMPATIBLE);
        assert!(send_behind_a_slow_request(|_, runs| unnamed(runs)).is_empty());
        assert_eq!(
            gate(&unnamed),
            Err(Stop::Failed(Refusal::LlmProviderUnnamed.text()))
        );
        // Another profile: nothing goes out, and the request starts over,
        // to go where a new one would.
        let other = enforce("com.typewhisper.openai-compatible:p1");
        assert!(send_behind_a_slow_request(|_, runs| other(runs)).is_empty());
        assert_eq!(gate(&other), Err(Stop::StartOver));
        // Once the text went out, it is not sent again, and the answer is
        // not used.
        let (noted, gate, _) = change_while_the_plugin_answers(other);
        assert_eq!(noted.len(), 2);
        assert_eq!(gate, Err(Stop::Failed(Refusal::LlmProvider.text())));
    }

    #[test]
    fn runs_one_refresh_at_a_time_and_lists_once_more_when_asked_meanwhile() {
        let mut refreshes = Refreshes::default();
        assert!(refreshes.start());
        // Workflows and the editor open while the plugins are asked.
        assert!(!refreshes.start());
        assert!(!refreshes.start());
        assert!(refreshes.next());
        assert!(!refreshes.next());
        // Done: the next one starts.
        assert!(refreshes.start());
        assert!(!refreshes.next());
    }

    #[test]
    fn lists_with_the_keys_got_last_while_the_keyring_is_locked() {
        const GROQ: &str = "com.typewhisper.groq";
        fn block_on<F: std::future::Future>(future: F) -> F::Output {
            glib::MainContext::new().block_on(future)
        }
        let mut last = HashMap::new();
        // Locked before its keys were ever read: the list gives none and
        // leaves the keyring locked, and a request reads them.
        let store = SecretStore::in_memory_locked();
        let read = block_on(store.load_all_if_unlocked(GROQ)).unwrap();
        assert_eq!(keys_to_give(&mut last, GROQ, read), None);
        assert!(block_on(store.is_locked()).unwrap());
        // Unlocked, as when the key was saved.
        block_on(store.store(GROQ, "api-key", "gsk_one")).unwrap();
        let read = block_on(store.load_all_if_unlocked(GROQ)).unwrap();
        let keys = keys_to_give(&mut last, GROQ, read).unwrap();
        assert_eq!(keys["api-key"], "gsk_one");
        // Locked again: the plugin keeps the keys it got last.
        let locked = SecretStore::in_memory_locked();
        let read = block_on(locked.load_all_if_unlocked(GROQ)).unwrap();
        assert_eq!(keys_to_give(&mut last, GROQ, read), Some(keys));
        assert!(block_on(locked.is_locked()).unwrap());
        // A key removed is gone from the next keys read.
        assert_eq!(
            keys_to_give(&mut last, GROQ, Some(Keys::new())),
            Some(Keys::new())
        );
        assert_eq!(keys_to_give(&mut last, GROQ, None), Some(Keys::new()));
    }

    #[test]
    fn takes_the_default_models_model_and_effort_also_by_the_plugin_id() {
        let providers = [
            of_plugin("Claude", "com.typewhisper.claude"),
            of_plugin("Groq", "com.typewhisper.groq"),
        ];
        let (claude, groq) = (&providers[0], &providers[1]);
        let default = |provider: &str| {
            Some(ModelChoice {
                id: "default".into(),
                provider_id: provider.into(),
                model_id: Some("claude-haiku-4-5".into()),
                effort_id: Some("low".into()),
            })
        };
        let pair = |model: &str, effort: &str| (Some(model.to_owned()), Some(effort.to_owned()));
        let none = || (None, None);
        // Windows saves the default by the plugin's ID, macOS by the provider's.
        for id in ["com.typewhisper.claude", "Claude"] {
            assert_eq!(
                model_and_effort(&providers, None, none(), default(id), claude),
                pair("claude-haiku-4-5", "low")
            );
        }
        // A workflow without a provider of its own takes the default's.
        assert_eq!(
            model_and_effort(
                &providers,
                None,
                (Some("claude-opus-4-8".into()), None),
                default("com.typewhisper.claude"),
                claude
            ),
            pair("claude-haiku-4-5", "low")
        );
        // Not for another provider, nor for a workflow that chose one.
        assert_eq!(
            model_and_effort(&providers, None, none(), default("Gone"), groq),
            none()
        );
        assert_eq!(
            model_and_effort(
                &providers,
                None,
                none(),
                default("com.typewhisper.claude"),
                groq
            ),
            none()
        );
        assert_eq!(
            model_and_effort(
                &providers,
                Some("com.typewhisper.claude"),
                none(),
                default("Claude"),
                claude
            ),
            none()
        );
    }

    #[test]
    fn stops_a_cloud_service_request_when_the_keyring_fails() {
        let manifest = |json: &str| serde_json::from_str::<Manifest>(json).unwrap();
        let claude = manifest(include_str!("../../../../plugins/claude/manifest.json"));
        let compatible = manifest(include_str!(
            "../../../../plugins/openai-compatible/manifest.json"
        ));
        assert_eq!(
            keyring_failure(&claude, &"The prompt was dismissed").as_deref(),
            Some("The keyring could not be read: The prompt was dismissed")
        );
        // A server without a key may still answer.
        assert_eq!(
            keyring_failure(&compatible, &"The prompt was dismissed"),
            None
        );
    }

    #[test]
    fn explains_a_text_too_long_for_the_provider() {
        let manifest: Manifest =
            serde_json::from_str(include_str!("../../../../plugins/claude/manifest.json")).unwrap();
        let error = PluginError::Plugin {
            code: -32020,
            message: "English".into(),
            kind: Some(error_kind::REQUEST_TOO_LARGE.into()),
            detail: None,
        };
        assert_eq!(
            explain(&error, "Claude", &manifest),
            "The text is too long for Claude."
        );
    }

    #[test]
    fn explains_a_claude_key_without_a_workspace() {
        let manifest: Manifest =
            serde_json::from_str(include_str!("../../../../plugins/claude/manifest.json")).unwrap();
        let error = |kind: &str| PluginError::Plugin {
            code: -32020,
            message: "English".into(),
            kind: Some(kind.into()),
            detail: Some("This API key is not scoped to a workspace".into()),
        };
        assert_eq!(
            explain(&error("keyWithoutWorkspace"), "Claude", &manifest),
            "This API key isn't assigned to a workspace. In the Claude Console, create a key in a \
             workspace such as Default."
        );
        assert_eq!(
            explain(&error("notConfigured"), "Claude", &manifest),
            "Claude needs an API key. Add it on the Claude page."
        );
    }

    #[test]
    fn refused_providers_count_as_gone_and_say_why_when_none_is_left() {
        let mut cloud = provider("cloud", true);
        cloud.plugin_id = "cloud-plugin".to_owned();
        let providers = [cloud.clone(), provider("local", true)];
        let refused = |p: &Provider| (p.plugin_id == "cloud-plugin").then_some(Refusal::CloudText);
        let id = |chosen: Result<Provider, Option<Refusal>>| chosen.map(|p| p.info.id);
        // The workflow's own choice is refused.
        assert_eq!(
            id(choose(&providers, Some("cloud"), None, refused)),
            Err(Some(Refusal::CloudText))
        );
        // A refused default falls back to one that is offered.
        assert_eq!(
            id(choose(&providers, None, Some("cloud"), refused)),
            Ok("local".into())
        );
        assert_eq!(
            id(choose(&providers, None, None, refused)),
            Ok("local".into())
        );
        // Without another, the refusal is the reason.
        let only = [cloud];
        assert_eq!(
            id(choose(&only, None, None, refused)),
            Err(Some(Refusal::CloudText))
        );
        assert_eq!(
            id(choose(&only, None, Some("cloud"), refused)),
            Err(Some(Refusal::CloudText))
        );
        // A default that is gone falls back to the refused provider, which
        // says why.
        assert_eq!(
            id(choose(&only, None, Some("gone"), refused)),
            Err(Some(Refusal::CloudText))
        );
        // A provider the workflow chose that is gone is no refusal.
        assert_eq!(id(choose(&only, Some("gone"), None, refused)), Err(None));
        assert_eq!(
            id(choose(&only, Some("gone"), Some("cloud"), refused)),
            Err(None)
        );
        assert_eq!(
            id(choose(&providers, Some("cloud"), None, |_| None)),
            Ok("cloud".into())
        );
    }

    #[test]
    fn names_the_managed_settings_when_they_leave_no_plugin_to_list() {
        let plugins = [installed("local"), installed("cloud")];
        let refusing = |ids: &'static [&'static str]| {
            move |plugin: &InstalledPlugin| {
                ids.contains(&plugin.manifest.id.as_str())
                    .then_some(Refusal::Plugin)
            }
        };
        // Each enabled plugin is refused, so none lists a provider.
        assert_eq!(
            all_refused(&plugins, refusing(&["local", "cloud"])),
            Some(Refusal::Plugin)
        );
        // One may list its providers: it has none set up.
        assert_eq!(all_refused(&plugins, refusing(&["cloud"])), None);
        assert_eq!(all_refused(&plugins, refusing(&[])), None);
        // Without plugins, nothing is set up.
        assert_eq!(all_refused(&[], refusing(&["cloud"])), None);
    }

    #[test]
    fn a_workflow_without_a_provider_sends_neither_its_model_nor_its_effort() {
        let own = || (Some("own-model".to_owned()), Some("high".to_owned()));
        let default = || {
            Some(ModelChoice {
                id: "default".to_owned(),
                provider_id: "cloud".to_owned(),
                model_id: Some("default-model".to_owned()),
                effort_id: Some("low".to_owned()),
            })
        };
        let pair = |model: Option<&str>, effort: Option<&str>| {
            (model.map(str::to_owned), effort.map(str::to_owned))
        };
        let providers = [provider("cloud", true), provider("local", true)];
        let (cloud, local) = (&providers[0], &providers[1]);
        // A provider of its own: the workflow's model and effort.
        assert_eq!(
            model_and_effort(&providers, Some("cloud"), own(), default(), cloud),
            pair(Some("own-model"), Some("high"))
        );
        // The default language model: its own model and effort.
        assert_eq!(
            model_and_effort(&providers, None, own(), default(), cloud),
            pair(Some("default-model"), Some("low"))
        );
        // Another provider, for Automatic or a default that is refused or
        // gone: neither, so it uses its own.
        assert_eq!(
            model_and_effort(&providers, None, own(), default(), local),
            pair(None, None)
        );
        assert_eq!(
            model_and_effort(&providers, None, own(), None, local),
            pair(None, None)
        );
    }

    fn installed(id: &str) -> InstalledPlugin {
        let manifest = json!({
            "id": id, "name": id, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin",
            "categories": ["llm"], "locality": "cloud",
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
    fn a_saved_key_or_setting_refreshes_only_a_plugin_with_language_models() {
        let mut transcription = installed("transcription");
        transcription.manifest.categories = vec!["transcription".to_owned()];
        let plugins = [installed("models"), transcription];
        assert!(offered_by(&plugins, "models"));
        assert!(!offered_by(&plugins, "transcription"));
        assert!(!offered_by(&plugins, "gone"));
    }

    #[test]
    fn text_goes_only_to_a_plugin_that_is_on_and_allowed() {
        let enabled = || vec![installed("on"), installed("refused")];
        let refused = |plugin: &InstalledPlugin| {
            (plugin.manifest.id == "refused").then_some(Refusal::CloudText)
        };
        assert_eq!(
            may_use(enabled(), "on", refused).map(|p| p.manifest.id),
            Ok("on".to_owned())
        );
        // Turned off or removed while the keyring opened: it is not in the
        // list of enabled plugins any more.
        assert_eq!(
            may_use(enabled(), "off", refused).map(|p| p.manifest.id),
            Err(
                "The plugin of the language model is turned off or no longer installed.".to_owned()
            )
        );
        assert_eq!(
            may_use(enabled(), "refused", refused).map(|p| p.manifest.id),
            Err(Refusal::CloudText.text())
        );
    }

    fn waiting(id: &str, purpose: Purpose, run: &Refused, wanted: Option<Wanted>) -> Waiting {
        Waiting {
            plugin_id: id.to_owned(),
            installed: installed(id),
            purpose,
            target: None,
            run: Arc::downgrade(run),
            wanted,
        }
    }

    #[test]
    fn a_waiting_run_stops_once_its_plugin_is_refused() {
        let allowed = Refused::default();
        let refused = Refused::default();
        let listing = Refused::default();
        let done = Refused::default();
        let mut waiting = vec![
            waiting("on", Purpose::Text, &allowed, None),
            waiting("cloud", Purpose::Text, &refused, None),
            waiting("cloud", Purpose::List, &listing, None),
            waiting("on", Purpose::Text, &done, None),
        ];
        drop(done);
        // The managed settings refuse the cloud plugin's text, but it may
        // still list its providers.
        refuse_waiting(&mut waiting, |run| {
            (run.plugin_id == "cloud" && run.purpose == Purpose::Text)
                .then(|| "Refused.".to_owned())
        });
        assert!(still_allowed(&allowed));
        assert!(!still_allowed(&refused));
        assert!(still_allowed(&listing));
        assert_eq!(refused.lock().unwrap().why.as_deref(), Some("Refused."));
        // Runs that are done are forgotten.
        assert_eq!(waiting.len(), 3);
    }

    /// A plugin's process that notes what it gets.
    #[derive(Clone, Default)]
    struct Noting(Arc<Mutex<Vec<String>>>);

    impl Noting {
        fn noted(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    impl Talk for Noting {
        fn takes_settings(&self) -> bool {
            true
        }

        fn configure(&mut self, _: &PluginSettings) -> Result<Value, PluginError> {
            self.0.lock().unwrap().push("settings".to_owned());
            Ok(json!({}))
        }

        fn call(&mut self, method: &str, params: Value, _: Duration) -> Result<Value, PluginError> {
            self.0.lock().unwrap().push(format!("{method} {params}"));
            Ok(json!({"text": "Done."}))
        }
    }

    /// Runs a dictation's request off the main thread while another request
    /// holds the plugin; `meanwhile` may cancel the dictation or change the
    /// settings before the other request returns. Returns what the plugin
    /// got from the run.
    fn send_behind_a_slow_request(
        meanwhile: impl FnOnce(&Cell<bool>, &mut Vec<Waiting>),
    ) -> Vec<String> {
        let plugin = Noting::default();
        let slot = Arc::new(Mutex::new(Some(Started {
            process: plugin.clone(),
            initialized: Value::Null,
        })));
        // The slow request of an earlier dictation holds the plugin.
        let slow = slot.lock().unwrap();
        let current = Rc::new(Cell::new(true));
        let refused = Refused::default();
        let wanted: Wanted = {
            let current = Rc::clone(&current);
            Rc::new(move || current.get())
        };
        let mut runs = vec![waiting("cloud", Purpose::Text, &refused, Some(wanted))];
        let run = std::thread::spawn({
            let slot = Arc::clone(&slot);
            let refused = Arc::clone(&refused);
            move || {
                let call = (
                    LLM_PROCESS,
                    json!({"userText": "Dictation"}),
                    Duration::ZERO,
                );
                let start = || -> Result<Started<Noting>, PluginError> { unreachable!() };
                run_in(
                    &slot,
                    start,
                    &PluginSettings::default(),
                    Some(call),
                    &refused,
                )
            }
        });
        meanwhile(&current, &mut runs);
        stop_unwanted(&mut runs);
        // The slow request returns, and the run gets the plugin.
        drop(slow);
        let result = run.join().unwrap();
        let noted = plugin.noted();
        if noted.is_empty() {
            let (configured, answer) = result.unwrap();
            assert_eq!(configured, Observation::default());
            assert_eq!(answer.unwrap(), Value::Null);
        }
        noted
    }

    #[test]
    fn a_dictation_cancelled_while_it_waits_for_the_plugin_sends_no_text() {
        // Not cancelled, its text goes out once the plugin is free.
        assert_eq!(
            send_behind_a_slow_request(|_, _| {}),
            [
                "settings".to_owned(),
                format!("{LLM_PROCESS} {{\"userText\":\"Dictation\"}}")
            ]
        );
        // Cancelled while it waits: the plugin gets neither settings nor
        // text.
        assert!(send_behind_a_slow_request(|current, _| current.set(false)).is_empty());
    }

    #[test]
    fn a_waiting_run_starts_over_with_a_plugin_found_in_another_version() {
        let held = installed("cloud");
        // Found again as it was, such as after another plugin was
        // installed: the run goes on.
        assert_eq!(after_change(&held, Ok(installed("cloud"))), None);
        // Updated meanwhile: the request starts over with the new version.
        let mut updated = installed("cloud");
        updated.manifest.version = "0.2.0".to_owned();
        let why = after_change(&held, Ok(updated));
        assert_eq!(gate_result(why), Err(Stop::StartOver));
        let mut moved = installed("cloud");
        moved.dir = "elsewhere".into();
        assert_eq!(after_change(&held, Ok(moved)), Some(CHANGED.to_owned()));
        // Turned off or refused: the reason why.
        assert_eq!(
            after_change(&held, Err("Turned off.".to_owned())),
            Some("Turned off.".to_owned())
        );
    }

    #[test]
    fn a_plugin_updated_while_the_keyring_opens_gets_no_request_made_for_the_old_one() {
        let listed = installed("cloud");
        // Found again as it was: the request goes on.
        assert_eq!(
            as_listed(listed.clone(), installed("cloud")).map(|p| p.manifest.version),
            Ok("0.1.0".to_owned())
        );
        // Updated meanwhile: the provider, model and timeout come from the
        // old version's list, so the request starts over.
        let mut updated = installed("cloud");
        updated.manifest.version = "0.2.0".to_owned();
        assert_eq!(
            as_listed(listed.clone(), updated).map(|p| p.manifest.version),
            Err(Stop::StartOver)
        );
        let mut moved = installed("cloud");
        moved.dir = "elsewhere".into();
        assert_eq!(
            as_listed(listed, moved).map(|p| p.manifest.version),
            Err(Stop::StartOver)
        );
    }

    #[test]
    fn waiting_text_goes_out_only_with_the_current_settings() {
        // Another plugin's settings changed: the text goes out.
        assert_eq!(
            send_behind_a_slow_request(|_, runs| stop_for_new_settings(runs, "other")).len(),
            2
        );
        // The server profile changed while the text waited: the plugin
        // gets neither the old settings nor the text, and the request
        // starts over with the new settings.
        let refused = Refused::default();
        let mut runs = vec![waiting("cloud", Purpose::Text, &refused, None)];
        stop_for_new_settings(&mut runs, "cloud");
        assert_eq!(gate_result(take_gate(&refused)), Err(Stop::StartOver));
        assert!(
            send_behind_a_slow_request(|_, runs| stop_for_new_settings(runs, "cloud")).is_empty()
        );
        // A run stopped for another reason keeps it and does not start
        // over.
        let cancelled = Refused::default();
        cancelled.lock().unwrap().refuse(NOT_WANTED.to_owned());
        let mut runs = vec![waiting("cloud", Purpose::Text, &cancelled, None)];
        stop_for_new_settings(&mut runs, "cloud");
        assert_eq!(
            gate_result(take_gate(&cancelled)),
            Err(Stop::Failed(NOT_WANTED.to_owned()))
        );
        assert_eq!(gate_result(None), Ok(()));
    }

    /// A plugin's process that answers a request only once the test lets
    /// it, and says when the request reached it.
    struct Answering {
        noting: Noting,
        reached: std::sync::mpsc::Sender<()>,
        answer: std::sync::mpsc::Receiver<()>,
    }

    impl Talk for Answering {
        fn takes_settings(&self) -> bool {
            true
        }

        fn configure(&mut self, settings: &PluginSettings) -> Result<Value, PluginError> {
            self.noting.configure(settings)
        }

        fn call(
            &mut self,
            method: &str,
            params: Value,
            limit: Duration,
        ) -> Result<Value, PluginError> {
            let answer = self.noting.call(method, params, limit);
            self.reached.send(()).unwrap();
            self.answer.recv().unwrap();
            answer
        }
    }

    /// Runs a dictation's request off the main thread; `meanwhile` may
    /// change or refuse the plugin after the text went out, while the plugin
    /// answers. Returns what the plugin got, what the run's gate says and
    /// the answer.
    fn change_while_the_plugin_answers(
        meanwhile: impl FnOnce(&mut Vec<Waiting>),
    ) -> (Vec<String>, Result<(), Stop>, Value) {
        let noting = Noting::default();
        let (reached, reaches) = std::sync::mpsc::channel();
        let (answers, answer) = std::sync::mpsc::channel();
        let refused = Refused::default();
        let mut runs = vec![waiting("cloud", Purpose::Text, &refused, None)];
        let run = std::thread::spawn({
            let process = Answering {
                noting: noting.clone(),
                reached,
                answer,
            };
            let refused = Arc::clone(&refused);
            move || {
                let slot = Mutex::new(Some(Started {
                    process,
                    initialized: Value::Null,
                }));
                let call = (
                    LLM_PROCESS,
                    json!({"userText": "Dictation"}),
                    Duration::ZERO,
                );
                let start = || -> Result<Started<Answering>, PluginError> { unreachable!() };
                run_in(
                    &slot,
                    start,
                    &PluginSettings::default(),
                    Some(call),
                    &refused,
                )
            }
        });
        // The text reached the plugin, which answers it.
        reaches.recv().unwrap();
        meanwhile(&mut runs);
        answers.send(()).unwrap();
        let (_, answer) = run.join().unwrap().unwrap();
        (
            noting.noted(),
            gate_result(take_gate(&refused)),
            answer.unwrap(),
        )
    }

    #[test]
    fn text_that_went_out_is_not_sent_again_after_a_change() {
        let sent = [
            "settings".to_owned(),
            format!("{LLM_PROCESS} {{\"userText\":\"Dictation\"}}"),
        ];
        // The server profile is saved while the plugin answers: the answer
        // is kept, as it was made with the settings the text went out with,
        // and the request does not start over and send the text again.
        let (noted, gate, answer) =
            change_while_the_plugin_answers(|runs| stop_for_new_settings(runs, "cloud"));
        assert_eq!(noted, sent);
        assert_eq!(gate, Ok(()));
        assert_eq!(answer, json!({"text": "Done."}));
        // So is a plugin found again in another version meanwhile.
        let (noted, gate, _) = change_while_the_plugin_answers(|runs| {
            refuse_waiting(runs, |run| {
                let mut updated = installed("cloud");
                updated.manifest.version = "0.2.0".to_owned();
                after_change(&run.installed, Ok(updated))
            });
        });
        assert_eq!(noted, sent);
        assert_eq!(gate, Ok(()));
        // A plugin turned off or refused meanwhile fails the run, without
        // sending the text again.
        let (noted, gate, _) = change_while_the_plugin_answers(|runs| {
            refuse_waiting(runs, |_| Some("Turned off.".to_owned()));
        });
        assert_eq!(noted, sent);
        assert_eq!(gate, Err(Stop::Failed("Turned off.".to_owned())));
        // New settings and then a refusal: the refusal counts.
        let (noted, gate, _) = change_while_the_plugin_answers(|runs| {
            stop_for_new_settings(runs, "cloud");
            refuse_waiting(runs, |_| Some("Turned off.".to_owned()));
        });
        assert_eq!(noted, sent);
        assert_eq!(gate, Err(Stop::Failed("Turned off.".to_owned())));
    }

    /// Runs a request for a plugin that does not run yet; `while_it_starts`
    /// may refuse the run before the plugin answers `initialize`. Returns
    /// what the started plugin got.
    fn send_to_a_plugin_that_starts(while_it_starts: impl FnOnce(&Refused)) -> Vec<String> {
        let plugin = Noting::default();
        let slot = Mutex::new(None);
        let refused = Refused::default();
        let start = || {
            while_it_starts(&refused);
            Ok(Started {
                process: plugin.clone(),
                initialized: Value::Null,
            })
        };
        let call = (
            LLM_PROCESS,
            json!({"userText": "Dictation"}),
            Duration::ZERO,
        );
        let result = run_in(
            &slot,
            start,
            &PluginSettings::default(),
            Some(call),
            &refused,
        );
        let noted = plugin.noted();
        if noted.is_empty() {
            let (configured, answer) = result.unwrap();
            assert_eq!(configured, Observation::default());
            assert_eq!(answer.unwrap(), Value::Null);
        }
        noted
    }

    /// A plugin whose provider is no longer ready: its settings say so, and
    /// its request fails with `error`.
    struct NotReady(Option<PluginError>);

    impl Talk for NotReady {
        fn takes_settings(&self) -> bool {
            true
        }

        fn configure(&mut self, _: &PluginSettings) -> Result<Value, PluginError> {
            Ok(json!({"llmProviders": [{"id": "cloud", "ready": false}]}))
        }

        fn call(&mut self, _: &str, _: Value, _: Duration) -> Result<Value, PluginError> {
            Err(self.0.take().expect("one request"))
        }
    }

    #[test]
    fn a_failed_request_keeps_what_the_settings_said() {
        let send = |error: PluginError| {
            let slot = Mutex::new(Some(Started {
                process: NotReady(Some(error)),
                initialized: Value::Null,
            }));
            let call = (LLM_PROCESS, json!({}), Duration::ZERO);
            let start = || -> Result<Started<NotReady>, PluginError> { unreachable!() };
            let ran = run_in(
                &slot,
                start,
                &PluginSettings::default(),
                Some(call),
                &Refused::default(),
            );
            let (configured, answer) = ran.unwrap();
            let listed = LlmProvider::list(&configured.listing);
            assert_eq!(listed.len(), 1);
            assert!(!listed[0].ready);
            assert!(configured.order > 0);
            (answer.unwrap_err(), slot.lock().unwrap().is_some())
        };
        // The plugin says the provider has no model: the process stays.
        let (error, kept) = send(PluginError::Plugin {
            code: -32000,
            message: "No model.".to_owned(),
            kind: Some(error_kind::NOT_CONFIGURED.to_owned()),
            detail: None,
        });
        assert!(matches!(error, PluginError::Plugin { .. }));
        assert!(kept);
        // The plugin timed out: a new process for the next request.
        let (error, kept) = send(PluginError::TimedOut(LLM_PROCESS.to_owned()));
        assert!(matches!(error, PluginError::TimedOut(_)));
        assert!(!kept);
    }

    #[test]
    fn a_plugin_turned_off_while_it_starts_gets_no_keys() {
        assert_eq!(
            send_to_a_plugin_that_starts(|_| {}),
            [
                "settings".to_owned(),
                format!("{LLM_PROCESS} {{\"userText\":\"Dictation\"}}")
            ]
        );
        // Turned off while it initializes: neither its settings and keys
        // nor the text reach it.
        let turned_off = send_to_a_plugin_that_starts(|refused| {
            refused.lock().unwrap().refuse("Turned off.".to_owned());
        });
        assert!(turned_off.is_empty());
    }

    /// Plugins whose settings wait for the keyring until it is unlocked.
    struct LockedKeyring {
        generation: Cell<u64>,
        enabled: RefCell<Vec<InstalledPlugin>>,
        refused: RefCell<Vec<String>>,
        unlocked: async_channel::Receiver<()>,
        /// The plugins whose settings are read.
        reading: RefCell<Vec<String>>,
        /// The plugins started or given their settings, with their keys.
        configured: RefCell<Vec<(String, PluginSettings)>>,
    }

    impl Listing for LockedKeyring {
        fn generation(&self) -> u64 {
            self.generation.get()
        }

        fn plugins(&self) -> Vec<InstalledPlugin> {
            self.enabled.borrow().clone()
        }

        fn hold(&self, id: &str) -> Result<(InstalledPlugin, Refused), String> {
            let refused = self.refused.borrow();
            let plugin = may_use(self.plugins(), id, |plugin| {
                refused
                    .contains(&plugin.manifest.id)
                    .then_some(Refusal::Plugin)
            })?;
            Ok((plugin, Refused::default()))
        }

        async fn settings(
            &self,
            plugin: &InstalledPlugin,
            keys: bool,
        ) -> Result<PluginSettings, SecretError> {
            assert!(keys, "only a request's list reads the keys and waits");
            self.reading.borrow_mut().push(plugin.manifest.id.clone());
            let _ = self.unlocked.recv().await;
            Ok(PluginSettings {
                secrets: [("api-key".to_owned(), "secret".to_owned())].into(),
                ..PluginSettings::default()
            })
        }

        async fn configure(
            &self,
            plugin: &InstalledPlugin,
            settings: PluginSettings,
            _refused: Refused,
        ) -> Result<Observation, PluginError> {
            let id = plugin.manifest.id.clone();
            let listing = json!({"llmProviders": [{"id": format!("{id}-model"), "ready": true}]});
            self.configured.borrow_mut().push((id, settings));
            Ok(Observation { listing, order: 1 })
        }
    }

    /// Lists the providers of the plugins `ids` while the keyring waits to
    /// be unlocked for the first one; `meanwhile` changes the plugins before
    /// it is. Returns the providers and the plugins that were configured.
    fn list_while_the_keyring_waits(
        ids: &[&str],
        meanwhile: impl FnOnce(&LockedKeyring),
    ) -> (Vec<String>, Vec<String>) {
        let (unlock, unlocked) = async_channel::unbounded();
        let app = LockedKeyring {
            generation: Cell::new(1),
            enabled: RefCell::new(ids.iter().copied().map(installed).collect()),
            refused: RefCell::default(),
            unlocked,
            reading: RefCell::default(),
            configured: RefCell::default(),
        };
        let unlock_later = async {
            assert_eq!(*app.reading.borrow(), [ids[0]]);
            meanwhile(&app);
            // Unlocked for this read and any after it.
            drop(unlock);
        };
        let (found, ()) = glib::MainContext::new()
            .block_on(async { futures_util::join!(list(&app, 1, true), unlock_later) });
        assert!(!found.failed());
        let configured = app.configured.take();
        for (_, settings) in &configured {
            assert_eq!(settings.secret("api-key"), Some("secret"));
        }
        (
            found.providers().into_iter().map(|p| p.info.id).collect(),
            configured.into_iter().map(|(id, _)| id).collect(),
        )
    }

    #[test]
    fn a_plugin_turned_off_or_refused_while_its_keys_are_read_is_not_started() {
        // Unchanged, each plugin gets its settings and keys and lists its
        // providers.
        assert_eq!(
            list_while_the_keyring_waits(&["first", "second"], |_| {}),
            (
                vec!["first-model".to_owned(), "second-model".to_owned()],
                vec!["first".to_owned(), "second".to_owned()]
            )
        );
        // Turned off while its keys are read: no plugin is started or gets
        // its keys, and the list, out of date, is made again.
        let turned_off = list_while_the_keyring_waits(&["first", "second"], |app| {
            app.enabled
                .borrow_mut()
                .retain(|p| p.manifest.id != "first");
            app.generation.set(2);
        });
        assert_eq!(turned_off, (Vec::new(), Vec::new()));
        // Refused by the managed settings meanwhile.
        let refused = list_while_the_keyring_waits(&["first"], |app| {
            app.refused.borrow_mut().push("first".to_owned());
            app.generation.set(2);
        });
        assert_eq!(refused, (Vec::new(), Vec::new()));
        // Also without a change counted, a plugin that may no longer be
        // used is left out.
        let uncounted = list_while_the_keyring_waits(&["first", "second"], |app| {
            app.refused.borrow_mut().push("first".to_owned());
        });
        assert_eq!(
            uncounted,
            (vec!["second-model".to_owned()], vec!["second".to_owned()])
        );
    }

    #[test]
    fn a_plugin_without_settings_lists_its_providers_from_initialize() {
        let initialized = json!({"llmProviders": [{"id": "local", "ready": true}]});
        let settings = json!({"llmProviders": [{"id": "profile", "ready": true}]});
        assert_eq!(listing(false, Value::Null, &initialized), initialized);
        assert_eq!(listing(true, settings.clone(), &initialized), settings);
    }

    #[test]
    fn an_older_answer_published_later_keeps_the_newer_providers() {
        let of = |plugin: &str, id: &str, ready: bool| Provider {
            plugin_id: plugin.to_owned(),
            ..provider(id, ready)
        };
        let ready = |providers: &[Provider]| -> Vec<bool> {
            providers.iter().map(|p| p.info.ready).collect()
        };
        let mut newest = HashMap::new();
        // Two requests: the plugin's provider is ready at the first answer
        // and no longer at the second, which is published first.
        assert!(newer(&mut newest, "p1", 2));
        assert!(!newer(&mut newest, "p1", 1));
        assert!(!newer(&mut newest, "p1", 2));
        // Another plugin counts on its own.
        assert!(newer(&mut newest, "p2", 1));
        // A list whose answer from p1 is older than the request's keeps
        // p1's newer providers, in the list's order, and takes p2's.
        let known = [of("p1", "a", false), of("p2", "b", false)];
        let found = |p1: u64, p2: u64| Found {
            plugins: vec![
                (
                    "p1".to_owned(),
                    Answered::Listed(vec![of("p1", "a", true)], p1),
                ),
                (
                    "p2".to_owned(),
                    Answered::Listed(vec![of("p2", "b", true)], p2),
                ),
            ],
            keyring: None,
        };
        let merged = merge_listing(Some(&known), &mut newest, found(1, 3), 0);
        assert_eq!(ready(&merged), [false, true]);
        assert_eq!(newest["p2"], 3);
        // Newer than all, the list counts as it is.
        let merged = merge_listing(Some(&known), &mut newest, found(4, 5), 0);
        assert_eq!(ready(&merged), [true, true]);
    }

    #[test]
    fn a_plugin_keeps_its_place_and_newer_providers_whatever_the_list_got() {
        let of = |plugin: &str, id: &str| Provider {
            plugin_id: plugin.to_owned(),
            ..provider(id, true)
        };
        let ids = |providers: &[Provider]| -> Vec<String> {
            providers.iter().map(|p| p.info.id.clone()).collect()
        };
        // The list began at answer 10. A request published p1's provider,
        // answer 12, while the list waited for p2.
        let known = [of("p2", "b"), of("p1", "a")];
        let newest = || HashMap::from([("p1".to_owned(), 12), ("p2".to_owned(), 5)]);
        let found = |p1: Answered| Found {
            plugins: vec![
                ("p1".to_owned(), p1),
                ("p2".to_owned(), Answered::Listed(vec![of("p2", "b")], 13)),
            ],
            keyring: None,
        };
        // p1 listed none at answer 11, before the request: its newer
        // provider stays, ahead of p2's, as the plugins were asked.
        let merged = merge_listing(
            Some(&known),
            &mut newest(),
            found(Answered::Listed(Vec::new(), 11)),
            10,
        );
        assert_eq!(ids(&merged), ["a", "b"]);
        // p1 timed out: the request's answer, newer than the list, stays.
        let merged = merge_listing(Some(&known), &mut newest(), found(Answered::Failed), 10);
        assert_eq!(ids(&merged), ["a", "b"]);
        // A request answered before the list began does not keep it.
        let merged = merge_listing(Some(&known), &mut newest(), found(Answered::Failed), 12);
        assert_eq!(ids(&merged), ["b"]);
        // An empty list newer than the request's answer removes it.
        let merged = merge_listing(
            Some(&known),
            &mut newest(),
            found(Answered::Listed(Vec::new(), 14)),
            10,
        );
        assert_eq!(ids(&merged), ["b"]);
    }

    #[test]
    fn new_metadata_keeps_the_order_automatic_picks_from() {
        let of = |plugin: &str, id: &str, name: &str| Provider {
            plugin_id: plugin.to_owned(),
            info: LlmProvider {
                name: name.to_owned(),
                ..provider(id, true).info
            },
        };
        let mut providers = vec![of("p1", "a", "A"), of("p2", "b", "B")];
        assert!(!replace_providers(
            &mut providers,
            "p1",
            vec![of("p1", "a", "A")]
        ));
        assert!(replace_providers(
            &mut providers,
            "p1",
            vec![of("p1", "a", "A renamed")]
        ));
        let ids: Vec<&str> = providers.iter().map(|p| p.info.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(providers[0].info.name, "A renamed");
        assert_eq!(
            choose(&providers, None, None, |_| None).map(|p| p.info.id),
            Ok("a".to_owned())
        );
        // A plugin listed for the first time comes last.
        assert!(replace_providers(
            &mut providers,
            "p3",
            vec![of("p3", "c", "C")]
        ));
        assert_eq!(providers.last().unwrap().info.id, "c");
    }
}
