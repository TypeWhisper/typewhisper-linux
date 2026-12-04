//! OpenAI-style chat completions, as Groq, Cerebras and many other services
//! offer them: a port of the macOS SDK's `PluginOpenAIChatHelper`.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tw_plugin_protocol::error_kind;

use crate::{Error, http};

/// One request to `…/chat/completions`.
#[derive(Clone, Default)]
pub struct Chat<'a> {
    pub url: &'a str,
    pub api_key: &'a str,
    pub model: &'a str,
    pub system_prompt: &'a str,
    pub user_text: &'a str,
    /// `None` leaves the service's own.
    pub temperature: Option<f64>,
    /// Sent as `reasoning_effort`.
    pub reasoning_effort: Option<&'a str>,
    /// Sent as `reasoning_format`, which Groq takes for some models.
    pub reasoning_format: Option<&'a str>,
    /// The output limit, under the parameter the service takes.
    pub max_tokens: Option<(&'a str, u32)>,
    /// The service's name, for the English messages.
    pub service: &'a str,
    pub timeout: Duration,
}

/// Keeps the API key out of logs and panic messages.
impl std::fmt::Debug for Chat<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chat")
            .field("url", &self.url)
            .field("api_key", &"…")
            .field("model", &self.model)
            .field("system_prompt", &self.system_prompt)
            .field("user_text", &self.user_text)
            .field("temperature", &self.temperature)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("reasoning_format", &self.reasoning_format)
            .field("max_tokens", &self.max_tokens)
            .field("service", &self.service)
            .field("timeout", &self.timeout)
            .finish()
    }
}

impl Chat<'_> {
    /// The JSON body, as the macOS helper builds it.
    pub fn body(&self) -> Value {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.model));
        body.insert(
            "messages".into(),
            json!([
                {"role": "system", "content": self.system_prompt},
                {"role": "user", "content": self.user_text},
            ]),
        );
        if let Some(temperature) = self.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        if let Some((parameter, tokens)) = self.max_tokens {
            body.insert(parameter.into(), json!(tokens));
        }
        if let Some(effort) = self.reasoning_effort.filter(|e| !e.is_empty()) {
            body.insert("reasoning_effort".into(), json!(effort));
        }
        if let Some(format) = self.reasoning_format.filter(|f| !f.is_empty()) {
            body.insert("reasoning_format".into(), json!(format));
        }
        Value::Object(body)
    }

    /// Sends the request and returns the model's text.
    pub fn send(&self) -> Result<String, Error> {
        let authorization = format!("Bearer {}", self.api_key);
        let answer = http::post_json(
            self.url,
            &[("Authorization", &authorization)],
            &self.body(),
            self.timeout,
        )?;
        parse(&answer, self.service)
    }
}

/// The text of a chat completion. A reply cut off at its token limit fails,
/// so that the app inserts the dictation instead of a partial text; so does
/// one that ran into an error, which OpenRouter reports in an answer with
/// status 200, at the top level or on the choice next to partial text.
pub fn parse(body: &str, service: &str) -> Result<String, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| Error::invalid_response(service))?;
    let choice = &json["choices"][0];
    if let Some(error) = [&json["error"], &choice["error"]]
        .into_iter()
        .find(|e| !e.is_null())
    {
        return Err(reported_error(error));
    }
    if !choice["message"].is_object() {
        return Err(Error::invalid_response(service));
    }
    if choice["finish_reason"] == "length" {
        return Err(Error::truncated(service));
    }
    if choice["finish_reason"] == "error" {
        return Err(Error::new(
            error_kind::SERVER,
            format!("{service} stopped the response with an error."),
        ));
    }
    let text = message_text(&choice["message"]);
    let text = text.trim();
    if text.is_empty() {
        return Err(Error::empty(service));
    }
    Ok(text.to_owned())
}

/// The error for an `error` object in a successful answer: its `code`, an
/// HTTP status as OpenRouter gives it, classifies it as an error answer would
/// be, and a code that is none counts as the provider's failure.
fn reported_error(error: &Value) -> Error {
    let status = error["code"]
        .as_u64()
        .and_then(|code| u16::try_from(code).ok())
        .filter(|code| (400..600).contains(code))
        .unwrap_or(502);
    Error::from_status(status, &json!({ "error": error }).to_string())
}

/// The visible answer of a chat `message`: `content` as a string, or its
/// typed text parts. Reasoning, in `reasoning` or in parts of another type,
/// never becomes the answer.
pub fn message_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str().or_else(|| part["content"].as_str()))
            .collect(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat() -> Chat<'static> {
        Chat {
            url: "https://api.example.com/v1/chat/completions",
            api_key: "key",
            model: "llama",
            system_prompt: "Fix it.",
            user_text: "hello",
            service: "Example",
            ..Chat::default()
        }
    }

    #[test]
    fn sends_only_the_controls_it_has() {
        let plain = chat().body();
        assert_eq!(
            plain,
            json!({"model": "llama", "messages": [
                {"role": "system", "content": "Fix it."},
                {"role": "user", "content": "hello"}
            ]})
        );
        let all = Chat {
            temperature: Some(0.3),
            reasoning_effort: Some("high"),
            reasoning_format: Some("hidden"),
            max_tokens: Some(("max_completion_tokens", 4096)),
            ..chat()
        }
        .body();
        assert_eq!(all["temperature"], 0.3);
        assert_eq!(all["reasoning_effort"], "high");
        assert_eq!(all["reasoning_format"], "hidden");
        assert_eq!(all["max_completion_tokens"], 4096);
        assert!(all.get("max_tokens").is_none());
        let empty_effort = Chat {
            reasoning_effort: Some(""),
            ..chat()
        };
        assert!(empty_effort.body().get("reasoning_effort").is_none());
    }

    #[test]
    fn keeps_the_api_key_out_of_debug_output() {
        let chat = Chat {
            api_key: "gsk_secret",
            ..chat()
        };
        let printed = format!("{chat:?}");
        assert!(!printed.contains("gsk_secret"), "{printed}");
        assert!(printed.contains("llama"), "{printed}");
    }

    #[test]
    fn reads_the_answer_and_refuses_cut_off_or_empty_ones() {
        let answer = |message: Value, reason: &str| {
            json!({"choices": [{"message": message, "finish_reason": reason}]}).to_string()
        };
        assert_eq!(
            parse(&answer(json!({"content": " Hello. "}), "stop"), "Groq").unwrap(),
            "Hello."
        );
        let parts = json!({"content": [
            {"type": "reasoning", "text": "thinking"},
            {"type": "text", "text": "Hel"}, {"type": "text", "content": "lo"}
        ]});
        assert_eq!(parse(&answer(parts, "stop"), "Groq").unwrap(), "Hello");
        let cut = parse(&answer(json!({"content": "Hel"}), "length"), "Groq").unwrap_err();
        assert_eq!(cut.kind, error_kind::OUTPUT_TRUNCATED);
        assert_eq!(cut.message, "Groq stopped the response at its token limit.");
        // A reasoning model whose visible answer is empty.
        let empty = json!({"content": null, "reasoning": "…"});
        assert_eq!(
            parse(&answer(empty, "stop"), "Groq").unwrap_err().kind,
            error_kind::EMPTY_RESPONSE
        );
        // An error during generation, next to partial text or in its place.
        let failed = json!({"choices": [{"message": {"content": "Hal"}, "finish_reason": "error",
                                         "error": {"code": 502, "message": "Provider disconnected"}}]});
        let error = parse(&failed.to_string(), "OpenRouter").unwrap_err();
        assert_eq!(error.kind, error_kind::SERVER);
        assert_eq!(error.message, "API error 502: Provider disconnected");
        assert_eq!(error.detail.as_deref(), Some("Provider disconnected"));
        let limited = json!({"error": {"code": 429, "message": "Slow down"}});
        let error = parse(&limited.to_string(), "OpenRouter").unwrap_err();
        assert_eq!(error.kind, error_kind::RATE_LIMIT);
        let unnamed = json!({"error": {"code": "server_error", "message": "Broken"}});
        assert_eq!(
            parse(&unnamed.to_string(), "OpenRouter")
                .unwrap_err()
                .message,
            "API error 502: Broken"
        );
        let silent = answer(json!({"content": "Hal"}), "error");
        assert_eq!(
            parse(&silent, "OpenRouter").unwrap_err().message,
            "OpenRouter stopped the response with an error."
        );
        for broken in ["", "{}", r#"{"choices": []}"#] {
            assert_eq!(
                parse(broken, "Groq").unwrap_err().kind,
                error_kind::SERVER,
                "{broken}"
            );
        }
    }
}
