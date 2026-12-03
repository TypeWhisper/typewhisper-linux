//! The language models of the plugins, for workflows: the providers they
//! offer, under the IDs the macOS app uses, and their requests.
//!
//! Each plugin with language models runs in a process of its own, apart from
//! transcription. It gets its settings and keys before every request, so a
//! changed server profile counts at once, and answers with its providers.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gtk::{gio, glib};
use serde_json::{Value, json};
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::secrets::SecretError;
use tw_plugin_host::{InstalledPlugin, PluginError, PluginProcess};
use tw_plugin_protocol::{
    LLM_PROCESS, LlmProvider, LlmRequest, Manifest, PluginSettings, Temperature, error_kind,
};
use tw_workflows::ModelChoice;

use super::{App, secret_store};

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

/// A provider with the plugin that offers it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Provider {
    pub plugin_id: String,
    pub info: LlmProvider,
}

type Slot = Arc<Mutex<Option<PluginProcess>>>;
/// A plugin's secrets, by entry name.
type Keys = BTreeMap<String, String>;

#[derive(Default)]
pub(super) struct LanguageModels {
    /// The providers as the plugins last listed them, or `None` before the
    /// first answer and after a change.
    providers: Option<Vec<Provider>>,
    /// Each plugin's process, by plugin ID, started on first use.
    processes: HashMap<String, Slot>,
    /// Counts the changes, so that an answer to an older list does not
    /// overwrite a newer one.
    generation: u64,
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

/// The enabled plugins with language models that run here.
fn plugins(app: &App) -> Vec<InstalledPlugin> {
    let settings = app.settings.borrow();
    app.state
        .borrow()
        .plugins
        .iter()
        .filter(|p| p.manifest.categories.iter().any(|c| c == CATEGORY))
        .filter(|p| p.is_compatible() && settings.plugin_enabled(&p.manifest.id))
        .cloned()
        .collect()
}

/// The plugins, their settings or their profiles changed: the providers are
/// asked for again when next needed, and plugins that went are stopped.
pub(super) fn changed(app: &Rc<App>) {
    let ids: Vec<String> = plugins(app).into_iter().map(|p| p.manifest.id).collect();
    let gone: Vec<Slot> = {
        let mut models = app.language_models.borrow_mut();
        models.providers = None;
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

/// A plugin's API key was saved or removed: the keys it got last no longer
/// count.
pub(super) fn keys_changed(app: &Rc<App>, plugin_id: &str) {
    app.language_models.borrow_mut().keys.remove(plugin_id);
    changed(app);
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

/// The providers as last listed, without asking the plugins.
pub(super) fn known_providers(app: &App) -> Option<Vec<Provider>> {
    app.language_models.borrow().providers.clone()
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
            list(&app, false).await;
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

/// The providers of all plugins, asked for when they are not known.
pub(super) async fn providers(app: &Rc<App>) -> Vec<Provider> {
    if let Some(providers) = known_providers(app) {
        return providers;
    }
    list(app, false).await.0
}

/// Asks every plugin for its providers; with `keys`, after reading their keys
/// from the keyring, so that providers that need a key know whether they
/// have one. Also returns why the keyring could not be read for a cloud
/// service, which may be why none is ready.
async fn list(app: &Rc<App>, keys: bool) -> (Vec<Provider>, Option<String>) {
    let generation = app.language_models.borrow().generation;
    let mut providers = Vec::new();
    // The keyring's first error. After it, as when the user dismissed the
    // prompt, the other plugins get the keys they got last and do not ask
    // again.
    let mut failed: Option<String> = None;
    let mut keyring = None;
    for plugin in plugins(app) {
        let settings = match plugin_settings(app, &plugin, keys && failed.is_none()).await {
            Ok(settings) => settings,
            Err(error) => {
                failed = Some(error.to_string());
                without_keys(app, &plugin, &error)
            }
        };
        if let Some(error) = &failed {
            keyring = keyring.or_else(|| keyring_failure(&plugin.manifest, error));
        }
        match run(app, &plugin, settings, None).await {
            Ok((answer, _)) => providers.extend(listed(&plugin, &answer)),
            Err(error) => eprintln!(
                "typewhisper: {} lists no language models: {error}",
                plugin.manifest.name
            ),
        }
    }
    let mut models = app.language_models.borrow_mut();
    if models.generation == generation {
        models.providers = Some(providers.clone());
    }
    (providers, keyring)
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

/// The provider a workflow uses: its own choice, else the default language
/// model, else the first provider that is ready, as macOS falls back to its
/// default provider. A choice is the provider's ID as macOS saves it, or the
/// plugin's ID as Windows saves it.
pub(super) fn resolve<'a>(
    providers: &'a [Provider],
    chosen: Option<&str>,
    default: Option<&str>,
) -> Option<&'a Provider> {
    match chosen {
        Some(id) => find(providers, id),
        None => default
            .and_then(|id| find(providers, id))
            .or_else(|| providers.iter().find(|p| p.info.ready)),
    }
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

/// Whether a plugin's keys were never read, as the keyring was not open or
/// stayed locked whenever the providers were listed: a provider that needs a
/// key may have one without knowing it.
fn keys_unread(app: &App) -> bool {
    if app.state.borrow().secrets.is_none() {
        return true;
    }
    let models = app.language_models.borrow();
    plugins(app).iter().any(|p| {
        p.manifest.id != tw_openai_compatible::PLUGIN_ID
            && !models.keys.contains_key(&p.manifest.id)
    })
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

fn slot(app: &App, plugin_id: &str) -> Slot {
    Arc::clone(
        app.language_models
            .borrow_mut()
            .processes
            .entry(plugin_id.to_owned())
            .or_default(),
    )
}

/// Gives the plugin `settings` and, with `call`, sends it a request off the
/// main thread. Returns the answer to the settings and to the request.
async fn run(
    app: &App,
    plugin: &InstalledPlugin,
    settings: PluginSettings,
    call: Option<(&'static str, Value, Duration)>,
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
                let (process, _) =
                    PluginProcess::start(&installed, &data, env!("CARGO_PKG_VERSION"))?;
                *slot = Some(process);
            }
            let process = slot.as_mut().expect("started above");
            let configured = process.configure(&settings)?;
            let answer = match call {
                Some((method, params, limit)) => {
                    process.call_with_limit(method, params, limit, &mut |_, _| {})?
                }
                None => Value::Null,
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

/// Sends a workflow's request to its provider. Returns the model's text, or
/// why there is none, in the app's language.
pub(super) async fn process(app: &Rc<App>, request: Request) -> Result<String, String> {
    let mut providers = providers(app).await;
    let default = super::workflows::default_model(app);
    let chosen = request.provider_id.as_deref();
    let default_id = default.as_ref().map(|d| d.provider_id.as_str());
    // Listed without the keyring, a provider that needs a key does not know
    // it has one; the first that is ready may be one of them.
    let mut keyring = None;
    if resolve(&providers, chosen, default_id).is_none() && chosen.is_none() && keys_unread(app) {
        (providers, keyring) = list(app, true).await;
    }
    let Some(provider) = resolve(&providers, chosen, default_id) else {
        return Err(match chosen {
            Some(id) => tr_with(
                "The language model “{provider}” is not available. Choose another one for the workflow.",
                &[("provider", id)],
            ),
            None => keyring.unwrap_or_else(|| tr(NO_PROVIDER)),
        });
    };
    let (model, effort) = model_and_effort(
        &providers,
        provider,
        chosen,
        default,
        request.model,
        request.effort,
    );
    let Some(plugin) = plugins(app)
        .into_iter()
        .find(|p| p.manifest.id == provider.plugin_id)
    else {
        return Err(tr(
            "The plugin of the language model is no longer installed.",
        ));
    };
    let effort = effort_for(&provider.info, model.as_deref(), effort);
    let llm = LlmRequest {
        provider_id: provider.info.id.clone(),
        model,
        system_prompt: request.system_prompt,
        user_text: request.user_text,
        temperature: request.temperature.filter(|_| provider.info.temperature),
        effort,
    };
    let params = serde_json::to_value(&llm).unwrap_or_else(|_| json!({}));
    let timeout = provider
        .info
        .timeout_seconds
        .map_or(DEFAULT_TIMEOUT, |s| Duration::from_secs(u64::from(s)));
    let name = provider.info.name.clone();
    let settings = match plugin_settings(app, &plugin, true).await {
        Ok(settings) => settings,
        Err(error) => match keyring_failure(&plugin.manifest, &error) {
            Some(reason) => return Err(reason),
            None => without_keys(app, &plugin, &error),
        },
    };
    match run(
        app,
        &plugin,
        settings,
        Some((LLM_PROCESS, params, timeout + PLUGIN_MARGIN)),
    )
    .await
    {
        Ok((configured, answer)) => {
            remember(app, &plugin, &configured);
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
        Err(error) => Err(explain(&error, &name, &plugin.manifest)),
    }
}

/// The model and effort a request sends: the workflow's, else, for the
/// default language model, the default's own, also when it names the
/// provider by its plugin's ID as Windows saves it. They count only for it.
fn model_and_effort(
    providers: &[Provider],
    provider: &Provider,
    chosen: Option<&str>,
    default: Option<ModelChoice>,
    model: Option<String>,
    effort: Option<String>,
) -> (Option<String>, Option<String>) {
    match (chosen, default) {
        (None, Some(default))
            if find(providers, &default.provider_id).is_some_and(|p| std::ptr::eq(p, provider)) =>
        {
            (model.or(default.model_id), effort.or(default.effort_id))
        }
        _ => (model, effort),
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
/// changed since they were last asked for.
fn remember(app: &Rc<App>, plugin: &InstalledPlugin, configured: &Value) {
    let fresh = listed(plugin, configured);
    let changed = {
        let mut models = app.language_models.borrow_mut();
        let Some(providers) = models.providers.as_mut() else {
            return;
        };
        let before: Vec<LlmProvider> = providers
            .iter()
            .filter(|p| p.plugin_id == plugin.manifest.id)
            .map(|p| p.info.clone())
            .collect();
        let after: Vec<LlmProvider> = fresh.iter().map(|p| p.info.clone()).collect();
        if before == after {
            false
        } else {
            providers.retain(|p| p.plugin_id != plugin.manifest.id);
            providers.extend(fresh);
            true
        }
    };
    if changed {
        super::workflows::providers_changed(app);
    }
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
    use super::*;
    use tw_platform::secrets::SecretStore;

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
        // Windows saves the plugin's ID.
        assert_eq!(
            id(resolve(&providers, Some("plugin"), None)),
            Some("a".into())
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
        let own = |model: &str, effort: &str| (Some(model.to_owned()), Some(effort.to_owned()));
        // Windows saves the default by the plugin's ID, macOS by the provider's.
        for id in ["com.typewhisper.claude", "Claude"] {
            assert_eq!(
                model_and_effort(&providers, claude, None, default(id), None, None),
                own("claude-haiku-4-5", "low")
            );
        }
        // The workflow's own model counts first; the default fills in.
        assert_eq!(
            model_and_effort(
                &providers,
                claude,
                None,
                default("com.typewhisper.claude"),
                Some("claude-opus-4-8".into()),
                None
            ),
            own("claude-opus-4-8", "low")
        );
        // Not for another provider, nor for a workflow that chose one.
        assert_eq!(
            model_and_effort(&providers, groq, None, default("Gone"), None, None),
            (None, None)
        );
        assert_eq!(
            model_and_effort(
                &providers,
                claude,
                Some("com.typewhisper.claude"),
                default("Claude"),
                None,
                None
            ),
            (None, None)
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
}
