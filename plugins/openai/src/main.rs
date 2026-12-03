//! OpenAI's transcription models as a TypeWhisper plugin process.
//!
//! The models and their requests are those of the macOS plugin. GPT
//! Transcribe takes the spoken languages, the dictionary terms as keywords and
//! the user's transcription context. Whisper 1 and the GPT-4o models take one
//! language and the dictionary terms as their prompt, and Whisper 1 also
//! translates into English. OpenAI shuts the three older models down on 26
//! February 2027; from then on the plugin offers GPT Transcribe alone and uses
//! it for a saved older model, as the macOS plugin does.
//!
//! Each request carries a 16 kHz WAV file, as in the Windows app. Recordings
//! longer than ten minutes, or five for the GPT-4o models, go in parts, as on
//! macOS, since OpenAI takes at most 25 MB in one request.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tw_cloud_plugin::{self as cloud, Engine, Error, Job, Model, Transcript, chunks};
use tw_openai_transcription::{self as openai, WHISPER_LANGUAGES};

const PLUGIN_ID: &str = "com.typewhisper.openai";
const BASE_URL: &str = "https://api.openai.com/v1";
/// OpenAI's limit for an uploaded file.
const MAXIMUM_UPLOAD_BYTES: usize = 25_000_000;
/// The setting with the background for GPT Transcribe, as the macOS and
/// Windows plugins name it, and its length there.
const TRANSCRIPTION_CONTEXT: &str = "transcriptionContext";
const MAXIMUM_CONTEXT: usize = 8000;
/// The Windows plugin sends at most this many dictionary terms as keywords.
const MAXIMUM_KEYWORDS: usize = 100;
/// The GPT-4o models take at most 25 minutes of audio in one request; the
/// macOS plugin sends them parts of five.
const GPT_4O_PART: Duration = Duration::from_secs(300);
/// 26 February 2027, 00:00 UTC. OpenAI shuts down Whisper 1, GPT-4o
/// Transcribe and GPT-4o Mini Transcribe that day.
const OLDER_MODELS_SHUT_DOWN: u64 = 1_803_600_000;

static GPT_TRANSCRIBE: Model = Model::new("gpt-transcribe", "GPT Transcribe").with_language_hints();
static WHISPER_1: Model = Model::new("whisper-1", "Whisper 1").translating();
static GPT_4O_TRANSCRIBE: Model = Model::new("gpt-4o-transcribe", "GPT-4o Transcribe");
static GPT_4O_MINI_TRANSCRIBE: Model =
    Model::new("gpt-4o-mini-transcribe", "GPT-4o Mini Transcribe");

/// The models of the macOS plugin without its two live models, in its order.
const MODELS: [&Model; 4] = [
    &GPT_TRANSCRIBE,
    &WHISPER_1,
    &GPT_4O_TRANSCRIBE,
    &GPT_4O_MINI_TRANSCRIBE,
];

struct OpenAi {
    base_url: String,
    /// The time for the model list in seconds since 1970, for the tests; the
    /// clock's otherwise.
    now: Option<u64>,
}

impl OpenAi {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
            now: None,
        }
    }

    fn older_models_shut_down(&self) -> bool {
        let now = self.now.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        });
        now >= OLDER_MODELS_SHUT_DOWN
    }

    /// One request for `samples`, a part of the job's recording.
    fn transcribe_part(&self, job: &Job<'_>, samples: &[f32]) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(samples, MAXIMUM_UPLOAD_BYTES)?;
        let model = job.model;
        if model.id == GPT_TRANSCRIBE.id {
            let context = job.setting(TRANSCRIPTION_CONTEXT).map(clip_context);
            let keywords = keywords(&job.terms());
            let languages = job.languages();
            let mut fields = vec![("model", model.id), ("response_format", "json")];
            fields.extend(context.map(|c| ("prompt", c)));
            fields.extend(keywords.iter().map(|k| ("keywords[]", *k)));
            fields.extend(languages.iter().map(|l| ("languages[]", *l)));
            let url = format!("{}/audio/transcriptions", self.base_url);
            let body = openai::form(&fields, &wav);
            return openai::send(&url, Some(job.api_key), &body, job.time_left()?);
        }
        // A translation goes to its own endpoint and, as on macOS, without the
        // spoken language.
        let translate = job.options.translate;
        let endpoint = if translate {
            "translations"
        } else {
            "transcriptions"
        };
        let url = format!("{}/audio/{endpoint}", self.base_url);
        let request = openai::Request {
            url: &url,
            api_key: Some(job.api_key),
            model: model.id,
            language: job.language().filter(|_| !translate),
            prompt: job.options.prompt.as_deref(),
            response_format: if model.translates {
                "verbose_json"
            } else {
                "json"
            },
        };
        openai::transcribe(&request, &wav, job.time_left()?)
    }
}

impl Engine for OpenAi {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "OpenAI"
    }

    fn models(&self) -> Vec<&'static Model> {
        if self.older_models_shut_down() {
            vec![&GPT_TRANSCRIBE]
        } else {
            MODELS.to_vec()
        }
    }

    fn model(&self, id: &str) -> Option<&'static Model> {
        let model = MODELS.into_iter().find(|m| m.id == id)?;
        if self.older_models_shut_down() {
            Some(&GPT_TRANSCRIBE)
        } else {
            Some(model)
        }
    }

    fn languages(&self) -> &'static [&'static str] {
        WHISPER_LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let part = if job.model.id.starts_with("gpt-4o") {
            GPT_4O_PART
        } else {
            chunks::DEFAULT_LENGTH
        };
        let samples = chunks::padded(job.samples);
        chunks::transcribe(&samples, part, |part| self.transcribe_part(job, part))
    }
}

/// The dictionary terms that GPT Transcribe takes as keywords: without the
/// characters the macOS plugin leaves out, and at most as many as the Windows
/// plugin sends.
fn keywords<'a>(terms: &[&'a str]) -> Vec<&'a str> {
    terms
        .iter()
        .filter(|t| !t.contains(['<', '>', '\r', '\n']))
        .take(MAXIMUM_KEYWORDS)
        .copied()
        .collect()
}

fn clip_context(context: &str) -> &str {
    match context.char_indices().nth(MAXIMUM_CONTEXT) {
        Some((end, _)) => context[..end].trim_end(),
        None => context,
    }
}

fn main() -> std::io::Result<()> {
    cloud::run(OpenAi::new(BASE_URL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};
    use serde_json::{Value, json};

    /// The form fields of a multipart request, in their order, without the
    /// file.
    fn fields(request: &Received) -> Vec<(String, String)> {
        let content_type = request.header("Content-Type").unwrap();
        let boundary = content_type.split_once("boundary=").unwrap().1;
        request
            .text()
            .split(&format!("--{boundary}"))
            .filter_map(|part| {
                let (head, value) = part.split_once("\r\n\r\n")?;
                let name = head.split_once("name=\"")?.1.split_once('"')?.0;
                (!head.contains("filename="))
                    .then(|| (name.to_owned(), value.trim_end_matches("\r\n").to_owned()))
            })
            .collect()
    }

    fn path(request: &Received) -> &str {
        request.head.split_whitespace().nth(1).unwrap()
    }

    /// A plugin as it runs the day before OpenAI shuts the older models
    /// down; the test above covers the day itself.
    fn plugin(url: &str, model: &str, context: &str) -> Plugin<OpenAi> {
        let mut plugin = Plugin::new(OpenAi {
            base_url: format!("{url}/v1"),
            now: Some(OLDER_MODELS_SHUT_DOWN - 86_400),
        });
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": model, "transcriptionContext": context},
                   "secrets": {"api-key": "sk-test"}}),
        );
        plugin
    }

    fn ok(body: Value) -> (&'static str, String) {
        ("200 OK", body.to_string())
    }

    #[test]
    fn offers_the_macos_models_until_openai_shuts_the_older_ones_down() {
        let mut plugin = Plugin::new(OpenAi::new(BASE_URL));
        let info = initialize(&mut plugin);
        let ids: Vec<&str> = info["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        if now.as_secs() < OLDER_MODELS_SHUT_DOWN {
            assert_eq!(
                ids,
                [
                    "gpt-transcribe",
                    "whisper-1",
                    "gpt-4o-transcribe",
                    "gpt-4o-mini-transcribe"
                ]
            );
        }
        assert_eq!(info["models"][0]["recommended"], true);
        assert_eq!(info["models"][0]["acceptsLanguageHints"], true);
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 100);

        let engine = |now| OpenAi {
            base_url: BASE_URL.into(),
            now: Some(now),
        };
        let before = engine(OLDER_MODELS_SHUT_DOWN - 1);
        assert_eq!(before.models().len(), 4);
        assert_eq!(before.model("whisper-1"), Some(&WHISPER_1));
        let after = engine(OLDER_MODELS_SHUT_DOWN);
        assert_eq!(after.models(), [&GPT_TRANSCRIBE]);
        assert_eq!(after.model("whisper-1"), Some(&GPT_TRANSCRIBE));
        assert_eq!(after.model("gpt-4o-mini-transcribe"), Some(&GPT_TRANSCRIBE));
        assert_eq!(after.model("gpt-live-transcribe"), None);
    }

    #[test]
    fn sends_gpt_transcribe_the_languages_the_keywords_and_the_context() {
        let (url, received) = fake_service(vec![ok(json!({"text": "Hallo TypeWhisper."}))]);
        let mut plugin = plugin(
            &url,
            "gpt-transcribe",
            "  A talk about speech recognition. ",
        );
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "languageHints": ["en"],
                   "prompt": "TypeWhisper, <b>Bold</b>, Groq"}),
            &[0.1; 32000],
        );
        assert_eq!(reply["result"]["text"], "Hallo TypeWhisper.");
        let request = received.recv().unwrap();
        assert_eq!(path(&request), "/v1/audio/transcriptions");
        assert_eq!(request.header("Authorization"), Some("Bearer sk-test"));
        assert_eq!(
            fields(&request),
            [
                ("model", "gpt-transcribe"),
                ("response_format", "json"),
                ("prompt", "A talk about speech recognition."),
                ("keywords[]", "TypeWhisper"),
                ("keywords[]", "Groq"),
                ("languages[]", "de"),
                ("languages[]", "en"),
            ]
            .map(|(n, v)| (n.to_owned(), v.to_owned()))
        );
    }

    #[test]
    fn sends_the_older_models_one_language_and_the_terms_as_prompt() {
        let (url, received) = fake_service(vec![ok(json!({"text": "Hello."}))]);
        let mut plugin = plugin(&url, "gpt-4o-mini-transcribe", "Ignored here");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "en", "prompt": "TypeWhisper, Groq"}),
            &[0.1; 32000],
        );
        assert_eq!(reply["result"]["text"], "Hello.");
        let request = received.recv().unwrap();
        assert_eq!(path(&request), "/v1/audio/transcriptions");
        assert_eq!(
            fields(&request),
            [
                ("model", "gpt-4o-mini-transcribe"),
                ("response_format", "json"),
                ("language", "en"),
                ("prompt", "TypeWhisper, Groq"),
            ]
            .map(|(n, v)| (n.to_owned(), v.to_owned()))
        );
    }

    #[test]
    fn reports_the_language_whisper_1_detected_as_a_code() {
        let answer = json!({"text": "Hallo Welt.", "language": "german",
                            "segments": [{"text": "Hallo Welt.", "start": 0, "end": 1}]});
        let (url, received) = fake_service(vec![ok(answer)]);
        let mut plugin = plugin(&url, "whisper-1", "");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation"}),
            &[0.1; 32000],
        );
        assert_eq!(reply["result"]["text"], "Hallo Welt.");
        // OpenAI names the language; the app reads its code.
        assert_eq!(reply["result"]["language"], "de");
        let request = received.recv().unwrap();
        assert_eq!(path(&request), "/v1/audio/transcriptions");
        assert!(fields(&request).iter().all(|(n, _)| n != "language"));
    }

    #[test]
    fn translates_with_whisper_1_without_the_spoken_language() {
        let answer = json!({"text": "Hello world.", "language": "german",
                            "segments": [{"text": "Hello world.", "start": 0, "end": 1,
                                          "no_speech_prob": 0.1}]});
        let (url, received) = fake_service(vec![ok(answer)]);
        let mut plugin = plugin(&url, "whisper-1", "");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "translate": true}),
            &[0.1; 32000],
        );
        assert_eq!(reply["result"]["text"], "Hello world.");
        assert_eq!(reply["result"]["noSpeechProbability"], 0.1);
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hello world.", "start": 0.0, "end": 1.0}])
        );
        let request = received.recv().unwrap();
        assert_eq!(path(&request), "/v1/audio/translations");
        assert_eq!(
            fields(&request),
            [("model", "whisper-1"), ("response_format", "verbose_json")]
                .map(|(n, v)| (n.to_owned(), v.to_owned()))
        );

        // GPT Transcribe does not translate, so nothing goes out.
        let mut plugin = plugin_without_service("gpt-transcribe");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "translate": true}),
            &[0.1; 100],
        );
        assert_eq!(
            reply["error"]["message"],
            "GPT Transcribe does not translate."
        );
    }

    fn plugin_without_service(model: &str) -> Plugin<OpenAi> {
        plugin("http://127.0.0.1:9", model, "")
    }

    #[test]
    fn pads_short_recordings_to_a_second() {
        let (url, received) = fake_service(vec![ok(json!({"text": "Ja."}))]);
        let mut plugin = plugin(&url, "gpt-transcribe", "");
        dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        let request = received.recv().unwrap();
        // The WAV header and a second of 16-bit samples.
        assert!(request.body.len() > 44 + 32000);
        assert!(fields(&request).iter().all(|(n, _)| n != "languages[]"));
    }

    #[test]
    fn reports_a_refused_key_by_its_kind() {
        let refused = (
            "401 Unauthorized",
            json!({"error": {"message": "Incorrect API key provided: sk-test."}}).to_string(),
        );
        let (url, _received) = fake_service(vec![refused]);
        let mut plugin = plugin(&url, "gpt-transcribe", "");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation"}),
            &[0.1; 16000],
        );
        assert_eq!(reply["error"]["data"]["kind"], "authentication");
        assert!(reply["error"]["data"].get("detail").is_none());
    }

    #[test]
    fn limits_the_keywords_and_the_context() {
        let terms: Vec<String> = (0..150).map(|i| format!("Term{i}")).collect();
        let terms: Vec<&str> = terms.iter().map(String::as_str).collect();
        assert_eq!(keywords(&terms).len(), MAXIMUM_KEYWORDS);
        assert_eq!(keywords(&["a\nb", "x>y", "ok"]), ["ok"]);
        let long = "ä".repeat(MAXIMUM_CONTEXT + 10);
        assert_eq!(clip_context(&long).chars().count(), MAXIMUM_CONTEXT);
        assert_eq!(clip_context("short"), "short");
    }

    #[test]
    fn the_manifest_names_the_plugin_and_its_setting() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["settings"][0]["key"], TRANSCRIPTION_CONTEXT);
        assert_eq!(manifest["settings"][0]["maxLength"], MAXIMUM_CONTEXT);
    }
}
