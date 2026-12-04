//! Groq's chat models for workflows, as the macOS plugin offers them.

use std::time::Duration;

use tw_cloud_llm::chat::Chat;
use tw_cloud_llm::{Efforts, Error, FetchedModel, Model, Request, Service};

/// Groq's OpenAI-style API.
const API: &str = "https://api.groq.com/openai/v1";
/// The macOS plugin's timeout for a chat request.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The macOS plugin's output limit; longer texts get the Windows budget.
const MIN_OUTPUT_TOKENS: u32 = 4096;

/// Groq's production chat models, the macOS plugin's list until Groq's own
/// is fetched. The first is the default.
const MODELS: &[Model] = &[
    Model {
        id: "openai/gpt-oss-120b",
        name: "GPT-OSS 120B",
    },
    Model {
        id: "openai/gpt-oss-20b",
        name: "GPT-OSS 20B",
    },
];

/// Words in the IDs of Groq's models that do not write text: speech, voices
/// and safety checks, as the macOS and Windows plugins leave them out.
const NOT_CHAT: &[&str] = &[
    "whisper",
    "distil-whisper",
    "tool-use",
    "orpheus",
    "prompt-guard",
    "safeguard",
    "tts",
];

/// The `reasoning_effort` levels Groq documents per model and the level it
/// uses without one, from the macOS plugin. Other models take none.
fn efforts(model: &str) -> Efforts {
    let (ids, service_default): (&'static [&'static str], &'static str) = match model {
        "openai/gpt-oss-120b" | "openai/gpt-oss-20b" => (&["low", "medium", "high"], "medium"),
        // Groq also takes `default`, which behaves like `none`.
        "qwen/qwen3.8-27b" => (&["none", "low", "medium", "high"], "none"),
        "meta-models/muse-spark-open" => (&["low", "medium", "high", "xhigh"], "xhigh"),
        _ => {
            return Efforts {
                ids: &[],
                service_default: None,
            };
        }
    };
    Efforts {
        ids,
        service_default: Some(service_default),
    }
}

/// Groq's chat API; tests point it at a local stand-in.
#[derive(Clone)]
pub struct GroqChat {
    api: String,
}

impl Default for GroqChat {
    fn default() -> Self {
        Self::at(API)
    }
}

impl GroqChat {
    pub fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }
}

impl Service for GroqChat {
    fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    fn provider_id(&self) -> &'static str {
        "Groq"
    }

    fn name(&self) -> &'static str {
        "Groq"
    }

    fn models(&self) -> &'static [Model] {
        MODELS
    }

    fn default_model(&self) -> &'static str {
        MODELS[0].id
    }

    fn efforts(&self, model: &str) -> Efforts {
        efforts(model)
    }

    fn timeout(&self) -> Duration {
        TIMEOUT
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
        let tokens = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
            .max(MIN_OUTPUT_TOKENS);
        Chat {
            url: &format!("{}/chat/completions", self.api),
            api_key: request.api_key,
            model: request.model,
            system_prompt: request.system_prompt,
            user_text: request.user_text,
            temperature: request.temperature,
            reasoning_effort: request.effort,
            reasoning_format: hides_reasoning(request.model).then_some("hidden"),
            max_tokens: Some(("max_tokens", tokens)),
            service: "Groq",
            timeout: request.timeout,
        }
        .send()
    }
}

/// Groq documents `raw`, the reasoning as a `<think>` block in the answer,
/// as Qwen's default `reasoning_format`; the Windows plugin asks for
/// `hidden` instead.
fn hides_reasoning(model: &str) -> bool {
    model.to_lowercase().starts_with("qwen")
}

/// The chat models of Groq's model list, by ID; Groq names them by ID.
fn chat_models(json: &serde_json::Value) -> Vec<FetchedModel> {
    let mut models: Vec<FetchedModel> = json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["id"].as_str())
        .filter(|id| {
            let id = id.to_lowercase();
            !NOT_CHAT.iter().any(|word| id.contains(word))
        })
        .map(|id| FetchedModel {
            id: id.to_owned(),
            name: id.to_owned(),
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_only_chat_models() {
        let listed = json!({"data": [
            {"id": "whisper-large-v3"}, {"id": "openai/gpt-oss-20b"},
            {"id": "llama-3.1-8b-instant"}, {"id": "playai-tts"},
            {"id": "meta-llama/llama-prompt-guard-2-86m"}, {"id": "openai/gpt-oss-safeguard-20b"},
            {"id": "canopylabs/orpheus-v1-english"}, {"id": "distil-whisper-large-v3-en"}
        ]});
        let ids: Vec<String> = chat_models(&listed).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["llama-3.1-8b-instant", "openai/gpt-oss-20b"]);
    }

    #[test]
    fn knows_the_efforts_of_the_reasoning_models() {
        assert_eq!(
            efforts("openai/gpt-oss-20b").service_default,
            Some("medium")
        );
        assert_eq!(efforts("qwen/qwen3.8-27b").ids[0], "none");
        assert!(efforts("llama-3.1-8b-instant").ids.is_empty());
    }
}
