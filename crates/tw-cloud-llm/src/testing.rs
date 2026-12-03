use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

use serde_json::{Value, json};
use tw_plugin_protocol::{Frame, read_frame, write_frame};

use crate::{Service, serve};

/// What the stand-in received: the request line and headers, and the body.
pub struct Received {
    pub head: String,
    pub body: Vec<u8>,
}

impl Received {
    /// A header's value; names compare without case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// A local server that answers each request with the next of `answers`
/// (status line and JSON body) and reports what it got. Returns its
/// address, such as `http://127.0.0.1:4711`.
pub fn fake_service(answers: Vec<(&'static str, String)>) -> (String, mpsc::Receiver<Received>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sent, received) = mpsc::channel();
    std::thread::spawn(move || {
        for (status, body) in answers {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                head.push_str(&line);
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let length: usize = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse().unwrap())
                })
                .unwrap_or(0);
            let mut content = vec![0; length];
            reader.read_exact(&mut content).unwrap();
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader.get_mut().write_all(answer.as_bytes()).unwrap();
            let _ = sent.send(Received {
                head,
                body: content,
            });
        }
    });
    (url, received)
}

/// Sends `requests` (method and params) through the plugin's own loop, as
/// the host would, and returns the replies.
pub fn exchange<S: Service + Clone + Send + 'static>(
    service: S,
    requests: &[(&str, Value)],
) -> Vec<Value> {
    let mut input = Vec::new();
    for (id, (method, params)) in requests.iter().enumerate() {
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        write_frame(&mut input, &Frame::Json(message)).unwrap();
    }
    let mut output = Vec::new();
    serve(&mut input.as_slice(), &mut output, service).unwrap();
    let mut reader = output.as_slice();
    let mut replies = Vec::new();
    while let Some(frame) = read_frame(&mut reader).unwrap() {
        match frame {
            Frame::Json(reply) => replies.push(reply),
            Frame::Pcm(_) => panic!("a language model plugin sends no audio"),
        }
    }
    replies
}
