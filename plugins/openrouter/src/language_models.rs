//! The language models OpenRouter passes on, for workflows, as the macOS
//! plugin offers them: the text models of OpenRouter's list, each with the
//! reasoning efforts the list names for it, and the workflow's temperature or
//! the plugin's own. A model that reasons gets the Windows plugins' reserve
//! on top of the text's budget, within the limits the list names for it.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tw_cloud_llm::{Error, FetchedModel, Model, Request, Service};

/// OpenRouter's API.
pub const API: &str = "https://openrouter.ai/api/v1";
/// The Windows plugin's timeout for a chat request. The macOS plugin's 30
/// seconds cut off reasoning models at a high effort on long texts.
const TIMEOUT: Duration = Duration::from_secs(120);
/// The macOS plugin's output limit; longer texts get the Windows budget.
const MIN_OUTPUT_TOKENS: u32 = 4096;

/// The macOS plugin's list until OpenRouter's own is fetched. The first is
/// the default.
const MODELS: &[Model] = &[
    Model {
        id: "openai/gpt-4o",
        name: "OpenAI: GPT-4o",
    },
    Model {
        id: "anthropic/claude-sonnet-4",
        name: "Anthropic: Claude Sonnet 4",
    },
    Model {
        id: "google/gemini-2.5-flash-preview",
        name: "Google: Gemini 2.5 Flash",
    },
    Model {
        id: "meta-llama/llama-3.3-70b-instruct",
        name: "Meta: Llama 3.3 70B",
    },
];

/// The efforts the macOS plugin knows, lowest first, which are also all
/// those OpenRouter takes. Others in the list are left out rather than shown
/// as raw IDs.
const EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Words in the IDs of models without a modality that do not write text, as
/// the macOS plugin leaves them out.
const NOT_TEXT: &[&str] = &[
    "embed",
    "tts",
    "audio",
    "image-gen",
    "dall-e",
    "stable-diffusion",
    "midjourney",
    "whisper",
    "moderation",
];

/// OpenRouter's language models; tests point them at a local stand-in.
#[derive(Clone)]
pub struct OpenRouterModels {
    api: String,
}

impl Default for OpenRouterModels {
    fn default() -> Self {
        Self::at(API)
    }
}

impl OpenRouterModels {
    pub fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }
}

impl Service for OpenRouterModels {
    fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    fn provider_id(&self) -> &'static str {
        "OpenRouter"
    }

    fn name(&self) -> &'static str {
        "OpenRouter"
    }

    fn models(&self) -> &'static [Model] {
        MODELS
    }

    fn default_model(&self) -> &'static str {
        MODELS[0].id
    }

    fn timeout(&self) -> Duration {
        TIMEOUT
    }

    fn fetch_models(&self, api_key: &str) -> Option<Result<Vec<FetchedModel>, Error>> {
        let authorization = format!("Bearer {api_key}");
        let listed = tw_cloud_llm::get_json(
            &format!("{}/models", self.api),
            &[("Authorization", &authorization)],
            Duration::from_secs(15),
        );
        Some(listed.map(|json| text_models(&json)))
    }

    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        let tokens = max_tokens(request);
        let mut body = Map::new();
        body.insert("model".into(), json!(request.model));
        body.insert(
            "messages".into(),
            json!([
                {"role": "system", "content": request.system_prompt},
                {"role": "user", "content": request.user_text},
            ]),
        );
        body.insert("max_tokens".into(), json!(tokens));
        if let Some(temperature) = request.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        // OpenRouter's own reasoning object, which it translates for each
        // provider.
        if let Some(effort) = request.effort {
            body.insert("reasoning".into(), json!({"effort": effort}));
        }
        let authorization = format!("Bearer {}", request.api_key);
        let answer = tw_cloud_llm::post_json(
            &format!("{}/chat/completions", self.api),
            &[("Authorization", &authorization)],
            &Value::Object(body),
            request.timeout,
        )?;
        tw_cloud_llm::chat::parse(&answer, "OpenRouter")
    }
}

/// The `max_tokens` of a request, which OpenRouter's Chat Completions share
/// between the reasoning and the text: the text's budget, plus the Windows
/// plugins' reserve when the model reasons or the request names an effort,
/// at most what the list says the model writes and its context leaves after
/// the prompt.
fn max_tokens(request: &Request<'_>) -> u32 {
    let budget = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
        .max(MIN_OUTPUT_TOKENS);
    let listed = request.listed;
    let wanted = if request.effort.is_some() || listed.is_some_and(|m| m.reasons) {
        budget + tw_cloud_llm::REASONING_RESERVE_TOKENS
    } else {
        budget
    };
    let Some(listed) = listed else {
        return wanted;
    };
    let prompt = tw_cloud_llm::estimated_input_tokens(request.system_prompt, request.user_text);
    let room = listed.context_tokens.map(|c| c.saturating_sub(prompt));
    [listed.max_output_tokens, room]
        .into_iter()
        .flatten()
        .filter(|limit| *limit > 0)
        .fold(wanted, u32::min)
}

/// A token count of OpenRouter's list.
fn tokens(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// The models of OpenRouter's list that write text, with their efforts, by
/// name without case, as the macOS plugin lists them. A model reasons when
/// it has a reasoning entry or takes the `reasoning` parameter; its limits
/// are those of the provider OpenRouter names first.
fn text_models(json: &Value) -> Vec<FetchedModel> {
    let mut models: Vec<FetchedModel> = json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| writes_text(model))
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            let name = model["name"].as_str().unwrap_or(id);
            Some(FetchedModel {
                efforts: efforts(&model["reasoning"]),
                default_effort: model["reasoning"]["default_effort"]
                    .as_str()
                    .map(str::to_owned),
                reasons: model["reasoning"].is_object()
                    || model["supported_parameters"]
                        .as_array()
                        .is_some_and(|p| p.iter().any(|p| p == "reasoning")),
                max_output_tokens: tokens(&model["top_provider"]["max_completion_tokens"]),
                context_tokens: tokens(&model["top_provider"]["context_length"])
                    .or_else(|| tokens(&model["context_length"])),
                ..FetchedModel::new(id, name)
            })
        })
        .collect();
    models.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// The efforts a model's reasoning entry offers, lowest first, as OpenRouter
/// documents `supported_efforts`: without it, none; `null`, all of them; else
/// those it lists. A model that must reason does not take `none`.
fn efforts(reasoning: &Value) -> Vec<String> {
    let listed: Vec<&str> = match reasoning.get("supported_efforts") {
        None => return Vec::new(),
        Some(Value::Null) => EFFORTS.to_vec(),
        Some(listed) => listed
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect(),
    };
    let mandatory = reasoning["mandatory"].as_bool() == Some(true);
    EFFORTS
        .iter()
        .filter(|effort| listed.contains(effort))
        .filter(|effort| !(mandatory && **effort == "none"))
        .map(|effort| (*effort).to_owned())
        .collect()
}

/// A model that answers with text: its modality says so, or without one, its
/// ID names nothing else.
fn writes_text(model: &Value) -> bool {
    let modality = model["architecture"]["modality"].as_str().unwrap_or("");
    if !modality.is_empty() {
        return modality.ends_with("->text");
    }
    let id = model["id"].as_str().unwrap_or("").to_lowercase();
    !NOT_TEXT.iter().any(|word| id.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_text_models_with_their_efforts() {
        let listed = json!({"data": [
            {"id": "openai/gpt-5.5", "name": "OpenAI: GPT-5.5",
             "architecture": {"modality": "text+image->text"},
             "context_length": 1_050_000,
             "top_provider": {"context_length": 400_000, "max_completion_tokens": 128_000},
             "reasoning": {"supported_efforts": ["high", "low", "turbo", "none", "xhigh"], "default_effort": "medium"}},
            {"id": "anthropic/claude-sonnet-4", "name": "anthropic: Claude Sonnet 4",
             "architecture": {"modality": "text->text"}, "context_length": 200_000,
             "supported_parameters": ["max_tokens", "reasoning"]},
            {"id": "openai/gpt-image-1", "name": "OpenAI: GPT Image", "architecture": {"modality": "text->image"}},
            {"id": "someone/whisper-large", "name": "Whisper"},
            {"id": "someone/plain", "name": "Plain", "supported_parameters": ["max_tokens"],
             "top_provider": {"max_completion_tokens": null}}
        ]});
        let models = text_models(&listed);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "anthropic/claude-sonnet-4",
                "openai/gpt-5.5",
                "someone/plain"
            ]
        );
        assert!(models[0].efforts.is_empty());
        assert_eq!(models[1].efforts, ["none", "low", "high", "xhigh"]);
        assert_eq!(models[1].default_effort.as_deref(), Some("medium"));
        // Whether each reasons, and the limits of the first provider, else
        // those of the model.
        let limits: Vec<_> = models
            .iter()
            .map(|m| (m.reasons, m.max_output_tokens, m.context_tokens))
            .collect();
        assert_eq!(
            limits,
            [
                (true, None, Some(200_000)),
                (true, Some(128_000), Some(400_000)),
                (false, None, None)
            ]
        );
    }

    #[test]
    fn tells_efforts_left_out_from_all_efforts() {
        let offered = |reasoning: Value| efforts(&reasoning);
        // No reasoning entry, or one without `supported_efforts`: none.
        assert!(offered(Value::Null).is_empty());
        assert!(offered(json!({"mandatory": true})).is_empty());
        // `null`: every effort OpenRouter takes.
        assert_eq!(
            offered(json!({"supported_efforts": null})),
            ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        // A model that must reason does not take `none`.
        assert_eq!(
            offered(json!({"supported_efforts": null, "mandatory": true})),
            ["minimal", "low", "medium", "high", "xhigh", "max"]
        );
        // An empty list: none; a list: those it names, lowest first.
        assert!(offered(json!({"supported_efforts": []})).is_empty());
        assert_eq!(
            offered(json!({"supported_efforts": ["high", "medium", "low", "minimal"]})),
            ["minimal", "low", "medium", "high"]
        );
    }

    fn request<'a>(
        listed: Option<&'a FetchedModel>,
        effort: Option<&'a str>,
        user_text: &'a str,
        settings: &'a tw_cloud_llm::Values,
    ) -> Request<'a> {
        Request {
            api_key: "sk-or-test",
            model: "some/model",
            system_prompt: "Fix it.",
            user_text,
            temperature: None,
            effort,
            timeout: TIMEOUT,
            settings,
            listed,
        }
    }

    #[test]
    fn leaves_room_for_the_reasoning() {
        let settings = tw_cloud_llm::Values::new();
        let tokens = |listed: Option<&FetchedModel>, effort: Option<&str>, text: &str| {
            max_tokens(&request(listed, effort, text, &settings))
        };
        let plain = FetchedModel::new("some/plain", "Plain");
        let thinker = FetchedModel {
            reasons: true,
            ..FetchedModel::new("some/thinker", "Thinker")
        };
        // The text's budget, and the reserve with an effort or for a model
        // that reasons.
        assert_eq!(tokens(None, None, "hallo"), 4096);
        assert_eq!(tokens(Some(&plain), None, "hallo"), 4096);
        assert_eq!(tokens(None, Some("high"), "hallo"), 4096 + 25_000);
        assert_eq!(tokens(Some(&plain), Some("low"), "hallo"), 4096 + 25_000);
        assert_eq!(tokens(Some(&thinker), None, "hallo"), 4096 + 25_000);
        // At most what the model writes.
        let short = FetchedModel {
            max_output_tokens: Some(16_384),
            ..thinker.clone()
        };
        assert_eq!(tokens(Some(&short), Some("high"), "hallo"), 16_384);
        // At most what the context leaves after the prompt: 8,000 characters
        // and the system prompt's 7 are 2,002 tokens.
        let long = "a".repeat(8000);
        let small = FetchedModel {
            max_output_tokens: Some(32_768),
            context_tokens: Some(20_000),
            ..thinker.clone()
        };
        assert_eq!(tokens(Some(&small), None, &long), 20_000 - 2002);
        // A prompt longer than the context leaves the service to say so.
        let tiny = FetchedModel {
            context_tokens: Some(1000),
            ..thinker
        };
        assert_eq!(tokens(Some(&tiny), None, &long), 4096 + 25_000);
    }
}
