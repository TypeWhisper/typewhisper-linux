//! Polar's license key API for customers, which a desktop app may call
//! without a secret: activate a key on this device, validate the
//! activation, deactivate it.
//!
//! Every request names the API version it was written for. Polar keeps a
//! version for about nine months and answers a version it no longer serves
//! with a bare 404. Such an answer must not look like a key that is gone, or
//! an outdated app would forget valid licenses; only a 404 that carries the
//! pinned version and Polar's `ResourceNotFound` counts as gone.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::Entitlement;

/// Where the endpoints live.
pub const API_BASE: &str = "https://api.polar.sh/v1/customer-portal/license-keys";
/// The API version the requests and their answers follow. Polar retires a
/// version three months after the next one becomes current, so check its
/// versions each quarter and move on in step with the macOS and Windows apps.
pub const API_VERSION: &str = "2026-10";
/// TypeWhisper's organization in Polar.
pub const ORGANIZATION_ID: &str = "96de503c-3c8b-4d08-9ded-c7f6e20fdde4";
/// No request waits longer.
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// A key and its activation on this device, as the keyring keeps them: the
/// JSON of the macOS app's Keychain items.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    pub key: String,
    #[serde(rename = "activationId")]
    pub activation_id: String,
}

impl Credential {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// `None` for an entry that is not a credential or is incomplete.
    pub fn from_json(text: &str) -> Option<Self> {
        serde_json::from_str::<Self>(text)
            .ok()
            .filter(|c| !c.key.trim().is_empty() && !c.activation_id.trim().is_empty())
    }
}

/// What Polar learns about the device an activation is for. Its customers
/// see the label in Polar's portal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub label: String,
    pub app_version: String,
    /// `flatpak` or `native`.
    pub distribution: String,
}

impl Device {
    /// The label of an activation: the computer and the user, since each
    /// user of a computer activates a key on their own, as on Windows.
    pub fn label(host: &str, user: &str) -> String {
        match (host.trim(), user.trim()) {
            ("", "") => "Linux".to_owned(),
            (host, "") => host.to_owned(),
            ("", user) => format!("Linux ({user})"),
            (host, user) => format!("{host} ({user})"),
        }
    }
}

/// Polar's answer to a validation, as far as TypeWhisper reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Validation {
    /// `granted`; older API versions also answered `revoked` or `disabled`.
    /// An answer without it cannot be read, so it never counts as revoked.
    pub status: String,
    #[serde(default)]
    pub benefit_id: Option<String>,
    /// Older API versions sent the benefit as an object.
    #[serde(default)]
    pub benefit: Option<Benefit>,
    /// Missing for a lifetime license.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// How many devices the key activates at once, if limited.
    #[serde(default)]
    pub limit_activations: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Benefit {
    #[serde(default)]
    pub id: Option<String>,
}

impl Validation {
    pub fn granted(&self) -> bool {
        self.status.eq_ignore_ascii_case("granted")
    }

    /// What the key gives; `None` for a benefit TypeWhisper does not sell.
    pub fn entitlement(&self) -> Option<Entitlement> {
        let benefit = self
            .benefit_id
            .as_deref()
            .or_else(|| self.benefit.as_ref()?.id.as_deref())?;
        Entitlement::from_benefit(benefit, self.expires_at.is_some())
    }
}

/// Why a request did not succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// No answer: no connection, no name resolution, a timeout, TLS.
    Network(String),
    /// Polar confirmed that the key, its activation or the license is gone:
    /// mistyped, revoked, expired, refunded, or deactivated elsewhere.
    NotFound,
    /// Polar refused to activate the key: it is revoked, disabled or
    /// expired, or the most devices are activated already.
    NotPermitted,
    /// Polar no longer serves [`API_VERSION`], or answered a 404 it did not
    /// explain. Only a newer app gets through.
    Unsupported,
    /// Polar found the request malformed, such as a key of the wrong shape.
    Rejected,
    /// A redirect, which the client never follows, so a key goes nowhere
    /// else.
    Redirected(u16),
    /// Any other HTTP status.
    Status(u16),
    /// An answer that could not be read.
    BadAnswer(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Network(error) => write!(f, "no answer from Polar: {error}"),
            Error::NotFound => f.write_str("Polar: ResourceNotFound"),
            Error::NotPermitted => f.write_str("Polar: NotPermitted"),
            Error::Unsupported => write!(f, "Polar no longer accepts API version {API_VERSION}"),
            Error::Rejected => f.write_str("Polar rejected the request (HTTP 422)"),
            Error::Redirected(status) => write!(f, "Polar redirected the request (HTTP {status})"),
            Error::Status(status) => write!(f, "Polar answered HTTP {status}"),
            Error::BadAnswer(error) => write!(f, "unreadable answer from Polar: {error}"),
        }
    }
}

impl std::error::Error for Error {}

/// An HTTP answer, reduced to what the client reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    /// The `Polar-Version` header: the version that handled the request.
    pub version: Option<String>,
    pub body: String,
}

/// Sends a JSON body by POST and returns the answer whatever its status,
/// without following redirects. Tests replace the network with their own.
pub trait Transport: Send + Sync {
    fn post(&self, url: &str, body: &str) -> Result<Answer, Error>;
}

/// The network, through ureq with rustls.
pub struct Http {
    agent: ureq::Agent,
}

impl Http {
    pub fn new() -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self { agent }
    }
}

impl Default for Http {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for Http {
    fn post(&self, url: &str, body: &str) -> Result<Answer, Error> {
        let mut response = self
            .agent
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("Polar-Version", API_VERSION)
            .send(body.as_bytes())
            .map_err(|error| match error {
                ureq::Error::Timeout(_) => Error::Network("timed out".to_owned()),
                ureq::Error::TooManyRedirects => Error::Redirected(0),
                other => Error::Network(other.to_string()),
            })?;
        let status = response.status().as_u16();
        let version = response
            .headers()
            .get("Polar-Version")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        // An error page without a body is still an answer.
        let body = response
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_string()
            .unwrap_or_default();
        Ok(Answer {
            status,
            version,
            body,
        })
    }
}

/// The client of the three endpoints.
pub struct Client<T: Transport = Http> {
    base: String,
    transport: T,
}

impl Client<Http> {
    pub fn new() -> Self {
        Self::with_transport(API_BASE, Http::new())
    }
}

impl Default for Client<Http> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Transport> Client<T> {
    /// A client of the endpoints under `base`, such as a test server's.
    pub fn with_transport(base: &str, transport: T) -> Self {
        Self {
            base: base.trim_end_matches('/').to_owned(),
            transport,
        }
    }

    /// Activates `key` for `device` and returns the activation's ID. Each
    /// activation takes one of the key's devices until it is deactivated.
    pub fn activate(&self, key: &str, device: &Device) -> Result<String, Error> {
        let body = json!({
            "key": key,
            "organization_id": ORGANIZATION_ID,
            "label": device.label,
            "meta": {
                "platform": "linux",
                "app_version": device.app_version,
                "distribution": device.distribution,
            },
        });
        let answer = self.call("activate", &body)?;
        #[derive(Deserialize)]
        struct Activation {
            id: String,
        }
        let activation: Activation = serde_json::from_str(&answer.body)
            .map_err(|error| Error::BadAnswer(error.to_string()))?;
        if activation.id.trim().is_empty() {
            return Err(Error::BadAnswer("activation without an ID".to_owned()));
        }
        Ok(activation.id)
    }

    /// Checks the activation of `credential`.
    pub fn validate(&self, credential: &Credential) -> Result<Validation, Error> {
        let answer = self.call("validate", &with_activation(credential))?;
        serde_json::from_str(&answer.body).map_err(|error| Error::BadAnswer(error.to_string()))
    }

    /// Ends the activation of `credential`, which frees its device.
    pub fn deactivate(&self, credential: &Credential) -> Result<(), Error> {
        self.call("deactivate", &with_activation(credential))
            .map(drop)
    }

    fn call(&self, endpoint: &str, body: &Value) -> Result<Answer, Error> {
        let url = format!("{}/{endpoint}", self.base);
        let answer = self.transport.post(&url, &body.to_string())?;
        check(answer)
    }
}

fn with_activation(credential: &Credential) -> Value {
    json!({
        "key": credential.key,
        "organization_id": ORGANIZATION_ID,
        "activation_id": credential.activation_id,
    })
}

/// The answer, if it is a success, or what went wrong.
fn check(answer: Answer) -> Result<Answer, Error> {
    match answer.status {
        200..=299 => Ok(answer),
        300..=399 => Err(Error::Redirected(answer.status)),
        403 if error_code(&answer).as_deref() == Some("NotPermitted") => Err(Error::NotPermitted),
        404 if answer.version.as_deref() == Some(API_VERSION)
            && error_code(&answer).as_deref() == Some("ResourceNotFound") =>
        {
            Err(Error::NotFound)
        }
        404 => Err(Error::Unsupported),
        422 => Err(Error::Rejected),
        status => Err(Error::Status(status)),
    }
}

/// Polar's `error` field, such as `ResourceNotFound`.
fn error_code(answer: &Answer) -> Option<String> {
    serde_json::from_str::<Value>(&answer.body)
        .ok()?
        .get("error")?
        .as_str()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u16, version: Option<&str>, body: &str) -> Answer {
        Answer {
            status,
            version: version.map(str::to_owned),
            body: body.to_owned(),
        }
    }

    const NOT_FOUND: &str = r#"{"error":"ResourceNotFound","detail":"Not found"}"#;

    #[test]
    fn counts_only_a_confirmed_404_as_gone() {
        assert_eq!(
            check(answer(404, Some(API_VERSION), NOT_FOUND)),
            Err(Error::NotFound)
        );
        // A version Polar no longer serves: a bare 404 without the header.
        assert_eq!(
            check(answer(404, None, r#"{"detail":"Not Found"}"#)),
            Err(Error::Unsupported)
        );
        // The right error from another version, or without its code.
        assert_eq!(
            check(answer(404, Some("2026-04"), NOT_FOUND)),
            Err(Error::Unsupported)
        );
        assert_eq!(
            check(answer(404, Some(API_VERSION), r#"{"detail":"Not found"}"#)),
            Err(Error::Unsupported)
        );
        assert_eq!(
            check(answer(404, Some(API_VERSION), "<html>")),
            Err(Error::Unsupported)
        );
    }

    #[test]
    fn sorts_the_other_answers() {
        assert!(check(answer(204, Some(API_VERSION), "")).is_ok());
        assert_eq!(
            check(answer(
                403,
                Some(API_VERSION),
                r#"{"error":"NotPermitted","detail":"License key activation limit already reached"}"#
            )),
            Err(Error::NotPermitted)
        );
        assert_eq!(
            check(answer(403, None, "Forbidden")),
            Err(Error::Status(403))
        );
        assert_eq!(
            check(answer(422, Some(API_VERSION), r#"{"detail":[]}"#)),
            Err(Error::Rejected)
        );
        assert_eq!(check(answer(307, None, "")), Err(Error::Redirected(307)));
        assert_eq!(check(answer(503, None, "")), Err(Error::Status(503)));
    }

    #[test]
    fn reads_the_benefit_of_both_answer_shapes() {
        let current: Validation = serde_json::from_str(
            r#"{"status":"granted","benefit_id":"5138b20a-57ba-48aa-a664-2139cd6df0de",
                "expires_at":"2027-01-03T00:00:00Z","limit_activations":10}"#,
        )
        .unwrap();
        assert!(current.granted());
        assert_eq!(
            current.entitlement(),
            Some(Entitlement::Commercial {
                tier: crate::CommercialTier::Team,
                lifetime: false
            })
        );
        let older: Validation = serde_json::from_str(
            r#"{"status":"granted","benefit":{"id":"9ca12e41-b407-4368-9745-76b72ff2c7c2"},
                "expires_at":null}"#,
        )
        .unwrap();
        assert_eq!(
            older.entitlement(),
            Some(Entitlement::Supporter(crate::SupporterTier::Silver))
        );
        let revoked: Validation = serde_json::from_str(r#"{"status":"revoked"}"#).unwrap();
        assert!(!revoked.granted());
        assert_eq!(revoked.entitlement(), None);
    }

    #[test]
    fn reads_no_status_as_no_answer() {
        assert!(serde_json::from_str::<Validation>("{}").is_err());
        assert!(
            serde_json::from_str::<Validation>(
                r#"{"benefit_id":"5138b20a-57ba-48aa-a664-2139cd6df0de"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn stores_credentials_as_the_macos_app_does() {
        let credential = Credential {
            key: "TYPEWHISPER-ABCD".to_owned(),
            activation_id: "b1f7f5d2-0000-4000-8000-000000000001".to_owned(),
        };
        let json = credential.to_json();
        assert_eq!(
            json,
            r#"{"key":"TYPEWHISPER-ABCD","activationId":"b1f7f5d2-0000-4000-8000-000000000001"}"#
        );
        assert_eq!(Credential::from_json(&json), Some(credential));
        assert_eq!(
            Credential::from_json(r#"{"key":"K","activationId":" "}"#),
            None
        );
        assert_eq!(Credential::from_json("TYPEWHISPER-ABCD"), None);
    }

    #[test]
    fn labels_the_device_by_computer_and_user() {
        assert_eq!(Device::label("fedora", "ada"), "fedora (ada)");
        assert_eq!(Device::label(" fedora ", ""), "fedora");
        assert_eq!(Device::label("", "ada"), "Linux (ada)");
        assert_eq!(Device::label("", ""), "Linux");
    }
}
