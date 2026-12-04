//! OpenAI's language models for workflows, as the macOS plugin offers them
//! with an API key: GPT-5 models through the Responses API, the others
//! through Chat Completions, each with the reasoning efforts the model takes.
//! As on macOS, a workflow sets no temperature; the plugin's own setting
//! goes to the models that take one. The output limits are the Windows
//! plugin's. ChatGPT sign-in is only in the macOS plugin.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tw_cloud_llm::chat::Chat;
use tw_cloud_llm::{Efforts, Error, FetchedModel, Model, Request, Service, Values};

/// OpenAI's API.
pub const API: &str = "https://api.openai.com/v1";
/// The macOS plugin's setting with the effort for all models, and the one it
/// starts with.
const REASONING_EFFORT: &str = "reasoningEffort";
const DEFAULT_EFFORT: &str = "medium";
/// The efforts the macOS plugin knows.
const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
/// The macOS plugin's timeouts for the Responses API and for chat.
const RESPONSES_TIMEOUT: Duration = Duration::from_secs(120);
const CHAT_TIMEOUT: Duration = Duration::from_secs(30);
/// The macOS plugin's output limit for chat; longer texts get the Windows
/// budget.
const MIN_OUTPUT_TOKENS: u32 = 4096;
/// What the macOS plugin sends to a model that takes a temperature while its
/// setting leaves the service's own.
const DEFAULT_TEMPERATURE: f64 = 0.3;
/// What the Responses API gets without a system prompt, as on macOS.
const DEFAULT_INSTRUCTIONS: &str = "You are a helpful assistant.";

/// The macOS plugin's list until OpenAI's own is fetched. GPT-4.1 Nano and
/// o4-mini are left out: OpenAI shut both down on 23 October 2026. The first
/// is the default.
const MODELS: &[Model] = &[
    Model {
        id: "gpt-5.5",
        name: "GPT-5.5",
    },
    Model {
        id: "gpt-4.1-mini",
        name: "GPT-4.1 Mini",
    },
    Model {
        id: "gpt-4.1",
        name: "GPT-4.1",
    },
    Model {
        id: "gpt-4o",
        name: "GPT-4o",
    },
    Model {
        id: "gpt-4o-mini",
        name: "GPT-4o Mini",
    },
];

/// The efforts a model takes, lowest first, from the macOS plugin's table of
/// OpenAI's reasoning guide, and GPT-6 Astra's from the Windows plugin; the
/// first row that matches wins.
fn efforts(model: &str) -> &'static [&'static str] {
    let id = model.to_lowercase();
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| id.starts_with(p));
    if id.contains("-chat") {
        &[]
    } else if id == "gpt-6-astra" || starts(&["gpt-6-astra-"]) {
        &["low", "medium", "high", "xhigh", "max"]
    } else if starts(&["gpt-5.6"]) {
        &["none", "low", "medium", "high", "xhigh", "max"]
    } else if starts(&["gpt-5.5-pro", "gpt-5.4-pro", "gpt-5.2-pro"]) {
        &["medium", "high", "xhigh"]
    } else if starts(&["gpt-5-pro"]) {
        &["high"]
    } else if starts(&["gpt-5.3-codex", "gpt-5.2-codex", "gpt-5.1-codex-max"]) {
        &["low", "medium", "high", "xhigh"]
    } else if id.contains("codex") {
        &["low", "medium", "high"]
    } else if starts(&["gpt-5.5", "gpt-5.4", "gpt-5.2"]) {
        &["none", "low", "medium", "high", "xhigh"]
    } else if starts(&["gpt-5.1"]) {
        &["none", "low", "medium", "high"]
    } else if starts(&["gpt-5"]) {
        &["minimal", "low", "medium", "high"]
    } else if starts(&["o1-mini", "o1-preview", "o1-pro", "o3-pro"]) {
        &[]
    } else if starts(&["o1", "o3", "o4"]) {
        &["low", "medium", "high"]
    } else {
        &[]
    }
}

/// The effort OpenAI uses for a model without one, from the macOS plugin.
fn default_effort(model: &str) -> Option<&'static str> {
    let supported = efforts(model);
    let first = *supported.first()?;
    let id = model.to_lowercase();
    if id.starts_with("gpt-5.5-pro") || id.starts_with("gpt-5-pro") {
        return Some("high");
    }
    if (id.starts_with("gpt-5.4") && !id.starts_with("gpt-5.4-pro"))
        || (id.starts_with("gpt-5.2") && !id.starts_with("gpt-5.2-pro") && !id.contains("codex"))
        || (id.starts_with("gpt-5.1") && !id.contains("codex"))
    {
        return Some("none");
    }
    Some(if supported.contains(&"medium") {
        "medium"
    } else {
        first
    })
}

/// The macOS plugin's Responses API models, and those the Windows plugin
/// adds because Chat Completions does not serve them.
fn uses_responses_api(model: &str) -> bool {
    let id = model.to_lowercase();
    let named = |name: &str| id == name || id.starts_with(&format!("{name}-"));
    id.starts_with("gpt-5") || named("o1-pro") || named("o3-pro") || named("gpt-6-astra")
}

/// Models whose reasoning counts against the output limit, which the Windows
/// plugin raises for them, and the other GPT-6 models, which all reason.
fn uses_reasoning_tokens(model: &str) -> bool {
    let id = model.to_lowercase();
    !id.contains("-chat")
        && (uses_responses_api(model)
            || ["o1", "o3", "o4", "gpt-6"]
                .iter()
                .any(|p| id.starts_with(p)))
}

fn output_token_parameter(model: &str) -> &'static str {
    let id = model.to_lowercase();
    if ["gpt-5", "gpt-6", "o1", "o3", "o4"]
        .iter()
        .any(|p| id.starts_with(p))
    {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }
}

/// The temperature the macOS plugin sends when its setting leaves the
/// service's own, or `None` for a model that takes none: GPT-5 models take
/// one only as GPT-5.1 or 5.2 without reasoning. The reasoning models o1, o3
/// and o4 take none, and neither do the GPT-6 models: the Windows plugin
/// knows it for GPT-6 Astra, OpenAI's guide for GPT-6.2.
fn default_temperature(model: &str, effort: Option<&str>) -> Option<f64> {
    let id = model.to_lowercase();
    if id.starts_with("gpt-6") {
        return None;
    }
    if id.starts_with("gpt-5") {
        let at_none =
            (id.starts_with("gpt-5.1") || id.starts_with("gpt-5.2")) && effort == Some("none");
        return at_none.then_some(DEFAULT_TEMPERATURE);
    }
    if ["o1", "o3", "o4"].iter().any(|p| id.starts_with(p)) {
        return None;
    }
    Some(DEFAULT_TEMPERATURE)
}

/// The Windows plugin's test for a chat model in OpenAI's model list. The
/// macOS plugin's lets dated transcription models such as
/// `gpt-4o-mini-transcribe-2025-12-15` through. A fine-tuned model counts as
/// its base model.
fn is_chat_model(model: &str) -> bool {
    let mut id = model.to_lowercase();
    if id.starts_with("ft:") {
        let parts: Vec<&str> = id.splitn(3, ':').collect();
        if parts.len() != 3 || parts[2].trim().is_empty() {
            return false;
        }
        id = parts[1].to_owned();
    }
    let chat = id.starts_with("gpt-")
        || id == "o1"
        || id == "o3"
        || ["o1-", "o3-", "o4-", "chatgpt-"]
            .iter()
            .any(|p| id.starts_with(p));
    chat && !["-tts", "-embedding"].iter().any(|s| id.ends_with(s))
        && ![
            "dall-e",
            "whisper",
            "transcribe",
            "tts-",
            "text-embedding",
            "audio",
            "realtime",
            "gpt-live",
            "-instruct",
            "gpt-image",
            "-search",
        ]
        .iter()
        .any(|w| id.contains(w))
}

/// OpenAI's language models; tests point them at a local stand-in.
#[derive(Clone)]
pub struct OpenAiModels {
    api: String,
}

impl OpenAiModels {
    pub fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }

    fn responses(&self, request: &Request<'_>) -> Result<String, Error> {
        let budget = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
            .max(MIN_OUTPUT_TOKENS);
        let reasons = request.effort.is_some() || uses_reasoning_tokens(request.model);
        let instructions = if request.system_prompt.trim().is_empty() {
            DEFAULT_INSTRUCTIONS
        } else {
            request.system_prompt
        };
        let mut body = Map::new();
        body.insert("model".into(), json!(request.model));
        body.insert("instructions".into(), json!(instructions));
        body.insert(
            "input".into(),
            json!([{"role": "user", "content": [{"type": "input_text", "text": request.user_text}]}]),
        );
        body.insert("store".into(), json!(false));
        body.insert(
            "max_output_tokens".into(),
            json!(if reasons {
                budget + tw_cloud_llm::REASONING_RESERVE_TOKENS
            } else {
                budget
            }),
        );
        if let Some(effort) = request.effort {
            body.insert("reasoning".into(), json!({"effort": effort}));
        }
        if let Some(temperature) = request.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        tw_cloud_llm::responses::send(
            &format!("{}/responses", self.api),
            request.api_key,
            &Value::Object(body),
            request.timeout,
            "OpenAI",
        )
    }

    fn chat(&self, request: &Request<'_>) -> Result<String, Error> {
        let budget = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
            .max(MIN_OUTPUT_TOKENS);
        let tokens = if uses_reasoning_tokens(request.model) {
            budget + tw_cloud_llm::REASONING_RESERVE_TOKENS
        } else {
            budget
        };
        Chat {
            url: &format!("{}/chat/completions", self.api),
            api_key: request.api_key,
            model: request.model,
            system_prompt: request.system_prompt,
            user_text: request.user_text,
            temperature: request.temperature,
            reasoning_effort: request.effort,
            max_tokens: Some((output_token_parameter(request.model), tokens)),
            service: "OpenAI",
            timeout: request.timeout,
            ..Chat::default()
        }
        .send()
    }
}

impl Default for OpenAiModels {
    fn default() -> Self {
        Self::at(API)
    }
}

impl Service for OpenAiModels {
    fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    fn provider_id(&self) -> &'static str {
        "OpenAI"
    }

    fn name(&self) -> &'static str {
        "OpenAI"
    }

    fn models(&self) -> &'static [Model] {
        MODELS
    }

    fn default_model(&self) -> &'static str {
        MODELS[0].id
    }

    fn efforts(&self, model: &str) -> Efforts {
        Efforts {
            ids: efforts(model),
            service_default: default_effort(model),
        }
    }

    /// The macOS plugin keeps one effort for all models, Medium unless
    /// chosen; a model that does not take it uses its own default.
    fn saved_effort<'a>(&self, settings: &'a Values, model: &str) -> Option<&'a str> {
        let preferred = settings
            .get(REASONING_EFFORT)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|e| EFFORTS.contains(e))
            .unwrap_or(DEFAULT_EFFORT);
        if efforts(model).contains(&preferred) {
            Some(preferred)
        } else {
            default_effort(model)
        }
    }

    /// A workflow's temperature cannot reach most GPT-5 models, so the macOS
    /// plugin takes none; its own setting still applies.
    fn takes_temperature(&self) -> bool {
        false
    }

    fn temperature(&self, model: &str, effort: Option<&str>, chosen: Option<f64>) -> Option<f64> {
        let default = default_temperature(model, effort);
        match chosen {
            Some(value) => default.map(|_| value),
            None => default,
        }
    }

    fn timeout(&self) -> Duration {
        RESPONSES_TIMEOUT
    }

    fn request_timeout(&self, model: &str, _effort: Option<&str>) -> Duration {
        if uses_responses_api(model) {
            RESPONSES_TIMEOUT
        } else {
            CHAT_TIMEOUT
        }
    }

    fn fetch_models(&self, api_key: &str) -> Option<Result<Vec<FetchedModel>, Error>> {
        let authorization = format!("Bearer {api_key}");
        let listed = tw_cloud_llm::get_json(
            &format!("{}/models", self.api),
            &[("Authorization", &authorization)],
            Duration::from_secs(10),
        );
        Some(listed.map(|json| chat_models(&json)))
    }

    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        if uses_responses_api(request.model) {
            self.responses(request)
        } else {
            self.chat(request)
        }
    }
}

/// The chat models of OpenAI's model list by ID, named by their IDs, as on
/// macOS.
fn chat_models(json: &Value) -> Vec<FetchedModel> {
    let mut models: Vec<FetchedModel> = json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["id"].as_str())
        .filter(|id| is_chat_model(id))
        .map(|id| FetchedModel::new(id, id))
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_efforts_of_each_model_as_macos_does() {
        assert_eq!(
            efforts("gpt-5.5"),
            ["none", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(default_effort("gpt-5.5"), Some("medium"));
        assert_eq!(default_effort("gpt-5.4-mini"), Some("none"));
        assert_eq!(default_effort("gpt-5.2-codex"), Some("medium"));
        assert_eq!(efforts("gpt-5.6-sol").last(), Some(&"max"));
        assert_eq!(efforts("gpt-5-pro"), ["high"]);
        assert_eq!(default_effort("gpt-5.5-pro"), Some("high"));
        assert_eq!(efforts("gpt-5-mini")[0], "minimal");
        assert!(efforts("gpt-5-chat-latest").is_empty());
        assert_eq!(efforts("o3-mini"), ["low", "medium", "high"]);
        assert!(efforts("o3-pro").is_empty() && efforts("gpt-4.1").is_empty());
        assert_eq!(default_effort("gpt-4.1"), None);
        // GPT-6 Astra's, as the Windows plugin knows them.
        assert_eq!(
            efforts("gpt-6-astra"),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(efforts("gpt-6-astra-2026-09-01"), efforts("gpt-6-astra"));
        assert_eq!(default_effort("gpt-6-astra"), Some("medium"));
    }

    #[test]
    fn picks_the_api_the_limit_and_the_temperature_per_model() {
        assert!(uses_responses_api("gpt-5.5") && uses_responses_api("o3-pro-2025"));
        assert!(!uses_responses_api("gpt-4.1") && !uses_responses_api("o3-mini"));
        assert_eq!(output_token_parameter("o3-mini"), "max_completion_tokens");
        assert_eq!(output_token_parameter("gpt-4o"), "max_tokens");
        assert!(uses_reasoning_tokens("o4-mini") && !uses_reasoning_tokens("gpt-5-chat-latest"));
        assert_eq!(default_temperature("gpt-4.1", None), Some(0.3));
        assert_eq!(default_temperature("gpt-5.5", Some("none")), None);
        assert_eq!(default_temperature("gpt-5.2", Some("none")), Some(0.3));
        assert_eq!(default_temperature("gpt-5.2", Some("low")), None);
        assert_eq!(default_temperature("o3-mini", Some("low")), None);
        // GPT-6 models take no temperature and reason, also through chat.
        assert!(!uses_responses_api("gpt-6.2-astra"));
        assert_eq!(default_temperature("gpt-6.2-astra", None), None);
        assert_eq!(default_temperature("gpt-6-astra", Some("low")), None);
        assert_eq!(
            output_token_parameter("gpt-6.2-sol"),
            "max_completion_tokens"
        );
        assert!(uses_reasoning_tokens("gpt-6.2-astra"));
        let models = OpenAiModels::default();
        assert_eq!(
            Service::temperature(&models, "gpt-6.2-astra", None, Some(0.7)),
            None
        );
    }

    #[test]
    fn lists_only_chat_models() {
        let listed = json!({"data": [
            {"id": "gpt-5.5"}, {"id": "gpt-4o-transcribe"}, {"id": "whisper-1"},
            {"id": "o3-mini"}, {"id": "text-embedding-3-large"}, {"id": "gpt-image-1"},
            {"id": "chatgpt-4o-latest"}, {"id": "gpt-4o-mini-tts"}, {"id": "gpt-realtime"},
            {"id": "gpt-4o-search-preview"}, {"id": "dall-e-3"}, {"id": "gpt-4.1"},
            {"id": "gpt-4o-mini-transcribe-2025-12-15"}, {"id": "gpt-4o-transcribe-diarize"},
            {"id": "gpt-audio-mini"}, {"id": "gpt-live-transcribe"}, {"id": "gpt-3.5-turbo-instruct"},
            {"id": "o3"}, {"id": "ft:gpt-4.1-mini:acme::abc123"}, {"id": "ft:gpt-4o-mini"},
            {"id": "ft:whisper-1:acme::x"}
        ]});
        let ids: Vec<String> = chat_models(&listed).into_iter().map(|m| m.id).collect();
        assert_eq!(
            ids,
            [
                "chatgpt-4o-latest",
                "ft:gpt-4.1-mini:acme::abc123",
                "gpt-4.1",
                "gpt-5.5",
                "o3",
                "o3-mini"
            ]
        );
    }
}
