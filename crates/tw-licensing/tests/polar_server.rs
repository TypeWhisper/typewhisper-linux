//! The Polar client over real HTTP against a local server that answers as
//! Polar does. The answers in `fixtures/` follow Polar's API version
//! 2026-10, with invented keys and IDs; Polar's error bodies and the bare 404
//! of a version it no longer serves were observed on 2026-12-03 with an
//! invented key.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use tw_licensing::polar::{API_VERSION, Http, ORGANIZATION_ID};
use tw_licensing::{
    ActivationError, Checked, Client, CommercialTier, Credential, Device, Entitlement, Error, Kind,
    Left, Licenses, Retirements, Status, SupporterTier, activate,
};

const KEY: &str = "TYPEWHISPER-TEST-0000-1A2B";
const ACTIVATION: &str = "7d5f3c2a-1b4e-4c8d-9f0a-2e6b8c4d1a01";

#[derive(Debug)]
struct Request {
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct Reply {
    status: u16,
    /// The `Polar-Version` header, as Polar sends it with every answer of a
    /// version it serves.
    version: Option<&'static str>,
    extra: Option<(&'static str, &'static str)>,
    body: String,
}

fn reply(status: u16, fixture: &str) -> Reply {
    Reply {
        status,
        version: Some(API_VERSION),
        extra: None,
        body: fixture_text(fixture),
    }
}

fn fixture_text(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// A server that gives `replies` in order, one per connection, and records
/// each request.
struct Server {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!(
            "http://{}/v1/customer-portal/license-keys",
            listener.local_addr().unwrap()
        );
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let mut headers = Vec::new();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        headers.push((name.trim().to_owned(), value.trim().to_owned()));
                    }
                }
                let length: usize = headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.parse().ok())
                    .unwrap_or(0);
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                recorded.lock().unwrap().push(Request {
                    path,
                    headers,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                });
                let mut head = format!(
                    "HTTP/1.1 {} Answer\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                    reply.status,
                    reply.body.len()
                );
                if let Some(version) = reply.version {
                    head.push_str(&format!("Polar-Version: {version}\r\n"));
                }
                if let Some((name, value)) = reply.extra {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                let mut stream = reader.into_inner();
                stream
                    .write_all(format!("{head}\r\n{}", reply.body).as_bytes())
                    .unwrap();
            }
        });
        Self { base, requests }
    }

    fn client(&self) -> Client<Http> {
        Client::with_transport(&self.base, Http::new())
    }

    fn paths(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.path.rsplit('/').next().unwrap_or_default().to_owned())
            .collect()
    }
}

fn device() -> Device {
    Device {
        label: Device::label("fedora", "ada"),
        app_version: "0.1.0".to_owned(),
        distribution: "native".to_owned(),
    }
}

fn credential() -> Credential {
    Credential {
        key: KEY.to_owned(),
        activation_id: ACTIVATION.to_owned(),
    }
}

#[test]
fn activates_a_key_and_learns_its_plan() {
    let server = Server::start(vec![
        reply(200, "activate-individual.json"),
        reply(200, "validate-individual.json"),
    ]);
    let activated = activate(
        &server.client(),
        &format!("  {KEY}\n"),
        &device(),
        &mut Retirements::default(),
    )
    .unwrap();
    assert_eq!(activated.credential, credential());
    assert_eq!(
        activated.entitlement,
        Entitlement::Commercial {
            tier: CommercialTier::Individual,
            lifetime: false
        }
    );

    let requests = server.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let activation = &requests[0];
    assert_eq!(activation.path, "/v1/customer-portal/license-keys/activate");
    assert_eq!(activation.header("Polar-Version"), Some(API_VERSION));
    assert_eq!(activation.header("Content-Type"), Some("application/json"));
    assert_eq!(activation.body["key"], KEY);
    assert_eq!(activation.body["organization_id"], ORGANIZATION_ID);
    assert_eq!(activation.body["label"], "fedora (ada)");
    assert_eq!(activation.body["meta"]["platform"], "linux");
    assert_eq!(activation.body["meta"]["app_version"], "0.1.0");
    assert_eq!(activation.body["meta"]["distribution"], "native");
    // Nothing else goes to Polar, and no authorization: the endpoints are public.
    assert_eq!(activation.body.as_object().unwrap().len(), 4);
    assert_eq!(activation.header("Authorization"), None);

    let validation = &requests[1];
    assert_eq!(validation.path, "/v1/customer-portal/license-keys/validate");
    assert_eq!(validation.header("Polar-Version"), Some(API_VERSION));
    assert_eq!(
        validation.body,
        serde_json::json!({
            "key": KEY,
            "organization_id": ORGANIZATION_ID,
            "activation_id": ACTIVATION,
        })
    );
}

#[test]
fn tells_supporter_keys_apart() {
    let server = Server::start(vec![
        reply(200, "activate-individual.json"),
        reply(200, "validate-supporter-gold.json"),
    ]);
    let activated = activate(
        &server.client(),
        KEY,
        &device(),
        &mut Retirements::default(),
    )
    .unwrap();
    assert_eq!(
        activated.entitlement,
        Entitlement::Supporter(SupporterTier::Gold)
    );
    assert_eq!(activated.entitlement.kind(), Kind::Supporter);
}

#[test]
fn gives_back_the_activation_of_a_key_it_does_not_know() {
    let server = Server::start(vec![
        reply(200, "activate-individual.json"),
        reply(200, "validate-unknown-benefit.json"),
        Reply {
            body: String::new(),
            ..reply(204, "not-found.json")
        },
    ]);
    let mut left = Retirements::default();
    let result = activate(&server.client(), KEY, &device(), &mut left);
    assert_eq!(result, Err(ActivationError::Unrecognized));
    assert_eq!(server.paths(), ["activate", "validate", "deactivate"]);
    assert!(left.is_empty());
    let requests = server.requests.lock().unwrap();
    assert_eq!(requests[2].body["activation_id"], ACTIVATION);
}

#[test]
fn gives_back_the_activation_when_its_validation_fails() {
    let server = Server::start(vec![
        reply(200, "activate-individual.json"),
        reply(500, "not-found.json"),
        Reply {
            body: String::new(),
            ..reply(204, "not-found.json")
        },
    ]);
    let result = activate(
        &server.client(),
        KEY,
        &device(),
        &mut Retirements::default(),
    );
    assert_eq!(result, Err(ActivationError::Polar(Error::Status(500))));
    assert_eq!(server.paths(), ["activate", "validate", "deactivate"]);
}

#[test]
fn keeps_an_activation_it_could_not_give_back() {
    let server = Server::start(vec![
        reply(200, "activate-individual.json"),
        reply(500, "not-found.json"),
        reply(503, "not-found.json"),
    ]);
    let mut left = Retirements::default();
    let result = activate(&server.client(), KEY, &device(), &mut left);
    assert_eq!(result, Err(ActivationError::Polar(Error::Status(500))));
    assert_eq!(server.paths(), ["activate", "validate", "deactivate"]);
    assert_eq!(left.into_credentials(), [credential()]);
}

#[test]
fn frees_a_key_held_by_an_activation_this_device_left() {
    // A first try's activation, whose validation and rollback both failed,
    // holds the key's last device.
    let mut waiting = Retirements::default();
    waiting.add(Credential {
        key: KEY.to_owned(),
        activation_id: "left-behind".to_owned(),
    });
    let server = Server::start(vec![
        reply(403, "not-permitted.json"),
        Reply {
            body: String::new(),
            ..reply(204, "not-found.json")
        },
        reply(200, "activate-individual.json"),
        reply(200, "validate-individual.json"),
    ]);
    let client = server.client();
    let mut left = Retirements::default();
    let error = activate(&client, KEY, &device(), &mut left).unwrap_err();
    assert!(error.retry_after_retiring());
    let pass = waiting.retire(&client, None);
    assert_eq!((pass.ended, pass.left), (1, Left::Nothing));
    let activated = activate(&client, KEY, &device(), &mut left).unwrap();
    assert_eq!(activated.credential, credential());
    assert_eq!(
        server.paths(),
        ["activate", "deactivate", "activate", "validate"]
    );
    assert_eq!(
        server.requests.lock().unwrap()[1].body["activation_id"],
        "left-behind"
    );
    assert!(left.is_empty());
    assert!(waiting.is_empty());
}

#[test]
fn tries_again_only_when_polar_refused_the_key() {
    assert!(ActivationError::Polar(Error::NotPermitted).retry_after_retiring());
    for error in [
        ActivationError::Polar(Error::NotFound),
        ActivationError::Polar(Error::Network("offline".to_owned())),
        ActivationError::Polar(Error::Unsupported),
        ActivationError::Polar(Error::Status(500)),
        ActivationError::Unrecognized,
        ActivationError::NotGranted,
    ] {
        assert!(!error.retry_after_retiring(), "{error:?}");
    }
}

#[test]
fn counts_only_a_confirmed_404_as_an_ended_activation() {
    let server = Server::start(vec![
        reply(404, "not-found.json"),
        // A version Polar no longer serves.
        Reply {
            version: None,
            ..reply(404, "version-not-served.json")
        },
        // The pinned version, but without Polar's error code.
        reply(404, "version-not-served.json"),
    ]);
    let mut retirements = Retirements::default();
    for id in ["gone", "unserved", "uncoded"] {
        retirements.add(Credential {
            key: KEY.to_owned(),
            activation_id: id.to_owned(),
        });
    }
    let pass = retirements.retire(&server.client(), None);
    assert_eq!(server.paths(), ["deactivate", "deactivate", "deactivate"]);
    assert_eq!(pass.ended, 1);
    assert_eq!(pass.errors, [Error::Unsupported, Error::Unsupported]);
    assert_eq!(pass.left, Left::Failed);
    let kept: Vec<_> = retirements
        .into_credentials()
        .into_iter()
        .map(|c| c.activation_id)
        .collect();
    assert_eq!(kept, ["unserved", "uncoded"]);
}

#[test]
fn reports_a_full_key_and_a_mistyped_one() {
    let server = Server::start(vec![reply(403, "not-permitted.json")]);
    assert_eq!(
        activate(
            &server.client(),
            KEY,
            &device(),
            &mut Retirements::default()
        ),
        Err(ActivationError::Polar(Error::NotPermitted))
    );
    assert_eq!(server.paths(), ["activate"]);

    let server = Server::start(vec![reply(404, "not-found.json")]);
    assert_eq!(
        activate(
            &server.client(),
            "TYPEWHISPER-TYPO",
            &device(),
            &mut Retirements::default()
        ),
        Err(ActivationError::Polar(Error::NotFound))
    );
}

#[test]
fn keeps_the_license_when_polar_stops_serving_the_version() {
    // What Polar answered on 2026-12-03 for a version it does not serve.
    let server = Server::start(vec![Reply {
        version: None,
        ..reply(404, "version-not-served.json")
    }]);
    let now = SystemTime::now();
    let mut licenses = Licenses::default();
    licenses.activate(
        Entitlement::Commercial {
            tier: CommercialTier::Team,
            lifetime: true,
        },
        now - Duration::from_secs(8 * 24 * 60 * 60),
    );
    let before = licenses;
    let result = server.client().validate(&credential());
    assert_eq!(result, Err(Error::Unsupported));
    let checked = licenses.apply_check(Kind::Commercial, result, now);
    assert!(matches!(
        checked,
        Checked::Failed {
            error: Error::Unsupported,
            lapsed: false
        }
    ));
    assert_eq!(licenses, before);
}

#[test]
fn forgets_a_license_polar_confirmed_gone() {
    let server = Server::start(vec![reply(404, "not-found.json")]);
    let now = SystemTime::now();
    let mut licenses = Licenses::default();
    licenses.activate(Entitlement::Supporter(SupporterTier::Bronze), now);
    let result = server.client().validate(&credential());
    assert_eq!(result, Err(Error::NotFound));
    assert_eq!(
        licenses.apply_check(Kind::Supporter, result, now),
        Checked::Forget
    );
    assert_eq!(licenses.supporter.status, Status::Unlicensed);
}

#[test]
fn renews_the_check_of_a_valid_license() {
    let server = Server::start(vec![reply(200, "validate-individual.json")]);
    let now = SystemTime::now();
    let mut licenses = Licenses::default();
    licenses.activate(
        Entitlement::Commercial {
            tier: CommercialTier::Individual,
            lifetime: false,
        },
        now - Duration::from_secs(8 * 24 * 60 * 60),
    );
    assert!(licenses.check_due(Kind::Commercial, now));
    let result = server.client().validate(&credential());
    assert_eq!(result.as_ref().unwrap().limit_activations, Some(3));
    assert_eq!(
        licenses.apply_check(Kind::Commercial, result, now),
        Checked::Confirmed
    );
    assert!(!licenses.check_due(Kind::Commercial, now));
}

#[test]
fn deactivates_this_device() {
    let server = Server::start(vec![Reply {
        body: String::new(),
        ..reply(204, "not-found.json")
    }]);
    server.client().deactivate(&credential()).unwrap();
    let requests = server.requests.lock().unwrap();
    assert_eq!(
        requests[0].path,
        "/v1/customer-portal/license-keys/deactivate"
    );
    assert_eq!(requests[0].body["key"], KEY);
    assert_eq!(requests[0].body["activation_id"], ACTIVATION);
}

#[test]
fn never_follows_a_redirect() {
    // The key would go along to wherever the redirect points.
    let server = Server::start(vec![
        Reply {
            extra: Some(("Location", "/elsewhere")),
            body: String::new(),
            ..reply(307, "not-found.json")
        },
        reply(200, "validate-individual.json"),
    ]);
    let result = server.client().validate(&credential());
    assert!(matches!(result, Err(Error::Redirected(_))), "{result:?}");
    assert_eq!(server.paths(), ["validate"]);
}

#[test]
fn reports_an_unreachable_server_as_a_network_error() {
    // A port that was free a moment ago.
    let base = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}/v1", listener.local_addr().unwrap())
    };
    let client = Client::with_transport(&base, Http::new());
    assert!(matches!(
        client.validate(&credential()),
        Err(Error::Network(_))
    ));
}

#[test]
fn reports_an_answer_it_cannot_read() {
    let server = Server::start(vec![Reply {
        body: "<html>Bad gateway</html>".to_owned(),
        ..reply(200, "not-found.json")
    }]);
    assert!(matches!(
        server.client().validate(&credential()),
        Err(Error::BadAnswer(_))
    ));
}
