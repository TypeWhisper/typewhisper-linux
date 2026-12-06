//! The WebSocket of a live session: opening it with a deadline, TLS from the
//! same roots as the HTTP requests, and the reads and writes of the exchange,
//! which wait at most a moment and never take a signal for a failure.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tungstenite::client::IntoClientRequest;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// How long connecting to one of the server's addresses may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the server has to answer the upgrade, and a blocking read or
/// write before the exchange, within the deadline.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// The Windows app refuses larger messages.
pub const MAX_MESSAGE: usize = 1 << 20;

/// An open live connection.
pub type Socket = WebSocket<MaybeTlsStream<Retrying>>;

/// A TCP stream that repeats a read or write a signal interrupted. With a
/// timeout on the socket, Linux does not restart them after the process was
/// stopped and continued, as by SIGSTOP and SIGCONT, see signal(7); without
/// this, TLS and the WebSocket took the `EINTR` for a broken connection.
///
/// While the connection opens, each read and write waits at most until its
/// deadline, and afterwards each read of a message, see [`read_within`]: TLS
/// and the WebSocket read on as long as data comes, so a server that sends
/// a message a few bytes at a time would otherwise hold them past it.
#[derive(Debug)]
pub struct Retrying {
    stream: TcpStream,
    opening_by: Option<Instant>,
    /// When the read of the current message gives up, once the connection
    /// is open.
    reading_by: Option<Instant>,
}

impl Retrying {
    /// Sets the socket's timeout of a read or write to the time left until
    /// `deadline`; a timeout once it has passed.
    fn bound(
        &self,
        deadline: Option<Instant>,
        set: fn(&TcpStream, Option<Duration>) -> io::Result<()>,
    ) -> io::Result<()> {
        let Some(deadline) = deadline else {
            return Ok(());
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        set(&self.stream, Some(left.min(READY_TIMEOUT)))
    }
}

impl Read for Retrying {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            self.bound(
                self.opening_by.or(self.reading_by),
                TcpStream::set_read_timeout,
            )?;
            match self.stream.read(buffer) {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                other => return other,
            }
        }
    }
}

impl Write for Retrying {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            self.bound(self.opening_by, TcpStream::set_write_timeout)?;
            match self.stream.write(bytes) {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                other => return other,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        loop {
            match self.stream.flush() {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                other => return other,
            }
        }
    }
}

/// Why a connection could not open or broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketError {
    /// The server answered the upgrade with an HTTP error status.
    Status { status: u16, body: String },
    /// A step took longer than its time.
    Timeout,
    /// The network or TLS failed, with the system's reason.
    Network(String),
    /// The address or a header cannot be sent; the English text says which.
    Invalid(&'static str),
    /// The WebSocket broke in another way, as by a protocol violation.
    Broken,
}

/// The text for an address that cannot be used.
pub const INVALID_URL: &str =
    "Enter an HTTP or HTTPS server URL without credentials, a query, or a fragment.";
/// The text for a key that cannot go in a header.
pub const INVALID_KEY: &str = "The API key contains characters that cannot be sent.";

impl From<tungstenite::Error> for SocketError {
    fn from(error: tungstenite::Error) -> Self {
        match error {
            tungstenite::Error::Http(response) => {
                let body = response
                    .body()
                    .as_deref()
                    .map(String::from_utf8_lossy)
                    .unwrap_or_default()
                    .into_owned();
                SocketError::Status {
                    status: response.status().as_u16(),
                    body,
                }
            }
            tungstenite::Error::Io(e) if waits(&e) => SocketError::Timeout,
            tungstenite::Error::Io(e) => SocketError::Network(e.to_string()),
            tungstenite::Error::Tls(e) => SocketError::Network(e.to_string()),
            _ => SocketError::Broken,
        }
    }
}

/// The host and port of a `ws` or `wss` address, for addresses the plugin
/// itself builds; IPv6 hosts lose their brackets.
pub fn host_and_port(url: &str) -> Result<(String, u16), SocketError> {
    let request = url
        .into_client_request()
        .map_err(|_| SocketError::Invalid(INVALID_URL))?;
    let uri = request.uri();
    let host = uri
        .host()
        .filter(|h| !h.is_empty())
        .ok_or(SocketError::Invalid(INVALID_URL))?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = uri
        .port_u16()
        .unwrap_or(if uri.scheme_str() == Some("wss") {
            443
        } else {
            80
        });
    Ok((host.to_owned(), port))
}

/// Opens the WebSocket at `url`, on `host` and `port`, with `headers`, by
/// `deadline`: a connect timeout for each address, and the server's answer
/// within [`READY_TIMEOUT`] and the deadline.
pub fn connect(
    url: &str,
    host: &str,
    port: u16,
    headers: &[(&'static str, String)],
    deadline: Instant,
) -> Result<Socket, SocketError> {
    let addresses = resolve(host, port, deadline)?;
    let mut last_error = None;
    let mut stream = None;
    for address in addresses {
        let left = time_left(deadline)?;
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT.min(left)) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(e) => last_error = Some(e),
        }
    }
    let stream = stream.ok_or_else(|| {
        SocketError::Network(last_error.map_or_else(|| "no address".to_owned(), |e| e.to_string()))
    })?;
    stream
        .set_nodelay(true)
        .map_err(|e| SocketError::Network(e.to_string()))?;

    let mut request = url
        .into_client_request()
        .map_err(|_| SocketError::Invalid(INVALID_URL))?;
    for (name, value) in headers {
        let value = value
            .parse()
            .map_err(|_| SocketError::Invalid(INVALID_KEY))?;
        request.headers_mut().insert(*name, value);
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let opening = Retrying {
        stream,
        opening_by: Some(deadline),
        reading_by: None,
    };
    let mut socket = match tungstenite::client_tls_with_config(request, opening, Some(config), None)
    {
        Ok((socket, _)) => socket,
        Err(tungstenite::HandshakeError::Failure(error)) => return Err(error.into()),
        Err(tungstenite::HandshakeError::Interrupted(_)) => return Err(SocketError::Timeout),
    };
    // The session's own steps set their times from here on; until they do,
    // a read or write waits as long as it may while the session opens.
    let timeout = READY_TIMEOUT.min(time_left(deadline)?);
    if let Some(retrying) = retrying(&mut socket) {
        retrying.opening_by = None;
    }
    set_timeouts(&socket, timeout);
    Ok(socket)
}

/// The TCP stream under TLS and the WebSocket.
fn retrying(socket: &mut Socket) -> Option<&mut Retrying> {
    match socket.get_mut() {
        MaybeTlsStream::Plain(stream) => Some(stream),
        MaybeTlsStream::Rustls(stream) => Some(stream.get_mut()),
        _ => None,
    }
}

/// Reads the next message, for `wait` at most in all, not only for each
/// wait for data: a message that comes a few bytes at a time would
/// otherwise hold the session's checks, such as its heartbeat and whether
/// the plugin dropped it, until its last byte. A message the time cuts
/// short goes on with the next read.
pub fn read_within(socket: &mut Socket, wait: Duration) -> tungstenite::Result<Message> {
    if let Some(retrying) = retrying(socket) {
        retrying.reading_by = Some(Instant::now() + wait);
    }
    let read = socket.read();
    if let Some(retrying) = retrying(socket) {
        retrying.reading_by = None;
    }
    read
}

/// The server's addresses. A lookup takes no timeout, so it runs in a thread
/// of its own, which the session leaves behind at the deadline.
fn resolve(host: &str, port: u16, deadline: Instant) -> Result<Vec<SocketAddr>, SocketError> {
    let (found, addresses) = mpsc::channel();
    let host = host.to_owned();
    std::thread::Builder::new()
        .name("realtime-lookup".into())
        .spawn(move || {
            let looked_up = (host.as_str(), port).to_socket_addrs();
            let _ = found.send(looked_up.map(Iterator::collect));
        })
        .map_err(|e| SocketError::Network(e.to_string()))?;
    match addresses.recv_timeout(time_left(deadline)?) {
        Ok(addresses) => addresses.map_err(|e| SocketError::Network(e.to_string())),
        Err(_) => Err(SocketError::Timeout),
    }
}

/// The time until `deadline`; a timeout once it has passed.
pub fn time_left(deadline: Instant) -> Result<Duration, SocketError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(SocketError::Timeout)
    } else {
        Ok(left)
    }
}

/// Sends `message` during the exchange; false while the connection takes
/// nothing. The message then stays queued for the next write or flush, and
/// the heartbeat decides when the connection is gone.
pub fn queue<S: Read + Write>(
    socket: &mut WebSocket<S>,
    message: Message,
) -> Result<bool, SocketError> {
    match socket.send(message) {
        Ok(()) => Ok(true),
        Err(tungstenite::Error::Io(e)) if waits(&e) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Writes what is still queued; true once the connection took all of it.
pub fn flushed<S: Read + Write>(socket: &mut WebSocket<S>) -> Result<bool, SocketError> {
    match socket.flush() {
        Ok(()) => Ok(true),
        Err(tungstenite::Error::Io(e)) if waits(&e) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The connection took or had nothing within its timeout, or a signal
/// interrupted the call, which the next one repeats.
pub fn waits(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

/// The TCP stream under the WebSocket and TLS.
pub fn tcp(socket: &Socket) -> Option<&TcpStream> {
    match socket.get_ref() {
        MaybeTlsStream::Plain(stream) => Some(&stream.stream),
        MaybeTlsStream::Rustls(stream) => Some(&stream.get_ref().stream),
        _ => None,
    }
}

/// Sets the time a read and a write of the exchange wait at most.
pub fn set_timeouts(socket: &Socket, timeout: Duration) {
    if let Some(stream) = tcp(socket) {
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_gives_up_by_its_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // A server that takes the connection and never answers the handshake.
        std::thread::spawn(move || {
            let held = listener.accept();
            std::thread::sleep(Duration::from_secs(5));
            drop(held);
        });
        let started = Instant::now();
        let url = format!("ws://127.0.0.1:{port}/v1/realtime");
        let opened = connect(
            &url,
            "127.0.0.1",
            port,
            &[],
            started + Duration::from_millis(300),
        );
        assert!(opened.is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // A deadline that has passed tries nothing.
        assert_eq!(
            connect(&url, "127.0.0.1", port, &[], Instant::now()).err(),
            Some(SocketError::Timeout)
        );
    }

    #[test]
    fn a_server_that_answers_a_byte_at_a_time_does_not_hold_the_opening() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // A server that begins its answer to the upgrade and then sends one
        // byte every 50 ms, for five seconds, never ending the headers.
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = [0; 2048];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nX-Pad: ");
            for _ in 0..100 {
                if stream.write_all(b"a").is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let started = Instant::now();
        let url = format!("ws://127.0.0.1:{port}/v1/realtime");
        let opened = connect(
            &url,
            "127.0.0.1",
            port,
            &[],
            started + Duration::from_millis(300),
        );
        assert_eq!(opened.err(), Some(SocketError::Timeout));
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn reads_the_host_and_port_of_an_address() {
        assert_eq!(
            host_and_port("wss://api.deepgram.com/v1/listen?model=nova-3").unwrap(),
            ("api.deepgram.com".to_owned(), 443)
        );
        assert_eq!(
            host_and_port("ws://127.0.0.1:8080/v2").unwrap(),
            ("127.0.0.1".to_owned(), 8080)
        );
        assert_eq!(
            host_and_port("ws://[::1]:9/x").unwrap(),
            ("::1".to_owned(), 9)
        );
        assert!(host_and_port("not a url").is_err());
    }

    /// A stream whose every other call a signal interrupts.
    struct Jumpy {
        interrupt: bool,
        input: io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Jumpy {
        fn interrupted(&mut self) -> bool {
            self.interrupt = !self.interrupt;
            !self.interrupt
        }
    }

    impl Read for Jumpy {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.interrupted() {
                return Err(ErrorKind::Interrupted.into());
            }
            self.input.read(buffer)
        }
    }

    impl Write for Jumpy {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.interrupted() {
                return Err(ErrorKind::Interrupted.into());
            }
            self.written.extend_from_slice(&bytes[..bytes.len().min(3)]);
            Ok(bytes.len().min(3))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_signal_during_the_exchange_is_no_failure() {
        use tungstenite::protocol::Role;

        // What the server sent: one text message.
        let mut sent = Vec::new();
        {
            let mut server =
                WebSocket::from_raw_socket(io::Cursor::new(&mut sent), Role::Server, None);
            server.send(Message::Text("hello".into())).unwrap();
        }
        let jumpy = Jumpy {
            interrupt: false,
            input: io::Cursor::new(sent),
            written: Vec::new(),
        };
        let mut socket = WebSocket::from_raw_socket(jumpy, Role::Client, None);
        // Each interrupted call counts as waiting; the next one goes on
        // where it stopped.
        let mut read = None;
        for _ in 0..20 {
            match socket.read() {
                Ok(message) => {
                    read = Some(message);
                    break;
                }
                Err(tungstenite::Error::Io(e)) => assert!(waits(&e), "{e}"),
                Err(other) => panic!("{other}"),
            }
        }
        assert_eq!(read, Some(Message::Text("hello".into())));
        let mut taken = queue(&mut socket, Message::Text("audio".into())).unwrap();
        for _ in 0..20 {
            if taken {
                break;
            }
            taken = flushed(&mut socket).unwrap();
        }
        assert!(taken);
        let written = std::mem::take(&mut socket.get_mut().written);
        let mut server = WebSocket::from_raw_socket(io::Cursor::new(written), Role::Server, None);
        assert_eq!(server.read().unwrap(), Message::Text("audio".into()));
    }
}
