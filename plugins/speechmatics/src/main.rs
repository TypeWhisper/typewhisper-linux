//! Speechmatics' batch speech to text as a TypeWhisper plugin process.
//!
//! As the macOS and Windows plugins do without live text, the plugin sends a
//! recording as a 16 kHz WAV file with a job config to the chosen region,
//! asks for the job once a second and then fetches its transcript. Without a
//! spoken language Speechmatics identifies it. Dictionary terms go as
//! additional vocabulary. The words' times give a segment per sentence.

use std::time::Duration;

use serde_json::{Value, json};
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
use tw_openai_transcription::{self as openai, Method};

const PLUGIN_ID: &str = "com.typewhisper.speechmatics";
const EUROPE_URL: &str = "https://eu1.asr.api.speechmatics.com";
const UNITED_STATES_URL: &str = "https://us1.asr.api.speechmatics.com";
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

struct Speechmatics {
    /// The region's server, by the `region` setting.
    servers: [(&'static str, String); 2],
    poll_interval: Duration,
}

impl Speechmatics {
    fn new() -> Self {
        Self {
            servers: [("eu", EUROPE_URL.into()), ("us", UNITED_STATES_URL.into())],
            poll_interval: POLL_INTERVAL,
        }
    }

    /// The server of the chosen region, Europe unless the user picked the
    /// United States.
    fn server(&self, job: &Job<'_>) -> &str {
        let region = job.setting(REGION).unwrap_or("eu");
        let [europe, _] = &self.servers;
        let (_, url) = self
            .servers
            .iter()
            .find(|(name, _)| *name == region)
            .unwrap_or(europe);
        url
    }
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
}

/// The job config: the model's operating point, the spoken language or
/// `auto`, and the dictionary terms within Speechmatics' limits.
fn job_config(job: &Job<'_>, language: Option<&str>) -> Value {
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
    json!({"type": "transcription", "transcription_config": config})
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
    let mut previous_attaches_next = false;
    for item in results {
        let Some(first) = item["alternatives"].get(0) else {
            continue;
        };
        let word = first["content"].as_str().ok_or_else(invalid_response)?;
        let punctuation = item["type"] == "punctuation";
        if item["type"] == "word" {
            detected = detected.or(first["language"].as_str());
        }
        let attaches_to = item["attaches_to"].as_str();
        let attaches_previous = punctuation && !matches!(attaches_to, Some("next" | "none"));
        let separate = !previous_attaches_next && !attaches_previous;
        if !text.is_empty() && separate {
            text.push_str(delimiter);
        }
        text.push_str(word);
        sentence.add(item, word, if separate { delimiter } else { "" });
        if punctuation && item["is_eos"] == true {
            segments.extend(sentence.finish());
        }
        previous_attaches_next = punctuation && matches!(attaches_to, Some("next" | "both"));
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
