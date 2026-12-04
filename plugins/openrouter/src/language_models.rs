//! The language models OpenRouter passes on, for workflows, as the macOS
//! plugin offers them: the text models of OpenRouter's list, each with the
//! reasoning efforts the list names for it, and the workflow's temperature or
//! the plugin's own.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tw_cloud_llm::{Error, FetchedModel, Model, Request, Service};

/// OpenRouter's API.
pub const API: &str = "https://openrouter.ai/api/v1";
/// The macOS plugin's timeout for a chat request.
const TIMEOUT: Duration = Duration::from_secs(30);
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

/// The efforts the macOS plugin knows, lowest first. Others in the list are
/// left out rather than shown as raw IDs.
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
        let tokens = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
            .max(MIN_OUTPUT_TOKENS);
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

/// The models of OpenRouter's list that write text, with their efforts, by
/// name without case, as the macOS plugin lists them.
fn text_models(json: &Value) -> Vec<FetchedModel> {
    let mut models: Vec<FetchedModel> = json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| writes_text(model))
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            let name = model["name"].as_str().unwrap_or(id);
            let listed: Vec<&str> = model["reasoning"]["supported_efforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            Some(FetchedModel {
                efforts: EFFORTS
                    .iter()
                    .filter(|effort| listed.contains(effort))
                    .map(|effort| (*effort).to_owned())
                    .collect(),
                default_effort: model["reasoning"]["default_effort"]
                    .as_str()
                    .map(str::to_owned),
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
             "reasoning": {"supported_efforts": ["high", "low", "turbo", "none", "xhigh"], "default_effort": "medium"}},
            {"id": "anthropic/claude-sonnet-4", "name": "anthropic: Claude Sonnet 4",
             "architecture": {"modality": "text->text"}},
            {"id": "openai/gpt-image-1", "name": "OpenAI: GPT Image", "architecture": {"modality": "text->image"}},
            {"id": "someone/whisper-large", "name": "Whisper"},
            {"id": "someone/plain", "name": "Plain"}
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
    }
}
