//! The language models of the plugins, for workflows: the providers they
//! offer, under the IDs the macOS app uses, and their requests.
//!
//! Each plugin with language models runs in a process of its own, apart from
//! transcription. It gets its settings and keys before every request, so a
//! changed server profile counts at once, and answers with its providers.
//!
//! As on macOS, the providers of a plugin that the managed settings do not
//! let text go to, see `AllowCloudTextProcessing`, are not offered, and a
//! request to one is refused right before it would be sent.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use gtk::gio;
use serde_json::{Value, json};
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_host::{InstalledPlugin, PluginError, PluginProcess};
use tw_plugin_protocol::{
    LLM_PROCESS, LlmProvider, LlmRequest, PluginSettings, Temperature, error_kind,
};

use super::{App, secret_store};
use crate::managed::Refusal;

/// The category of plugins with language models.
const CATEGORY: &str = "llm";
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

/// A provider with the plugin that offers it.
#[derive(Clone, Debug)]
pub(super) struct Provider {
    pub plugin_id: String,
    pub info: LlmProvider,
}

/// A plugin's process and its answer to `initialize`, which lists the
/// providers of a plugin that takes no settings.
struct Started {
    process: PluginProcess,
    initialized: Value,
}

type Slot = Arc<Mutex<Option<Started>>>;

/// Why a request's text may no longer go out, once a change refused its
/// plugin while the request waited for it. `None` while the text may go.
type Refused = Arc<Mutex<Option<String>>>;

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
    /// The text requests that wait for their plugin, by plugin ID.
    sending: Vec<(String, Weak<Mutex<Option<String>>>)>,
}

/// A workflow's request.
pub(super) struct Request {
    /// The provider, model and effort the workflow chose; `None` for the
    /// default language model.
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
    let ids: Vec<String> = plugins(app).into_iter().map(|p| p.manifest.id).collect();
    let gone: Vec<Slot> = {
        let mut models = app.language_models.borrow_mut();
        models.providers = None;
        models.incomplete = None;
        models.generation += 1;
        let (keep, gone) = std::mem::take(&mut models.processes)
            .into_iter()
            .partition(|(id, _)| ids.contains(id));
        models.processes = keep;
        gone.into_values().collect()
    };
    stop(gone);
    // Text that waits for its plugin does not go out once the plugin may no
    // longer get it, such as after the managed settings changed.
    let mut sending = std::mem::take(&mut app.language_models.borrow_mut().sending);
    refuse_waiting(&mut sending, |id| plugin_for_text(app, id).err());
    app.language_models.borrow_mut().sending = sending;
    super::workflows::providers_changed(app);
}

/// Says in each waiting request whose plugin `refusal` names a reason for
/// why its text may not go out, and forgets the requests that are done.
fn refuse_waiting(
    sending: &mut Vec<(String, Weak<Mutex<Option<String>>>)>,
    refusal: impl Fn(&str) -> Option<String>,
) {
    sending.retain(|(id, request)| {
        let Some(request) = request.upgrade() else {
            return false;
        };
        if let Some(why) = refusal(id) {
            *request.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
        }
        true
    });
}

/// Whether a request's text may still go out: no change refused it.
fn may_send(refused: Option<&Refused>) -> bool {
    refused.is_none_or(|refused| refused.lock().is_ok_and(|why| why.is_none()))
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
pub(super) fn plugins_found(app: &Rc<App>) {
    let all = std::mem::take(&mut app.language_models.borrow_mut().processes);
    stop(all.into_values().collect());
    changed(app);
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

/// Why the managed settings do not let text go to the plugin with the ID
/// `id`, such as `AllowCloudTextProcessing` for one that is not local.
fn refusal(app: &App, id: &str) -> Option<Refusal> {
    let plugin = app
        .state
        .borrow()
        .plugins
        .iter()
        .find(|p| p.manifest.id == id)
        .cloned()?;
    app.text_refusal(&plugin)
}

/// The providers as last listed that the managed settings offer, without
/// asking the plugins.
pub(super) fn known_providers(app: &App) -> Option<Vec<Provider>> {
    let mut providers = listed_providers(app)?;
    providers.retain(|p| refusal(app, &p.plugin_id).is_none());
    Some(providers)
}

/// Whether the managed settings refuse the language models of a plugin
/// that offers some: why, for Workflows.
pub(super) fn managed_refusal(app: &App) -> Option<Refusal> {
    llm_plugins(app)
        .iter()
        .find_map(|plugin| app.text_refusal(plugin))
}

/// The providers of all plugins, also those the managed settings refuse,
/// asked for when they are not known, or again a while after a plugin did
/// not answer. A list that a change made out of date while it was made is
/// made again, so that a workflow picks from the plugins and settings of
/// the moment.
pub(super) async fn providers(app: &Rc<App>) -> Vec<Provider> {
    if !out_of_date(app)
        && let Some(providers) = listed_providers(app)
    {
        return providers;
    }
    let mut providers = Vec::new();
    for _ in 0..LIST_ATTEMPTS {
        let generation = app.language_models.borrow().generation;
        let (listed, failed) = list(app, generation).await;
        providers = listed;
        let mut models = app.language_models.borrow_mut();
        if models.generation == generation {
            models.providers = Some(providers.clone());
            models.incomplete = failed.then(Instant::now);
            break;
        }
    }
    providers
}

/// Asks each plugin for its providers. Also returns whether one did not
/// answer. Stops early once a change makes the list out of date, so that a
/// plugin turned off meanwhile is not started.
async fn list(app: &Rc<App>, generation: u64) -> (Vec<Provider>, bool) {
    let mut providers = Vec::new();
    let mut failed = false;
    for plugin in plugins(app) {
        if app.language_models.borrow().generation != generation {
            break;
        }
        match configure(app, &plugin).await {
            Ok(answer) => providers.extend(listed(&plugin, &answer)),
            Err(error) => {
                failed = true;
                eprintln!(
                    "typewhisper: {} lists no language models: {error}",
                    plugin.manifest.name
                );
            }
        }
    }
    (providers, failed)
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

/// The provider a workflow uses: its own choice, else the default language
/// model, else the first provider that is ready, as macOS falls back to its
/// default provider.
pub(super) fn resolve<'a>(
    providers: &'a [Provider],
    chosen: Option<&str>,
    default: Option<&str>,
) -> Option<&'a Provider> {
    let by_id = |id: &str| providers.iter().find(|p| p.info.id == id);
    match chosen {
        Some(id) => by_id(id),
        None => default
            .and_then(by_id)
            .or_else(|| providers.iter().find(|p| p.info.ready)),
    }
}

/// The provider a workflow uses among those the managed settings offer, as
/// [`resolve`] picks it; `refused` tells why they do not offer a plugin's.
/// A refused provider counts as gone, so the default falls back to one that
/// is offered. Without one, the refusal of the provider the workflow or the
/// default chose, or of any refused provider, is the reason.
fn choose(
    providers: &[Provider],
    chosen: Option<&str>,
    default: Option<&str>,
    refused: impl Fn(&str) -> Option<Refusal>,
) -> Result<Provider, Option<Refusal>> {
    let offered: Vec<Provider> = providers
        .iter()
        .filter(|p| refused(&p.plugin_id).is_none())
        .cloned()
        .collect();
    if let Some(found) = resolve(&offered, chosen, default) {
        return Ok(found.clone());
    }
    let named = chosen.or(default);
    let refusal = providers
        .iter()
        .filter(|p| named.is_none_or(|id| p.info.id == id))
        .find_map(|p| refused(&p.plugin_id));
    Err(refusal)
}

/// The settings and keys the plugin gets before each request: those of the
/// server profiles for OpenAI Compatible, else its saved settings and the
/// keys in the keyring. Without `keys`, as for listing the providers, the
/// keyring is not opened, so showing a page never asks to unlock it; keys
/// read before still count.
async fn plugin_settings(app: &App, plugin: &InstalledPlugin, keys: bool) -> PluginSettings {
    let id = &plugin.manifest.id;
    let profiles = app.state.borrow().server_profiles.clone();
    if let Some(profiles) = profiles.filter(|_| id == tw_openai_compatible::PLUGIN_ID) {
        if keys {
            profiles.load_keys().await;
        }
        return profiles.plugin_settings();
    }
    let store = if keys {
        secret_store(app)
            .await
            .inspect_err(|error| eprintln!("typewhisper: no keyring for the keys of {id}: {error}"))
            .ok()
    } else {
        app.state.borrow().secrets.clone()
    };
    let secrets = match store {
        Some(store) => store.load_all(id).await.unwrap_or_else(|error| {
            eprintln!("typewhisper: the keys of {id} could not be read: {error}");
            Default::default()
        }),
        None => Default::default(),
    };
    PluginSettings {
        values: app.settings.borrow().plugin_values(id),
        secrets,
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

/// The plugin with the ID `id` among the enabled plugins that run here, when
/// it may get a workflow's text: the managed settings refuse neither the
/// plugin nor its text. Why not, in the app's language.
fn may_get_text(
    enabled: Vec<InstalledPlugin>,
    id: &str,
    refused: impl Fn(&InstalledPlugin) -> Option<Refusal>,
) -> Result<InstalledPlugin, String> {
    let Some(plugin) = enabled.into_iter().find(|p| p.manifest.id == id) else {
        return Err(tr(
            "The plugin of the language model is turned off or no longer installed.",
        ));
    };
    match refused(&plugin) {
        Some(refusal) => Err(refusal.text()),
        None => Ok(plugin),
    }
}

/// [`may_get_text`] for the app's plugins and managed settings of the moment.
fn plugin_for_text(app: &App, id: &str) -> Result<InstalledPlugin, String> {
    may_get_text(llm_plugins(app), id, |plugin| app.text_refusal(plugin))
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
/// the main thread. Returns the answer to the settings and to the request.
/// A request that `refused` stops by the time the plugin is free is not
/// sent, and its answer is `null`.
async fn run(
    app: &App,
    plugin: &InstalledPlugin,
    settings: PluginSettings,
    call: Option<(&'static str, Value, Duration)>,
    refused: Option<Refused>,
) -> Result<(Value, Value), PluginError> {
    let slot = slot(app, &plugin.manifest.id);
    let installed = plugin.clone();
    gio::spawn_blocking(move || {
        let mut slot = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = (|| -> Result<(Value, Value), PluginError> {
            if slot.is_none() {
                let data = tw_platform::plugin_data_dir(&installed.manifest.id)?;
                let (process, initialized) =
                    PluginProcess::start(&installed, &data, env!("CARGO_PKG_VERSION"))?;
                *slot = Some(Started {
                    process,
                    initialized,
                });
            }
            let started = slot.as_mut().expect("started above");
            let process = &mut started.process;
            let configured = listing(
                process.takes_settings(),
                process.configure(&settings)?,
                &started.initialized,
            );
            let answer = match call {
                // Right before the text goes out: while this waited for the
                // plugin, a change may have refused it.
                Some((method, params, limit)) if may_send(refused.as_ref()) => {
                    process.call_with_limit(method, params, limit, &mut |_, _| {})?
                }
                _ => Value::Null,
            };
            Ok((configured, answer))
        })();
        if matches!(
            result,
            Err(PluginError::Io(_) | PluginError::Protocol(_) | PluginError::TimedOut(_))
        ) {
            // A new process for the next request.
            *slot = None;
        }
        result
    })
    .await
    .unwrap_or_else(|_| Err(PluginError::Protocol("the plugin host crashed".into())))
}

/// Gives the plugin its settings without the keys it has not been given
/// before, so that listing the providers never asks to unlock the keyring.
async fn configure(app: &App, plugin: &InstalledPlugin) -> Result<Value, PluginError> {
    let settings = plugin_settings(app, plugin, false).await;
    run(app, plugin, settings, None, None)
        .await
        .map(|(configured, _)| configured)
}

/// Sends a workflow's request to its provider. Returns the model's text, or
/// why there is none, in the app's language. `wanted` says whether the
/// request is still wanted, such as a dictation that was not cancelled. It
/// is asked after each wait, and once it says no, no text goes out.
pub(super) async fn process(
    app: &Rc<App>,
    request: Request,
    wanted: impl Fn() -> bool,
) -> Result<String, String> {
    let providers = providers(app).await;
    // Before the keyring may ask to be unlocked.
    if !wanted() {
        return Err(NOT_WANTED.to_owned());
    }
    let default = super::workflows::default_model(app);
    let chosen = request.provider_id.as_deref();
    let provider = match choose(
        &providers,
        chosen,
        default.as_ref().map(|d| d.provider_id.as_str()),
        |id| refusal(app, id),
    ) {
        Ok(provider) => provider,
        Err(Some(refusal)) => return Err(refusal.text()),
        Err(None) => {
            return Err(match chosen {
                Some(id) => tr_with(
                    "The language model “{provider}” is not available. Choose another one for the workflow.",
                    &[("provider", id)],
                ),
                None => tr(
                    "No language model is set up. Set up a server profile with a language model on the OpenAI Compatible page.",
                ),
            });
        }
    };
    // The default language model's own model and effort count only for it.
    let (model, effort) = match (chosen, default) {
        (None, Some(default)) if default.provider_id == provider.info.id => (
            request.model.or(default.model_id),
            request.effort.or(default.effort_id),
        ),
        _ => (request.model, request.effort),
    };
    let plugin = plugin_for_text(app, &provider.plugin_id)?;
    let llm = LlmRequest {
        provider_id: provider.info.id.clone(),
        model,
        system_prompt: request.system_prompt,
        user_text: request.user_text,
        temperature: request.temperature.filter(|_| provider.info.temperature),
        effort: effort.filter(|e| provider.info.efforts.iter().any(|c| &c.id == e)),
    };
    let params = serde_json::to_value(&llm).unwrap_or_else(|_| json!({}));
    let timeout = provider
        .info
        .timeout_seconds
        .map_or(DEFAULT_TIMEOUT, |s| Duration::from_secs(u64::from(s)));
    let name = provider.info.name.clone();
    let settings = plugin_settings(app, &plugin, true).await;
    // Right before the text is sent, as for audio: while the keyring opened,
    // the dictation may have been cancelled, the plugin may have been turned
    // off, removed or updated, and the managed settings may have changed.
    if !wanted() {
        return Err(NOT_WANTED.to_owned());
    }
    let plugin = plugin_for_text(app, &plugin.manifest.id)?;
    let generation = app.language_models.borrow().generation;
    // `run` may still wait for the plugin, such as while it lists its
    // providers. A change meanwhile that refuses the plugin keeps the text
    // here.
    let refused = Refused::default();
    app.language_models
        .borrow_mut()
        .sending
        .push((plugin.manifest.id.clone(), Arc::downgrade(&refused)));
    let call = (LLM_PROCESS, params, timeout + PLUGIN_MARGIN);
    let result = run(
        app,
        &plugin,
        settings,
        Some(call),
        Some(Arc::clone(&refused)),
    )
    .await;
    if let Some(why) = refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        return Err(why);
    }
    match result {
        Ok((configured, answer)) => {
            remember(app, &plugin, &configured, generation);
            let text = answer["text"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if text.is_empty() {
                Err(tr_with(
                    "{engine} answered without any text.",
                    &[("engine", &name)],
                ))
            } else {
                Ok(text)
            }
        }
        Err(error) => Err(explain(&error, &name, &plugin.manifest.name)),
    }
}

/// Keeps the providers a plugin listed with its settings, which may have
/// changed since they were last asked for. A request that began before a
/// change, `generation`, keeps nothing, as its answer is out of date.
fn remember(app: &Rc<App>, plugin: &InstalledPlugin, configured: &Value, generation: u64) {
    let fresh = listed(plugin, configured);
    let changed = {
        let mut models = app.language_models.borrow_mut();
        if models.generation != generation {
            return;
        }
        let Some(providers) = models.providers.as_mut() else {
            return;
        };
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

/// Why a request failed, in the app's language.
fn explain(error: &PluginError, provider: &str, plugin: &str) -> String {
    match error {
        PluginError::Plugin {
            kind: Some(kind), ..
        } if kind == error_kind::NOT_CONFIGURED => tr_with(
            "“{provider}” has no language model. Choose one for the workflow or in the server profile.",
            &[("provider", provider)],
        ),
        PluginError::Plugin { .. } => crate::cloud::explain(error, provider),
        PluginError::TimedOut(_) => {
            tr_with("{engine} timed out. Try again.", &[("engine", provider)])
        }
        other => tr_with(
            "The {plugin} plugin stopped: {error}",
            &[("plugin", plugin), ("error", &other.to_string())],
        ),
    }
}

#[cfg(test)]
mod tests {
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
    fn resolves_the_workflow_choice_then_the_default_then_a_ready_provider() {
        let providers = [
            provider("a", false),
            provider("b", true),
            provider("c", true),
        ];
        let id = |p: Option<&Provider>| p.map(|p| p.info.id.clone());
        assert_eq!(
            id(resolve(&providers, Some("c"), Some("b"))),
            Some("c".into())
        );
        assert_eq!(id(resolve(&providers, Some("gone"), Some("b"))), None);
        assert_eq!(id(resolve(&providers, None, Some("a"))), Some("a".into()));
        assert_eq!(
            id(resolve(&providers, None, Some("gone"))),
            Some("b".into())
        );
        assert_eq!(id(resolve(&providers, None, None)), Some("b".into()));
        assert_eq!(id(resolve(&[provider("a", false)], None, None)), None);
    }

    #[test]
    fn refused_providers_count_as_gone_and_say_why_when_none_is_left() {
        let mut cloud = provider("cloud", true);
        cloud.plugin_id = "cloud-plugin".to_owned();
        let providers = [cloud.clone(), provider("local", true)];
        let refused = |id: &str| (id == "cloud-plugin").then_some(Refusal::CloudText);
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
        // A provider that is gone is no refusal.
        assert_eq!(id(choose(&only, Some("gone"), None, refused)), Err(None));
        assert_eq!(
            id(choose(&providers, Some("cloud"), None, |_| None)),
            Ok("cloud".into())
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
    fn text_goes_only_to_a_plugin_that_is_on_and_allowed() {
        let enabled = || vec![installed("on"), installed("refused")];
        let refused = |plugin: &InstalledPlugin| {
            (plugin.manifest.id == "refused").then_some(Refusal::CloudText)
        };
        assert_eq!(
            may_get_text(enabled(), "on", refused).map(|p| p.manifest.id),
            Ok("on".to_owned())
        );
        // Turned off or removed while the keyring opened: it is not in the
        // list of enabled plugins any more.
        assert_eq!(
            may_get_text(enabled(), "off", refused).map(|p| p.manifest.id),
            Err(
                "The plugin of the language model is turned off or no longer installed.".to_owned()
            )
        );
        assert_eq!(
            may_get_text(enabled(), "refused", refused).map(|p| p.manifest.id),
            Err(Refusal::CloudText.text())
        );
    }

    #[test]
    fn waiting_text_stays_here_once_its_plugin_is_refused() {
        let allowed = Refused::default();
        let refused = Refused::default();
        let done = Refused::default();
        let mut sending = vec![
            ("on".to_owned(), Arc::downgrade(&allowed)),
            ("off".to_owned(), Arc::downgrade(&refused)),
            ("on".to_owned(), Arc::downgrade(&done)),
        ];
        drop(done);
        refuse_waiting(&mut sending, |id| {
            (id == "off").then(|| "Refused.".to_owned())
        });
        assert!(may_send(Some(&allowed)));
        assert!(!may_send(Some(&refused)));
        assert_eq!(refused.lock().unwrap().as_deref(), Some("Refused."));
        // Requests that are done are forgotten.
        assert_eq!(sending.len(), 2);
        // Listing the providers sends no text.
        assert!(may_send(None));
    }

    #[test]
    fn a_plugin_without_settings_lists_its_providers_from_initialize() {
        let initialized = json!({"llmProviders": [{"id": "local", "ready": true}]});
        let settings = json!({"llmProviders": [{"id": "profile", "ready": true}]});
        assert_eq!(listing(false, Value::Null, &initialized), initialized);
        assert_eq!(listing(true, settings.clone(), &initialized), settings);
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
            resolve(&providers, None, None).map(|p| p.info.id.as_str()),
            Some("a")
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
