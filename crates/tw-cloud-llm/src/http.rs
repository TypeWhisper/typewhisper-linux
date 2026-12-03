//! JSON requests to a service, whatever their answer's status.

use std::time::Duration;

use serde_json::Value;

use crate::Error;

/// Largest answer read into memory; a language model's text is far smaller.
const MAX_BODY: u64 = 16 * 1024 * 1024;

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .user_agent(concat!("TypeWhisper/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// A service's answer, whatever its status, for a plugin that reads some
/// error answers itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub body: String,
}

impl Answer {
    /// The body of a successful answer, or the error for its status.
    pub fn text(self) -> Result<String, Error> {
        if (200..300).contains(&self.status) {
            Ok(self.body)
        } else {
            Err(Error::from_status(self.status, &self.body))
        }
    }
}

fn read(response: ureq::http::Response<ureq::Body>) -> Result<Answer, Error> {
    let status = response.status().as_u16();
    let body = response
        .into_body()
        .with_config()
        .limit(MAX_BODY)
        .read_to_string()
        .map_err(transport_error)?;
    Ok(Answer { status, body })
}

/// Posts `body` as JSON with the given headers. Fails only when no answer
/// came.
pub fn post(
    url: &str,
    headers: &[(&str, &str)],
    body: &Value,
    timeout: Duration,
) -> Result<Answer, Error> {
    let mut request = agent(timeout)
        .post(url)
        .header("Content-Type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    read(
        request
            .send(body.to_string().as_bytes())
            .map_err(transport_error)?,
    )
}

/// Posts `body` as JSON with the given headers. Returns the body of a
/// successful answer, or the error for its status.
pub fn post_json(
    url: &str,
    headers: &[(&str, &str)],
    body: &Value,
    timeout: Duration,
) -> Result<String, Error> {
    post(url, headers, body, timeout)?.text()
}

/// Gets `url` with the given headers. Fails only when no answer came.
pub fn get(url: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<Answer, Error> {
    let mut request = agent(timeout).get(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    read(request.call().map_err(transport_error)?)
}

/// Gets a JSON answer with the given headers, such as a model list.
pub fn get_json(url: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<Value, Error> {
    let text = get(url, headers, timeout)?.text()?;
    serde_json::from_str(&text).map_err(|_| {
        Error::new(
            tw_plugin_protocol::error_kind::SERVER,
            "The answer was not JSON.",
        )
    })
}

fn transport_error(error: ureq::Error) -> Error {
    match error {
        ureq::Error::Timeout(_) => Error::timeout(),
        ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => Error::timeout(),
        other => Error::network(other),
    }
}
