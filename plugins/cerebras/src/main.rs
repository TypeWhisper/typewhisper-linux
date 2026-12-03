//! Cerebras' language models as a TypeWhisper plugin process, for workflows.
//!
//! Cerebras serves OpenAI-style chat completions. The models, their efforts
//! and the IDs it retired are the macOS plugin's; the output limit with the
//! room for reasoning is the Windows plugin's.

use std::io;
use std::time::Duration;

use tw_cloud_llm::chat::Chat;
use tw_cloud_llm::{Efforts, Error, FetchedModel, Model, Request, Service};

const PLUGIN_ID: &str = "com.typewhisper.cerebras";
const API: &str = "https://api.cerebras.ai/v1";
/// The macOS plugin's timeout for a chat request.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The macOS plugin's output limit; longer texts get the Windows budget.
const MIN_OUTPUT_TOKENS: u32 = 4096;

/// The macOS plugin's list until Cerebras' own is fetched.
const MODELS: &[Model] = &[Model {
    id: "gpt-oss-120b",
    name: "GPT-OSS 120B",
}];

/// Models Cerebras retired, which the macOS plugin moves to its default.
const RETIRED: &[&str] = &[
    "llama3.1-8b",
    "qwen-3-235b-a22b-instruct-2507",
    "zai-glm-4.7",
];

/// Models whose reasoning counts against the output limit, which the Windows
/// plugin gives room for. Retired ones never reach a request.
const REASONING: &[&str] = &["gpt-oss-120b", "qwen-3.8-27b", "kimi-k2.7-code"];

/// The `reasoning_effort` levels Cerebras documents per model and the level
/// it uses without one, from the macOS plugin.
fn efforts(model: &str) -> Efforts {
    let (ids, service_default): (&'static [&'static str], &'static str) = match model {
        "gpt-oss-120b" => (&["low", "medium", "high"], "medium"),
        "qwen-3.8-27b" => (&["none", "low", "medium", "high"], "high"),
        "kimi-k3" => (&["low", "high", "max"], "max"),
        "kimi-k3.1-pro" => (&["low", "medium", "high", "max"], "max"),
        "zai-glm-5.3-flash" => (&["low", "high", "max"], "max"),
        "gemma-4-31b" => (&["none", "high"], "none"),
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

/// Cerebras' API; tests point it at a local stand-in.
#[derive(Clone)]
struct Cerebras {
    api: String,
}

impl Default for Cerebras {
    fn default() -> Self {
        Self::at(API)
    }
}

impl Cerebras {
    fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }
}

/// The output limit of a request.
fn max_tokens(request: &Request<'_>) -> u32 {
    let tokens = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
        .max(MIN_OUTPUT_TOKENS);
    if REASONING.contains(&request.model) {
        tokens + tw_cloud_llm::REASONING_RESERVE_TOKENS
    } else {
        tokens
    }
}

impl Service for Cerebras {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn provider_id(&self) -> &'static str {
        "Cerebras"
    }

    fn name(&self) -> &'static str {
        "Cerebras"
    }

    fn models(&self) -> &'static [Model] {
        MODELS
    }

    fn default_model(&self) -> &'static str {
        MODELS[0].id
    }

    fn successor(&self, model: &str) -> Option<&'static str> {
        RETIRED.contains(&model).then_some(MODELS[0].id)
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
        Some(listed.map(|json| {
            let mut models: Vec<FetchedModel> = json["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|model| model["id"].as_str())
                .map(|id| FetchedModel {
                    id: id.to_owned(),
                    name: id.to_owned(),
                })
                .collect();
            models.sort_by(|a, b| a.id.cmp(&b.id));
            models
        }))
    }

    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        Chat {
            url: &format!("{}/chat/completions", self.api),
            api_key: request.api_key,
            model: request.model,
            system_prompt: request.system_prompt,
            user_text: request.user_text,
            temperature: request.temperature,
            reasoning_effort: request.effort,
            reasoning_format: None,
            max_tokens: Some(("max_completion_tokens", max_tokens(request))),
            service: "Cerebras",
            timeout: request.timeout,
        }
        .send()
    }
}

fn main() -> io::Result<()> {
    tw_cloud_llm::run(Cerebras::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tw_cloud_llm::testing::{exchange, fake_service};
    use tw_plugin_protocol::{LLM_PROCESS, LlmProvider, PROTOCOL_VERSION, SETTINGS_UPDATE};

    #[test]
    fn sends_a_workflows_text_to_cerebras() {
        let (url, received) = fake_service(vec![
            (
                "200 OK",
                r#"{"choices":[{"message":{"content":"Hallo."},"finish_reason":"stop"}]}"#.into(),
            ),
            (
                "402 Payment Required",
                r#"{"message":"Insufficient credit","type":"payment_required"}"#.into(),
            ),
        ]);
        let replies = exchange(
            Cerebras::at(&format!("{url}/v1")),
            &[
                ("initialize", json!({"protocolVersion": PROTOCOL_VERSION})),
                (
                    SETTINGS_UPDATE,
                    json!({"values": {"selectedLLMModel": "llama3.1-8b"},
                           "secrets": {"api-key": "csk-test"}}),
                ),
                (
                    LLM_PROCESS,
                    json!({"providerId": "Cerebras", "effort": "high",
                           "systemPrompt": "Translate.", "userText": "Hello."}),
                ),
                (
                    LLM_PROCESS,
                    json!({"providerId": "Cerebras", "model": "kimi-k3", "effort": "medium",
                           "systemPrompt": "", "userText": "again"}),
                ),
            ],
        );
        let provider = &LlmProvider::list(&replies[1]["result"])[0];
        assert_eq!(provider.id, "Cerebras");
        assert!(provider.ready);
        // A retired saved model counts as its successor.
        assert_eq!(provider.default_model.as_deref(), Some("gpt-oss-120b"));
        assert_eq!(replies[2]["result"]["text"], "Hallo.");
        let sent = received.recv().unwrap();
        assert!(
            sent.head
                .starts_with("POST /v1/chat/completions HTTP/1.1\r\n")
        );
        assert_eq!(sent.header("authorization"), Some("Bearer csk-test"));
        let json = sent.json();
        assert_eq!(json["model"], "gpt-oss-120b");
        assert_eq!(json["reasoning_effort"], "high");
        assert_eq!(json["max_completion_tokens"], 4096 + 25_000);
        let error = &replies[3]["error"];
        assert_eq!(error["data"]["kind"], "invalidRequest");
        assert_eq!(error["data"]["detail"], "Insufficient credit");
        // Kimi K3 takes no medium; the effort stays out.
        let json = received.recv().unwrap().json();
        assert_eq!(json["model"], "kimi-k3");
        assert!(json.get("reasoning_effort").is_none());
        assert_eq!(json["max_completion_tokens"], 4096);
        assert_eq!(
            exchange(
                Cerebras::default(),
                &[("initialize", json!({"protocolVersion": PROTOCOL_VERSION}))]
            )[0]["result"]["capabilities"],
            json!(["llm", "settings"])
        );
    }

    #[test]
    fn offers_no_retired_model_from_a_fetched_list() {
        let dir = std::env::temp_dir().join(format!("tw-plugin-cerebras-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Fetched before Cerebras retired two of them, sorted by ID.
        let kept = json!({"fetchedAt": 1, "models": [
            {"id": "gpt-oss-120b", "name": "gpt-oss-120b"},
            {"id": "llama3.1-8b", "name": "llama3.1-8b"},
            {"id": "qwen-3.8-27b", "name": "qwen-3.8-27b"},
            {"id": "zai-glm-4.7", "name": "zai-glm-4.7"}
        ]});
        std::fs::write(dir.join("llm-models.json"), kept.to_string()).unwrap();
        let replies = exchange(
            Cerebras::default(),
            &[(
                "initialize",
                json!({"protocolVersion": PROTOCOL_VERSION, "dataDir": dir}),
            )],
        );
        let provider = &LlmProvider::list(&replies[0]["result"])[0];
        let ids: Vec<&str> = provider.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-oss-120b", "qwen-3.8-27b"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn knows_the_efforts_of_the_reasoning_models() {
        assert_eq!(efforts("qwen-3.8-27b").service_default, Some("high"));
        assert_eq!(efforts("gemma-4-31b").ids, ["none", "high"]);
        assert!(efforts("llama-4-scout").ids.is_empty());
        assert_eq!(
            Cerebras::default().successor("zai-glm-4.7"),
            Some("gpt-oss-120b")
        );
        assert_eq!(Cerebras::default().successor("gpt-oss-120b"), None);
    }
}
