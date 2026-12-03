//! Mistral's Voxtral transcription models as a TypeWhisper plugin process.
//!
//! As the Windows plugin does for complete recordings, the plugin sends a
//! 16 kHz WAV file to `/v1/audio/transcriptions` in a multipart form. Mistral
//! takes a language only from the model's list and rejects a request with a
//! language and `return_language` together, so the plugin sends the base code
//! of a listed language, or else asks for the detected one. Dictionary terms
//! go as `context_bias`, one field per term.

use tw_cloud_plugin::{self as cloud, Engine, Error, Job, Model, Transcript};
use tw_openai_transcription as openai;

const PLUGIN_ID: &str = "com.typewhisper.voxtral";
const BASE_URL: &str = "https://api.mistral.ai";
/// Mistral names no limit for an uploaded file, so this is the WAV format's.
const MAXIMUM_UPLOAD_BYTES: usize = u32::MAX as usize;
/// The Windows plugin's limits for `context_bias`: Mistral sets none, the
/// terms count against the model's context.
const MAXIMUM_TERMS: usize = 200;
const MAXIMUM_TERM_CHARACTERS: usize = 200;
const MAXIMUM_TERMS_CHARACTERS: usize = 8000;

static MINI: Model = Model::new("voxtral-mini-transcribe-3-0", "Voxtral Mini Transcribe 3");
static SMALL: Model = Model::new("voxtral-small-transcribe-3-0", "Voxtral Small Transcribe 3");

/// Earlier names and aliases of the two models, as the Windows plugin maps
/// them. A saved realtime model gives way to Mini, which the Windows plugin
/// uses for complete recordings.
const ALIASES: &[(&str, &Model)] = &[
    ("voxtral-mini-transcribe-3", &MINI),
    ("voxtral-mini-transcribe-latest", &MINI),
    ("voxtral-mini-2602", &MINI),
    ("voxtral-mini-latest", &MINI),
    ("voxtral-mini-transcribe-realtime-3-0", &MINI),
    ("voxtral-mini-transcribe-realtime-3", &MINI),
    ("voxtral-mini-transcribe-realtime-2602", &MINI),
    ("voxtral-mini-realtime-2602", &MINI),
    ("voxtral-mini-realtime-latest", &MINI),
    ("voxtral-small-transcribe-3", &SMALL),
    ("voxtral-small-transcribe-latest", &SMALL),
];

/// The languages Mistral accepted for Voxtral Transcribe 3 in the Windows
/// plugin's test of 6 November 2026.
const LANGUAGES: &[&str] = &[
    "ar", "en", "de", "es", "fr", "hi", "it", "nl", "pt", "zh", "ru", "ko", "ja", "id", "tr", "vi",
    "sv", "pl", "th", "tl", "no", "da", "hu", "cs", "uk", "ro", "ms", "ca", "el", "sk", "fi", "lv",
    "km", "pa", "ta", "my", "bg", "mr", "ur", "et", "te", "gu", "kn", "fa", "sl", "ml", "is", "bn",
    "hr", "mk", "eu", "sr", "ps", "lb", "ga", "or", "lt", "mt",
];

struct Mistral {
    base_url: String,
}

impl Mistral {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
        }
    }
}

impl Engine for Mistral {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "Mistral"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&MINI, &SMALL]
    }

    fn model(&self, id: &str) -> Option<&'static Model> {
        let listed = self.models().into_iter().find(|m| m.id == id);
        listed.or_else(|| {
            ALIASES
                .iter()
                .find(|(alias, _)| *alias == id)
                .map(|(_, model)| *model)
        })
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let language = language(job.language());
        let mut fields = vec![("model", job.model.id)];
        match language {
            Some(language) => fields.push(("language", language)),
            None => fields.push(("return_language", "true")),
        }
        fields.extend(terms(job).into_iter().map(|term| ("context_bias", term)));
        let body = openai::form(&fields, &wav);
        let url = format!("{}/v1/audio/transcriptions", self.base_url);
        let mut transcript = openai::send(&url, Some(job.api_key), &body, job.time_left()?)?;
        if transcript.language.as_deref().is_none_or(str::is_empty) {
            transcript.language = language.map(str::to_owned);
        }
        Ok(transcript)
    }
}

/// The listed language for a spoken one, by its base code, such as `de` for
/// `de-CH`, or `None` to let Mistral detect it.
fn language(spoken: Option<&str>) -> Option<&'static str> {
    let base = spoken?.split(['-', '_']).next()?.to_lowercase();
    LANGUAGES.iter().copied().find(|code| *code == base)
}

/// The dictionary terms within the Windows plugin's limits, in their order.
fn terms<'a>(job: &'a Job<'_>) -> Vec<&'a str> {
    let mut terms = Vec::new();
    let mut characters = 0;
    let short = |term: &&str| term.chars().count() <= MAXIMUM_TERM_CHARACTERS;
    for term in job.terms().into_iter().filter(short).take(MAXIMUM_TERMS) {
        let separator = if terms.is_empty() { 0 } else { 2 };
        characters += separator + term.chars().count();
        if characters > MAXIMUM_TERMS_CHARACTERS {
            break;
        }
        terms.push(term);
    }
    terms
}

fn main() -> std::io::Result<()> {
    cloud::run(Mistral::new(BASE_URL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};
    use serde_json::{Value, json};

    fn configured(url: &str, model: &str) -> Plugin<Mistral> {
        let mut plugin = Plugin::new(Mistral::new(url));
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": model}, "secrets": {"api-key": "mi-test"}}),
        );
        plugin
    }

    /// The form's fields besides the file, in their order.
    fn sent_fields(request: &Received) -> Vec<(String, String)> {
        let text = request.text();
        text.split("Content-Disposition: form-data; name=\"")
            .skip(2)
            .map(|part| {
                let (name, rest) = part.split_once("\"\r\n\r\n").unwrap();
                let value = rest.split("\r\n--").next().unwrap();
                (name.to_owned(), value.to_owned())
            })
            .collect()
    }

    fn answer(body: Value) -> (&'static str, String) {
        ("200 OK", body.to_string())
    }

    #[test]
    fn offers_mini_and_small_and_maps_their_old_names() {
        let mut plugin = Plugin::new(Mistral::new(BASE_URL));
        let info = initialize(&mut plugin);
        let ids: Vec<&str> = info["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "voxtral-mini-transcribe-3-0",
                "voxtral-small-transcribe-3-0"
            ]
        );
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 58);
        assert_eq!(info["supportsTranslation"], false);
        let engine = Mistral::new(BASE_URL);
        assert_eq!(engine.model("voxtral-mini-latest"), Some(&MINI));
        assert_eq!(engine.model("voxtral-mini-realtime-latest"), Some(&MINI));
        assert_eq!(
            engine.model("voxtral-small-transcribe-latest"),
            Some(&SMALL)
        );
        assert_eq!(engine.model("whisper-1"), None);
    }

    #[test]
    fn sends_a_listed_language_and_the_terms() {
        let body = json!({"model": "voxtral-mini-transcribe-3-0", "text": " Grüezi. ",
                          "language": null,
                          "segments": [{"text": "Grüezi.", "start": 0.0, "end": 0.8}]});
        let (url, received) = fake_service(vec![answer(body)]);
        let mut plugin = configured(&url, "voxtral-mini-latest");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de-CH",
                   "prompt": "TypeWhisper, Grüezi mitenand"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Grüezi.");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Grüezi.", "start": 0.0, "end": 0.8}])
        );
        let request = received.recv().unwrap();
        assert!(request.head.starts_with("POST /v1/audio/transcriptions "));
        assert_eq!(request.header("Authorization"), Some("Bearer mi-test"));
        let expected = [
            ("model", "voxtral-mini-transcribe-3-0"),
            ("language", "de"),
            ("context_bias", "TypeWhisper"),
            ("context_bias", "Grüezi mitenand"),
        ];
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        assert_eq!(sent_fields(&request), expected);
    }

    #[test]
    fn asks_for_the_language_without_a_listed_one() {
        let answers = vec![
            answer(json!({"text": "Hello.", "language": "en"})),
            answer(json!({"text": "Hallo."})),
        ];
        let (url, received) = fake_service(answers);
        let mut plugin = configured(&url, "voxtral-small-transcribe-3-0");
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["language"], "en");
        let fields = sent_fields(&received.recv().unwrap());
        assert_eq!(fields[1], ("return_language".into(), "true".into()));

        // Swahili is not on the list.
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "sw"}),
            &[0.1; 1600],
        );
        assert!(reply["result"]["language"].is_null());
        let fields = sent_fields(&received.recv().unwrap());
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[1].0, "return_language");
    }

    #[test]
    fn keeps_the_terms_within_the_limits() {
        let mut prompt = vec!["x".repeat(201)];
        prompt.extend((0..300).map(|i| format!("Term{i:03}")));
        let (url, received) = fake_service(vec![answer(json!({"text": ""}))]);
        let mut plugin = configured(&url, "voxtral-mini-transcribe-3-0");
        dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": prompt.join(", ")}),
            &[0.1; 1600],
        );
        let fields = sent_fields(&received.recv().unwrap());
        let terms = fields
            .iter()
            .filter(|(name, _)| name == "context_bias")
            .count();
        assert_eq!(terms, MAXIMUM_TERMS);

        let long: Vec<String> = (0..60)
            .map(|i| format!("{i:02}{}", "y".repeat(148)))
            .collect();
        let (url, received) = fake_service(vec![answer(json!({"text": ""}))]);
        let mut plugin = configured(&url, "voxtral-mini-transcribe-3-0");
        dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": long.join(", ")}),
            &[0.1; 1600],
        );
        let fields = sent_fields(&received.recv().unwrap());
        let terms = fields
            .iter()
            .filter(|(name, _)| name == "context_bias")
            .count();
        // 52 terms of 150 characters with ", " between them stay within 8000.
        assert_eq!(terms, 52);
    }

    #[test]
    fn reports_mistrals_own_words_for_a_refused_request() {
        let refusal = json!({"object": "error", "type": "invalid_request_error",
                             "message": {"detail": [{"loc": ["body", "language"],
                                                     "msg": "Input should be a valid language"}]}});
        let (url, _received) =
            fake_service(vec![("422 Unprocessable Entity", refusal.to_string())]);
        let mut plugin = configured(&url, "voxtral-mini-transcribe-3-0");
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert_eq!(
            reply["error"]["data"]["detail"],
            "Input should be a valid language"
        );
    }

    #[test]
    fn the_manifest_names_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-mistral");
        assert_eq!(manifest["dictionaryTerms"]["support"], "supported");
    }
}
