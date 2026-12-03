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
//! picks the spoken language of the whole recording. The user's languages go
//! along where Deepgram takes them, unlike on macOS and Windows: Nova-3 gets
//! them as `language_hint`, Nova-2 detects only among them. The dictionary
//! terms go as `keyterm` to Nova-3 and as `keywords` to Nova-2.
//!
//! With `smart_format`, the answer has the text in sentences with their times,
//! which the host gets as segments for subtitles.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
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
/// The languages Nova-3 takes as `language_hint` with `multi`; Deepgram
/// refuses a request with any other hint.
/// <https://developers.deepgram.com/docs/multilingual-code-switching>
const NOVA_3_HINTS: &[&str] = &[
    "af", "ar", "be", "bg", "bn", "bs", "ca", "cs", "da", "de", "el", "en", "en-AU", "en-CA",
    "en-GB", "en-IN", "en-NZ", "en-US", "es", "et", "fa", "fi", "fr", "gl", "gu", "he", "hi", "hr",
    "hu", "id", "it", "ja", "kn", "ko", "lt", "lv", "mk", "mr", "ms", "nl", "nl-BE", "no", "pl",
    "pt", "ro", "ru", "sk", "sl", "sr", "sv", "ta", "te", "th", "tl", "tr", "uk", "vi", "xh", "zh",
    "zh-CN", "zh-Hans", "zh-HK", "zu",
];
/// The languages Deepgram's language detection picks from; `detect_language`
/// with some of them detects only among those.
/// <https://developers.deepgram.com/docs/language-detection>
const DETECTED_LANGUAGES: &[&str] = &[
    "bg", "ca", "cs", "da", "de", "de-CH", "el", "en", "es", "et", "fi", "fr", "hi", "hu", "id",
    "it", "ja", "ko", "lt", "lv", "ms", "nl", "nl-BE", "no", "pl", "pt", "ro", "ru", "sk", "sv",
    "th", "tr", "uk", "vi", "zh",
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
    /// spoken `languages`: one, several or none.
    fn url(&self, job: &Job<'_>, languages: &[&str]) -> String {
        let nova_3 = job.model.id.starts_with("nova-3");
        let mut url = format!(
            "{}/v1/listen?model={}&smart_format=true&punctuate=true",
            self.base_url,
            encoded(job.model.id)
        );
        match languages {
            [language] => url.push_str(&format!("&language={}", encoded(language))),
            _ if nova_3 => {
                url.push_str(&format!("&language={MULTILINGUAL}"));
                for hint in listed(languages, NOVA_3_HINTS) {
                    url.push_str(&format!("&language_hint={}", encoded(hint)));
                }
            }
            _ => {
                let among = listed(languages, DETECTED_LANGUAGES);
                if among.is_empty() {
                    url.push_str("&detect_language=true");
                }
                for language in among {
                    url.push_str(&format!("&detect_language={}", encoded(language)));
                }
            }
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
        let url = self.url(job, &languages);
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let authorization = format!("Token {}", job.api_key);
        let headers = [("Authorization", authorization.as_str())];
        let answer = openai::post(&url, &headers, "audio/wav", &wav, job.time_left()?)?;
        parse_answer(&answer, requested)
    }
}

/// Each of `languages` as `list` names it, the code itself or else its
/// language without the region, such as `de` for `de-CH`. Languages the list
/// lacks are left out.
fn listed(languages: &[&str], list: &[&'static str]) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = Vec::new();
    for language in languages {
        let base = language.split(['-', '_']).next().unwrap_or_default();
        let code = list
            .iter()
            .find(|code| code.eq_ignore_ascii_case(language))
            .or_else(|| list.iter().find(|code| code.eq_ignore_ascii_case(base)));
        if let Some(&code) = code
            && !found.contains(&code)
        {
            found.push(code);
        }
    }
    found
}

fn encoded(value: &str) -> String {
    utf8_percent_encode(value, QUERY_VALUE).to_string()
}

/// The text of the first channel's best alternative, with its sentences as
/// segments. The language is the requested one, or else the one Deepgram
/// detected.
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
        segments: sentences(alternative),
    })
}

/// The sentences of the paragraphs that `smart_format` adds to an
/// alternative, with their times in seconds. Sentences without text or times
/// are left out.
fn sentences(alternative: &Value) -> Vec<Segment> {
    let paragraphs = alternative["paragraphs"]["paragraphs"].as_array();
    paragraphs
        .into_iter()
        .flatten()
        .filter_map(|paragraph| paragraph["sentences"].as_array())
        .flatten()
        .filter_map(|sentence| {
            Some(Segment {
                text: sentence["text"].as_str()?.to_owned(),
                start: sentence["start"].as_f64()?,
                end: sentence["end"].as_f64()?,
                no_speech_probability: None,
            })
        })
        .collect()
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
        let reply = dictate(&mut nova_3, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "Hallo.");
        assert!(reply["result"]["language"].is_null());
        assert!(target(&received.recv().unwrap()).ends_with("&punctuate=true&language=multi"));
    }

    #[test]
    fn passes_several_languages_on_as_hints_or_candidates() {
        let answers = vec![
            answer("Hallo.", json!({})),
            answer("Hallo.", json!({"detected_language": "de-CH"})),
            answer("Hallo.", json!({})),
        ];
        let (url, received) = fake_service(answers);
        // Nova-3 takes the base language of de-CH and refuses Georgian as a hint.
        let mut nova_3 = plugin(&url, "nova-3");
        let hints =
            json!({"requestId": "dictation", "languageHints": ["de-CH", "zh-HK", "ka", "de"]});
        dictate(&mut nova_3, hints, &[0.1; 1600]);
        assert!(
            target(&received.recv().unwrap())
                .ends_with("&punctuate=true&language=multi&language_hint=de&language_hint=zh-HK")
        );
        // Nova-2 detects only among the user's languages.
        let mut nova_2 = plugin(&url, "nova-2");
        let hints = json!({"requestId": "dictation", "languageHints": ["de-CH", "en-US", "pt-BR"]});
        let reply = dictate(&mut nova_2, hints, &[0.1; 1600]);
        assert_eq!(reply["result"]["language"], "de-CH");
        assert!(target(&received.recv().unwrap()).ends_with(
            "&punctuate=true&detect_language=de-CH&detect_language=en&detect_language=pt"
        ));
        // Hints Deepgram knows none of leave it to plain multilingual recognition.
        let mut nova_3 = plugin(&url, "nova-3");
        let hints = json!({"requestId": "dictation", "languageHints": ["ka", "as"]});
        dictate(&mut nova_3, hints, &[0.1; 1600]);
        assert!(target(&received.recv().unwrap()).ends_with("&punctuate=true&language=multi"));
    }

    #[test]
    fn hands_the_sentences_with_their_times_to_the_host() {
        let paragraphs = json!({"paragraphs": [
            {"sentences": [{"text": "Hallo Welt.", "start": 0.08, "end": 0.9},
                           {"text": "Wie geht's?", "start": 1.1, "end": 1.94}]},
            {"sentences": [{"text": "Gut.", "start": 2.5, "end": 2.8},
                           {"text": "Ohne Zeit."}]}
        ]});
        let body = json!({"results": {"channels": [{"alternatives": [{
            "transcript": "Hallo Welt. Wie geht's? Gut. Ohne Zeit.",
            "paragraphs": paragraphs}]}]}});
        let (url, _received) = fake_service(vec![("200 OK", body.to_string())]);
        let mut plugin = plugin(&url, "nova-3");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation"}),
            &[0.1; 48000],
        );
        assert_eq!(
            reply["result"]["segments"],
            json!([
                {"text": "Hallo Welt.", "start": 0.08, "end": 0.9},
                {"text": "Wie geht's?", "start": 1.1, "end": 1.94},
                {"text": "Gut.", "start": 2.5, "end": 2.8}
            ])
        );
        // An answer without paragraphs has no segments.
        let plain =
            json!({"results": {"channels": [{"alternatives": [{"transcript": "Hallo."}]}]}});
        assert!(
            parse_answer(&plain.to_string(), None)
                .unwrap()
                .segments
                .is_empty()
        );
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
    fn the_manifest_names_the_plugin_and_takes_dictionary_terms() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-deepgram");
        // Without it, the host sends no terms for keyterm and keywords.
        assert_eq!(manifest["dictionaryTerms"], json!({"support": "supported"}));
    }
}
