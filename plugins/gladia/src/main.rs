//! Gladia's speech to text as a TypeWhisper plugin process.
//!
//! As the macOS and Windows plugins do without live text, the plugin uploads
//! a recording as a 16 kHz WAV file, starts a pre-recorded job with it and asks
//! for the result once a second. Two or more spoken languages let Gladia
//! switch between them; dictionary terms go as custom vocabulary. Gladia's
//! utterances, with their times, become the segments.

use std::time::Duration;

use serde_json::{Value, json};
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
use tw_openai_transcription as openai;

const PLUGIN_ID: &str = "com.typewhisper.gladia";
const BASE_URL: &str = "https://api.gladia.io";
/// Gladia's limit for an uploaded file, 1 GB.
const MAXIMUM_UPLOAD_BYTES: usize = 1_000_000_000;
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// The custom vocabulary the macOS plugin sends: up to 1000 terms of at most
/// 50 characters.
const MAXIMUM_TERMS: usize = 1_000;
const MAXIMUM_TERM_CHARACTERS: usize = 50;

static SOLARIA_1: Model = Model::new("solaria-1", "Solaria-1").with_language_hints();

/// The languages of Gladia's V2 API, as the Windows plugin lists them.
const LANGUAGES: &[&str] = &[
    "af", "am", "ar", "as", "az", "ba", "be", "bg", "bn", "bo", "br", "bs", "ca", "cs", "cy", "da",
    "de", "el", "en", "es", "et", "eu", "fa", "fi", "fo", "fr", "gl", "gu", "ha", "haw", "he",
    "hi", "hr", "ht", "hu", "hy", "id", "is", "it", "ja", "jw", "ka", "kk", "km", "kn", "ko", "la",
    "lb", "ln", "lo", "lt", "lv", "mg", "mi", "mk", "ml", "mn", "mr", "ms", "mt", "my", "ne", "nl",
    "nn", "no", "oc", "pa", "pl", "ps", "pt", "ro", "ru", "sa", "sd", "si", "sk", "sl", "sn", "so",
    "sq", "sr", "su", "sv", "sw", "ta", "te", "tg", "th", "tk", "tl", "tr", "tt", "uk", "ur", "uz",
    "vi", "yi", "yo", "zh",
];

struct Gladia {
    base_url: String,
    poll_interval: Duration,
}

impl Gladia {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
            poll_interval: POLL_INTERVAL,
        }
    }
}

impl Engine for Gladia {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "Gladia"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&SOLARIA_1]
    }

    /// Solaria-1 is Gladia's only model; the Windows plugin calls it `default`.
    fn model(&self, _id: &str) -> Option<&'static Model> {
        Some(&SOLARIA_1)
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let headers = [("x-gladia-key", job.api_key)];
        let form = openai::form_named("audio", &[], &wav);
        let upload = format!("{}/v2/upload", self.base_url);
        let uploaded = parse(&openai::post(
            &upload,
            &headers,
            &form.content_type,
            &form.bytes,
            job.time_left()?,
        )?)?;
        let audio_url = required(&uploaded, "audio_url")?;
        let languages: Vec<String> = job
            .languages()
            .iter()
            .map(|l| l.to_ascii_lowercase())
            .collect();
        let body = job_body(audio_url, job.model, &languages, &terms(job)).to_string();
        let start = format!("{}/v2/pre-recorded", self.base_url);
        let started = parse(&openai::post(
            &start,
            &headers,
            "application/json",
            body.as_bytes(),
            job.time_left()?,
        )?)?;
        let id = required(&started, "id")?;
        if !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Err(invalid_response());
        }
        let result = format!("{}/v2/pre-recorded/{id}", self.base_url);
        loop {
            std::thread::sleep(self.poll_interval.min(job.time_left()?));
            let answer = openai::request(
                openai::Method::Get,
                &result,
                &headers,
                None,
                job.time_left()?,
            )?;
            let state = parse(&answer.into_text()?)?;
            match state["status"].as_str() {
                Some("done") => return parse_result(&state, languages.first().map(String::as_str)),
                Some("queued" | "processing") => continue,
                Some("error") => {
                    let reason = state["error_code"]
                        .as_i64()
                        .map_or("no reason given".to_owned(), |code| format!("error {code}"));
                    return Err(Error::new(
                        ErrorKind::Server,
                        format!("Gladia could not transcribe the recording: {reason}"),
                    ));
                }
                _ => return Err(invalid_response()),
            }
        }
    }
}

/// The dictionary terms that Gladia takes, in their order.
fn terms<'a>(job: &'a Job<'_>) -> Vec<&'a str> {
    job.terms()
        .into_iter()
        .filter(|term| term.chars().count() <= MAXIMUM_TERM_CHARACTERS)
        .take(MAXIMUM_TERMS)
        .collect()
}

/// The pre-recorded job. With two or more languages Gladia switches between
/// them; the macOS plugin's intensity of 0.7 weighs the terms.
fn job_body(audio_url: &str, model: &Model, languages: &[String], terms: &[&str]) -> Value {
    let mut body = json!({"audio_url": audio_url, "model": model.id});
    if !languages.is_empty() {
        body["language_config"] = json!({
            "languages": languages,
            "code_switching": languages.len() > 1,
        });
    }
    if !terms.is_empty() {
        body["custom_vocabulary"] = json!(true);
        body["custom_vocabulary_config"] = json!({"vocabulary": terms, "default_intensity": 0.7});
    }
    body
}

/// The text of a finished job, the first language Gladia detected or else
/// the first requested one, the length of the audio and a segment per
/// utterance.
fn parse_result(json: &Value, requested: Option<&str>) -> Result<Transcript, Error> {
    let transcription = &json["result"]["transcription"];
    let text = transcription["full_transcript"]
        .as_str()
        .ok_or_else(invalid_response)?;
    let language = transcription["languages"][0]
        .as_str()
        .filter(|l| !l.trim().is_empty())
        .or(requested);
    let segments = transcription["utterances"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|utterance| {
            let text = utterance["text"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())?;
            Some(Segment {
                text: text.to_owned(),
                start: utterance["start"].as_f64()?,
                end: utterance["end"].as_f64()?,
                no_speech_probability: None,
            })
        })
        .collect();
    Ok(Transcript {
        text: text.trim().to_owned(),
        language: language.map(str::to_owned),
        duration: json["result"]["metadata"]["audio_duration"].as_f64(),
        segments,
    })
}

fn parse(body: &str) -> Result<Value, Error> {
    serde_json::from_str::<Value>(body)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(invalid_response)
}

fn required<'a>(json: &'a Value, name: &str) -> Result<&'a str, Error> {
    json[name]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(invalid_response)
}

fn invalid_response() -> Error {
    Error::new(
        ErrorKind::Server,
        "Gladia returned an invalid or incomplete response.",
    )
}

fn main() -> std::io::Result<()> {
    cloud::run(Gladia::new(BASE_URL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{configure, dictate, fake_service, initialize};

    const JOB: &str = "45463597-20b7-4af7-b3b3-f5fb778203ab";

    fn configured(url: &str) -> Plugin<Gladia> {
        let mut plugin = Plugin::new(Gladia {
            base_url: url.to_owned(),
            poll_interval: Duration::from_millis(1),
        });
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "default"}, "secrets": {"api-key": "gladia-test"}}),
        );
        plugin
    }

    fn ok(body: Value) -> (&'static str, String) {
        ("200 OK", body.to_string())
    }

    fn done(text: &str, languages: Value) -> (&'static str, String) {
        let utterances =
            json!([{"text": text, "start": 0.2, "end": 2.1, "language": languages[0]}]);
        ok(json!({"id": JOB, "status": "done", "result": {
            "metadata": {"audio_duration": 2.5},
            "transcription": {"full_transcript": text, "languages": languages,
                              "utterances": utterances}}}))
    }

    #[test]
    fn offers_solaria_with_language_hints() {
        let mut plugin = Plugin::new(Gladia::new(BASE_URL));
        let info = initialize(&mut plugin);
        let models = info["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "solaria-1");
        assert_eq!(models[0]["acceptsLanguageHints"], true);
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 99);
        assert_eq!(Gladia::new(BASE_URL).model("default"), Some(&SOLARIA_1));
    }

    #[test]
    fn uploads_starts_a_job_and_asks_until_it_is_done() {
        let (url, received) = fake_service(vec![
            ok(json!({"audio_url": "https://api.gladia.io/file/abc"})),
            (
                "201 Created",
                json!({"id": JOB, "result_url": "x"}).to_string(),
            ),
            ok(json!({"id": JOB, "status": "queued"})),
            ok(json!({"id": JOB, "status": "processing"})),
            done(" Hallo Welt. ", json!(["de"])),
        ]);
        let mut plugin = configured(&url);
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "languageHints": ["en"],
                   "prompt": "TypeWhisper, Groq"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hallo Welt.");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hallo Welt.", "start": 0.2, "end": 2.1}])
        );
        let upload = received.recv().unwrap();
        assert!(upload.head.starts_with("POST /v2/upload "));
        assert_eq!(upload.header("x-gladia-key"), Some("gladia-test"));
        assert!(
            upload
                .text()
                .contains("name=\"audio\"; filename=\"audio.wav\"")
        );
        let start = received.recv().unwrap();
        assert!(start.head.starts_with("POST /v2/pre-recorded "));
        assert_eq!(
            serde_json::from_slice::<Value>(&start.body).unwrap(),
            json!({"audio_url": "https://api.gladia.io/file/abc", "model": "solaria-1",
                   "language_config": {"languages": ["de", "en"], "code_switching": true},
                   "custom_vocabulary": true,
                   "custom_vocabulary_config": {"vocabulary": ["TypeWhisper", "Groq"],
                                                "default_intensity": 0.7}})
        );
        for _ in 0..3 {
            let poll = received.recv().unwrap();
            assert!(
                poll.head
                    .starts_with(&format!("GET /v2/pre-recorded/{JOB} "))
            );
        }
    }

    #[test]
    fn leaves_the_language_to_gladia_without_one() {
        let (url, received) = fake_service(vec![
            ok(json!({"audio_url": "https://api.gladia.io/file/abc"})),
            ok(json!({"id": JOB})),
            done("Hello.", json!(["en"])),
        ]);
        let mut plugin = configured(&url);
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["language"], "en");
        received.recv().unwrap();
        let start: Value = serde_json::from_slice(&received.recv().unwrap().body).unwrap();
        assert_eq!(
            start,
            json!({"audio_url": "https://api.gladia.io/file/abc", "model": "solaria-1"})
        );
    }

    #[test]
    fn each_utterance_with_times_is_a_segment() {
        let utterances = json!([
            {"text": " Hello there. ", "start": 0.21, "end": 1.4, "language": "en"},
            {"text": "How are you?", "start": 1.9, "end": 3.1, "language": "en"},
            {"text": "Fine.", "language": "en"},
            {"text": " ", "start": 3.2, "end": 3.3}
        ]);
        let result = json!({"result": {"transcription": {
            "full_transcript": "Hello there. How are you? Fine.",
            "languages": ["en"],
            "utterances": utterances}}});
        let transcript = parse_result(&result, None).unwrap();
        let segments: Vec<(&str, f64, f64)> = transcript
            .segments
            .iter()
            .map(|s| (s.text.as_str(), s.start, s.end))
            .collect();
        assert_eq!(
            segments,
            [("Hello there.", 0.21, 1.4), ("How are you?", 1.9, 3.1)]
        );
        let without = json!({"result": {"transcription": {"full_transcript": "Hi."}}});
        assert!(parse_result(&without, None).unwrap().segments.is_empty());
    }

    #[test]
    fn a_failed_job_is_a_server_error() {
        let (url, _received) = fake_service(vec![
            ok(json!({"audio_url": "https://api.gladia.io/file/abc"})),
            ok(json!({"id": JOB})),
            ok(json!({"id": JOB, "status": "error", "error_code": 500})),
        ]);
        let mut plugin = configured(&url);
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "server");
    }

    #[test]
    fn reports_gladias_own_words_for_a_refused_request() {
        let refusal = json!({"statusCode": 400, "message": "Invalid language: xx"});
        let (url, _received) = fake_service(vec![("400 Bad Request", refusal.to_string())]);
        let mut plugin = configured(&url);
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert_eq!(reply["error"]["data"]["detail"], "Invalid language: xx");
    }

    #[test]
    fn the_manifest_names_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-gladia");
        // The host sends the dictionary terms only to a plugin that asks.
        assert_eq!(manifest["dictionaryTerms"]["support"], "supported");
    }
}
