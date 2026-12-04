//! The HTTP/1.1 the local API speaks, as the macOS app's server does: one
//! request per connection, a body only with `Content-Length`, and JSON
//! answers that close the connection.

use std::io::{self, Read, Write};
use std::time::Instant;

use serde_json::{Value, json};

/// The largest body the server takes, as on macOS.
pub const MAX_BODY: usize = 256 * 1024 * 1024;
/// The request line and the headers together.
const MAX_HEAD: usize = 32 * 1024;

/// The request line and the headers.
#[derive(Debug, Default, Clone)]
pub struct Head {
    pub method: String,
    /// Without the query.
    pub path: String,
    pub query: Vec<(String, String)>,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
}

impl Head {
    /// The first header of that name, trimmed.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn query(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The length of the body; `None` for a chunked body, which the server
    /// does not take.
    pub fn content_length(&self) -> Result<Option<usize>, ReadError> {
        if self
            .header("transfer-encoding")
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
        {
            return Ok(None);
        }
        match self.header("content-length") {
            None => Ok(Some(0)),
            Some(value) => value
                .parse::<usize>()
                .map(Some)
                .map_err(|_| ReadError::Malformed),
        }
    }

    /// The token sent as `Authorization: Bearer …` or in
    /// `X-TypeWhisper-API-Token`, as on macOS.
    pub fn token(&self) -> Option<&str> {
        let bearer = self.header("authorization").and_then(|value| {
            let (scheme, token) = value.split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then(|| token.trim())
                .filter(|t| !t.is_empty())
        });
        bearer.or_else(|| {
            self.header("x-typewhisper-api-token")
                .filter(|t| !t.is_empty())
        })
    }
}

#[derive(Debug, Default, Clone)]
pub struct Request {
    pub head: Head,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub enum ReadError {
    /// The client closed the connection before sending a request.
    Closed,
    Malformed,
    HeadTooLarge,
    /// The connection failed or timed out; nothing can answer it.
    Io,
}

impl From<io::Error> for ReadError {
    fn from(_: io::Error) -> Self {
        ReadError::Io
    }
}

/// Reads the request line and the headers. Returns them with the bytes that
/// came after them, the start of the body.
pub fn read_head(stream: &mut impl Read) -> Result<(Head, Vec<u8>), ReadError> {
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = find(&buffer, b"\r\n\r\n") {
            if end > MAX_HEAD {
                return Err(ReadError::HeadTooLarge);
            }
            let head = parse_head(&buffer[..end])?;
            return Ok((head, buffer[end + 4..].to_vec()));
        }
        if buffer.len() > MAX_HEAD {
            return Err(ReadError::HeadTooLarge);
        }
        let read = match stream.read(&mut chunk) {
            Ok(read) => read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if read == 0 {
            return Err(if buffer.is_empty() {
                ReadError::Closed
            } else {
                ReadError::Malformed
            });
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

/// Reads the rest of a body of `length` bytes, of which `start` came with
/// the head, until `deadline`.
pub fn read_body(
    stream: &mut impl Read,
    mut start: Vec<u8>,
    length: usize,
    deadline: Instant,
) -> io::Result<Vec<u8>> {
    start.truncate(length);
    let mut body = start;
    body.reserve(length - body.len());
    let mut chunk = vec![0u8; 64 * 1024];
    while body.len() < length {
        if Instant::now() > deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let wanted = (length - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..wanted]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(body)
}

fn parse_head(bytes: &[u8]) -> Result<Head, ReadError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ReadError::Malformed)?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or(ReadError::Malformed)?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err(ReadError::Malformed);
    };
    if method.is_empty() || !target.starts_with('/') {
        return Err(ReadError::Malformed);
    }
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, parse_query(query)),
        None => (target, Vec::new()),
    };
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        })
        .collect();
    Ok(Head {
        method: method.to_owned(),
        path: percent_decode(path),
        query,
        headers,
    })
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            Some((form_decode(name), form_decode(value)))
        })
        .collect()
}

fn form_decode(text: &str) -> String {
    percent_decode(&text.replace('+', " "))
}

/// Decodes `%XX`; a `%` without two hex digits stays as it is.
pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Encodes everything but unreserved characters, for a query value.
pub fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A part of a `multipart/form-data` body.
#[derive(Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub data: Vec<u8>,
}

/// The boundary of a `multipart/form-data` content type.
pub fn boundary(content_type: &str) -> Option<&str> {
    let (kind, parameters) = content_type.split_once(';')?;
    if !kind.trim().eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    parameters.split(';').find_map(|parameter| {
        let (name, value) = parameter.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| value.trim().trim_matches('"'))
            .filter(|b| !b.is_empty())
    })
}

/// The parts of a `multipart/form-data` body, as far as they are whole.
pub fn parse_multipart(body: &[u8], boundary: &str) -> Vec<Part> {
    let delimiter = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let Some(mut at) = find(body, &delimiter) else {
        return parts;
    };
    loop {
        at += delimiter.len();
        if body[at..].starts_with(b"--") {
            break;
        }
        // The line break after the delimiter.
        let Some(start) = body[at..].starts_with(b"\r\n").then_some(at + 2) else {
            break;
        };
        let Some(head_end) = find(&body[start..], b"\r\n\r\n").map(|e| start + e) else {
            break;
        };
        let data_start = head_end + 4;
        let Some(next) = find(&body[data_start..], &delimiter).map(|n| data_start + n) else {
            break;
        };
        // The line break before the next delimiter belongs to it.
        let data_end = next.saturating_sub(2).max(data_start);
        if let Ok(head) = std::str::from_utf8(&body[start..head_end]) {
            let mut part = Part {
                name: String::new(),
                filename: None,
                content_type: None,
                data: body[data_start..data_end].to_vec(),
            };
            for line in head.split("\r\n") {
                let Some((name, value)) = line.split_once(':') else {
                    continue;
                };
                match name.trim().to_ascii_lowercase().as_str() {
                    "content-disposition" => {
                        part.name = disposition_parameter(value, "name").unwrap_or_default();
                        part.filename = disposition_parameter(value, "filename");
                    }
                    "content-type" => part.content_type = Some(value.trim().to_owned()),
                    _ => {}
                }
            }
            parts.push(part);
        }
        at = next;
    }
    parts
}

fn disposition_parameter(value: &str, name: &str) -> Option<String> {
    value.split(';').skip(1).find_map(|parameter| {
        let (key, value) = parameter.split_once('=')?;
        (key.trim() == name).then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// An answer to a request.
#[derive(Debug, Clone, PartialEq)]
pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub headers: Vec<(&'static str, String)>,
}

impl Response {
    pub fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: serde_json::to_vec(value).unwrap_or_default(),
            headers: Vec::new(),
        }
    }

    pub fn text(status: u16, text: &str) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            body: text.as_bytes().to_vec(),
            headers: Vec::new(),
        }
    }

    /// `{"error": {"code": …, "message": …}}`, as on macOS and Windows.
    pub fn error(status: u16, message: &str) -> Self {
        Self::coded_error(status, error_code(status), message)
    }

    /// An error with a code of its own, such as `workflow_not_found`, as
    /// macOS answers its routes for workflows and language models.
    pub fn coded_error(status: u16, code: &str, message: &str) -> Self {
        Self::json(
            status,
            &json!({"error": {"code": code, "message": message}}),
        )
    }

    pub fn no_content() -> Self {
        Self {
            status: 204,
            content_type: "text/plain",
            body: Vec::new(),
            headers: Vec::new(),
        }
    }

    pub fn with_header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_owned()));
        self
    }

    pub fn write_to(&self, stream: &mut impl Write) -> io::Result<()> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
            self.status,
            reason(self.status),
            self.content_type,
            self.body.len()
        );
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("Connection: close\r\n\r\n");
        stream.write_all(head.as_bytes())?;
        stream.write_all(&self.body)?;
        stream.flush()
    }
}

/// The codes of the macOS and Windows apps.
fn error_code(status: u16) -> &'static str {
    match status {
        400 => "bad_request",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "payload_too_large",
        503 => "service_unavailable",
        _ => "error",
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

/// `true`, `1`, `yes`, `on` and their opposites, as on macOS.
pub fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_request_with_query_headers_and_the_start_of_its_body() {
        let raw = b"POST /v1/transcribe?await_download=1&q=meeting+notes%21 HTTP/1.1\r\n\
            Host: 127.0.0.1:8978\r\nContent-Length: 5\r\nAuthorization: Bearer abc\r\n\r\nhel";
        let (head, rest) = read_head(&mut &raw[..]).unwrap();
        assert_eq!(head.method, "POST");
        assert_eq!(head.path, "/v1/transcribe");
        assert_eq!(head.query("await_download"), Some("1"));
        assert_eq!(head.query("q"), Some("meeting notes!"));
        assert_eq!(head.header("host"), Some("127.0.0.1:8978"));
        assert_eq!(head.content_length().unwrap(), Some(5));
        assert_eq!(head.token(), Some("abc"));
        assert_eq!(rest, b"hel");
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        let body = read_body(&mut &b"lo"[..], rest, 5, deadline).unwrap();
        assert_eq!(body, b"hello");
    }

    #[test]
    fn takes_the_token_header_and_rejects_bad_requests() {
        let raw = b"GET / HTTP/1.1\r\nX-TypeWhisper-API-Token:  xyz \r\n\r\n";
        assert_eq!(read_head(&mut &raw[..]).unwrap().0.token(), Some("xyz"));
        let raw = b"GET / HTTP/1.1\r\nAuthorization: Basic abc\r\n\r\n";
        assert_eq!(read_head(&mut &raw[..]).unwrap().0.token(), None);
        assert!(matches!(read_head(&mut &b""[..]), Err(ReadError::Closed)));
        assert!(matches!(
            read_head(&mut &b"GET\r\n\r\n"[..]),
            Err(ReadError::Malformed)
        ));
        let raw = b"POST / HTTP/1.1\r\nContent-Length: x\r\n\r\n";
        assert!(
            read_head(&mut &raw[..])
                .unwrap()
                .0
                .content_length()
                .is_err()
        );
        let raw = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n";
        assert_eq!(
            read_head(&mut &raw[..])
                .unwrap()
                .0
                .content_length()
                .unwrap(),
            None
        );
        let long = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD + 10));
        assert!(matches!(
            read_head(&mut long.as_bytes()),
            Err(ReadError::HeadTooLarge)
        ));
    }

    #[test]
    fn a_body_that_ends_early_fails() {
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        assert!(read_body(&mut &b"ab"[..], Vec::new(), 5, deadline).is_err());
    }

    #[test]
    fn parses_multipart_forms() {
        let body = b"--XyZ\r\n\
            Content-Disposition: form-data; name=\"file\"; filename=\"a b.wav\"\r\n\
            Content-Type: audio/wav\r\n\r\n\
            RIFF\r\n--not\r\n\
            --XyZ\r\n\
            Content-Disposition: form-data; name=\"language_hint\"\r\n\r\n\
            de\r\n\
            --XyZ\r\n\
            Content-Disposition: form-data; name=\"language_hint\"\r\n\r\n\
            en\r\n\
            --XyZ--\r\n";
        let boundary = boundary("multipart/form-data; boundary=\"XyZ\"").unwrap();
        let parts = parse_multipart(body, boundary);
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0].name, "file");
        assert_eq!(parts[0].filename.as_deref(), Some("a b.wav"));
        assert_eq!(parts[0].content_type.as_deref(), Some("audio/wav"));
        assert_eq!(parts[0].data, b"RIFF\r\n--not");
        assert_eq!(parts[1].data, b"de");
        assert_eq!(parts[2].data, b"en");
        assert_eq!(boundary_of("application/json"), None);
    }

    fn boundary_of(content_type: &str) -> Option<&str> {
        boundary(content_type)
    }

    #[test]
    fn writes_errors_as_the_other_apps_do() {
        let mut out = Vec::new();
        Response::error(401, "Missing or invalid API token")
            .with_header("WWW-Authenticate", "Bearer")
            .write_to(&mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(text.contains("WWW-Authenticate: Bearer\r\n"));
        assert!(text.contains("Connection: close\r\n"));
        assert!(text.ends_with(
            r#"{"error":{"code":"unauthorized","message":"Missing or invalid API token"}}"#
        ));
    }

    #[test]
    fn encodes_and_decodes_query_values() {
        assert_eq!(percent_encode("a b/ü"), "a%20b%2F%C3%BC");
        assert_eq!(percent_decode("a%20b%2F%C3%BC%zz"), "a b/ü%zz");
        assert_eq!(parse_bool(" Yes "), Some(true));
        assert_eq!(parse_bool("off"), Some(false));
        assert_eq!(parse_bool("maybe"), None);
    }
}
