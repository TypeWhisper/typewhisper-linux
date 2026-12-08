//! The listener of the local API, on 127.0.0.1 only. A thread accepts the
//! connections and one thread per connection reads its request; requests
//! that pass the checks go to the app's main thread as [`Job`]s, and the
//! connection's thread writes the answer.
//!
//! The checks run before the body is read, so a client without the token
//! cannot make the app take in a large upload: the client's user (see
//! [`super::peer`]), the browser rules of the macOS app, the route and the
//! token.

use std::io::{self, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::http::{self, MAX_BODY, ReadError, Request, Response};
use super::peer;

/// Requests that run at once, as on Windows; more get 429.
const MAX_CONNECTIONS: usize = 4;
/// How long a client may pause while it sends.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a whole request may take to arrive, as on Windows.
const REQUEST_DEADLINE: Duration = Duration::from_secs(5 * 60);

/// The routes, by method and path.
pub const ROUTES: &[(&str, &str)] = &[
    ("GET", "/v1/status"),
    ("GET", "/v1/models"),
    ("GET", "/v1/capabilities"),
    ("POST", "/v1/transcribe"),
    ("POST", "/v1/transcribe/local-file"),
    ("POST", "/v1/dictation/start"),
    ("POST", "/v1/dictation/stop"),
    ("GET", "/v1/dictation/status"),
    ("GET", "/v1/dictation/transcription"),
    ("POST", "/v1/recorder/start"),
    ("POST", "/v1/recorder/stop"),
    ("GET", "/v1/recorder/status"),
    ("GET", "/v1/recorder/session"),
    ("GET", "/v1/history"),
    ("DELETE", "/v1/history"),
    ("GET", "/v1/workflows"),
    ("POST", "/v1/workflows/run"),
    ("GET", "/v1/llm/models"),
    ("POST", "/v1/llm/process"),
    ("GET", "/v1/rules"),
    ("PUT", "/v1/rules/toggle"),
    ("GET", "/v1/profiles"),
    ("PUT", "/v1/profiles/toggle"),
    ("GET", "/v1/settings/export"),
    ("POST", "/v1/settings/import"),
];

/// The only route that answers without the token, as on macOS and Windows.
fn is_public(method: &str, path: &str) -> bool {
    method == "GET" && path == "/v1/status"
}

/// Whether clients must send the token, and the token. The settings change
/// it while the server runs.
#[derive(Debug, Clone, Default)]
pub struct Auth {
    pub required: bool,
    pub token: String,
}

pub type SharedAuth = Arc<RwLock<Auth>>;

/// A request for the app, and where its answer goes.
pub struct Job {
    pub request: Request,
    pub reply: async_channel::Sender<Response>,
}

pub struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Listens on 127.0.0.1:`port`. With `check_peer`, only processes of
    /// this user get answers.
    pub fn start(
        port: u16,
        auth: SharedAuth,
        jobs: async_channel::Sender<Job>,
        check_peer: bool,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("api-listener".into())
            .spawn(move || accept(listener, &stopped, &auth, &jobs, check_peer))?;
        Ok(Self {
            port,
            stop,
            thread: Some(thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Server {
    /// Stops accepting; requests already accepted still get their answer.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the thread from accept().
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn accept(
    listener: TcpListener,
    stop: &AtomicBool,
    auth: &SharedAuth,
    jobs: &async_channel::Sender<Job>,
    check_peer: bool,
) {
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else {
            continue;
        };
        if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Ordering::SeqCst);
            let mut stream = stream;
            let _ = stream.set_write_timeout(Some(READ_TIMEOUT));
            let _ = Response::error(429, "Too many requests").write_to(&mut stream);
            continue;
        }
        let (auth, jobs, active) = (Arc::clone(auth), jobs.clone(), Arc::clone(&active));
        let spawned = std::thread::Builder::new()
            .name("api-request".into())
            .spawn(move || {
                serve(stream, &auth, &jobs, check_peer);
                active.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            eprintln!("typewhisper: the API could not start a thread for a request");
        }
    }
}

fn serve(
    mut stream: TcpStream,
    auth: &SharedAuth,
    jobs: &async_channel::Sender<Job>,
    check_peer: bool,
) {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(READ_TIMEOUT));
    let response = answer(&mut stream, auth, jobs, check_peer);
    if let Some(response) = response {
        let _ = response.write_to(&mut stream);
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

/// The answer to the request on `stream`, or `None` when there is nobody
/// to answer.
fn answer(
    stream: &mut TcpStream,
    auth: &SharedAuth,
    jobs: &async_channel::Sender<Job>,
    check_peer: bool,
) -> Option<Response> {
    let deadline = Instant::now() + REQUEST_DEADLINE;
    if check_peer {
        let same = match (stream.local_addr(), stream.peer_addr()) {
            (Ok(local), Ok(peer)) => peer::same_user(local, peer),
            _ => false,
        };
        if !same {
            return Some(Response::error(403, "Forbidden"));
        }
    }
    let (head, start) = match http::read_head(stream) {
        Ok(read) => read,
        Err(ReadError::Closed | ReadError::Io) => return None,
        Err(ReadError::HeadTooLarge) => return Some(Response::error(400, "Headers too large")),
        Err(ReadError::Malformed) => return Some(Response::error(400, "Malformed request")),
    };
    let auth = auth.read().map(|a| a.clone()).unwrap_or_default();
    if let Some(rejection) = check(&head, &auth) {
        return Some(rejection);
    }
    let length = match head.content_length() {
        Ok(Some(length)) => length,
        Ok(None) => return Some(Response::error(411, "Send the body with a Content-Length")),
        Err(_) => return Some(Response::error(400, "Malformed request")),
    };
    if length > MAX_BODY {
        return Some(Response::error(
            413,
            "Payload too large. Maximum request body size is 256 MiB.",
        ));
    }
    if length > start.len()
        && head
            .header("expect")
            .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .and_then(|()| stream.flush());
    }
    let body = match http::read_body(stream, start, length, deadline) {
        Ok(body) => body,
        Err(e) if e.kind() == io::ErrorKind::TimedOut || e.kind() == io::ErrorKind::WouldBlock => {
            return Some(Response::error(408, "The request took too long to arrive"));
        }
        Err(_) => return Some(Response::error(400, "Incomplete request")),
    };
    let (reply, answer) = async_channel::bounded(1);
    let job = Job {
        request: Request { head, body },
        reply,
    };
    if jobs.send_blocking(job).is_err() {
        return Some(Response::error(503, "TypeWhisper is quitting"));
    }
    Some(
        answer
            .recv_blocking()
            .unwrap_or_else(|_| Response::error(503, "TypeWhisper is quitting")),
    )
}

/// What the server answers without the app: requests from web pages,
/// preflights, unknown routes and missing tokens.
pub fn check(head: &http::Head, auth: &Auth) -> Option<Response> {
    let carries_token = !auth.token.is_empty()
        && head
            .token()
            .is_some_and(|token| constant_time_equal(token.as_bytes(), auth.token.as_bytes()));
    if let Some(rejection) = browser_rejection(head, carries_token) {
        return Some(Response::error(403, rejection));
    }
    if head.method == "OPTIONS" {
        return Some(Response::no_content());
    }
    let known_path = ROUTES.iter().any(|(_, path)| *path == head.path);
    let known = ROUTES
        .iter()
        .any(|(method, path)| *method == head.method && *path == head.path);
    if !known {
        return Some(if known_path {
            Response::error(405, "Method not allowed")
        } else {
            Response::error(404, &format!("Not found: {} {}", head.method, head.path))
        });
    }
    if auth.required && !is_public(&head.method, &head.path) && !carries_token {
        return Some(
            Response::error(401, "Missing or invalid API token")
                .with_header("WWW-Authenticate", "Bearer"),
        );
    }
    None
}

/// The macOS app's rules against web pages. The API serves local tools,
/// which send no browser headers or talk to 127.0.0.1 directly. Pages from
/// other sites, also through DNS rebinding, are refused even without a
/// token. Browser extensions send their own origin and pass; a cross-site
/// request passes with the token, which a page does not know.
fn browser_rejection(head: &http::Head, carries_token: bool) -> Option<&'static str> {
    if let Some(host) = head.header("host")
        && !is_loopback_host(host)
    {
        return Some("Requests must be addressed to 127.0.0.1 or localhost");
    }
    let origin = head.header("origin");
    if let Some(origin) = origin
        && !is_allowed_origin(origin)
    {
        return Some("Requests from web pages on other sites are not allowed");
    }
    let cross_site = head
        .header("sec-fetch-site")
        .is_some_and(|s| s.eq_ignore_ascii_case("cross-site"));
    if cross_site && !carries_token && !origin.is_some_and(is_loopback_web_origin) {
        return Some("Requests from web pages on other sites are not allowed");
    }
    None
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    is_loopback_name(name)
}

fn is_loopback_name(name: &str) -> bool {
    ["127.0.0.1", "localhost", "::1"]
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name))
}

/// Pages served from this computer, and origins that are not web pages,
/// such as browser extensions. `null` comes from sandboxed frames and local
/// files, which any site can make, so it does not pass.
fn is_allowed_origin(origin: &str) -> bool {
    let Some((scheme, _)) = origin.trim().split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return !scheme.is_empty();
    }
    is_loopback_web_origin(origin)
}

fn is_loopback_web_origin(origin: &str) -> bool {
    let Some((scheme, rest)) = origin.trim().split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    is_loopback_host(authority)
}

fn constant_time_equal(a: &[u8], b: &[u8]) -> bool {
    let mut difference = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        difference |= usize::from(x ^ y);
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use serde_json::json;

    use super::*;

    fn head(method: &str, path: &str, headers: &[(&str, &str)]) -> http::Head {
        http::Head {
            method: method.into(),
            path: path.into(),
            query: Vec::new(),
            headers: headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
        }
    }

    fn required() -> Auth {
        Auth {
            required: true,
            token: "secret".into(),
        }
    }

    fn status(response: Option<Response>) -> u16 {
        response.map_or(0, |r| r.status)
    }

    #[test]
    fn asks_for_the_token_except_for_the_status() {
        let auth = required();
        assert_eq!(status(check(&head("GET", "/v1/status", &[]), &auth)), 0);
        assert_eq!(status(check(&head("GET", "/v1/models", &[]), &auth)), 401);
        let bearer = [("authorization", "Bearer secret")];
        assert_eq!(status(check(&head("GET", "/v1/models", &bearer), &auth)), 0);
        let wrong = [("authorization", "Bearer secreT")];
        assert_eq!(
            status(check(&head("GET", "/v1/models", &wrong), &auth)),
            401
        );
        let header = [("x-typewhisper-api-token", "secret")];
        assert_eq!(
            status(check(&head("POST", "/v1/dictation/stop", &header), &auth)),
            0
        );
        let open = Auth {
            required: false,
            ..required()
        };
        assert_eq!(status(check(&head("GET", "/v1/models", &[]), &open)), 0);
    }

    #[test]
    fn tells_unknown_routes_from_wrong_methods() {
        let auth = required();
        assert_eq!(status(check(&head("GET", "/v1/nothing", &[]), &auth)), 404);
        assert_eq!(status(check(&head("POST", "/v1/status", &[]), &auth)), 405);
        assert_eq!(
            status(check(&head("OPTIONS", "/v1/models", &[]), &auth)),
            204
        );
    }

    #[test]
    fn knows_the_workflow_and_language_model_routes() {
        let auth = required();
        let bearer = [("authorization", "Bearer secret")];
        for (method, path) in [
            ("GET", "/v1/workflows"),
            ("POST", "/v1/workflows/run"),
            ("GET", "/v1/llm/models"),
            ("POST", "/v1/llm/process"),
            ("GET", "/v1/rules"),
            ("PUT", "/v1/rules/toggle"),
            ("GET", "/v1/profiles"),
            ("PUT", "/v1/profiles/toggle"),
        ] {
            assert_eq!(status(check(&head(method, path, &bearer), &auth)), 0);
            assert_eq!(status(check(&head(method, path, &[]), &auth)), 401);
            let wrong = if method == "GET" { "DELETE" } else { "GET" };
            assert_eq!(status(check(&head(wrong, path, &bearer), &auth)), 405);
        }
    }

    #[test]
    fn knows_the_history_routes() {
        let auth = required();
        let bearer = [("authorization", "Bearer secret")];
        for method in ["GET", "DELETE"] {
            assert_eq!(
                status(check(&head(method, "/v1/history", &bearer), &auth)),
                0
            );
            assert_eq!(status(check(&head(method, "/v1/history", &[]), &auth)), 401);
        }
        assert_eq!(
            status(check(&head("POST", "/v1/history", &bearer), &auth)),
            405
        );
    }

    #[test]
    fn refuses_web_pages_as_the_macos_app_does() {
        let auth = required();
        let token = ("authorization", "Bearer secret");
        let status_of =
            |headers: &[(&str, &str)]| status(check(&head("GET", "/v1/status", headers), &auth));
        assert_eq!(status_of(&[("host", "127.0.0.1:8978")]), 0);
        assert_eq!(status_of(&[("host", "localhost")]), 0);
        assert_eq!(status_of(&[("host", "[::1]:8978")]), 0);
        assert_eq!(status_of(&[("host", "evil.example:8978")]), 403);
        assert_eq!(status_of(&[("origin", "https://evil.example")]), 403);
        assert_eq!(status_of(&[("origin", "null")]), 403);
        assert_eq!(status_of(&[("origin", "http://localhost:3000")]), 0);
        assert_eq!(status_of(&[("origin", "chrome-extension://abcdef")]), 0);
        assert_eq!(status_of(&[("sec-fetch-site", "cross-site")]), 403);
        assert_eq!(status_of(&[("sec-fetch-site", "cross-site"), token]), 0);
        assert_eq!(
            status_of(&[
                ("sec-fetch-site", "cross-site"),
                ("origin", "http://127.0.0.1:5173")
            ]),
            0
        );
        assert_eq!(status_of(&[("sec-fetch-site", "same-origin")]), 0);
    }

    /// Sends `raw` to the server and returns the status and body.
    fn send(port: u16, raw: &[u8]) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.write_all(raw).unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        let status = out[9..12].parse().unwrap();
        let body = out
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_owned())
            .unwrap();
        (status, body)
    }

    fn server(auth: Auth) -> (Server, std::thread::JoinHandle<usize>) {
        let (jobs, inbox) = async_channel::unbounded::<Job>();
        let server = Server::start(0, Arc::new(RwLock::new(auth)), jobs, true).unwrap();
        // Answers each job with what it asked for, until the server goes.
        let worker = std::thread::spawn(move || {
            let mut answered = 0;
            while let Ok(job) = inbox.recv_blocking() {
                let request = &job.request;
                let reply = json!({
                    "path": request.head.path,
                    "body": String::from_utf8_lossy(&request.body),
                });
                let _ = job.reply.send_blocking(Response::json(200, &reply));
                answered += 1;
            }
            answered
        });
        (server, worker)
    }

    #[test]
    fn answers_over_loopback_after_the_checks() {
        let (server, worker) = server(required());
        let port = server.port();
        let (code, body) = send(port, b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(code, 200);
        assert!(body.contains("/v1/status"), "{body}");
        let (code, _) = send(port, b"GET /v1/models HTTP/1.1\r\n\r\n");
        assert_eq!(code, 401);
        // A client that waits for the interim answer before the body.
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .write_all(
                b"POST /v1/dictation/start HTTP/1.1\r\nAuthorization: Bearer secret\r\n\
                  Content-Length: 2\r\nExpect: 100-continue\r\n\r\n",
            )
            .unwrap();
        let mut interim = [0u8; 25];
        stream.read_exact(&mut interim).unwrap();
        assert_eq!(&interim, b"HTTP/1.1 100 Continue\r\n\r\n");
        stream.write_all(b"{}").unwrap();
        let mut out = String::new();
        stream.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 200 OK"));
        assert!(out.contains(r#""body":"{}""#));
        let (code, _) = send(
            port,
            b"POST /v1/transcribe HTTP/1.1\r\nAuthorization: Bearer secret\r\n\
              Content-Length: 999999999999\r\n\r\n",
        );
        assert_eq!(code, 413);
        let (code, _) = send(
            port,
            b"POST /v1/transcribe HTTP/1.1\r\nAuthorization: Bearer secret\r\n\
              Transfer-Encoding: chunked\r\n\r\n",
        );
        assert_eq!(code, 411);
        let (code, _) = send(port, b"nonsense\r\n\r\n");
        assert_eq!(code, 400);
        drop(server);
        // The port is free again.
        assert!(TcpListener::bind(("127.0.0.1", port)).is_ok());
        // The jobs channel closes with the server.
        assert_eq!(worker.join().unwrap(), 2);
    }
}
