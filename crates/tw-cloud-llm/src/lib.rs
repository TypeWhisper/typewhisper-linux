//! Language models of TypeWhisper's cloud plugins, for workflows.
//!
//! A plugin describes its service in a [`Service`]: the provider ID the
//! macOS app uses, the models and the efforts each takes, and how one request
//! goes out. [`LanguageModels`] does the plugin's side of the protocol around
//! it: the API key and the settings from `settings.update`, `llmProviders` in
//! the answers, and `llm.process` with its model, temperature and effort.
//! [`run`] serves a plugin that offers nothing else; a transcription plugin
//! calls [`LanguageModels`] from its own loop.
//!
//! As on macOS, a service may list its models: the plugin then keeps the
//! list in its data folder, fetches it after the first request with a key
//! and again once a day, and offers it in place of its own list. A list can
//! name each model's efforts, as OpenRouter's does.
//!
//! A plugin that also transcribes hands its [`LanguageModels`] to its own
//! loop as a [`Part`].

pub mod chat;
mod error;
mod http;
mod models;
pub mod responses;

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use tw_plugin_protocol::{
    CAPABILITY_LLM, CAPABILITY_SETTINGS, ErrorData, Frame, LLM_PROCESS, LlmChoice, LlmModel,
    LlmProvider, LlmRequest, PROTOCOL_VERSION, PluginSettings, SETTINGS_UPDATE, Temperature,
    error_kind, read_frame, write_frame,
};

pub use error::{Error, REQUEST_FAILED, error_detail};
pub use http::{Answer, get, get_json, post, post_json};
pub use models::FetchedModel;

/// The keyring entry of the API key, the macOS plugins' secret name.
pub const API_KEY: &str = "api-key";
/// The macOS plugins' setting for the model a request without one uses.
pub const SELECTED_LLM_MODEL: &str = "selectedLLMModel";
/// The macOS plugins' temperature settings, which a workflow without a
/// temperature of its own uses.
pub const TEMPERATURE_MODE: &str = "llmTemperatureMode";
pub const TEMPERATURE_VALUE: &str = "llmTemperatureValue";
/// The macOS plugins' efforts chosen in the plugin settings, by model ID.
pub const REASONING_EFFORTS: &str = "reasoningEfforts";

/// A model the plugin knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
}

/// The efforts a model takes, as the macOS plugins list them per model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Efforts {
    /// Lowest first.
    pub ids: &'static [&'static str],
    /// The level the service uses when a request names none.
    pub service_default: Option<&'static str>,
}

/// The plugin's settings from `settings.update`, without the secrets.
pub type Values = serde_json::Map<String, Value>;

/// One request, with its model and settings decided.
#[derive(Clone)]
pub struct Request<'a> {
    pub api_key: &'a str,
    pub model: &'a str,
    pub system_prompt: &'a str,
    pub user_text: &'a str,
    /// `None` leaves the service's own.
    pub temperature: Option<f64>,
    /// One of the model's efforts, or `None` for the service's default.
    pub effort: Option<&'a str>,
    pub timeout: Duration,
    /// The plugin's settings, for those only the service knows.
    pub settings: &'a Values,
    /// The model's entry in the fetched list, if the list has one.
    pub listed: Option<&'a FetchedModel>,
}

/// Keeps the API key out of logs and panic messages.
impl std::fmt::Debug for Request<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("api_key", &"…")
            .field("model", &self.model)
            .field("system_prompt", &self.system_prompt)
            .field("user_text", &self.user_text)
            .field("temperature", &self.temperature)
            .field("effort", &self.effort)
            .field("timeout", &self.timeout)
            .field("settings", &self.settings)
            .field("listed", &self.listed)
            .finish()
    }
}

/// A language model service.
pub trait Service {
    /// The plugin's ID, as on macOS and Windows, such as `com.typewhisper.claude`.
    fn plugin_id(&self) -> &'static str;

    /// The provider's ID, the macOS plugin's `providerName`, such as `Claude`.
    /// Workflows name the provider by it on every platform.
    fn provider_id(&self) -> &'static str;

    /// The name people know it by, for the provider list and the messages.
    fn name(&self) -> &'static str;

    /// The models of the macOS plugin when it has fetched none, in its order.
    fn models(&self) -> &'static [Model];

    /// The model a request uses when neither the request nor the settings
    /// name one.
    fn default_model(&self) -> &'static str;

    /// The model that took over from a retired one, as the macOS plugin maps
    /// saved IDs that the service no longer serves.
    fn successor(&self, model: &str) -> Option<&'static str> {
        let _ = model;
        None
    }

    /// The efforts `model` takes; none for most models.
    fn efforts(&self, model: &str) -> Efforts {
        let _ = model;
        Efforts {
            ids: &[],
            service_default: None,
        }
    }

    /// The English name of an effort; the app shows its own translation
    /// for the efforts it knows.
    fn effort_name(&self, effort: &str) -> String {
        effort_name(effort).to_owned()
    }

    /// The effort chosen for `model` in the macOS plugin's settings: by
    /// model in [`REASONING_EFFORTS`], as Groq and Cerebras keep it. One
    /// the model does not take counts as none.
    fn saved_effort<'a>(&self, settings: &'a Values, model: &str) -> Option<&'a str> {
        settings.get(REASONING_EFFORTS)?.get(model)?.as_str()
    }

    /// Whether a workflow may set the temperature. The plugin's own setting
    /// still reaches [`Service::temperature`] when it may not.
    fn takes_temperature(&self) -> bool {
        true
    }

    /// The temperature a request with `model` and `effort` sends, from the
    /// one `chosen` by the workflow or the plugin's settings, if any, within
    /// 0 and [`Service::max_temperature`]. `None` leaves the service's own.
    fn temperature(&self, model: &str, effort: Option<&str>, chosen: Option<f64>) -> Option<f64> {
        let _ = (model, effort);
        chosen.filter(|_| self.takes_temperature())
    }

    /// The highest temperature the service takes.
    fn max_temperature(&self) -> f64 {
        2.0
    }

    /// The longest a request may take, which the app waits for.
    fn timeout(&self) -> Duration {
        Duration::from_secs(60)
    }

    /// How long a request with `model` and `effort` may take.
    fn request_timeout(&self, model: &str, effort: Option<&str>) -> Duration {
        let _ = (model, effort);
        self.timeout()
    }

    /// Fetches the service's models with `api_key`, for services that list
    /// them, in the order to offer them. `None` keeps [`Service::models`].
    fn fetch_models(&self, api_key: &str) -> Option<Result<Vec<FetchedModel>, Error>> {
        let _ = api_key;
        None
    }

    /// Sends one request and returns the model's text.
    fn send(&self, request: &Request<'_>) -> Result<String, Error>;
}

pub const MIN_OUTPUT_TOKENS: u32 = 2048;
pub const MAX_OUTPUT_TOKENS: u32 = 8192;
/// What the Windows plugins add to the output limit of a model that reasons.
pub const REASONING_RESERVE_TOKENS: u32 = 25_000;

/// The tokens of a request's prompt as the Windows SDK estimates them: four
/// characters a token.
pub fn estimated_input_tokens(system_prompt: &str, user_text: &str) -> u32 {
    let characters = (system_prompt.chars().count() + user_text.chars().count()) as u64;
    u32::try_from(characters.div_ceil(4)).unwrap_or(u32::MAX)
}

/// The Windows SDK's `LlmOutputTokenBudget`: 2048 tokens for short inputs,
/// otherwise the estimated input (four characters a token) plus 2048, in
/// steps of 256, at most 8192.
pub fn output_token_budget(system_prompt: &str, user_text: &str) -> u32 {
    let input_tokens = u64::from(estimated_input_tokens(system_prompt, user_text));
    if input_tokens <= 1024 {
        return MIN_OUTPUT_TOKENS;
    }
    let desired = (input_tokens + 2048).div_ceil(256) * 256;
    desired.clamp(u64::from(MIN_OUTPUT_TOKENS), u64::from(MAX_OUTPUT_TOKENS)) as u32
}

/// The English names the macOS plugins give the efforts.
pub fn effort_name(effort: &str) -> &str {
    match effort {
        "none" => "Off",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        other => other,
    }
}

/// The efforts of a model the provider lists: the plugin's own, else those
/// of the fetched list.
struct ModelEfforts {
    ids: Vec<String>,
    service_default: Option<String>,
}

/// The plugin's side of the language model requests, around a [`Service`].
pub struct LanguageModels<S> {
    service: S,
    api_key: Option<String>,
    values: Values,
    models: models::Cache,
}

impl<S: Service> LanguageModels<S> {
    pub fn new(service: S) -> Self {
        Self {
            service,
            api_key: None,
            values: Values::new(),
            models: models::Cache::default(),
        }
    }

    pub fn service(&self) -> &S {
        &self.service
    }

    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }

    /// Takes the `dataDir` of `initialize`, where fetched model lists stay.
    pub fn initialize(&mut self, params: &Value) {
        if let Some(dir) = params["dataDir"].as_str().filter(|d| !d.is_empty()) {
            self.models = models::Cache::load(PathBuf::from(dir));
        }
    }

    /// Takes the settings of `settings.update`.
    pub fn configure(&mut self, settings: &PluginSettings) {
        self.api_key = settings.secret(API_KEY).map(str::to_owned);
        self.values = settings.values.clone();
    }

    /// The models on offer: the fetched list, else the plugin's own. A list
    /// fetched before the service retired a model can still hold it; it
    /// offers the successor in its place, once, as macOS does.
    fn model_list(&self) -> Vec<FetchedModel> {
        let fetched = self.models.models();
        if fetched.is_empty() {
            return self
                .service
                .models()
                .iter()
                .map(|m| FetchedModel::new(m.id, m.name))
                .collect();
        }
        let mut listed: Vec<FetchedModel> = Vec::with_capacity(fetched.len());
        for model in fetched {
            let model = match self.service.successor(&model.id) {
                Some(successor) => FetchedModel::new(successor, self.model_name(successor)),
                None => model,
            };
            if !listed.iter().any(|listed| listed.id == model.id) {
                listed.push(model);
            }
        }
        listed
    }

    /// The efforts `model` takes: the plugin's own, else those its entry in
    /// the list names.
    fn efforts(&self, model: &str, listed: Option<&FetchedModel>) -> ModelEfforts {
        let own = self.service.efforts(model);
        if !own.ids.is_empty() {
            return ModelEfforts {
                ids: own.ids.iter().map(|e| (*e).to_owned()).collect(),
                service_default: own.service_default.map(str::to_owned),
            };
        }
        match listed {
            Some(listed) if !listed.efforts.is_empty() => ModelEfforts {
                ids: listed.efforts.clone(),
                service_default: listed
                    .default_effort
                    .clone()
                    .filter(|e| listed.efforts.contains(e)),
            },
            _ => ModelEfforts {
                ids: Vec::new(),
                service_default: None,
            },
        }
    }

    /// The name the plugin gives a model it knows, else its ID.
    fn model_name(&self, id: &str) -> String {
        self.service
            .models()
            .iter()
            .find(|m| m.id == id)
            .map_or(id, |m| m.name)
            .to_owned()
    }

    /// The model a request without one uses: the one chosen in the settings
    /// while the list still offers it, as on macOS, else the default.
    fn default_model(&self, models: &[FetchedModel]) -> String {
        let offered = |id: &str| models.iter().any(|m| m.id == id);
        if let Some(saved) = self.setting(SELECTED_LLM_MODEL) {
            let saved = self.service.successor(saved).unwrap_or(saved);
            if offered(saved) {
                return saved.to_owned();
            }
        }
        let default = self.service.default_model();
        if offered(default) || models.is_empty() {
            default.to_owned()
        } else {
            models[0].id.clone()
        }
    }

    fn setting(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
    }

    /// The effort chosen for `model` in the plugin's settings, if the
    /// model takes it.
    fn saved_effort(&self, model: &str, efforts: &ModelEfforts) -> Option<&str> {
        let saved = self.service.saved_effort(&self.values, model)?.trim();
        efforts.ids.iter().any(|e| e == saved).then_some(saved)
    }

    fn choices(&self, ids: &[String]) -> Vec<LlmChoice> {
        ids.iter()
            .map(|id| LlmChoice {
                id: id.clone(),
                name: self.service.effort_name(id),
            })
            .collect()
    }

    /// The provider as `llmProviders` lists it.
    pub fn provider(&self) -> LlmProvider {
        let listed = self.model_list();
        let default_model = self.default_model(&listed);
        let models = listed
            .into_iter()
            .map(|model| {
                let efforts = self.efforts(&model.id, Some(&model));
                LlmModel {
                    efforts: Some(self.choices(&efforts.ids)),
                    default_effort: self
                        .saved_effort(&model.id, &efforts)
                        .map(str::to_owned)
                        .or(efforts.service_default),
                    id: model.id,
                    name: model.name,
                }
            })
            .collect();
        LlmProvider {
            id: self.service.provider_id().to_owned(),
            name: self.service.name().to_owned(),
            models,
            default_model: Some(default_model),
            efforts: Vec::new(),
            default_effort: None,
            temperature: self.service.takes_temperature(),
            ready: self.api_key.is_some(),
            timeout_seconds: u32::try_from(self.service.timeout().as_secs()).ok(),
        }
    }

    /// The temperature a request sends: the workflow's, where the service
    /// lets workflows set it, else the one in the plugin's settings, which by
    /// default leaves the service's own; then as [`Service::temperature`]
    /// decides for the model and effort.
    fn temperature(
        &self,
        model: &str,
        effort: Option<&str>,
        requested: Option<Temperature>,
    ) -> Option<f64> {
        let requested = requested.filter(|_| self.service.takes_temperature());
        let chosen = match requested {
            Some(Temperature::Custom { value }) => Some(value),
            Some(Temperature::ProviderDefault) => None,
            None => match self.setting(TEMPERATURE_MODE) {
                Some("custom") => Some(
                    self.values
                        .get(TEMPERATURE_VALUE)
                        .and_then(Value::as_f64)
                        .unwrap_or(0.3),
                ),
                _ => None,
            },
        };
        let chosen = chosen
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, self.service.max_temperature()));
        self.service.temperature(model, effort, chosen)
    }

    /// Answers `llm.process`.
    pub fn process(&self, params: &Value) -> Result<Value, Error> {
        let request: LlmRequest = serde_json::from_value(params.clone()).map_err(|e| {
            Error::new(error_kind::INVALID_REQUEST, format!("invalid request: {e}"))
        })?;
        let api_key = self.api_key.as_deref().ok_or_else(Error::no_api_key)?;
        let listed = self.model_list();
        let model = match request.model.as_deref().map(str::trim) {
            Some(model) if !model.is_empty() => self
                .service
                .successor(model)
                .map_or_else(|| model.to_owned(), str::to_owned),
            _ => self.default_model(&listed),
        };
        // An effort the model does not take is left out, as on macOS; so is
        // none at all, unless the settings chose one.
        let entry = listed.iter().find(|m| m.id == model);
        let efforts = self.efforts(&model, entry);
        let effort = request
            .effort
            .as_deref()
            .filter(|e| efforts.ids.iter().any(|id| id == e))
            .or_else(|| self.saved_effort(&model, &efforts));
        let text = self.service.send(&Request {
            api_key,
            model: &model,
            system_prompt: &request.system_prompt,
            user_text: &request.user_text,
            temperature: self.temperature(&model, effort, request.temperature),
            effort,
            timeout: self.service.request_timeout(&model, effort),
            settings: &self.values,
            listed: entry,
        })?;
        Ok(json!({"text": text}))
    }

    /// Answers `llm.process` in a plugin's loop: the text, or the JSON-RPC
    /// error, which the log gets too. Then refreshes the model list.
    pub fn answer(&self, params: &Value) -> Result<Value, Value>
    where
        S: Clone + Send + 'static,
    {
        let answer = self.process(params).map_err(|error| {
            eprintln!("{}: {error}", self.service.name());
            error.to_rpc()
        });
        self.refresh_models();
        answer
    }

    /// Fetches the service's model list in the background when the plugin
    /// has a key and the list it keeps is missing or a day old, as macOS
    /// refreshes it.
    pub fn refresh_models(&self)
    where
        S: Clone + Send + 'static,
    {
        let Some(key) = self.api_key.clone() else {
            return;
        };
        let service = self.service.clone();
        self.models
            .refresh_if_stale(move || service.fetch_models(&key));
    }
}

/// The language models of a plugin that also transcribes, as its own loop
/// calls them: `initialize`, `settings.update`, `llmProviders` in their
/// answers, and `llm.process`.
pub trait Part {
    /// Takes the params of `initialize`.
    fn initialize(&mut self, params: &Value);
    /// Takes the settings of `settings.update`.
    fn configure(&mut self, settings: &PluginSettings);
    /// The provider for `llmProviders`.
    fn provider(&self) -> LlmProvider;
    /// Answers `llm.process` with the result or the JSON-RPC error.
    fn answer(&self, params: &Value) -> Result<Value, Value>;
}

impl<S: Service + Clone + Send + 'static> Part for LanguageModels<S> {
    fn initialize(&mut self, params: &Value) {
        LanguageModels::initialize(self, params);
    }

    fn configure(&mut self, settings: &PluginSettings) {
        LanguageModels::configure(self, settings);
    }

    fn provider(&self) -> LlmProvider {
        LanguageModels::provider(self)
    }

    fn answer(&self, params: &Value) -> Result<Value, Value> {
        LanguageModels::answer(self, params)
    }
}

type RpcResult = Result<Value, Value>;

fn rpc_error(code: i64, message: &str) -> Value {
    json!({"code": code, "message": message})
}

/// A plugin that offers only language models.
struct Plugin<S> {
    models: LanguageModels<S>,
}

impl<S: Service + Clone + Send + 'static> Plugin<S> {
    fn handle(&mut self, method: &str, params: &Value) -> RpcResult {
        match method {
            "initialize" => {
                if params["protocolVersion"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
                    return Err(rpc_error(-32000, "unsupported protocol version"));
                }
                self.models.initialize(params);
                Ok(json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "pluginId": self.models.service().plugin_id(),
                    "capabilities": [CAPABILITY_LLM, CAPABILITY_SETTINGS],
                    "llmProviders": [self.models.provider()]
                }))
            }
            SETTINGS_UPDATE => {
                let settings: PluginSettings = serde_json::from_value(params.clone())
                    .map_err(|e| rpc_error(-32602, &format!("invalid settings: {e}")))?;
                self.models.configure(&settings);
                Ok(json!({
                    "configured": self.models.api_key().is_some(),
                    "llmProviders": [self.models.provider()]
                }))
            }
            LLM_PROCESS => self.models.answer(params),
            "shutdown" => Ok(json!({})),
            other => Err(rpc_error(-32601, &format!("unknown method {other}"))),
        }
    }
}

fn reply(id: Value, result: RpcResult) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
}

/// Serves requests from `input` until `shutdown` or the end of the input.
pub fn serve<S: Service + Clone + Send + 'static>(
    input: &mut impl io::Read,
    output: &mut impl Write,
    service: S,
) -> io::Result<()> {
    let mut plugin = Plugin {
        models: LanguageModels::new(service),
    };
    while let Some(frame) = read_frame(input)? {
        // A language model plugin gets no audio.
        let Frame::Json(message) = frame else {
            continue;
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = plugin.handle(&method, &params);
        write_frame(output, &Frame::Json(reply(id, result)))?;
        output.flush()?;
        if method == "shutdown" {
            break;
        }
    }
    Ok(())
}

/// The `main` of a plugin that offers only language models.
pub fn run<S: Service + Clone + Send + 'static>(service: S) -> io::Result<()> {
    serve(&mut io::stdin().lock(), &mut io::stdout().lock(), service)
}

/// The `data` member of an error, for plugins that build their own replies.
pub fn error_data(error: &Error) -> ErrorData {
    ErrorData {
        kind: error.kind.to_owned(),
        detail: error.detail.clone(),
    }
}

/// A stand-in for a service, for the plugins' tests, which turn on the
/// `testing` feature in their dev-dependencies.
#[cfg(any(test, feature = "testing"))]
pub mod testing;

#[cfg(test)]
mod tests;
