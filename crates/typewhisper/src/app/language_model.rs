//! The language models of the plugins, for workflows: the providers they
//! offer, under the IDs the macOS app uses, and their requests.
//!
//! Each plugin with language models runs in a process of its own, apart from
//! transcription. It gets its settings and keys before every request, so a
//! changed server profile counts at once, and answers with its providers.

use std::collections::HashMap;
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
        let (keep, gone) = std::mem::take(&mut models.processes)
            .into_iter()
            .partition(|(id, _)| ids.contains(id));
        models.processes = keep;
        gone.into_values().collect()
    };
    stop(gone);
    super::workflows::providers_changed(app);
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

/// Asks the plugins for their providers again, without the keyring, as a
/// page that shows them opens: a plugin may have fetched its models since it
/// last answered. Tells the pages when they changed.
pub(super) fn refresh(app: &Rc<App>) {
    let app = Rc::clone(app);
    glib::spawn_future_local(async move {
        let before = known_providers(&app);
        list(&app, false).await;
        let after = known_providers(&app);
        // A list that a change made out of date is not kept, and the change
        // has told the pages.
        if after.is_some() && after != before {
            super::workflows::providers_changed(&app);
        }
    });
}

/// The providers of all plugins, asked for when they are not known.
pub(super) async fn providers(app: &Rc<App>) -> Vec<Provider> {
    if let Some(providers) = known_providers(app) {
        return providers;
    }
    list(app, false).await
}

/// Asks every plugin for its providers; with `keys`, after reading their keys
/// from the keyring, so that providers that need a key know whether they
/// have one.
async fn list(app: &Rc<App>, keys: bool) -> Vec<Provider> {
    let generation = app.language_models.borrow().generation;
    let mut providers = Vec::new();
    for plugin in plugins(app) {
        match configure(app, &plugin, keys).await {
            Ok(answer) => providers.extend(listed(&plugin, &answer)),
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
    providers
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

/// The providers as a picker lists them, each with the ID to save and its
/// name. The one that `chosen` names by its plugin's ID keeps that ID, so an
/// unchanged choice is saved as it was; a `chosen` that names none comes
/// last, as not available.
pub(super) fn choices(providers: &[Provider], chosen: Option<&str>) -> Vec<(String, String)> {
    let named = chosen.and_then(|id| find(providers, id));
    let mut listed: Vec<(String, String)> = providers
        .iter()
        .map(|p| {
            let id = match (chosen, named) {
                (Some(chosen), Some(named)) if std::ptr::eq(p, named) => chosen.to_owned(),
                _ => p.info.id.clone(),
            };
            (id, p.info.name.clone())
        })
        .collect();
    if let Some(chosen) = chosen
        && named.is_none()
    {
        let name = tr_with("{provider} (not available)", &[("provider", chosen)]);
        listed.push((chosen.to_owned(), name));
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
/// keyring is not opened, so showing a page never asks to unlock it; keys
/// read before still count. Fails only with `keys`, when the keyring stays
/// locked or cannot be read.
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
    let store = if keys {
        Some(secret_store(app).await?)
    } else {
        app.state.borrow().secrets.clone()
    };
    let secrets = match store {
        Some(store) if keys => store.load_all(id).await?,
        Some(store) => store.load_all(id).await.unwrap_or_else(|error| {
            eprintln!("typewhisper: the keys of {id} could not be read: {error}");
            Default::default()
        }),
        None => Default::default(),
    };
    Ok(PluginSettings {
        values: app.settings.borrow().plugin_values(id),
        secrets,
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

/// Gives the plugin its settings; with `keys`, after reading its keys from
/// the keyring.
async fn configure(app: &App, plugin: &InstalledPlugin, keys: bool) -> Result<Value, PluginError> {
    let settings = plugin_settings(app, plugin, keys)
        .await
        .unwrap_or_else(|error| without_keys(app, plugin, &error));
    run(app, plugin, settings, None)
        .await
        .map(|(configured, _)| configured)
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
    if resolve(&providers, chosen, default_id).is_none()
        && chosen.is_none()
        && app.state.borrow().secrets.is_none()
    {
        if let Err(error) = secret_store(app).await
            && plugins(app).iter().any(is_cloud)
        {
            return Err(keyring_failed(&error));
        }
        providers = list(app, true).await;
    }
    let Some(provider) = resolve(&providers, chosen, default_id) else {
        return Err(match chosen {
            Some(id) => tr_with(
                "The language model “{provider}” is not available. Choose another one for the workflow.",
                &[("provider", id)],
            ),
            None => tr(NO_PROVIDER),
        });
    };
    // The default language model's own model and effort count only for it.
    let (model, effort) = match (chosen, default) {
        (None, Some(default))
            if find(&providers, &default.provider_id)
                .is_some_and(|p| std::ptr::eq(p, provider)) =>
        {
            (
                request.model.or(default.model_id),
                request.effort.or(default.effort_id),
            )
        }
        _ => (request.model, request.effort),
    };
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
        Err(error) if is_cloud(&plugin) => return Err(keyring_failed(&error)),
        Err(error) => without_keys(app, &plugin, &error),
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

fn is_cloud(plugin: &InstalledPlugin) -> bool {
    plugin.manifest.locality == "cloud"
}

/// A cloud service's key is in the keyring, so a keyring that stays locked
/// or fails is the reason a request has none.
fn keyring_failed(error: &SecretError) -> String {
    tr_with(
        "The keyring could not be read: {error}",
        &[("error", &error.to_string())],
    )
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

    fn of_plugin(id: &str, plugin_id: &str) -> Provider {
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
        let pair = |id: &str, name: &str| (id.to_owned(), name.to_owned());
        assert_eq!(
            choices(&providers, None),
            [pair("Claude", "Claude"), pair("Groq", "Groq")]
        );
        // The pickers show the provider under the saved ID, so a workflow
        // saved again unchanged keeps it.
        assert_eq!(
            choices(&providers, Some("com.typewhisper.claude")),
            [
                pair("com.typewhisper.claude", "Claude"),
                pair("Groq", "Groq")
            ]
        );
        let gone = choices(&providers, Some("Gone"));
        assert_eq!(gone.len(), 3);
        assert_eq!(gone[2].0, "Gone");
        assert_eq!(gone[2].1, "Gone (not available)");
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
