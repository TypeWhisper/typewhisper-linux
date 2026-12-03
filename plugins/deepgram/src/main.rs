//! Deepgram's Nova models as a TypeWhisper plugin process.
//!
//! As the macOS and Windows plugins do, the plugin sends a recording to
//! Deepgram's `/v1/listen` as the body of one request, a 16 kHz WAV file, with
//! the options in the query. Deepgram takes files of up to 2 GB, so long
//! recordings go in one piece.
//!
//! The spoken language goes as `language`. Without one, or with several,
//! Deepgram would assume English. Nova-3 then gets `multi`, which recognizes
//! and switches between languages, as on macOS. Nova-2 knows `multi` only for
//! English and Spanish, so it gets `detect_language`, as on Windows, which
//! picks the spoken language of the whole recording. The dictionary terms go
//! as `keyterm` to Nova-3 and as `keywords` to Nova-2.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Transcript};
use tw_openai_transcription as openai;

const PLUGIN_ID: &str = "com.typewhisper.deepgram";
const BASE_URL: &str = "https://api.deepgram.com";
/// Deepgram's limit for an uploaded file.
const MAXIMUM_UPLOAD_BYTES: usize = 2_000_000_000;
/// The macOS plugin sends at most this many dictionary terms.
const MAXIMUM_TERMS: usize = 100;
/// Nova-3's language for speech in one or more of several languages.
const MULTILINGUAL: &str = "multi";
/// What a query value keeps as it is: letters, digits and `-._~`.
const QUERY_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Both models take several languages: one goes as it is, Deepgram detects
/// which of more than one is spoken.
static NOVA_3: Model = Model::new("nova-3", "Nova-3")
    .with_language_hints()
    .with_languages(NOVA_3_LANGUAGES);
static NOVA_2: Model = Model::new("nova-2", "Nova-2")
    .with_language_hints()
    .with_languages(NOVA_2_LANGUAGES);

/// Deepgram's language codes per model, as the macOS plugin lists them,
/// without `multi`, which stands for automatic detection here.
/// <https://developers.deepgram.com/docs/models-languages-overview>
const NOVA_3_LANGUAGES: &[&str] = &[
    "af", "af-ZA", "ar", "ar-AE", "ar-DZ", "ar-EG", "ar-IQ", "ar-IR", "ar-JO", "ar-KW", "ar-LB",
    "ar-MA", "ar-PS", "ar-QA", "ar-SA", "ar-SD", "ar-SY", "ar-TD", "ar-TN", "as", "as-IN", "be",
    "bg", "bn", "bs", "ca", "cs", "cs-CZ", "da", "da-DK", "de", "de-CH", "el", "en", "en-AU",
    "en-GB", "en-IN", "en-NZ", "en-US", "es", "es-419", "et", "fa", "fi", "fr", "fr-CA", "gu",
    "gu-IN", "he", "hi", "hr", "hu", "hy", "id", "it", "ja", "ka", "ka-GE", "kk", "kk-KZ", "kn",
    "ko", "ko-KR", "lt", "lv", "mk", "mn", "mr", "ms", "ne", "nl", "nl-BE", "no", "pa", "pa-IN",
    "pl", "ps", "ps-AF", "pt", "pt-BR", "pt-PT", "ro", "ru", "sk", "sl", "sr", "sv", "sv-SE", "ta",
    "te", "th", "th-TH", "tl", "tr", "tr-TR", "uk", "ur", "vi", "zh", "zh-CN", "zh-Hans",
    "zh-Hant", "zh-HK", "zh-TW",
];
const NOVA_2_LANGUAGES: &[&str] = &[
    "bg", "ca", "cs", "da", "da-DK", "de", "de-CH", "el", "en", "en-AU", "en-GB", "en-IN", "en-NZ",
    "en-US", "es", "es-419", "et", "fi", "fr", "fr-CA", "hi", "hu", "id", "it", "ja", "ko",
    "ko-KR", "lt", "lv", "ms", "nl", "nl-BE", "no", "pl", "pt", "pt-BR", "pt-PT", "ro", "ru", "sk",
    "sv", "sv-SE", "th", "th-TH", "tr", "uk", "vi", "zh", "zh-CN", "zh-Hans", "zh-Hant", "zh-HK",
    "zh-TW",
];

struct Deepgram {
    base_url: String,
}

impl Deepgram {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
        }
    }

    /// The request's address with the job's options in the query, for the
    /// spoken `language` or none.
    fn url(&self, job: &Job<'_>, language: Option<&str>) -> String {
        let nova_3 = job.model.id.starts_with("nova-3");
        let mut url = format!(
            "{}/v1/listen?model={}&smart_format=true&punctuate=true",
            self.base_url,
            encoded(job.model.id)
        );
        match language {
            Some(language) => url.push_str(&format!("&language={}", encoded(language))),
            None if nova_3 => url.push_str(&format!("&language={MULTILINGUAL}")),
            None => url.push_str("&detect_language=true"),
        }
        let terms = if nova_3 { "keyterm" } else { "keywords" };
        for term in job.terms().into_iter().take(MAXIMUM_TERMS) {
            url.push_str(&format!("&{terms}={}", encoded(term)));
        }
        url
    }
}

impl Engine for Deepgram {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "Deepgram"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&NOVA_3, &NOVA_2]
    }

    fn languages(&self) -> &'static [&'static str] {
        NOVA_3_LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let languages = job.languages();
        let requested = match languages.as_slice() {
            [one] => Some(*one),
            _ => None,
        };
        let url = self.url(job, requested);
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let authorization = format!("Token {}", job.api_key);
        let headers = [("Authorization", authorization.as_str())];
        let answer = openai::post(&url, &headers, "audio/wav", &wav, job.time_left()?)?;
        parse_answer(&answer, requested)
    }
}

fn encoded(value: &str) -> String {
    utf8_percent_encode(value, QUERY_VALUE).to_string()
}

/// The text of the first channel's best alternative. The language is the
/// requested one, or else the one Deepgram detected.
fn parse_answer(body: &str, requested: Option<&str>) -> Result<Transcript, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| {
        Error::new(
            ErrorKind::Server,
            "The service answered with something other than JSON.",
        )
    })?;
    let channel = &json["results"]["channels"][0];
    let alternative = &channel["alternatives"][0];
    let text = alternative["transcript"]
        .as_str()
        .ok_or_else(|| Error::new(ErrorKind::Server, "Deepgram sent no transcript."))?;
    let detected = channel["detected_language"]
        .as_str()
        .or_else(|| alternative["languages"][0].as_str());
    Ok(Transcript {
        text: text.trim().to_owned(),
        language: requested.or(detected).map(str::to_owned),
        duration: json["metadata"]["duration"].as_f64(),
        segments: Vec::new(),
    })
}

fn main() -> std::io::Result<()> {
    cloud::run(Deepgram::new(BASE_URL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};
    use serde_json::json;

    fn plugin(url: &str, model: &str) -> Plugin<Deepgram> {
        let mut plugin = Plugin::new(Deepgram::new(url));
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": model}, "secrets": {"api-key": "dg-test"}}),
        );
        plugin
    }

    /// The path and the query of the request line.
    fn target(request: &Received) -> &str {
        request.head.split_whitespace().nth(1).unwrap()
    }

    fn answer(transcript: &str, extra: Value) -> (&'static str, String) {
        let mut channel = json!({"alternatives": [{"transcript": transcript}]});
        if let Some(extra) = extra.as_object() {
            channel.as_object_mut().unwrap().extend(extra.clone());
        }
        let body = json!({"metadata": {"duration": 2.0}, "results": {"channels": [channel]}});
        ("200 OK", body.to_string())
    }

    #[test]
    fn offers_nova_3_and_nova_2_with_their_languages() {
        let mut plugin = Plugin::new(Deepgram::new(BASE_URL));
        let info = initialize(&mut plugin);
        let models = info["models"].as_array().unwrap();
        let ids: Vec<&str> = models.iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["nova-3", "nova-2"]);
        assert_eq!(models[0]["recommended"], true);
        assert_eq!(models[0]["acceptsLanguageHints"], true);
        assert_eq!(info["supportsTranslation"], false);
        let count = |model: &Value| model["supportedLanguages"].as_array().unwrap().len();
        assert_eq!((count(&models[0]), count(&models[1])), (104, 53));
        let base = |codes: &[&str]| codes.iter().filter(|c| !c.contains('-')).count();
        assert_eq!((base(NOVA_3_LANGUAGES), base(NOVA_2_LANGUAGES)), (59, 33));
        assert!(!NOVA_3_LANGUAGES.contains(&MULTILINGUAL));
    }

    #[test]
    fn sends_the_wav_with_one_language_and_the_terms_as_keyterms() {
        let (url, received) = fake_service(vec![answer(" Hallo TypeWhisper. ", json!({}))]);
        let mut plugin = plugin(&url, "nova-3");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de-CH",
                   "prompt": "TypeWhisper, Grüezi & Co, typewhisper"}),
            &[0.1; 8000],
        );
        assert_eq!(reply["result"]["text"], "Hallo TypeWhisper.");
        assert_eq!(reply["result"]["language"], "de-CH");
        let request = received.recv().unwrap();
        assert_eq!(
            target(&request),
            "/v1/listen?model=nova-3&smart_format=true&punctuate=true&language=de-CH\
             &keyterm=TypeWhisper&keyterm=Gr%C3%BCezi%20%26%20Co"
        );
        assert_eq!(request.header("Authorization"), Some("Token dg-test"));
        assert_eq!(request.header("Content-Type"), Some("audio/wav"));
        // A WAV file of the samples as they are, without padding.
        assert_eq!(&request.body[..4], b"RIFF");
        assert_eq!(request.body.len(), 44 + 16000);
    }

    #[test]
    fn lets_deepgram_detect_the_language_without_one_and_reports_it() {
        let answers = vec![
            answer("Hello.", json!({"detected_language": "en"})),
            answer("Hallo.", json!({})),
        ];
        let (url, received) = fake_service(answers);
        let mut nova_2 = plugin(&url, "nova-2");
        let reply = dictate(
            &mut nova_2,
            json!({"requestId": "dictation", "prompt": "Groq"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["language"], "en");
        let request = received.recv().unwrap();
        assert!(target(&request).ends_with("&punctuate=true&detect_language=true&keywords=Groq"));

        let mut nova_3 = plugin(&url, "nova-3");
        let reply = dictate(
            &mut nova_3,
            json!({"requestId": "dictation", "languageHints": ["de", "en"]}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hallo.");
        assert!(reply["result"]["language"].is_null());
        assert!(target(&received.recv().unwrap()).ends_with("&punctuate=true&language=multi"));
    }

    #[test]
    fn reads_the_language_of_a_multilingual_answer() {
        let body = json!({"results": {"channels": [{"alternatives": [
            {"transcript": "Guten Morgen", "languages": ["de", "en"]}]}]}});
        let transcript = parse_answer(&body.to_string(), None).unwrap();
        assert_eq!(transcript.language.as_deref(), Some("de"));
        assert_eq!(transcript.duration, None);
        let missing = parse_answer(r#"{"results": {}}"#, None).unwrap_err();
        assert_eq!(missing.message, "Deepgram sent no transcript.");
    }

    #[test]
    fn limits_the_terms() {
        let prompt: Vec<String> = (0..150).map(|i| format!("Term{i}")).collect();
        let (url, received) = fake_service(vec![answer("", json!({}))]);
        let mut plugin = plugin(&url, "nova-3");
        dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": prompt.join(", ")}),
            &[0.1; 1600],
        );
        let request = received.recv().unwrap();
        assert_eq!(target(&request).matches("&keyterm=").count(), MAXIMUM_TERMS);
    }

    #[test]
    fn reports_deepgrams_own_words_for_a_refused_request() {
        let refused = (
            "400 Bad Request",
            json!({"err_code": "Bad Request", "err_msg": "No such model: nova-9."}).to_string(),
        );
        let (url, _received) = fake_service(vec![refused]);
        let mut plugin = plugin(&url, "nova-3");
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert_eq!(reply["error"]["data"]["detail"], "No such model: nova-9.");
    }

    #[test]
    fn the_manifest_names_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-deepgram");
    }
}
