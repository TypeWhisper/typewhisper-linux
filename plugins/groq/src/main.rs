//! Groq's hosted Whisper models as a TypeWhisper plugin process, and its
//! language models for workflows.
//!
//! The host gives the plugin the API key and the chosen model with
//! `settings.update`, after `initialize` and whenever the user changes them.
//! Each dictation goes to Groq's OpenAI-style endpoint as a 16 kHz WAV file, as
//! in the Windows app, or to its translation endpoint for a translation into
//! English. A workflow's text goes to Groq's chat completions, as on macOS;
//! the plugin keeps the list of Groq's language models in its data folder.

mod language_models;

use std::io::{self, Write};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tw_cloud_llm::LanguageModels;
use tw_openai_transcription::{self as openai, ErrorKind};
use tw_plugin_protocol::{
    CAPABILITY_LLM, CAPABILITY_SETTINGS, ErrorData, Frame, LLM_PROCESS, PROTOCOL_VERSION,
    PluginSettings, SETTINGS_UPDATE, TranscriptionOptions, error_kind, read_frame, write_frame,
};

use crate::language_models::GroqChat;

const PLUGIN_ID: &str = "com.typewhisper.groq";
const ENDPOINT: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
/// The secret and the setting of the macOS plugin.
const API_KEY: &str = "api-key";
const SELECTED_MODEL: &str = "selectedModel";
/// Groq's limit for an uploaded file, about 13 minutes of audio.
const MAXIMUM_UPLOAD_BYTES: usize = 25_000_000;
/// Time for the request besides the length of the audio, so that the plugin
/// gives up before the host's watchdog does: the host allows 30 seconds plus
/// the length of the audio.
const REQUEST_TIME: Duration = Duration::from_secs(25);

struct Model {
    id: &'static str,
    name: &'static str,
    /// Groq translates with Large V3 only; its model table says no for Turbo.
    translates: bool,
}

/// The models of the macOS and Windows plugins, in their order. The first is
/// their default.
const MODELS: &[Model] = &[
    Model {
        id: "whisper-large-v3",
        name: "Whisper Large V3",
        translates: true,
    },
    Model {
        id: "whisper-large-v3-turbo",
        name: "Whisper Large V3 Turbo",
        translates: false,
    },
];

/// JSON-RPC error code of a failed transcription; `data.kind` says why.
const TRANSCRIPTION_FAILED: i64 = -32020;

type RpcError = (i64, String, Option<&'static str>);
type RpcResult = Result<Value, RpcError>;

struct Plugin {
    endpoint: String,
    api_key: Option<String>,
    model: &'static Model,
    /// The request ID, language and prompt of the open request, and its audio.
    pending: Option<Pending>,
    /// Groq's language models, with the same key.
    llm: LanguageModels<GroqChat>,
}

struct Pending {
    request_id: Value,
    options: TranscriptionOptions,
    samples: Vec<f32>,
}

fn find_model(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id)
}

impl Plugin {
    fn new(endpoint: &str) -> Self {
        Self::with_chat(endpoint, GroqChat::default())
    }

    fn with_chat(endpoint: &str, chat: GroqChat) -> Self {
        Self {
            endpoint: endpoint.to_owned(),
            api_key: None,
            model: &MODELS[0],
            pending: None,
            llm: LanguageModels::new(chat),
        }
    }

    /// Answers a request: a workflow's text, with the service's own reason
    /// in a failure, or any other request.
    fn answer(&mut self, method: &str, params: &Value) -> Result<Value, Value> {
        if method == LLM_PROCESS {
            let answer = self.llm.process(params).map_err(|error| {
                eprintln!("Groq: {error}");
                error.to_rpc()
            });
            self.llm.refresh_models();
            return answer;
        }
        self.handle(method, params).map_err(rpc_error)
    }

    fn handle(&mut self, method: &str, params: &Value) -> RpcResult {
        match method {
            "initialize" => {
                if params["protocolVersion"].as_u64() != Some(u64::from(PROTOCOL_VERSION)) {
                    return Err((-32000, "unsupported protocol version".into(), None));
                }
                let models: Vec<Value> = MODELS
                    .iter()
                    .enumerate()
                    .map(|(i, m)| {
                        json!({
                            "id": m.id, "name": m.name, "recommended": i == 0,
                            "supportsTranslation": m.translates,
                            // A cloud model needs no download.
                            "sizeBytes": 0, "installed": true
                        })
                    })
                    .collect();
                self.llm.initialize(params);
                // Both models know Whisper's languages and take one of them.
                Ok(json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "pluginId": PLUGIN_ID,
                    "capabilities": ["transcription", CAPABILITY_LLM, CAPABILITY_SETTINGS],
                    "supportedLanguages": openai::WHISPER_LANGUAGES,
                    "supportsTranslation": true,
                    "models": models,
                    "llmProviders": [self.llm.provider()]
                }))
            }
            SETTINGS_UPDATE => {
                let settings: PluginSettings = serde_json::from_value(params.clone())
                    .map_err(|e| (-32602, format!("invalid settings: {e}"), None))?;
                self.api_key = settings.secret(API_KEY).map(str::to_owned);
                let selected = settings.values.get(SELECTED_MODEL).and_then(Value::as_str);
                if let Some(model) = selected.and_then(find_model) {
                    self.model = model;
                }
                self.llm.configure(&settings);
                Ok(json!({
                    "configured": self.api_key.is_some(),
                    "llmProviders": [self.llm.provider()]
                }))
            }
            // Cloud models are always there.
            "models.download" => Ok(json!({"installed": true})),
            "transcription.loadModel" => {
                if let Some(id) = params["modelId"].as_str() {
                    self.model = find_model(id)
                        .ok_or_else(|| (-32001, format!("unknown model {id}"), None))?;
                }
                if self.api_key.is_none() {
                    return Err(not_configured());
                }
                Ok(json!({"loadMs": 0}))
            }
            "transcription.begin" => {
                let options = serde_json::from_value(params.clone())
                    .map_err(|e| (-32602, format!("invalid request: {e}"), None))?;
                self.pending = Some(Pending {
                    request_id: params["requestId"].clone(),
                    options,
                    samples: Vec::new(),
                });
                Ok(json!({}))
            }
            "transcription.end" => {
                let pending =
                    self.pending
                        .take()
                        .ok_or((-32003, "no open request".to_string(), None))?;
                self.transcribe(pending)
            }
            "shutdown" => Ok(json!({})),
            other => Err((-32601, format!("unknown method {other}"), None)),
        }
    }

    fn transcribe(&self, pending: Pending) -> RpcResult {
        let api_key = self.api_key.as_deref().ok_or_else(not_configured)?;
        let started = Instant::now();
        let wav = openai::encode_wav(&pending.samples, MAXIMUM_UPLOAD_BYTES).map_err(|e| {
            if e.kind == ErrorKind::RequestTooLarge {
                // The text of the Windows app's Groq engine.
                let message =
                    "Recording exceeds Groq's 25 MB upload limit. Use a shorter recording.";
                (
                    TRANSCRIPTION_FAILED,
                    message.to_owned(),
                    Some(e.kind.name()),
                )
            } else {
                failure(e)
            }
        })?;
        let audio = Duration::from_millis(
            pending.samples.len() as u64 * 1000 / u64::from(openai::SAMPLE_RATE),
        );
        let options = &pending.options;
        // A translation goes to its own endpoint and, as on the Mac, without
        // the spoken language.
        let (url, language) = if options.translate {
            (translation_url(&self.endpoint), None)
        } else {
            (self.endpoint.clone(), options.language.as_deref())
        };
        let request = openai::Request {
            url: &url,
            api_key: Some(api_key),
            model: self.model.id,
            language,
            prompt: options.prompt.as_deref(),
            response_format: "verbose_json",
        };
        let mut transcript =
            openai::transcribe(&request, &wav, REQUEST_TIME + audio).map_err(failure)?;
        openai::drop_trailing_thank_you(&mut transcript);
        Ok(json!({
            "requestId": pending.request_id,
            "text": transcript.text,
            "language": transcript.language.as_deref().map(openai::language_code),
            "noSpeechProbability": transcript.no_speech_probability(),
            "segments": transcript.timed_segments(),
            "audioMs": audio.as_millis() as u64,
            "decodeMs": started.elapsed().as_millis() as u64
        }))
    }
}

/// Groq's translation endpoint next to its transcription endpoint.
fn translation_url(transcription: &str) -> String {
    match transcription.strip_suffix("/transcriptions") {
        Some(base) => format!("{base}/translations"),
        None => transcription.to_owned(),
    }
}

fn not_configured() -> RpcError {
    (
        TRANSCRIPTION_FAILED,
        "An API key is required for transcription.".into(),
        Some(error_kind::NOT_CONFIGURED),
    )
}

/// The service's error as a JSON-RPC error. The details go to the log; they
/// never hold the key.
fn failure(error: openai::Error) -> RpcError {
    eprintln!("Groq: {error}");
    (TRANSCRIPTION_FAILED, error.message, Some(error.kind.name()))
}

/// The JSON-RPC `error` member.
fn rpc_error((code, message, kind): RpcError) -> Value {
    let mut error = json!({"code": code, "message": message});
    if let Some(kind) = kind {
        error["data"] = json!(ErrorData {
            kind: kind.into(),
            detail: None,
        });
    }
    error
}

fn reply(id: Value, result: Result<Value, Value>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
}

fn serve(
    input: &mut impl io::Read,
    output: &mut impl Write,
    plugin: &mut Plugin,
) -> io::Result<()> {
    while let Some(frame) = read_frame(input)? {
        let message = match frame {
            Frame::Pcm(samples) => {
                if let Some(pending) = plugin.pending.as_mut() {
                    pending.samples.extend(samples);
                }
                continue;
            }
            Frame::Json(message) => message,
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = plugin.answer(&method, &params);
        write_frame(output, &Frame::Json(reply(id, result)))?;
        if method == "shutdown" {
            break;
        }
    }
    Ok(())
}

fn main() -> io::Result<()> {
    serve(
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
        &mut Plugin::new(ENDPOINT),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn initialize(plugin: &mut Plugin) -> Value {
        plugin
            .handle("initialize", &json!({"protocolVersion": PROTOCOL_VERSION}))
            .unwrap()
    }

    fn configure(plugin: &mut Plugin, settings: Value) -> Value {
        plugin.handle(SETTINGS_UPDATE, &settings).unwrap()
    }

    #[test]
    fn lists_the_models_and_takes_settings() {
        let mut plugin = Plugin::new(ENDPOINT);
        let info = initialize(&mut plugin);
        assert_eq!(info["pluginId"], PLUGIN_ID);
        assert_eq!(
            info["capabilities"],
            json!(["transcription", "llm", "settings"])
        );
        let ids: Vec<&str> = info["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["whisper-large-v3", "whisper-large-v3-turbo"]);
        assert_eq!(info["models"][0]["recommended"], true);
        assert_eq!(info["models"][1]["installed"], true);
        let languages = tw_plugin_protocol::SpokenLanguages::from_json(&info);
        assert_eq!(languages.supported_languages.unwrap().len(), 100);
        assert!(languages.accepts_language && !languages.accepts_language_hints);
        assert!(languages.supports_translation);
        assert_eq!(info["models"][0]["supportsTranslation"], true);
        assert_eq!(info["models"][1]["supportsTranslation"], false);

        let answer = configure(
            &mut plugin,
            json!({"values": {"selectedModel": "whisper-large-v3-turbo"}, "secrets": {"api-key": " gsk_x "}}),
        );
        assert_eq!(answer["configured"], true);
        assert_eq!(plugin.api_key.as_deref(), Some("gsk_x"));
        assert_eq!(plugin.model.id, "whisper-large-v3-turbo");
        // An unknown model keeps the current one; a later update without a key removes it.
        let answer = configure(&mut plugin, json!({"values": {"selectedModel": "nope"}}));
        assert_eq!(answer["configured"], false);
        assert_eq!(plugin.model.id, "whisper-large-v3-turbo");
        assert_eq!(plugin.api_key, None);
    }

    #[test]
    fn needs_a_key_before_it_transcribes() {
        let mut plugin = Plugin::new(ENDPOINT);
        initialize(&mut plugin);
        let error = plugin
            .handle(
                "transcription.loadModel",
                &json!({"modelId": "whisper-large-v3"}),
            )
            .unwrap_err();
        assert_eq!(error.2, Some(error_kind::NOT_CONFIGURED));
        let error = plugin
            .handle(
                "transcription.loadModel",
                &json!({"modelId": "whisper-large-v4"}),
            )
            .unwrap_err();
        assert_eq!(error.0, -32001);

        configure(&mut plugin, json!({"secrets": {"api-key": "gsk_x"}}));
        plugin
            .handle(
                "transcription.loadModel",
                &json!({"modelId": "whisper-large-v3-turbo"}),
            )
            .unwrap();
        assert_eq!(plugin.model.id, "whisper-large-v3-turbo");
    }

    #[test]
    fn refuses_recordings_over_the_upload_limit_before_sending() {
        // The endpoint does not exist, so a request would fail with a network error.
        let mut plugin = Plugin::new("http://127.0.0.1:9/never");
        initialize(&mut plugin);
        configure(&mut plugin, json!({"secrets": {"api-key": "gsk_x"}}));
        plugin
            .handle("transcription.begin", &json!({"requestId": "a"}))
            .unwrap();
        plugin.pending.as_mut().unwrap().samples = vec![0.0; (MAXIMUM_UPLOAD_BYTES - 44) / 2 + 1];
        let (code, message, kind) = plugin.handle("transcription.end", &json!({})).unwrap_err();
        assert_eq!(code, TRANSCRIPTION_FAILED);
        assert_eq!(kind, Some(error_kind::REQUEST_TOO_LARGE));
        assert_eq!(
            message,
            "Recording exceeds Groq's 25 MB upload limit. Use a shorter recording."
        );
    }

    /// A local stand-in for Groq that answers one request and reports what it got.
    fn fake_groq(
        status: &'static str,
        body: &'static str,
    ) -> (String, mpsc::Receiver<(String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/openai/v1/audio/transcriptions",
            listener.local_addr().unwrap()
        );
        let (sent, received) = mpsc::channel();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                head.push_str(&line);
                if line == "\r\n" {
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
                .unwrap();
            let mut content = vec![0; length];
            reader.read_exact(&mut content).unwrap();
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader.get_mut().write_all(answer.as_bytes()).unwrap();
            sent.send((head, content)).unwrap();
        });
        (url, received)
    }

    /// Runs one dictation through the plugin's own loop, as the host would.
    fn dictate(plugin: &mut Plugin, language: Option<&str>, prompt: Option<&str>) -> Value {
        let mut begin = json!({"requestId": "dictation", "language": language});
        if let Some(prompt) = prompt {
            begin["prompt"] = json!(prompt);
        }
        dictate_with(plugin, begin)
    }

    /// Runs one dictation with the params of `transcription.begin`.
    fn dictate_with(plugin: &mut Plugin, begin: Value) -> Value {
        let mut input = Vec::new();
        let request = |id: u64, method: &str, params: Value| {
            Frame::Json(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        };
        for frame in [
            request(1, "transcription.begin", begin),
            Frame::Pcm(vec![0.25; 1600]),
            Frame::Pcm(vec![-0.25; 1600]),
            request(2, "transcription.end", json!({"requestId": "dictation"})),
        ] {
            write_frame(&mut input, &frame).unwrap();
        }
        let mut output = Vec::new();
        serve(&mut input.as_slice(), &mut output, plugin).unwrap();
        let mut reader = output.as_slice();
        read_frame(&mut reader).unwrap();
        match read_frame(&mut reader).unwrap() {
            Some(Frame::Json(reply)) => reply,
            other => panic!("no reply: {other:?}"),
        }
    }

    #[test]
    fn sends_the_dictation_to_groq() {
        let (url, received) = fake_groq(
            "200 OK",
            r#"{"text":" Hallo Welt. Thank you.","language":"German","duration":0.2,"segments":[
                {"text":" Hallo Welt.","start":0,"end":0.1,"no_speech_prob":0.01},
                {"text":" Thank you.","start":0.1,"end":0.2,"no_speech_prob":0.9}]}"#,
        );
        let mut plugin = Plugin::new(&url);
        initialize(&mut plugin);
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "whisper-large-v3-turbo"}, "secrets": {"api-key": "gsk_test"}}),
        );
        let reply = dictate(&mut plugin, Some("de"), Some("TypeWhisper"));
        assert_eq!(reply["result"]["text"], "Hallo Welt.");
        assert_eq!(reply["result"]["requestId"], "dictation");
        // Groq names the language; the app reads its code.
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(reply["result"]["audioMs"], 200);

        let (head, content) = received.recv().unwrap();
        assert!(head.starts_with("POST /openai/v1/audio/transcriptions HTTP/1.1\r\n"));
        assert!(
            head.contains("\r\nauthorization: Bearer gsk_test\r\n")
                || head.contains("\r\nAuthorization: Bearer gsk_test\r\n")
        );
        let content = String::from_utf8_lossy(&content);
        for field in [
            "name=\"model\"\r\n\r\nwhisper-large-v3-turbo\r\n",
            "name=\"response_format\"\r\n\r\nverbose_json\r\n",
            "name=\"language\"\r\n\r\nde\r\n",
            "name=\"prompt\"\r\n\r\nTypeWhisper\r\n",
            "filename=\"audio.wav\"",
            "RIFF",
        ] {
            assert!(content.contains(field), "{field}");
        }
    }

    #[test]
    fn translates_through_the_translation_endpoint_without_a_language() {
        let (url, received) = fake_groq(
            "200 OK",
            r#"{"text":" Hello world.","segments":[{"text":" Hello world.","start":0,"end":0.2,"no_speech_prob":0.01}]}"#,
        );
        let mut plugin = Plugin::new(&url);
        initialize(&mut plugin);
        configure(&mut plugin, json!({"secrets": {"api-key": "gsk_test"}}));
        let reply = dictate_with(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "translate": true}),
        );
        assert_eq!(reply["result"]["text"], "Hello world.");
        let (head, content) = received.recv().unwrap();
        assert!(head.starts_with("POST /openai/v1/audio/translations HTTP/1.1\r\n"));
        let content = String::from_utf8_lossy(&content);
        assert!(content.contains("name=\"model\"\r\n\r\nwhisper-large-v3\r\n"));
        assert!(!content.contains("name=\"language\""));
        assert_eq!(
            translation_url(ENDPOINT),
            "https://api.groq.com/openai/v1/audio/translations"
        );
    }

    /// Sends `requests` through the plugin's own loop and returns the replies.
    fn exchange(plugin: &mut Plugin, requests: &[(&str, Value)]) -> Vec<Value> {
        let mut input = Vec::new();
        for (id, (method, params)) in requests.iter().enumerate() {
            let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
            write_frame(&mut input, &Frame::Json(message)).unwrap();
        }
        let mut output = Vec::new();
        serve(&mut input.as_slice(), &mut output, plugin).unwrap();
        let mut reader = output.as_slice();
        let mut replies = Vec::new();
        while let Some(Frame::Json(reply)) = read_frame(&mut reader).unwrap() {
            replies.push(reply);
        }
        replies
    }

    #[test]
    fn offers_groqs_language_models_to_workflows() {
        let mut plugin = Plugin::new(ENDPOINT);
        let info = initialize(&mut plugin);
        let providers = tw_plugin_protocol::LlmProvider::list(&info);
        assert_eq!(providers.len(), 1);
        let groq = &providers[0];
        assert_eq!((groq.id.as_str(), groq.name.as_str()), ("Groq", "Groq"));
        assert!(!groq.ready && groq.temperature);
        assert_eq!(groq.default_model.as_deref(), Some("openai/gpt-oss-120b"));
        assert_eq!(groq.timeout_seconds, Some(30));
        let efforts: Vec<&str> = groq
            .efforts_for(None)
            .unwrap()
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(efforts, ["low", "medium", "high"]);
        let answer = configure(&mut plugin, json!({"secrets": {"api-key": "gsk_x"}}));
        assert!(tw_plugin_protocol::LlmProvider::list(&answer)[0].ready);
    }

    #[test]
    fn sends_a_workflows_text_to_groqs_chat_completions() {
        let (url, received) = tw_cloud_llm::testing::fake_service(vec![
            (
                "200 OK",
                r#"{"choices":[{"message":{"role":"assistant","content":" Hallo Welt. ","reasoning":"…"},"finish_reason":"stop"}]}"#.into(),
            ),
            (
                "429 Too Many Requests",
                r#"{"error":{"message":"Rate limit reached for model","type":"tokens"}}"#.into(),
            ),
            (
                "200 OK",
                r#"{"choices":[{"message":{"content":"Hallo."},"finish_reason":"stop"}]}"#.into(),
            ),
        ]);
        let mut plugin = Plugin::with_chat(ENDPOINT, GroqChat::at(&format!("{url}/openai/v1")));
        let replies = exchange(
            &mut plugin,
            &[
                ("initialize", json!({"protocolVersion": PROTOCOL_VERSION})),
                (SETTINGS_UPDATE, json!({"secrets": {"api-key": "gsk_test"}})),
                (
                    LLM_PROCESS,
                    json!({"providerId": "Groq", "model": "openai/gpt-oss-20b", "effort": "high",
                           "temperature": {"mode": "custom", "value": 0.2},
                           "systemPrompt": "Translate into German.", "userText": "Hello world."}),
                ),
                (
                    LLM_PROCESS,
                    json!({"providerId": "Groq", "systemPrompt": "", "userText": "again"}),
                ),
                (
                    LLM_PROCESS,
                    json!({"providerId": "Groq", "model": "qwen/qwen3.8-27b", "effort": "none",
                           "systemPrompt": "", "userText": "Qwen"}),
                ),
            ],
        );
        assert_eq!(replies[2]["result"], json!({"text": "Hallo Welt."}));
        let sent = received.recv().unwrap();
        assert!(
            sent.head
                .starts_with("POST /openai/v1/chat/completions HTTP/1.1\r\n")
        );
        assert_eq!(sent.header("authorization"), Some("Bearer gsk_test"));
        assert_eq!(
            sent.json(),
            json!({"model": "openai/gpt-oss-20b",
                   "messages": [{"role": "system", "content": "Translate into German."},
                                {"role": "user", "content": "Hello world."}],
                   "temperature": 0.2, "max_tokens": 4096, "reasoning_effort": "high"})
        );
        let error = &replies[3]["error"];
        assert_eq!(error["data"]["kind"], "rateLimit");
        assert_eq!(error["data"]["detail"], "Rate limit reached for model");
        // The default model, without temperature or effort.
        let sent = received.recv().unwrap().json();
        assert_eq!(sent["model"], "openai/gpt-oss-120b");
        assert!(sent.get("temperature").is_none() && sent.get("reasoning_effort").is_none());
        // Qwen hides its reasoning, as on Windows.
        let sent = received.recv().unwrap().json();
        assert_eq!(sent["model"], "qwen/qwen3.8-27b");
        assert_eq!(sent["reasoning_effort"], "none");
        assert_eq!(sent["reasoning_format"], "hidden");
    }

    #[test]
    fn reports_a_rejected_key_by_its_kind() {
        let (url, received) = fake_groq(
            "401 Unauthorized",
            r#"{"error":{"message":"Invalid API Key","type":"invalid_request_error","code":"invalid_api_key"}}"#,
        );
        let mut plugin = Plugin::new(&url);
        initialize(&mut plugin);
        configure(&mut plugin, json!({"secrets": {"api-key": "gsk_wrong"}}));
        let reply = dictate(&mut plugin, None, None);
        assert_eq!(reply["error"]["code"], TRANSCRIPTION_FAILED);
        assert_eq!(reply["error"]["data"]["kind"], "authentication");
        assert_eq!(reply["error"]["message"], "Invalid API key");
        let (_, content) = received.recv().unwrap();
        let content = String::from_utf8_lossy(&content);
        assert!(!content.contains("name=\"language\"") && !content.contains("name=\"prompt\""));
        assert!(content.contains("whisper-large-v3\r\n"));
    }
}
