//! Anthropic's Claude models as a TypeWhisper plugin process, for workflows.
//!
//! A port of the macOS plugin's requests: the Messages API with the
//! workflow's system prompt on top, the effort as `output_config.effort` with
//! adaptive thinking where the model needs it, the prompt cache on the system
//! prompt and the server-side fallback when Claude declines. Its settings are
//! the macOS plugin's, from `settings.update`.

use std::io;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tw_cloud_llm::{Answer, Efforts, Error, FetchedModel, Model, Request, Service, Values};
use tw_plugin_protocol::error_kind;

const PLUGIN_ID: &str = "com.typewhisper.claude";
const API: &str = "https://api.anthropic.com/v1";
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// The macOS plugin's settings.
const REASONING_EFFORT: &str = "reasoningEffort";
const PROMPT_CACHE: &str = "promptCacheTTL";
const REFUSAL_FALLBACK: &str = "refusalFallback";
/// Room for thinking and the reply; only generated tokens are billed.
const MAX_OUTPUT_TOKENS: u32 = 16_000;
/// Claude 3 models write at most this many.
const CLAUDE_3_OUTPUT_TOKENS: u32 = 4_096;
/// The longest a request may take, at the effort `max`.
const LONGEST: Duration = Duration::from_secs(300);
/// Bounds the pages of the model list, as on macOS.
const MAX_MODEL_PAGES: usize = 20;

/// The macOS plugin's list until Anthropic's own is fetched. The first is
/// the default.
const MODELS: &[Model] = &[
    Model {
        id: "claude-opus-4-8",
        name: "Claude Opus 4.8",
    },
    Model {
        id: "claude-sonnet-5",
        name: "Claude Sonnet 5",
    },
    Model {
        id: "claude-opus-4-7",
        name: "Claude Opus 4.7",
    },
    Model {
        id: "claude-sonnet-4-6",
        name: "Claude Sonnet 4.6",
    },
    Model {
        id: "claude-haiku-4-5",
        name: "Claude Haiku 4.5",
    },
];

const LADDER: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// Models that may answer through a fallback model when a safety classifier
/// declines, with this beta header.
const REFUSAL_FALLBACK_MODELS: &[&str] = &[
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
    "claude-fable-5-1",
];
const REFUSAL_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// What a model takes, from the macOS plugin's table by ID prefix; the first
/// row that matches wins, so longer prefixes come first.
struct Capabilities {
    efforts: &'static [&'static str],
    adaptive_thinking: bool,
    default_effort: Option<&'static str>,
}

fn capabilities(model: &str) -> Capabilities {
    let id = model.to_lowercase();
    let rows: &[(&[&str], &'static [&'static str], bool, &'static str)] = &[
        (
            &["claude-opus-5-5", "claude-haiku-5-5"],
            LADDER,
            true,
            "medium",
        ),
        (
            &[
                "claude-fable-",
                "claude-mythos-5",
                "claude-opus-5",
                "claude-sonnet-5",
                "claude-opus-4-8",
                "claude-opus-4-7",
            ],
            LADDER,
            true,
            "high",
        ),
        (
            &[
                "claude-opus-4-6",
                "claude-sonnet-4-6",
                "claude-mythos-preview",
            ],
            &["low", "medium", "high", "max"],
            true,
            "high",
        ),
        // An effort, but `thinking.type.adaptive` is refused here.
        (
            &["claude-opus-4-5"],
            &["low", "medium", "high"],
            false,
            "high",
        ),
    ];
    rows.iter()
        .find(|(prefixes, ..)| prefixes.iter().any(|p| id.starts_with(p)))
        .map_or(
            Capabilities {
                efforts: &[],
                adaptive_thinking: false,
                default_effort: None,
            },
            |&(_, efforts, adaptive_thinking, default)| Capabilities {
                efforts,
                adaptive_thinking,
                default_effort: Some(default),
            },
        )
}

/// Newer models refuse sampling parameters such as `temperature`.
fn takes_temperature(model: &str) -> bool {
    let id = model.to_lowercase();
    [
        "claude-3-",
        "claude-haiku-4-5",
        "claude-sonnet-4-6",
        "claude-opus-4-6",
    ]
    .iter()
    .any(|p| id.starts_with(p))
}

/// The Messages API; tests point it at a local stand-in.
#[derive(Clone)]
struct Claude {
    api: String,
}

impl Default for Claude {
    fn default() -> Self {
        Self::at(API)
    }
}

impl Claude {
    fn at(api: &str) -> Self {
        Self {
            api: api.trim_end_matches('/').to_owned(),
        }
    }
}

/// The `cache_control` of the prompt cache setting; five minutes unless the
/// settings say `off` or `1h`.
fn cache_control(settings: &Values) -> Option<Value> {
    match settings.get(PROMPT_CACHE).and_then(Value::as_str) {
        Some("off") => None,
        Some("1h") => Some(json!({"type": "ephemeral", "ttl": "1h"})),
        _ => Some(json!({"type": "ephemeral"})),
    }
}

/// The request body, as the macOS plugin builds it.
fn body(request: &Request<'_>) -> Value {
    let capabilities = capabilities(request.model);
    let adaptive_thinking = request.effort.is_some() && capabilities.adaptive_thinking;
    let max_tokens = if request.model.to_lowercase().starts_with("claude-3-") {
        CLAUDE_3_OUTPUT_TOKENS
    } else {
        MAX_OUTPUT_TOKENS
    };
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("max_tokens".into(), json!(max_tokens));
    // The cache breakpoint closes the workflow's system prompt; the dictated
    // text after it differs every time.
    let system = match cache_control(request.settings) {
        Some(control) if !request.system_prompt.trim().is_empty() => {
            json!([{"type": "text", "text": request.system_prompt, "cache_control": control}])
        }
        _ => json!(request.system_prompt),
    };
    body.insert("system".into(), system);
    body.insert(
        "messages".into(),
        json!([{"role": "user", "content": request.user_text}]),
    );
    if let Some(effort) = request.effort {
        body.insert("output_config".into(), json!({"effort": effort}));
        if adaptive_thinking {
            body.insert("thinking".into(), json!({"type": "adaptive"}));
        }
    }
    if let Some(temperature) = request.temperature
        && !adaptive_thinking
        && takes_temperature(request.model)
    {
        body.insert("temperature".into(), json!(temperature));
    }
    if refusal_fallback(request) {
        body.insert("fallbacks".into(), json!("default"));
    }
    Value::Object(body)
}

fn refusal_fallback(request: &Request<'_>) -> bool {
    let enabled = request
        .settings
        .get(REFUSAL_FALLBACK)
        .and_then(Value::as_bool)
        .unwrap_or(true);
    enabled && REFUSAL_FALLBACK_MODELS.contains(&request.model.to_lowercase().as_str())
}

/// What the macOS and Windows plugins say about a key without a workspace.
const KEY_WITHOUT_WORKSPACE: &str = "This API key isn't assigned to a workspace. In the Claude \
     Console, create a key in a workspace such as Default.";

/// The text of a successful answer, or why it failed. The Claude Console
/// also makes keys for a whole organization, which belong to no workspace;
/// Anthropic refuses them unless a request names one, which the plugin
/// does not, so it tells how to make a key that works.
fn checked(answer: Answer) -> Result<String, Error> {
    if answer.status == 400 && names_no_workspace(&answer.body) {
        let mut error = Error::new(error_kind::KEY_WITHOUT_WORKSPACE, KEY_WITHOUT_WORKSPACE);
        error.detail = Some(tw_cloud_llm::error_detail(&answer.body));
        return Err(error);
    }
    answer.text()
}

/// Whether Anthropic's error answer says that the key names no workspace.
fn names_no_workspace(body: &str) -> bool {
    let Ok(json) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let error = &json["error"];
    let message = error["message"].as_str().unwrap_or_default().to_lowercase();
    error["type"] == "invalid_request_error"
        && (message.contains("anthropic-workspace-id")
            || message.contains("not scoped to a workspace"))
}

/// The reply's text, or why it must not be inserted.
fn reply_text(answer: &str, model: &str) -> Result<String, Error> {
    let json: Value =
        serde_json::from_str(answer).map_err(|_| Error::invalid_response("Claude"))?;
    let text: String = json["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    let text = text.trim();
    match json["stop_reason"].as_str() {
        // Never partial text from a declined reply.
        Some("refusal") => {
            let explanation = json["stop_details"]["explanation"]
                .as_str()
                .unwrap_or("Anthropic's safety checks stopped the reply.");
            let mut error = Error::new(
                error_kind::INVALID_REQUEST,
                format!(
                    "Claude declined this request: {explanation} Rephrase the text or try another model."
                ),
            );
            error.detail = Some(explanation.to_owned());
            return Err(error);
        }
        Some("max_tokens") => return Err(Error::truncated("Claude")),
        Some("model_context_window_exceeded") => {
            let mut error = Error::new(
                error_kind::INVALID_REQUEST,
                format!("The text is too long for {model}'s context window."),
            );
            error.detail = Some(error.message.clone());
            return Err(error);
        }
        _ => {}
    }
    if text.is_empty() {
        return Err(Error::empty("Claude"));
    }
    Ok(text.to_owned())
}

impl Service for Claude {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn provider_id(&self) -> &'static str {
        "Claude"
    }

    fn name(&self) -> &'static str {
        "Claude"
    }

    fn models(&self) -> &'static [Model] {
        MODELS
    }

    fn default_model(&self) -> &'static str {
        MODELS[0].id
    }

    fn efforts(&self, model: &str) -> Efforts {
        let capabilities = capabilities(model);
        Efforts {
            ids: capabilities.efforts,
            service_default: capabilities.default_effort,
        }
    }

    /// The macOS plugin keeps one effort for all models.
    fn saved_effort<'a>(&self, settings: &'a Values, _model: &str) -> Option<&'a str> {
        settings.get(REASONING_EFFORT)?.as_str()
    }

    /// Anthropic takes 0 to 1.
    fn max_temperature(&self) -> f64 {
        1.0
    }

    fn timeout(&self) -> Duration {
        LONGEST
    }

    /// A request waits for the whole reply, so the time covers the thinking
    /// of its effort, or of the model's default effort.
    fn request_timeout(&self, model: &str, effort: Option<&str>) -> Duration {
        let seconds = match effort.or(capabilities(model).default_effort) {
            Some("high") => 120,
            Some("xhigh") => 180,
            Some("max") => 300,
            _ => 60,
        };
        Duration::from_secs(seconds)
    }

    fn fetch_models(&self, api_key: &str) -> Option<Result<Vec<FetchedModel>, Error>> {
        let mut listed: Vec<(String, FetchedModel)> = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_MODEL_PAGES {
            let mut url = format!("{}/models?limit=1000", self.api);
            if let Some(after) = &after {
                url.push_str("&after_id=");
                url.push_str(after);
            }
            let page = tw_cloud_llm::get(
                &url,
                &[
                    ("x-api-key", api_key),
                    ("anthropic-version", ANTHROPIC_VERSION),
                ],
                Duration::from_secs(15),
            )
            .and_then(checked)
            .and_then(|text| {
                serde_json::from_str::<Value>(&text).map_err(|_| Error::invalid_response("Claude"))
            });
            let page = match page {
                Ok(page) => page,
                Err(error) => return Some(Err(error)),
            };
            for model in page["data"].as_array().into_iter().flatten() {
                let Some(id) = model["id"].as_str().filter(|id| !id.is_empty()) else {
                    continue;
                };
                let name = model["display_name"].as_str().unwrap_or(id);
                let created = model["created_at"].as_str().unwrap_or_default();
                listed.push((
                    created.to_owned(),
                    FetchedModel {
                        id: id.to_owned(),
                        name: name.to_owned(),
                    },
                ));
            }
            match page["last_id"].as_str() {
                Some(last) if page["has_more"] == true => after = Some(last.to_owned()),
                _ => break,
            }
        }
        // Newest first, as on macOS; the times are all in the same format.
        listed.sort_by(|a, b| b.0.cmp(&a.0));
        Some(Ok(listed.into_iter().map(|(_, model)| model).collect()))
    }

    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        let mut headers = vec![
            ("x-api-key", request.api_key),
            ("anthropic-version", ANTHROPIC_VERSION),
        ];
        if refusal_fallback(request) {
            headers.push(("anthropic-beta", REFUSAL_FALLBACK_BETA));
        }
        let answer = checked(tw_cloud_llm::post(
            &format!("{}/messages", self.api),
            &headers,
            &body(request),
            request.timeout,
        )?)?;
        reply_text(&answer, request.model)
    }
}

fn main() -> io::Result<()> {
    tw_cloud_llm::run(Claude::default())
}

#[cfg(test)]
mod tests;
