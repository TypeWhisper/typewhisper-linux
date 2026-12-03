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

use gtk::gio;
use serde_json::{Value, json};
use tw_platform::i18n::{n_, tr, tr_with};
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
#[derive(Clone, Debug)]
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

/// The provider a workflow uses: its own choice, else the default language
/// model, else the first provider that is ready, as macOS falls back to its
/// default provider. A choice is the provider's ID as macOS saves it, or the
/// plugin's ID as Windows saves it.
pub(super) fn resolve<'a>(
    providers: &'a [Provider],
    chosen: Option<&str>,
    default: Option<&str>,
) -> Option<&'a Provider> {
    let by_id = |id: &str| {
        providers
            .iter()
            .find(|p| p.info.id == id)
            .or_else(|| providers.iter().find(|p| p.plugin_id == id))
    };
    match chosen {
        Some(id) => by_id(id),
        None => default
            .and_then(by_id)
            .or_else(|| providers.iter().find(|p| p.info.ready)),
    }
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

fn slot(app: &App, plugin_id: &str) -> Slot {
    Arc::clone(
        app.language_models
            .borrow_mut()
            .processes
            .entry(plugin_id.to_owned())
            .or_default(),
    )
}

/// Gives the plugin its settings and, with `call`, sends it a request off
/// the main thread. Returns the answer to the settings and to the request.
/// Only a request, or a listing with `keys`, reads the keys from the keyring.
async fn run(
    app: &App,
    plugin: &InstalledPlugin,
    call: Option<(&'static str, Value, Duration)>,
    keys: bool,
) -> Result<(Value, Value), PluginError> {
    let settings = plugin_settings(app, plugin, keys || call.is_some()).await;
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

async fn configure(app: &App, plugin: &InstalledPlugin, keys: bool) -> Result<Value, PluginError> {
    run(app, plugin, None, keys)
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
        (None, Some(default)) if default.provider_id == provider.info.id => (
            request.model.or(default.model_id),
            request.effort.or(default.effort_id),
        ),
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
    // An effort the model does not take stays out, as the macOS app sends
    // none when a model's picker has no efforts.
    let effort = effort.filter(|e| {
        provider
            .info
            .efforts_for(model.as_deref())
            .iter()
            .any(|c| &c.id == e)
    });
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
    match run(
        app,
        &plugin,
        Some((LLM_PROCESS, params, timeout + PLUGIN_MARGIN)),
        true,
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
}
