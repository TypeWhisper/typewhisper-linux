//! Why a language model request failed, in the terms of the plugin protocol:
//! a kind from [`error_kind`] that the app explains in its own words, an
//! English message as the macOS and Windows plugins word it, and the
//! service's own text where it gave one.

use serde_json::{Value, json};
use tw_plugin_protocol::{ErrorData, error_kind};

/// JSON-RPC error code of a failed request; `data.kind` says why.
pub const REQUEST_FAILED: i64 = -32020;

#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    /// One of [`error_kind`].
    pub kind: &'static str,
    /// English; never holds the API key.
    pub message: String,
    /// The service's own reason, such as the message of an error answer.
    pub detail: Option<String>,
}

impl Error {
    pub fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            detail: None,
        }
    }

    /// The plugin has no API key.
    pub fn no_api_key() -> Self {
        Self::new(error_kind::NOT_CONFIGURED, "API key not configured")
    }

    pub fn timeout() -> Self {
        Self::new(error_kind::TIMEOUT, "API request timed out.")
    }

    pub fn network(error: impl std::fmt::Display) -> Self {
        Self::new(error_kind::NETWORK, format!("Network error: {error}"))
    }

    /// The model stopped at its token limit; its text would be cut off.
    pub fn truncated(service: &str) -> Self {
        Self::new(
            error_kind::OUTPUT_TRUNCATED,
            format!("{service} stopped the response at its token limit."),
        )
    }

    pub fn empty(service: &str) -> Self {
        Self::new(
            error_kind::EMPTY_RESPONSE,
            format!("{service} returned no text."),
        )
    }

    /// The answer was not what the API describes.
    pub fn invalid_response(service: &str) -> Self {
        Self::new(
            error_kind::SERVER,
            format!("{service} returned an invalid response."),
        )
    }

    /// The error for an answer with an HTTP error status, classified as the
    /// Windows app's `OpenAiApiHelper` does.
    pub fn from_status(status: u16, body: &str) -> Self {
        let kind = match status {
            401 => error_kind::AUTHENTICATION,
            403 => error_kind::PERMISSION,
            408 => error_kind::TIMEOUT,
            413 => error_kind::REQUEST_TOO_LARGE,
            429 => error_kind::RATE_LIMIT,
            400..=499 => error_kind::INVALID_REQUEST,
            _ => error_kind::SERVER,
        };
        let detail = error_detail(body);
        let message = match status {
            401 => "Invalid API key".to_owned(),
            429 => "Rate limit reached, please wait".to_owned(),
            _ => format!("API error {status}: {detail}"),
        };
        Self {
            kind,
            message,
            detail: Some(detail).filter(|d| !d.is_empty()),
        }
    }

    /// The JSON-RPC `error` member.
    pub fn to_rpc(&self) -> Value {
        let data = ErrorData {
            kind: self.kind.to_owned(),
            detail: self.detail.clone(),
        };
        json!({"code": REQUEST_FAILED, "message": self.message, "data": data})
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// The longest service reason a message carries.
const MAX_DETAIL: usize = 200;

/// `error.message`, `error` as a string, `detail` or `message` from a JSON
/// error body, else the body, at most 200 characters of it. Google's
/// OpenAI-style endpoint puts the error object in an array.
pub fn error_detail(body: &str) -> String {
    let found = serde_json::from_str::<Value>(body).ok().and_then(|json| {
        let json = match json {
            Value::Array(mut items) if !items.is_empty() => items.swap_remove(0),
            other => other,
        };
        match &json["error"] {
            Value::Object(error) => error.get("message").and_then(Value::as_str),
            Value::String(error) => Some(error.as_str()),
            _ => None,
        }
        .or_else(|| json["detail"].as_str())
        .or_else(|| json["message"].as_str())
        .filter(|t| !t.trim().is_empty())
        .map(str::to_owned)
    });
    found
        .as_deref()
        .unwrap_or(body)
        .trim()
        .chars()
        .take(MAX_DETAIL)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_error_answers_and_keeps_the_services_reason() {
        let anthropic = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        let error = Error::from_status(401, anthropic);
        assert_eq!(error.kind, error_kind::AUTHENTICATION);
        assert_eq!(error.message, "Invalid API key");
        assert_eq!(error.detail.as_deref(), Some("invalid x-api-key"));
        let overloaded = Error::from_status(529, r#"{"error":{"message":"Overloaded"}}"#);
        assert_eq!(overloaded.kind, error_kind::SERVER);
        assert_eq!(overloaded.message, "API error 529: Overloaded");
        let model = Error::from_status(404, "model not found");
        assert_eq!(model.kind, error_kind::INVALID_REQUEST);
        assert_eq!(model.to_rpc()["data"]["detail"], "model not found");
        assert_eq!(model.to_rpc()["code"], REQUEST_FAILED);
        assert_eq!(Error::from_status(429, "").kind, error_kind::RATE_LIMIT);
        assert_eq!(Error::from_status(500, "").detail, None);
    }

    #[test]
    fn cuts_a_long_reason_short() {
        let long = "x".repeat(500);
        assert_eq!(error_detail(&long).chars().count(), 200);
        let json = json!({"error": {"message": format!(" {long} ")}}).to_string();
        assert_eq!(error_detail(&json), "x".repeat(200));
        let detail = json!({"detail": "ü".repeat(300)}).to_string();
        assert_eq!(error_detail(&detail), "ü".repeat(200));
    }

    #[test]
    fn reads_an_error_object_in_an_array() {
        let google = r#"[{"error": {"code": 404, "message": "models/gemini-9 is not found", "status": "NOT_FOUND"}}]"#;
        assert_eq!(error_detail(google), "models/gemini-9 is not found");
        assert_eq!(error_detail("[]"), "[]");
    }
}
