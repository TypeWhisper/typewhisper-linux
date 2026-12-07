//! Speechmatics' batch speech to text as a TypeWhisper plugin process.
//!
//! As the macOS and Windows plugins do without live text, the plugin sends a
//! recording as a 16 kHz WAV file with a job config to the chosen region,
//! asks for the job once a second and then fetches its transcript. Without a
//! spoken language Speechmatics identifies it. Dictionary terms go as
//! additional vocabulary. The words' times give a segment per sentence.
//!
//! Dictations with a spoken language stream to the region's realtime API
//! while the user speaks, with the same options, see [`Recognition`]; its
//! final transcripts are the text. The realtime API identifies no
//! languages, so without one a dictation waits for the recording, as on
//! macOS.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tw_cloud_plugin::live::{self, Final, Live, Message, Protocol};
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
use tw_openai_transcription::{self as openai, Method};

const PLUGIN_ID: &str = "com.typewhisper.speechmatics";
const EUROPE_URL: &str = "https://eu1.asr.api.speechmatics.com";
const UNITED_STATES_URL: &str = "https://us1.asr.api.speechmatics.com";
/// The realtime API of each region, as the macOS plugin names them.
const EUROPE_LIVE_URL: &str = "wss://eu2.rt.speechmatics.com";
const UNITED_STATES_LIVE_URL: &str = "wss://usa.rt.speechmatics.com";
/// How long the realtime API may wait for more context before it finishes
/// words, as on macOS; the partial transcripts show them sooner.
const MAXIMUM_DELAY: f64 = 2.0;
/// 100 ms of audio in each message of a live session.
const LIVE_CHUNK: usize = cloud::SAMPLE_RATE as usize / 10;
/// The setting with the region that processes the audio.
const REGION: &str = "region";
/// Speechmatics' limit for a file, 1 GB.
const MAXIMUM_UPLOAD_BYTES: usize = 1_000_000_000;
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// Speechmatics' limits for additional vocabulary, as the macOS plugin keeps
/// them: up to 1000 terms of at most six words.
const MAXIMUM_TERMS: usize = 1_000;
const MAXIMUM_TERM_WORDS: usize = 6;

static ENHANCED: Model = Model::new("enhanced", "Enhanced");
static STANDARD: Model = Model::new("standard", "Standard");

/// The single languages of the Windows plugin, with `zh` for Mandarin, which
/// Speechmatics calls `cmn`, as the macOS plugin offers it.
const LANGUAGES: &[&str] = &[
    "ar", "ba", "eu", "be", "bn", "bg", "yue", "ca", "hr", "cs", "da", "nl", "en", "eo", "et",
    "fi", "fr", "gl", "de", "el", "he", "hi", "hu", "id", "ia", "ga", "it", "ja", "ko", "lv", "lt",
    "ms", "mt", "zh", "mr", "mn", "no", "fa", "pl", "pt", "ro", "ru", "sk", "sl", "es", "sw", "sv",
    "tl", "ta", "th", "tr", "uk", "ur", "ug", "vi", "cy",
];

type Servers = [(&'static str, String); 2];

struct Speechmatics {
    /// The region's server, by the `region` setting.
    servers: Servers,
    /// The region's realtime API; without them, dictations wait for the
    /// recording, as in the tests of the batch requests.
    live_servers: Option<Servers>,
    poll_interval: Duration,
}

impl Speechmatics {
    fn new() -> Self {
        Self {
            servers: [("eu", EUROPE_URL.into()), ("us", UNITED_STATES_URL.into())],
            live_servers: Some([
                ("eu", EUROPE_LIVE_URL.into()),
                ("us", UNITED_STATES_LIVE_URL.into()),
            ]),
            poll_interval: POLL_INTERVAL,
        }
    }

    /// The server of the chosen region, Europe unless the user picked the
    /// United States.
    fn server(&self, job: &Job<'_>) -> &str {
        region(&self.servers, job)
    }
}

/// The server of the chosen region in `servers`, Europe unless the user
/// picked the United States.
fn region<'a>(servers: &'a Servers, job: &Job<'_>) -> &'a str {
    let region = job.setting(REGION).unwrap_or("eu");
    let [europe, _] = servers;
    let (_, url) = servers
        .iter()
        .find(|(name, _)| *name == region)
        .unwrap_or(europe);
    url
}

impl Engine for Speechmatics {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "Speechmatics"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&ENHANCED, &STANDARD]
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let requested = job.language().map(str::to_ascii_lowercase);
        let config = job_config(job, requested.as_deref()).to_string();
        let body = openai::form_named("data_file", &[("config", &config)], &wav);
        let authorization = format!("Bearer {}", job.api_key);
        let headers = [("Authorization", authorization.as_str())];
        let server = self.server(job);
        let jobs = format!("{server}/v2/jobs");
        let submitted = parse(&openai::post(
            &jobs,
            &headers,
            &body.content_type,
            &body.bytes,
            job.time_left()?,
        )?)?;
        let id = submitted["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()))
            .ok_or_else(invalid_response)?;
        let status = format!("{jobs}/{id}");
        let duration = loop {
            std::thread::sleep(self.poll_interval.min(job.time_left()?));
            let answer = openai::request(Method::Get, &status, &headers, None, job.time_left()?)?;
            let state = parse(&answer.into_text()?)?;
            let details = &state["job"];
            match details["status"].as_str() {
                Some("done") => break details["duration"].as_f64(),
                Some("running" | "queued") => continue,
                Some("rejected") => {
                    let reason = details["errors"][0]["message"]
                        .as_str()
                        .unwrap_or("no reason given");
                    return Err(Error::new(
                        ErrorKind::InvalidRequest,
                        format!("Speechmatics rejected the recording: {reason}"),
                    ));
                }
                Some(other) => {
                    return Err(Error::new(
                        ErrorKind::Server,
                        format!("The Speechmatics job ended as {other}."),
                    ));
                }
                None => return Err(invalid_response()),
            }
        };
        let transcript = format!("{status}/transcript?format=json-v2");
        let answer = openai::request(Method::Get, &transcript, &headers, None, job.time_left()?)?;
        let mut result = parse_transcript(&parse(&answer.into_text()?)?, requested.as_deref())?;
        result.duration = duration;
        Ok(result)
    }

    /// Both operating points stream, with a spoken language.
    fn streams(&self, _model: &'static Model, _settings: &Map<String, Value>) -> bool {
        true
    }

    fn live(&self, job: &Job<'_>) -> Option<Live> {
        let servers = self.live_servers.as_ref()?;
        // The realtime API identifies no languages.
        let language = job.language()?.to_ascii_lowercase();
        Some(Live {
            url: format!("{}/v2", region(servers, job)),
            headers: vec![("Authorization", format!("Bearer {}", job.api_key))],
            protocol: Box::new(Recognition::new(job, &language)),
            final_from: Final::Stream,
        })
    }
}

/// The job config: the model's operating point, the spoken language or
/// `auto`, and the dictionary terms within Speechmatics' limits.
fn job_config(job: &Job<'_>, language: Option<&str>) -> Value {
    json!({"type": "transcription", "transcription_config": transcription_config(job, language)})
}

/// The transcription config of a job and of a live session.
fn transcription_config(job: &Job<'_>, language: Option<&str>) -> Value {
    let mut config = json!({
        "language": language.map_or("auto", |l| if l == "zh" { "cmn" } else { l }),
        "operating_point": job.model.id,
    });
    let terms: Vec<Value> = job
        .terms()
        .into_iter()
        .filter(|term| term.split_whitespace().count() <= MAXIMUM_TERM_WORDS)
        .take(MAXIMUM_TERMS)
        .map(|term| json!({"content": term}))
        .collect();
    if !terms.is_empty() {
        config["additional_vocab"] = json!(terms);
    }
    config
}

/// The realtime API's messages, as the macOS plugin reads them: the session
/// starts with `StartRecognition`, partial transcripts revise the words in
/// progress, final ones finish them, and `EndOfTranscript` follows the
/// last of them after `EndOfStream`. The text joins the items of the
/// transcripts as a batch transcript's: a final transcript can start with
/// the full stop of the word before.
/// <https://docs.speechmatics.com/rt-api-ref>
struct Recognition {
    start: Option<Value>,
    started: bool,
    /// The language's word delimiter, which `RecognitionStarted` names.
    delimiter: String,
    /// The items of the final transcripts and of the partial one after them.
    finals: Vec<Value>,
    partial: Vec<Value>,
    /// Audio messages sent, which `EndOfStream` names.
    sent: u64,
    done: bool,
    language: String,
    error: Option<String>,
}

impl Recognition {
    fn new(job: &Job<'_>, language: &str) -> Self {
        let mut config = transcription_config(job, Some(language));
        config["enable_partials"] = json!(true);
        config["max_delay"] = json!(MAXIMUM_DELAY);
        let start = json!({
            "message": "StartRecognition",
            "audio_format": {"type": "raw", "encoding": "pcm_s16le", "sample_rate": cloud::SAMPLE_RATE},
            "transcription_config": config,
        });
        Self {
            start: Some(start),
            started: false,
            delimiter: " ".into(),
            finals: Vec::new(),
            partial: Vec::new(),
            sent: 0,
            done: false,
            language: language.to_owned(),
            error: None,
        }
    }

    /// The items of a transcript message.
    fn items(event: &Value) -> Vec<Value> {
        event["results"].as_array().cloned().unwrap_or_default()
    }
}

impl Protocol for Recognition {
    fn opening(&mut self) -> Vec<Message> {
        self.start
            .take()
            .map(|start| vec![Message::Text(start.to_string().into())])
            .unwrap_or_default()
    }

    fn ready(&self) -> bool {
        self.started
    }

    fn chunk(&self) -> usize {
        LIVE_CHUNK
    }

    fn audio(&mut self, samples: &[f32]) -> Message {
        self.sent += 1;
        Message::Binary(live::pcm16_bytes(samples).into())
    }

    fn rest(&mut self, samples: &[f32]) -> Option<Message> {
        (!samples.is_empty()).then(|| self.audio(samples))
    }

    fn end(&mut self) -> Vec<Message> {
        let end = json!({"message": "EndOfStream", "last_seq_no": self.sent});
        vec![Message::Text(end.to_string().into())]
    }

    fn heard(&mut self, event: &str) {
        let Ok(event) = serde_json::from_str::<Value>(event) else {
            return;
        };
        match event["message"].as_str().unwrap_or_default() {
            "RecognitionStarted" => {
                self.started = true;
                let info = &event["language_pack_info"];
                if let Some(delimiter) = info["word_delimiter"].as_str() {
                    delimiter.clone_into(&mut self.delimiter);
                }
            }
            "AddPartialTranscript" => self.partial = Self::items(&event),
            "AddTranscript" => {
                self.finals.extend(Self::items(&event));
                self.partial.clear();
            }
            "EndOfTranscript" => self.done = true,
            "Error" => {
                let reason = event["reason"]
                    .as_str()
                    .or_else(|| event["type"].as_str())
                    .unwrap_or("Unknown error");
                self.error = Some(reason.to_owned());
            }
            _ => {}
        }
    }

    fn error(&mut self) -> Option<String> {
        self.error.take()
    }

    fn text(&self) -> String {
        joined(self.finals.iter().chain(&self.partial), &self.delimiter)
    }

    fn final_text(&self) -> String {
        joined(&self.finals, &self.delimiter)
    }

    fn language(&self) -> Option<String> {
        Some(self.language.clone())
    }

    fn is_final(&self) -> bool {
        self.done
    }

    fn refused(&self, code: u16, reason: &str) -> Option<String> {
        (code != 1000 && !reason.is_empty()).then(|| format!("{reason} ({code})"))
    }
}

/// Joins Speechmatics' items: the delimiter between words, punctuation
/// attached to the item before or after it, as its `attaches_to` says.
#[derive(Default)]
struct Joiner {
    attaches_next: bool,
}

impl Joiner {
    /// What goes before `item`'s content after the item before it: the
    /// delimiter, or nothing when one of them attaches to the other.
    fn before<'a>(&mut self, item: &Value, delimiter: &'a str) -> &'a str {
        let punctuation = item["type"] == "punctuation";
        let attaches_to = item["attaches_to"].as_str();
        let attaches_previous = punctuation && !matches!(attaches_to, Some("next" | "none"));
        let separate = !self.attaches_next && !attaches_previous;
        self.attaches_next = punctuation && matches!(attaches_to, Some("next" | "both"));
        if separate { delimiter } else { "" }
    }
}

/// The text of the items of realtime transcripts.
fn joined<'a>(items: impl IntoIterator<Item = &'a Value>, delimiter: &str) -> String {
    let mut joiner = Joiner::default();
    let mut text = String::new();
    for item in items {
        let Some(content) = item["alternatives"][0]["content"].as_str() else {
            continue;
        };
        let before = joiner.before(item, delimiter);
        if !text.is_empty() {
            text.push_str(before);
        }
        text.push_str(content);
    }
    text
}

/// The text of a JSON-v2 transcript, as the Windows plugin joins it: words
/// with the language's delimiter, punctuation attached to the word it belongs
/// to. The language is the one of the first word, which Speechmatics
/// identified, or else the requested one. A sentence, which ends at
/// punctuation Speechmatics marks as its end, is a segment from the start of
/// its first item to the end of its last.
fn parse_transcript(json: &Value, requested: Option<&str>) -> Result<Transcript, Error> {
    let results = json["results"].as_array().ok_or_else(invalid_response)?;
    let delimiter = json["metadata"]["language_pack_info"]["word_delimiter"]
        .as_str()
        .unwrap_or(" ");
    let mut text = String::new();
    let mut sentence = Sentence::default();
    let mut segments: Vec<Segment> = Vec::new();
    let mut detected: Option<&str> = None;
    let mut joiner = Joiner::default();
    for item in results {
        let Some(first) = item["alternatives"].get(0) else {
            continue;
        };
        let word = first["content"].as_str().ok_or_else(invalid_response)?;
        if item["type"] == "word" {
            detected = detected.or(first["language"].as_str());
        }
        let before = joiner.before(item, delimiter);
        if !text.is_empty() {
            text.push_str(before);
        }
        text.push_str(word);
        sentence.add(item, word, before);
        if item["type"] == "punctuation" && item["is_eos"] == true {
            segments.extend(sentence.finish());
        }
    }
    segments.extend(sentence.finish());
    let configured = json["metadata"]["transcription_config"]["language"]
        .as_str()
        .filter(|l| *l != "auto");
    let language = detected
        .or(configured)
        .map(|l| match l.to_ascii_lowercase().as_str() {
            "cmn" => "zh".to_owned(),
            other => other.to_owned(),
        })
        .or(requested.map(str::to_owned));
    Ok(Transcript {
        text: text.trim().to_owned(),
        language,
        duration: None,
        segments,
    })
}

/// The sentence being read, with the times of its items.
#[derive(Default)]
struct Sentence {
    text: String,
    start: Option<f64>,
    end: Option<f64>,
}

impl Sentence {
    /// Adds an item's content after `delimiter`, which a sentence does not
    /// start with.
    fn add(&mut self, item: &Value, content: &str, delimiter: &str) {
        if !self.text.is_empty() {
            self.text.push_str(delimiter);
        }
        self.text.push_str(content);
        let time = |name: &str| item[name].as_f64().filter(|t| t.is_finite() && *t >= 0.0);
        if let (Some(start), Some(end)) = (time("start_time"), time("end_time")) {
            self.start = Some(self.start.map_or(start, |s| s.min(start)));
            self.end = Some(self.end.map_or(end, |e| e.max(end)));
        }
    }

    /// The sentence as a segment, when it has text and times, and a new
    /// sentence after it.
    fn finish(&mut self) -> Option<Segment> {
        let Sentence { text, start, end } = std::mem::take(self);
        let text = text.trim();
        Some(Segment {
            text: (!text.is_empty()).then(|| text.to_owned())?,
            start: start?,
            end: end?,
            no_speech_probability: None,
        })
    }
}

fn parse(body: &str) -> Result<Value, Error> {
    serde_json::from_str::<Value>(body)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(invalid_response)
}

fn invalid_response() -> Error {
    Error::new(
        ErrorKind::Server,
        "Speechmatics returned an invalid or incomplete response.",
    )
}

fn main() -> std::io::Result<()> {
    cloud::run(Speechmatics::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};

    fn configured(url: &str, values: Value) -> Plugin<Speechmatics> {
        let mut plugin = Plugin::new(Speechmatics {
            servers: [("eu", format!("{url}/eu")), ("us", format!("{url}/us"))],
            live_servers: None,
            poll_interval: Duration::from_millis(1),
        });
        configure(
            &mut plugin,
            json!({"values": values, "secrets": {"api-key": "sm-test"}}),
        );
        plugin
    }

    fn ok(body: Value) -> (&'static str, String) {
        ("200 OK", body.to_string())
    }

    fn word(content: &str, language: &str) -> Value {
        json!({"type": "word", "alternatives": [{"content": content, "language": language}]})
    }

    fn mark(content: &str, attaches_to: &str) -> Value {
        json!({"type": "punctuation", "attaches_to": attaches_to,
               "alternatives": [{"content": content}]})
    }

    /// An item at a time; a sentence's last punctuation gets `is_eos`.
    fn timed(mut item: Value, start: f64, end: f64) -> Value {
        item["start_time"] = json!(start);
        item["end_time"] = json!(end);
        item
    }

    fn end_of_sentence(content: &str, at: f64) -> Value {
        let mut item = timed(mark(content, "previous"), at, at);
        item["is_eos"] = json!(true);
        item
    }

    /// The job config of the form.
    fn config(request: &Received) -> Value {
        let text = request.text();
        let part = text.split("name=\"config\"\r\n\r\n").nth(1).unwrap();
        serde_json::from_str(part.split("\r\n").next().unwrap()).unwrap()
    }

    #[test]
    fn offers_both_operating_points() {
        let mut plugin = Plugin::new(Speechmatics::new());
        let info = initialize(&mut plugin);
        let models = info["models"].as_array().unwrap();
        assert_eq!(models[0]["id"], "enhanced");
        assert_eq!(models[1]["id"], "standard");
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 56);
    }

    #[test]
    fn submits_a_job_asks_until_it_is_done_and_fetches_the_transcript() {
        let transcript = json!({"metadata": {"transcription_config": {"language": "de"}},
            "results": [timed(word("Hallo", "de"), 0.3, 0.7), timed(mark(",", "previous"), 0.7, 0.7),
                        timed(word("Welt", "de"), 0.8, 1.2), end_of_sentence(".", 1.2)]});
        let (url, received) = fake_service(vec![
            ("201 Created", json!({"id": "dbq0qg2u85"}).to_string()),
            ok(json!({"job": {"id": "dbq0qg2u85", "status": "running"}})),
            ok(json!({"job": {"id": "dbq0qg2u85", "status": "done", "duration": 3}})),
            ok(transcript),
        ]);
        let mut plugin = configured(&url, json!({"selectedModel": "standard"}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "prompt": "TypeWhisper, Groq"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hallo, Welt.");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hallo, Welt.", "start": 0.3, "end": 1.2}])
        );
        let submit = received.recv().unwrap();
        assert!(submit.head.starts_with("POST /eu/v2/jobs "));
        assert_eq!(submit.header("Authorization"), Some("Bearer sm-test"));
        assert!(
            submit
                .text()
                .contains("name=\"data_file\"; filename=\"audio.wav\"")
        );
        assert_eq!(
            config(&submit),
            json!({"type": "transcription", "transcription_config": {
                "language": "de", "operating_point": "standard",
                "additional_vocab": [{"content": "TypeWhisper"}, {"content": "Groq"}]}})
        );
        for _ in 0..2 {
            assert!(
                received
                    .recv()
                    .unwrap()
                    .head
                    .starts_with("GET /eu/v2/jobs/dbq0qg2u85 ")
            );
        }
        let fetch = received.recv().unwrap();
        assert!(
            fetch
                .head
                .starts_with("GET /eu/v2/jobs/dbq0qg2u85/transcript?format=json-v2 ")
        );
    }

    #[test]
    fn identifies_the_language_in_the_chosen_region() {
        let transcript = json!({"results": [word("你好", "cmn"), mark("。", "previous")],
            "metadata": {"language_pack_info": {"word_delimiter": ""},
                         "transcription_config": {"language": "auto"}}});
        let (url, received) = fake_service(vec![
            ok(json!({"id": "abc123"})),
            ok(json!({"job": {"status": "done"}})),
            ok(transcript),
        ]);
        let mut plugin = configured(&url, json!({"region": "us"}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "你好。");
        assert_eq!(reply["result"]["language"], "zh");
        let submit = received.recv().unwrap();
        assert!(submit.head.starts_with("POST /us/v2/jobs "));
        assert_eq!(
            config(&submit)["transcription_config"],
            json!({"language": "auto", "operating_point": "enhanced"})
        );
    }

    #[test]
    fn sends_mandarin_as_cmn() {
        let (url, received) = fake_service(vec![("500 Internal Server Error", "{}".into())]);
        let mut plugin = configured(&url, json!({}));
        dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "zh"}),
            &[0.1; 1600],
        );
        assert_eq!(
            config(&received.recv().unwrap())["transcription_config"]["language"],
            "cmn"
        );
    }

    #[test]
    fn a_rejected_job_is_an_invalid_request() {
        let rejected = json!({"job": {"status": "rejected",
            "errors": [{"message": "Audio is too short", "timestamp": "x"}]}});
        let (url, _received) = fake_service(vec![ok(json!({"id": "abc123"})), ok(rejected)]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
    }

    #[test]
    fn punctuation_can_attach_to_the_next_word() {
        let json = json!({"results": [mark("¿", "next"), word("Qué", "es"), mark("?", "previous"),
                                      word("Sí", "es")]});
        let transcript = parse_transcript(&json, None).unwrap();
        assert_eq!(transcript.text, "¿Qué? Sí");
        assert_eq!(transcript.language.as_deref(), Some("es"));
    }

    #[test]
    fn each_sentence_with_times_is_a_segment() {
        let json = json!({"results": [
            timed(word("Hello", "en"), 0.5, 0.9), timed(word("there", "en"), 1.0, 1.3),
            end_of_sentence(".", 1.3),
            timed(mark("¿", "next"), 1.8, 1.8), timed(word("Qué", "es"), 1.8, 2.2),
            end_of_sentence("?", 2.2),
            word("untimed", "en"), end_of_sentence(".", 3.0),
            timed(word("Last", "en"), 3.5, 3.9)]});
        let transcript = parse_transcript(&json, None).unwrap();
        assert_eq!(transcript.text, "Hello there. ¿Qué? untimed. Last");
        let segments: Vec<(&str, f64, f64)> = transcript
            .segments
            .iter()
            .map(|s| (s.text.as_str(), s.start, s.end))
            .collect();
        assert_eq!(
            segments,
            [
                ("Hello there.", 0.5, 1.3),
                ("¿Qué?", 1.8, 2.2),
                ("untimed.", 3.0, 3.0),
                ("Last", 3.5, 3.9)
            ]
        );
        let untimed = json!({"results": [word("Hi", "en"), mark(".", "previous")]});
        assert!(
            parse_transcript(&untimed, None)
                .unwrap()
                .segments
                .is_empty()
        );
    }

    fn job_with<'a>(
        options: &'a cloud::TranscriptionOptions,
        settings: &'a Map<String, Value>,
    ) -> Job<'a> {
        Job {
            api_key: "sm-test",
            model: &ENHANCED,
            samples: &[],
            options,
            settings,
            deadline: std::time::Instant::now(),
        }
    }

    fn options(value: Value) -> cloud::TranscriptionOptions {
        serde_json::from_value(value).unwrap()
    }

    /// The first message a live session sends.
    fn opening(protocol: &mut dyn Protocol) -> Value {
        let opening = protocol.opening();
        let [Message::Text(start)] = opening.as_slice() else {
            panic!("{opening:?}");
        };
        serde_json::from_str(start.as_str()).unwrap()
    }

    #[test]
    fn streams_dictations_with_a_spoken_language_to_the_region() {
        let speechmatics = Speechmatics::new();
        let mut settings = Map::new();
        let options = options(json!({"language": "zh", "prompt": "TypeWhisper, Speech Matics"}));
        let live = speechmatics.live(&job_with(&options, &settings)).unwrap();
        assert_eq!(live.url, "wss://eu2.rt.speechmatics.com/v2");
        assert_eq!(
            live.headers,
            [("Authorization", "Bearer sm-test".to_owned())]
        );
        assert_eq!(live.final_from, Final::Stream);
        let mut protocol = live.protocol;
        assert_eq!(
            opening(&mut *protocol),
            json!({"message": "StartRecognition",
                   "audio_format": {"type": "raw", "encoding": "pcm_s16le", "sample_rate": 16000},
                   "transcription_config": {"language": "cmn", "operating_point": "enhanced",
                       "enable_partials": true, "max_delay": 2.0,
                       "additional_vocab": [{"content": "TypeWhisper"}, {"content": "Speech Matics"}]}})
        );
        // Once only, and nothing goes out before Speechmatics started.
        assert!(protocol.opening().is_empty());
        assert!(!protocol.ready());
        settings.insert(REGION.into(), json!("us"));
        let live = speechmatics.live(&job_with(&options, &settings)).unwrap();
        assert_eq!(live.url, "wss://usa.rt.speechmatics.com/v2");
        // The realtime API identifies no languages.
        let automatic = cloud::TranscriptionOptions::default();
        assert!(
            speechmatics
                .live(&job_with(&automatic, &settings))
                .is_none()
        );
        // Without a live address, as in the batch tests, nothing streams.
        let batch = Speechmatics {
            live_servers: None,
            ..Speechmatics::new()
        };
        assert!(batch.live(&job_with(&options, &settings)).is_none());
    }

    /// A word or a full stop of a realtime transcript, as Speechmatics
    /// sends them.
    fn item(content: &str, start: f64, end: f64) -> Value {
        let mut item = json!({"alternatives": [{"confidence": 1.0, "content": content, "language": "en"}],
                              "start_time": start, "end_time": end, "type": "word"});
        if content == "." {
            item["type"] = json!("punctuation");
            item["attaches_to"] = json!("previous");
            item["is_eos"] = json!(true);
        }
        item
    }

    /// A transcript message of the realtime API, as recorded in November
    /// 2026; `metadata.transcript` ends with a space.
    fn transcript(message: &str, items: &[(&str, f64, f64)]) -> String {
        let results: Vec<Value> = items.iter().map(|(c, s, e)| item(c, *s, *e)).collect();
        let text: String = items.iter().map(|(c, _, _)| format!("{c} ")).collect();
        json!({"message": message, "format": "2.9", "results": results,
               "metadata": {"start_time": 0.0, "end_time": 8.0, "transcript": text}})
        .to_string()
    }

    #[test]
    fn collects_the_final_transcripts_and_the_partial_one() {
        let options = options(json!({"language": "en"}));
        let settings = Map::new();
        let mut recognition = Recognition::new(&job_with(&options, &settings), "en");
        recognition.heard(r#"{"message": "Info", "type": "concurrent_session_usage", "reason": "1 concurrent sessions active out of quota 2", "usage": 1, "quota": 2}"#);
        assert!(!recognition.ready());
        recognition.heard(
            r#"{"message": "RecognitionStarted", "orchestrator_version": "2026.11.28", "id": "c078",
                "language_pack_info": {"adapted": false, "itn": true, "language_description": "English",
                                       "word_delimiter": " ", "writing_direction": "left-to-right"}}"#,
        );
        assert!(recognition.ready());
        recognition.heard(&transcript("AddPartialTranscript", &[]));
        recognition.heard(&transcript("AddPartialTranscript", &[("next", 7.6, 7.8)]));
        assert_eq!(recognition.text(), "next");
        recognition.heard(&transcript(
            "AddTranscript",
            &[("next", 7.6, 7.8), ("to", 7.8, 7.9)],
        ));
        recognition.heard(&transcript("AddTranscript", &[("the", 7.9, 8.0)]));
        recognition.heard(&transcript("AddTranscript", &[("microphone", 8.0, 8.6)]));
        recognition.heard(r#"{"message": "AudioAdded", "seq_no": 87}"#);
        recognition.heard(&transcript(
            "AddPartialTranscript",
            &[(".", 8.6, 8.6), ("When", 9.1, 9.3)],
        ));
        // The full stop of the word before attaches to it.
        assert_eq!(recognition.text(), "next to the microphone. When");
        assert_eq!(recognition.final_text(), "next to the microphone");
        // The audio messages counted go out with the end.
        for _ in 0..3 {
            recognition.audio(&[0.0; LIVE_CHUNK]);
        }
        let end = recognition.end();
        let [Message::Text(end)] = end.as_slice() else {
            panic!("{end:?}");
        };
        assert_eq!(
            serde_json::from_str::<Value>(end.as_str()).unwrap(),
            json!({"message": "EndOfStream", "last_seq_no": 3})
        );
        recognition.heard(&transcript(
            "AddTranscript",
            &[(".", 8.6, 8.6), ("When", 9.1, 9.3), ("I", 9.3, 9.4)],
        ));
        assert!(!recognition.is_final());
        recognition.heard(r#"{"message": "EndOfTranscript"}"#);
        assert!(recognition.is_final());
        assert_eq!(recognition.final_text(), "next to the microphone. When I");
        assert_eq!(recognition.language().as_deref(), Some("en"));
        recognition.heard(
            r#"{"message": "Error", "type": "not_authorised", "reason": "Permission denied"}"#,
        );
        assert_eq!(recognition.error().as_deref(), Some("Permission denied"));
        assert_eq!(recognition.error(), None);
    }

    #[test]
    fn joins_words_without_spaces_where_the_language_has_none() {
        let options = options(json!({"language": "ja"}));
        let settings = Map::new();
        let mut recognition = Recognition::new(&job_with(&options, &settings), "ja");
        recognition.heard(
            r#"{"message": "RecognitionStarted", "language_pack_info": {"word_delimiter": ""}}"#,
        );
        recognition.heard(&transcript(
            "AddTranscript",
            &[("今日", 0.1, 0.4), ("は", 0.4, 0.5)],
        ));
        assert_eq!(recognition.final_text(), "今日は");
    }

    #[test]
    fn a_dictation_streams_and_ends_with_the_final_transcripts() {
        use cloud::testing::{fake_live_service, stream};

        let (live_url, server) = fake_live_service(|upgrade, socket| {
            let Message::Text(start) = socket.read().unwrap() else {
                panic!("no StartRecognition");
            };
            let start: Value = serde_json::from_str(start.as_str()).unwrap();
            socket
                .send(Message::Text(
                    r#"{"message": "RecognitionStarted", "id": "4f1b"}"#.into(),
                ))
                .unwrap();
            let (mut audio, mut messages) = (0, 0);
            let end = loop {
                match socket.read().unwrap() {
                    Message::Binary(bytes) => {
                        audio += bytes.len();
                        messages += 1;
                        if messages == 2 {
                            let partial =
                                transcript("AddPartialTranscript", &[("Hallo", 0.1, 0.4)]);
                            socket.send(Message::Text(partial.into())).unwrap();
                        }
                    }
                    Message::Text(text) => {
                        break serde_json::from_str::<Value>(text.as_str()).unwrap();
                    }
                    _ => {}
                }
            };
            for message in [
                transcript(
                    "AddTranscript",
                    &[("Hallo", 0.1, 0.4), ("Welt", 0.5, 0.8), (".", 0.8, 0.8)],
                ),
                json!({"message": "EndOfTranscript"}).to_string(),
            ] {
                let _ = socket.send(Message::Text(message.into()));
            }
            while socket.read().is_ok() {}
            (upgrade, start, audio, messages, end)
        });
        let mut plugin = Plugin::new(Speechmatics {
            servers: [
                ("eu", "http://127.0.0.1:9".into()),
                ("us", "http://127.0.0.1:9".into()),
            ],
            live_servers: Some([("eu", live_url.clone()), ("us", live_url)]),
            poll_interval: Duration::from_millis(1),
        });
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "standard"}, "secrets": {"api-key": "sm-test"}}),
        );
        let begin = json!({"requestId": "dictation-1", "language": "de", "prompt": "TypeWhisper"});
        let (reply, notifications) =
            stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(20));
        assert_eq!(reply["result"]["text"], "Hallo Welt.", "{reply}");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            notifications[0]["params"],
            json!({"requestId": "dictation-1", "text": "Hallo"})
        );
        let (upgrade, start, audio, messages, end) = server.join().unwrap();
        assert_eq!(upgrade.uri, "/v2");
        assert_eq!(upgrade.header("Authorization"), Some("Bearer sm-test"));
        let config = &start["transcription_config"];
        assert_eq!(config["operating_point"], "standard");
        assert_eq!(
            config["additional_vocab"],
            json!([{"content": "TypeWhisper"}])
        );
        assert_eq!(audio, 16000);
        assert_eq!(messages, 5);
        assert_eq!(end, json!({"message": "EndOfStream", "last_seq_no": 5}));
    }

    #[test]
    fn a_refused_session_leaves_the_recording_to_the_batch_api() {
        use cloud::testing::{fake_live_service, stream};

        let (live_url, _server) = fake_live_service(|_, socket| {
            let _ = socket.read();
            let error =
                r#"{"message": "Error", "type": "not_authorised", "reason": "Permission denied"}"#;
            let _ = socket.send(Message::Text(error.into()));
            while socket.read().is_ok() {}
        });
        let transcript = json!({"metadata": {"transcription_config": {"language": "de"}},
            "results": [timed(word("Hallo", "de"), 0.3, 0.7), end_of_sentence(".", 0.7)]});
        let (url, received) = fake_service(vec![
            ("201 Created", json!({"id": "dbq0qg2u85"}).to_string()),
            ok(json!({"job": {"status": "done", "duration": 0.5}})),
            ok(transcript),
        ]);
        let mut plugin = Plugin::new(Speechmatics {
            servers: [("eu", format!("{url}/eu")), ("us", format!("{url}/us"))],
            live_servers: Some([("eu", live_url.clone()), ("us", live_url)]),
            poll_interval: Duration::from_millis(1),
        });
        configure(&mut plugin, json!({"secrets": {"api-key": "sm-test"}}));
        let begin = json!({"requestId": "dictation-2", "language": "de"});
        let (reply, notifications) =
            stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(5));
        assert_eq!(reply["result"]["text"], "Hallo.", "{reply}");
        assert_eq!(received.try_iter().count(), 3);
        assert_eq!(notifications[0]["method"], "transcription.interrupted");
    }

    #[test]
    fn the_manifest_names_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-speechmatics");
        assert_eq!(manifest["settings"][0]["key"], REGION);
        // The host sends the dictionary terms only to a plugin that asks.
        assert_eq!(manifest["dictionaryTerms"]["support"], "supported");
    }
}
