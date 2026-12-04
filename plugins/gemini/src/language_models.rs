//! Gemini's language models for workflows, as the macOS plugin offers them:
//! through Google's OpenAI-compatible chat endpoint, with the workflow's
//! temperature or the plugin's own, and without efforts. The Windows plugin
//! uses the same endpoint.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::Value;
use tw_cloud_llm::chat::Chat;
use tw_cloud_llm::{Error, FetchedModel, Model, Request, Service};
use tw_plugin_protocol::error_kind;

/// Google's Gemini API.
pub const API: &str = "https://generativelanguage.googleapis.com/v1beta";
/// The macOS plugin's timeout for a chat request.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The macOS plugin's output limit; longer texts get the Windows budget.
const MIN_OUTPUT_TOKENS: u32 = 4096;
/// The macOS plugin's limits for the model list: its timeout, the models on
/// a page and the pages it reads at most.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const PAGE_SIZE: u32 = 1_000;
const MAX_PAGES: usize = 100;

/// The macOS plugin's list until Google's own is fetched: Google's aliases
/// that move on to its newest models. The first is the default.
const MODELS: &[Model] = &[
    Model {
        id: "gemini-flash-latest",
        name: "Gemini Flash Latest",
    },
    Model {
        id: "gemini-pro-latest",
        name: "Gemini Pro Latest",
    },
    Model {
        id: "gemini-flash-lite-latest",
        name: "Gemini Flash-Lite Latest",
    },
];

/// Words in the IDs of Gemini models that do not answer with text, as the
/// macOS plugin leaves them out of its list.
const NOT_CHAT: &[&str] = &[
    "embedding",
    "-image",
    "tts",
    "live",
    "audio",
    "robotics",
    "computer-use",
    "deep-research",
    "transcribe",
    "translate",
];

/// Gemini's language models; tests point them at a local stand-in.
#[derive(Clone)]
pub struct GeminiModels {
    api: String,
}

impl Default for GeminiModels {
    fn default() -> Self {
        Self::at(API)
    }
}

impl GeminiModels {
    pub fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }

    /// One page of the model list.
    fn page(&self, api_key: &str, token: Option<&str>) -> Result<Value, Error> {
        let mut url = format!("{}/models?pageSize={PAGE_SIZE}", self.api);
        if let Some(token) = token {
            url.push_str("&pageToken=");
            url.push_str(&query_value(token));
        }
        let answer = tw_cloud_llm::get(&url, &[("x-goog-api-key", api_key)], LIST_TIMEOUT)?;
        let body = successful(answer)?;
        serde_json::from_str(&body).map_err(|_| Error::invalid_response("Gemini"))
    }
}

/// The body of a successful answer. Gemini answers a wrong key with 400 and
/// the reason `API_KEY_INVALID`; that counts as a wrong key, as in the
/// transcription.
fn successful(answer: tw_cloud_llm::Answer) -> Result<String, Error> {
    if answer.status == 400 && answer.body.contains("API_KEY_INVALID") {
        return Err(Error::from_status(401, &answer.body));
    }
    answer.text()
}

impl Service for GeminiModels {
    fn plugin_id(&self) -> &'static str {
        crate::PLUGIN_ID
    }

    fn provider_id(&self) -> &'static str {
        "Gemini"
    }

    fn name(&self) -> &'static str {
        "Gemini"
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

    /// All pages of Google's model list, as the macOS plugin reads them. A
    /// list that does not end fails, so the plugin keeps the one it has.
    fn fetch_models(&self, api_key: &str) -> Option<Result<Vec<FetchedModel>, Error>> {
        let mut listed = Vec::new();
        let mut asked: HashSet<String> = HashSet::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = match self.page(api_key, token.as_deref()) {
                Ok(page) => page,
                Err(error) => return Some(Err(error)),
            };
            listed.extend(page["models"].as_array().into_iter().flatten().cloned());
            token = page["nextPageToken"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned);
            match &token {
                None => return Some(Ok(chat_models(&listed))),
                Some(next) if !asked.insert(next.clone()) => break,
                Some(_) => {}
            }
        }
        Some(Err(Error::new(
            error_kind::SERVER,
            "Gemini's model list did not end.",
        )))
    }

    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        let tokens = tw_cloud_llm::output_token_budget(request.system_prompt, request.user_text)
            .max(MIN_OUTPUT_TOKENS);
        let body = Chat {
            model: request.model,
            system_prompt: request.system_prompt,
            user_text: request.user_text,
            temperature: request.temperature,
            max_tokens: Some(("max_tokens", tokens)),
            ..Chat::default()
        }
        .body();
        let authorization = format!("Bearer {}", request.api_key);
        let answer = tw_cloud_llm::post(
            &format!("{}/openai/chat/completions", self.api),
            &[("Authorization", &authorization)],
            &body,
            request.timeout,
        )?;
        tw_cloud_llm::chat::parse(&successful(answer)?, "Gemini")
    }
}

/// The models of Google's list that write text, as the macOS plugin picks
/// them: Gemini models that take `generateContent`, without the IDs' `models/`
/// prefix, by ID, each once.
fn chat_models(listed: &[Value]) -> Vec<FetchedModel> {
    let mut seen = HashSet::new();
    let mut models: Vec<FetchedModel> = listed
        .iter()
        .filter_map(|model| {
            let name = model["name"].as_str()?;
            let id = name.strip_prefix("models/").unwrap_or(name);
            let generates = model["supportedGenerationMethods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|m| m.eq_ignore_ascii_case("generateContent"));
            let lower = id.to_lowercase();
            let chat = id.starts_with("gemini-")
                && generates
                && !NOT_CHAT.iter().any(|word| lower.contains(word));
            if !chat || !seen.insert(id.to_owned()) {
                return None;
            }
            let shown = model["displayName"]
                .as_str()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or(id);
            Some(FetchedModel::new(id, shown))
        })
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models
}

/// `value` for a URL's query, with everything but the unreserved characters
/// percent-encoded.
fn query_value(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_only_gemini_models_that_write_text() {
        let generate = json!(["generateContent", "countTokens"]);
        let listed = [
            json!({"name": "models/gemini-3-flash", "displayName": "Gemini 3 Flash",
                   "supportedGenerationMethods": generate}),
            json!({"name": "models/gemini-2.5-pro", "displayName": " ",
                   "supportedGenerationMethods": generate}),
            json!({"name": "models/gemini-3-flash", "displayName": "Again",
                   "supportedGenerationMethods": generate}),
            json!({"name": "models/gemini-embedding-001", "supportedGenerationMethods": ["embedContent"]}),
            json!({"name": "models/gemini-2.5-flash-image", "supportedGenerationMethods": generate}),
            json!({"name": "models/gemini-2.5-flash-preview-tts", "supportedGenerationMethods": generate}),
            json!({"name": "models/gemini-3.5-transcribe", "supportedGenerationMethods": generate}),
            json!({"name": "models/gemini-2.5-flash-live", "supportedGenerationMethods": generate}),
            json!({"name": "models/gemini-cheap", "supportedGenerationMethods": ["countTokens"]}),
            json!({"name": "models/gemma-3-27b-it", "supportedGenerationMethods": generate}),
            json!({"name": "models/Gemini-Upper", "supportedGenerationMethods": generate}),
        ];
        let models = chat_models(&listed);
        let shown: Vec<(&str, &str)> = models
            .iter()
            .map(|m| (m.id.as_str(), m.name.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("gemini-2.5-pro", "gemini-2.5-pro"),
                ("gemini-3-flash", "Gemini 3 Flash")
            ]
        );
    }

    #[test]
    fn encodes_a_page_token_for_the_query() {
        assert_eq!(query_value("Ab9-._~"), "Ab9-._~");
        assert_eq!(query_value("a+b/c=="), "a%2Bb%2Fc%3D%3D");
    }
}
