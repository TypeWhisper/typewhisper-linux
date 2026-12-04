//! The Responses API, as OpenAI and xAI offer it: the sending and reading
//! of the macOS plugins' `OpenAIResponsesClient` and `XAIResponsesClient`.
//! Each plugin builds its own body.

use std::time::Duration;

use serde_json::Value;
use tw_plugin_protocol::error_kind;

use crate::{Error, http};

/// Posts `body` to `url`, such as `https://api.openai.com/v1/responses`,
/// and returns the model's text. `service` names it in the messages.
pub fn send(
    url: &str,
    api_key: &str,
    body: &Value,
    timeout: Duration,
    service: &str,
) -> Result<String, Error> {
    let authorization = format!("Bearer {api_key}");
    let answer = http::post_json(url, &[("Authorization", &authorization)], body, timeout)?;
    parse(&answer, service)
}

/// The text of a response: `output_text`, else the text parts of `output`
/// joined, as on macOS. A response that stopped early fails, as the Windows
/// plugins check, so that the app inserts the dictation instead of a part
/// of the text; so does one the service marks as failed, with its reason.
pub fn parse(body: &str, service: &str) -> Result<String, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| Error::invalid_response(service))?;
    if !json.is_object() {
        return Err(Error::invalid_response(service));
    }
    if json["status"] == "failed" {
        let mut error = Error::new(
            error_kind::SERVER,
            format!("{service} could not finish the response."),
        );
        error.detail = json["error"]["message"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned);
        return Err(error);
    }
    if json["status"] == "incomplete" {
        return Err(match json["incomplete_details"]["reason"].as_str() {
            None | Some("max_output_tokens") => Error::truncated(service),
            Some(reason) => {
                let mut error = Error::new(
                    error_kind::INVALID_REQUEST,
                    format!("{service} stopped the response early: {reason}."),
                );
                error.detail = Some(reason.to_owned());
                error
            }
        });
    }
    if let Some(text) = json["output_text"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        return Ok(text.to_owned());
    }
    // Reasoning and refusals come in parts of other types.
    let text: String = json["output"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter(|part| matches!(part["type"].as_str(), None | Some("output_text" | "text")))
        .filter_map(|part| part["text"].as_str())
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return Err(Error::empty(service));
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_the_text_of_a_response() {
        let plain = json!({"output_text": " Hallo Welt. "}).to_string();
        assert_eq!(parse(&plain, "OpenAI").unwrap(), "Hallo Welt.");
        let parts = json!({"status": "completed", "output": [
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": "thinking"}]},
            {"type": "message", "content": [
                {"type": "output_text", "text": "Hallo "},
                {"type": "reasoning_text", "text": "no"},
                {"type": "refusal", "refusal": "no"},
                {"text": "Welt."}
            ]}
        ]})
        .to_string();
        assert_eq!(parse(&parts, "xAI").unwrap(), "Hallo Welt.");
    }

    #[test]
    fn refuses_cut_off_empty_or_broken_responses() {
        let cut =
            json!({"status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"},
                         "output_text": "Hal"})
            .to_string();
        let error = parse(&cut, "OpenAI").unwrap_err();
        assert_eq!(error.kind, error_kind::OUTPUT_TRUNCATED);
        assert_eq!(
            error.message,
            "OpenAI stopped the response at its token limit."
        );
        let filtered =
            json!({"status": "incomplete", "incomplete_details": {"reason": "content_filter"}})
                .to_string();
        let error = parse(&filtered, "OpenAI").unwrap_err();
        assert_eq!(error.kind, error_kind::INVALID_REQUEST);
        assert_eq!(error.detail.as_deref(), Some("content_filter"));
        // A failed response's text is not the answer.
        let failed = json!({"status": "failed",
                            "error": {"code": "server_error", "message": "The model failed."},
                            "output": [{"type": "message", "content": [{"type": "output_text", "text": "Hal"}]}]})
        .to_string();
        let error = parse(&failed, "OpenAI").unwrap_err();
        assert_eq!(error.kind, error_kind::SERVER);
        assert_eq!(error.message, "OpenAI could not finish the response.");
        assert_eq!(error.detail.as_deref(), Some("The model failed."));
        let silent = json!({"status": "failed", "output_text": "Hal"}).to_string();
        assert_eq!(parse(&silent, "xAI").unwrap_err().detail, None);
        let empty = json!({"output_text": " ", "output": []}).to_string();
        assert_eq!(
            parse(&empty, "OpenAI").unwrap_err().kind,
            error_kind::EMPTY_RESPONSE
        );
        for broken in ["", "[]", "\"text\""] {
            assert_eq!(
                parse(broken, "OpenAI").unwrap_err().kind,
                error_kind::SERVER,
                "{broken}"
            );
        }
    }
}
