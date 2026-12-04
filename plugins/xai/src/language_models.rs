//! xAI's Grok language models for workflows, as the macOS plugin offers them:
//! through the Responses API, with the system prompt as the first message.
//! As on macOS, a request sets neither a temperature nor an effort.

use std::time::Duration;

use serde_json::json;
use tw_cloud_llm::{Error, FetchedModel, Model, Request, Service};

/// xAI's API.
pub const API: &str = "https://api.x.ai/v1";
/// The macOS plugin's timeout for a request.
const TIMEOUT: Duration = Duration::from_secs(120);
/// The output limit: the Windows budget, at least 4096 tokens as the other
/// plugins send, plus room for the reasoning of the Grok models that think.
const MIN_OUTPUT_TOKENS: u32 = 4096;

/// The macOS plugin's list until xAI's own is fetched.
const MODELS: &[Model] = &[Model {
    id: "grok-4.3",
    name: "Grok 4.3",
}];

/// Words in the IDs of xAI's models that do not write text: the macOS
/// plugin's, and those the Windows plugin adds for its video and audio
/// models.
const NOT_CHAT: &[&str] = &[
    "stt",
    "tts",
    "voice",
    "image",
    "embedding",
    "video",
    "audio",
    "transcribe",
    "imagine",
];

/// xAI's language models; tests point them at a local stand-in.
#[derive(Clone)]
pub struct XaiModels {
    api: String,
}

impl Default for XaiModels {
    fn default() -> Self {
        Self::at(API)
    }
}

impl XaiModels {
    pub fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }
}

impl Service for XaiModels {
    fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    fn provider_id(&self) -> &'static str {
        "xAI / Grok"
    }

    fn name(&self) -> &'static str {
        "xAI / Grok"
    }

    fn models(&self) -> &'static [Model] {
        MODELS
    }

    fn default_model(&self) -> &'static str {
        MODELS[0].id
    }

    /// The macOS plugin sends no temperature, and has no setting for one.
    fn takes_temperature(&self) -> bool {
        false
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
        Some(listed.map(|json| chat_models(&json)))
    }

    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        let budget = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
            .max(MIN_OUTPUT_TOKENS);
        let body = json!({
            "model": request.model,
            "store": false,
            "max_output_tokens": budget + tw_cloud_llm::REASONING_RESERVE_TOKENS,
            "input": [
                {"role": "system", "content": request.system_prompt},
                {"role": "user", "content": request.user_text},
            ],
        });
        tw_cloud_llm::responses::send(
            &format!("{}/responses", self.api),
            request.api_key,
            &body,
            request.timeout,
            "xAI",
        )
    }
}

/// The models of xAI's list that write text, by ID; the macOS plugin names
/// them by ID.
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
    fn lists_only_models_that_write_text() {
        let listed = json!({"data": [
            {"id": "grok-4.3"}, {"id": "grok-stt"}, {"id": "grok-tts-1"},
            {"id": "grok-voice-transcribe-2.0"}, {"id": "grok-imagine-image"},
            {"id": "grok-4-fast-non-reasoning"}, {"id": "v1-embedding"}, {"id": "grok-4.3"},
            {"id": "grok-imagine-video"}, {"id": "grok-audio-1"}, {"id": "grok-imagine"}
        ]});
        let ids: Vec<String> = chat_models(&listed).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["grok-4-fast-non-reasoning", "grok-4.3"]);
    }
}
