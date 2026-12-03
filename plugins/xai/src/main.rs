//! xAI's Grok speech to text as a TypeWhisper plugin process.
//!
//! As the macOS and Windows plugins do without live text, the plugin sends a
//! recording to `/v1/stt` as a 16 kHz WAV file in a multipart form. xAI needs
//! the file as the form's last field. With a spoken language the plugin also
//! asks for written numbers and units (`format`), which xAI does only with a
//! language. Dictionary terms go as `keyterm`, one field per term. The word
//! timings become segments, one per word, as on both platforms.

use serde_json::Value;
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
use tw_openai_transcription as openai;

const PLUGIN_ID: &str = "com.typewhisper.xai";
const BASE_URL: &str = "https://api.x.ai";
/// xAI's limit for an uploaded file, 500 MB.
const MAXIMUM_UPLOAD_BYTES: usize = 500_000_000;
/// xAI's limits for `keyterm`.
const MAXIMUM_TERMS: usize = 100;
const MAXIMUM_TERM_CHARACTERS: usize = 50;

static GROK_2: Model = Model::new("grok-voice-transcribe-2.0", "Grok Voice Transcribe 2.0");

/// The languages xAI lists for its speech to text, as the macOS plugin has
/// them, under the app's codes: Norwegian is `no` and Tagalog `tl` here, so
/// that a language chosen for another engine stays chosen.
/// <https://docs.x.ai/developers/model-capabilities/audio/speech-to-text>
const LANGUAGES: &[&str] = &[
    "ar", "bg", "bs", "ca", "cs", "da", "de", "el", "en", "es", "fa", "fi", "fr", "hi", "hr", "hu",
    "id", "it", "ja", "ko", "mk", "ms", "nl", "no", "pl", "pt", "ro", "ru", "sk", "sv", "th", "tl",
    "tr", "uk", "ur", "vi", "yue", "zh",
];

/// The app's code and xAI's for the languages whose codes differ: xAI knows
/// Norwegian Bokmål as `nb` and Filipino as `fil`.
const XAI_CODES: [(&str, &str); 2] = [("no", "nb"), ("tl", "fil")];

struct Xai {
    base_url: String,
}

impl Xai {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
        }
    }
}

impl Engine for Xai {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "xAI"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&GROK_2]
    }

    /// The macOS plugin's `grok-stt` and earlier models give way to the
    /// current one, which xAI also uses without a model.
    fn model(&self, _id: &str) -> Option<&'static Model> {
        Some(&GROK_2)
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let language = job.language();
        let mut fields = vec![("model", job.model.id)];
        fields.extend(terms(job).into_iter().map(|term| ("keyterm", term)));
        if let Some(language) = language {
            fields.push(("format", "true"));
            fields.push(("language", xai_code(language)));
        }
        let body = openai::form_file_last(&fields, &wav);
        let url = format!("{}/v1/stt", self.base_url);
        let authorization = format!("Bearer {}", job.api_key);
        let headers = [("Authorization", authorization.as_str())];
        let answer = openai::post(
            &url,
            &headers,
            &body.content_type,
            &body.bytes,
            job.time_left()?,
        )?;
        parse_answer(&answer, language)
    }
}

/// xAI's code for one of the app's languages.
fn xai_code(language: &str) -> &str {
    XAI_CODES
        .iter()
        .find(|(app, _)| app.eq_ignore_ascii_case(language))
        .map_or(language, |&(_, xai)| xai)
}

/// The app's code for a language xAI reports.
fn app_code(language: &str) -> &str {
    XAI_CODES
        .iter()
        .find(|(_, xai)| xai.eq_ignore_ascii_case(language))
        .map_or(language, |&(app, _)| app)
}

/// The dictionary terms that xAI takes, in their order.
fn terms<'a>(job: &'a Job<'_>) -> Vec<&'a str> {
    job.terms()
        .into_iter()
        .filter(|term| term.chars().count() <= MAXIMUM_TERM_CHARACTERS)
        .take(MAXIMUM_TERMS)
        .collect()
}

/// The text, the language xAI reports or else the requested one, and a
/// segment per word.
fn parse_answer(body: &str, requested: Option<&str>) -> Result<Transcript, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| {
        Error::new(
            ErrorKind::Server,
            "The service answered with something other than JSON.",
        )
    })?;
    let segments: Vec<Segment> = json["words"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|word| {
            let text = word["text"].as_str().filter(|t| !t.trim().is_empty())?;
            Some(Segment {
                text: text.to_owned(),
                start: word["start"].as_f64()?,
                end: word["end"].as_f64()?,
                no_speech_probability: None,
            })
        })
        .collect();
    let language = json["language"]
        .as_str()
        .filter(|l| !l.trim().is_empty())
        .map(app_code)
        .or(requested);
    let last_word = segments.iter().map(|s| s.end).reduce(f64::max);
    Ok(Transcript {
        text: json["text"].as_str().unwrap_or_default().trim().to_owned(),
        language: language.map(str::to_owned),
        duration: json["duration"].as_f64().or(last_word),
        segments,
    })
}

fn main() -> std::io::Result<()> {
    cloud::run(Xai::new(BASE_URL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};
    use serde_json::json;

    fn configured(url: &str) -> Plugin<Xai> {
        let mut plugin = Plugin::new(Xai::new(url));
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "grok-stt"}, "secrets": {"api-key": "xai-test"}}),
        );
        plugin
    }

    /// The names of the form's parts, in their order.
    fn names(request: &Received) -> Vec<String> {
        request
            .text()
            .split("Content-Disposition: form-data; name=\"")
            .skip(1)
            .map(|part| part.split('"').next().unwrap().to_owned())
            .collect()
    }

    fn answer(body: Value) -> (&'static str, String) {
        ("200 OK", body.to_string())
    }

    #[test]
    fn offers_grok_voice_transcribe_and_its_languages() {
        let mut plugin = Plugin::new(Xai::new(BASE_URL));
        let info = initialize(&mut plugin);
        let models = info["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "grok-voice-transcribe-2.0");
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 38);
        assert_eq!(info["supportsTranslation"], false);
        assert_eq!(
            Xai::new(BASE_URL).model("grok-voice-transcribe-1.0"),
            Some(&GROK_2)
        );
    }

    #[test]
    fn sends_the_file_last_with_the_language_and_the_terms() {
        let words = json!([{"text": "Hallo", "start": 0.2, "end": 0.5},
                           {"text": "TypeWhisper.", "start": 0.5, "end": 1.1}]);
        let body = json!({"text": " Hallo TypeWhisper. ", "language": "de", "duration": 1.3,
                          "words": words});
        let (url, received) = fake_service(vec![answer(body)]);
        let mut plugin = configured(&url);
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "prompt": "TypeWhisper, Groq"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hallo TypeWhisper.");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hallo", "start": 0.2, "end": 0.5},
                   {"text": "TypeWhisper.", "start": 0.5, "end": 1.1}])
        );
        let request = received.recv().unwrap();
        assert!(request.head.starts_with("POST /v1/stt "));
        assert_eq!(request.header("Authorization"), Some("Bearer xai-test"));
        assert_eq!(
            names(&request),
            ["model", "keyterm", "keyterm", "format", "language", "file"]
        );
        let text = request.text();
        assert!(text.contains("name=\"model\"\r\n\r\ngrok-voice-transcribe-2.0\r\n"));
        assert!(text.contains("name=\"language\"\r\n\r\nde\r\n"));
    }

    #[test]
    fn sends_norwegian_and_tagalog_under_xais_codes() {
        assert!(LANGUAGES.contains(&"no") && LANGUAGES.contains(&"tl"));
        assert!(!LANGUAGES.contains(&"nb") && !LANGUAGES.contains(&"fil"));
        let answers = vec![
            answer(json!({"text": "Hei.", "language": "nb"})),
            answer(json!({"text": "Kumusta.", "language": "fil"})),
        ];
        let (url, received) = fake_service(answers);
        let mut plugin = configured(&url);
        for (app, xai) in [("no", "nb"), ("tl", "fil")] {
            let reply = dictate(
                &mut plugin,
                json!({"requestId": "dictation", "language": app}),
                &[0.1; 1600],
            );
            assert_eq!(reply["result"]["language"], app);
            let request = received.recv().unwrap();
            assert!(names(&request).contains(&"format".to_owned()));
            assert!(
                request
                    .text()
                    .contains(&format!("name=\"language\"\r\n\r\n{xai}\r\n"))
            );
        }
    }

    #[test]
    fn leaves_out_format_without_a_language_and_long_terms() {
        let mut prompt = vec!["x".repeat(51)];
        prompt.extend((0..120).map(|i| format!("Term{i}")));
        // A language name, should xAI send one, reaches the host as its code.
        let named = answer(json!({"text": "Hello.", "language": "English"}));
        let (url, received) = fake_service(vec![named]);
        let mut plugin = configured(&url);
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": prompt.join(", ")}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["language"], "en");
        let names = names(&received.recv().unwrap());
        assert_eq!(
            names.iter().filter(|n| *n == "keyterm").count(),
            MAXIMUM_TERMS
        );
        assert!(!names.iter().any(|n| n == "format" || n == "language"));
        assert_eq!(names.last().unwrap(), "file");
    }

    #[test]
    fn makes_a_segment_per_word() {
        let body = json!({"text": "Hi there", "words": [
            {"text": "Hi", "start": 0.1, "end": 0.3}, {"text": " ", "start": 0.3, "end": 0.3},
            {"text": "there", "start": 0.4, "end": 0.9}, {"text": "late"}]});
        let transcript = parse_answer(&body.to_string(), Some("en")).unwrap();
        let texts: Vec<&str> = transcript
            .segments
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(texts, ["Hi", "there"]);
        assert_eq!(transcript.duration, Some(0.9));
        assert_eq!(transcript.language.as_deref(), Some("en"));
    }

    #[test]
    fn reports_xais_own_words_for_a_refused_request() {
        let refusal = json!({"code": "Client specified an invalid argument",
                             "error": "Unsupported language: xx"});
        let (url, _received) = fake_service(vec![("400 Bad Request", refusal.to_string())]);
        let mut plugin = configured(&url);
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert_eq!(reply["error"]["data"]["detail"], "Unsupported language: xx");
    }

    #[test]
    fn the_manifest_names_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-xai");
        assert_eq!(manifest["dictionaryTerms"]["support"], "supported");
    }
}
