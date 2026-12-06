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
//!
//! Dictations stream to `/v1/listen` over a WebSocket, as on macOS and
//! Windows: the audio goes out as 16 kHz PCM while the user speaks, the text
//! so far comes back with each result, and the final results make up the
//! text. Nova-3 streams with one language or `multi` and the same hints;
//! Nova-2, which knows `multi` only for English and Spanish, streams only
//! with one language and otherwise waits for the recording. A stream that
//! cannot finish the recording leaves it to the request above.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value};
use tw_cloud_plugin::live::{self, Final, Live, Message, Pieces, Protocol};
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
use tw_openai_transcription as openai;

const PLUGIN_ID: &str = "com.typewhisper.deepgram";
const BASE_URL: &str = "https://api.deepgram.com";
const LIVE_URL: &str = "wss://api.deepgram.com";
/// 100 ms of audio in each message of a live session.
const LIVE_CHUNK: usize = cloud::SAMPLE_RATE as usize / 10;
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
    /// Where live sessions go; without one, dictations wait for the
    /// recording, as in the tests of the batch requests.
    live_url: Option<String>,
}

impl Deepgram {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
            live_url: None,
        }
    }

    /// The address of a live session with the job's options in the query,
    /// as the macOS plugin builds it, or `None` for Nova-2 without exactly
    /// one language.
    fn live_url(&self, base: &str, job: &Job<'_>) -> Option<String> {
        let nova_3 = job.model.id.starts_with("nova-3");
        let languages = job.languages();
        let language = match languages.as_slice() {
            [language] => format!("&language={}", encoded(language)),
            _ if nova_3 => multilingual(&languages),
            _ => return None,
        };
        let mut url = format!(
            "{base}/v1/listen?model={}&encoding=linear16&sample_rate={}&channels=1\
             &smart_format=true&punctuate=true&interim_results=true&endpointing=300\
             {language}",
            encoded(job.model.id),
            cloud::SAMPLE_RATE,
        );
        let terms = if nova_3 { "keyterm" } else { "keywords" };
        for term in job.terms().into_iter().take(MAXIMUM_TERMS) {
            url.push_str(&format!("&{terms}={}", encoded(term)));
        }
        Some(url)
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
            _ if nova_3 => url.push_str(&multilingual(languages)),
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

    /// Both models stream; Nova-2 only with one language, see
    /// [`Deepgram::live_url`].
    fn streams(&self, _model: &'static Model, _settings: &Map<String, Value>) -> bool {
        true
    }

    fn live(&self, job: &Job<'_>) -> Option<Live> {
        let url = self.live_url(self.live_url.as_deref()?, job)?;
        let requested = match job.languages().as_slice() {
            [language] => Some((*language).to_owned()),
            _ => None,
        };
        Some(Live {
            url,
            headers: vec![("Authorization", format!("Token {}", job.api_key))],
            protocol: Box::new(Listen::new(requested)),
            final_from: Final::Stream,
        })
    }
}

/// Deepgram's live results: interim ones revise the words in progress, final
/// ones finish them. After `CloseStream`, Deepgram sends the rest, its
/// metadata, and closes the connection. Only the metadata completes the
/// transcript: a connection that ends before it, with or without a close
/// frame, may have lost final results, so the recording goes to the request.
/// <https://developers.deepgram.com/docs/lower-level-websockets>
#[derive(Default)]
struct Listen {
    pieces: Pieces,
    /// The language the session was given.
    requested: Option<String>,
    /// The language of the last final result, with `multi`.
    detected: Option<String>,
    error: Option<String>,
    ended: bool,
    complete: bool,
}

impl Listen {
    fn new(requested: Option<String>) -> Self {
        Self {
            requested,
            ..Self::default()
        }
    }
}

impl Protocol for Listen {
    fn ready(&self) -> bool {
        true
    }

    fn chunk(&self) -> usize {
        LIVE_CHUNK
    }

    fn audio(&mut self, samples: &[f32]) -> Message {
        Message::Binary(live::pcm16_bytes(samples).into())
    }

    fn rest(&mut self, samples: &[f32]) -> Option<Message> {
        (!samples.is_empty()).then(|| self.audio(samples))
    }

    fn end(&mut self) -> Vec<Message> {
        vec![Message::Text(r#"{"type":"CloseStream"}"#.into())]
    }

    fn heard(&mut self, event: &str) {
        // Like the macOS plugin, the session skips what it cannot read.
        let Ok(event) = serde_json::from_str::<Value>(event) else {
            return;
        };
        match event["type"].as_str() {
            Some("Results") | None => {
                let alternative = &event["channel"]["alternatives"][0];
                let text = alternative["transcript"].as_str().unwrap_or_default();
                if event["is_final"].as_bool() == Some(true) {
                    self.pieces.finish(text);
                    if let Some(language) = alternative["languages"][0].as_str() {
                        self.detected = Some(language.to_owned());
                    }
                } else {
                    self.pieces.revise(text);
                }
            }
            Some("Metadata") => self.complete = self.ended,
            Some("Error") => {
                let message = ["description", "message", "error"]
                    .into_iter()
                    .find_map(|key| event[key].as_str())
                    .unwrap_or("Unknown Deepgram streaming error");
                self.error = Some(message.to_owned());
            }
            Some(_) => {}
        }
    }

    fn error(&mut self) -> Option<String> {
        self.error.take()
    }

    fn text(&self) -> String {
        self.pieces.current()
    }

    fn final_text(&self) -> String {
        self.pieces.finished()
    }

    fn language(&self) -> Option<String> {
        self.requested.clone().or_else(|| self.detected.clone())
    }

    fn is_final(&self) -> bool {
        self.complete
    }

    fn refused(&self, code: u16, reason: &str) -> Option<String> {
        (code != 1000 && !reason.is_empty()).then(|| format!("{reason} ({code})"))
    }

    fn ended(&mut self) {
        self.ended = true;
    }
}

/// Nova-3's `multi`, with those of `languages` it takes as hints.
fn multilingual(languages: &[&str]) -> String {
    let mut query = format!("&language={MULTILINGUAL}");
    for hint in listed(languages, NOVA_3_HINTS) {
        query.push_str(&format!("&language_hint={}", encoded(hint)));
    }
    query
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
    cloud::run(Deepgram {
        live_url: Some(LIVE_URL.to_owned()),
        ..Deepgram::new(BASE_URL)
    })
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

    fn job_with<'a>(
        model: &'static Model,
        options: &'a cloud::TranscriptionOptions,
        settings: &'a Map<String, Value>,
    ) -> Job<'a> {
        Job {
            api_key: "dg-test",
            model,
            samples: &[],
            options,
            settings,
            deadline: std::time::Instant::now(),
        }
    }

    fn options(value: Value) -> cloud::TranscriptionOptions {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn streams_with_the_options_of_the_macos_plugin() {
        let deepgram = Deepgram::new(BASE_URL);
        let settings = Map::new();
        let url = |model, value| {
            let options = options(value);
            deepgram.live_url(LIVE_URL, &job_with(model, &options, &settings))
        };
        assert_eq!(
            url(
                &NOVA_3,
                json!({"language": "de-CH", "prompt": "TypeWhisper, Grüezi & Co"})
            )
            .as_deref(),
            Some(
                "wss://api.deepgram.com/v1/listen?model=nova-3&encoding=linear16\
                 &sample_rate=16000&channels=1&smart_format=true&punctuate=true\
                 &interim_results=true&endpointing=300&language=de-CH\
                 &keyterm=TypeWhisper&keyterm=Gr%C3%BCezi%20%26%20Co"
            )
        );
        // Nova-3 streams several languages, or none, as `multi`, with the
        // hints of the request after the recording.
        let several = url(&NOVA_3, json!({"languageHints": ["de-CH", "ka", "en"]})).unwrap();
        assert!(
            several.ends_with("&endpointing=300&language=multi&language_hint=de&language_hint=en"),
            "{several}"
        );
        let none = url(&NOVA_3, json!({"prompt": "Groq"})).unwrap();
        assert!(none.ends_with("&language=multi&keyterm=Groq"), "{none}");
        // Nova-2 streams only one language, with the terms as keywords.
        let one = url(&NOVA_2, json!({"language": "en", "prompt": "Groq"})).unwrap();
        assert!(one.ends_with("&language=en&keywords=Groq"), "{one}");
        assert_eq!(url(&NOVA_2, json!({})), None);
        assert_eq!(url(&NOVA_2, json!({"languageHints": ["de", "en"]})), None);
        // Without a live address, as in the batch tests, nothing streams.
        let options = options(json!({}));
        assert!(
            deepgram
                .live(&job_with(&NOVA_3, &options, &settings))
                .is_none()
        );
    }

    /// Results of a live session as Deepgram sends them, shortened.
    fn result(text: &str, is_final: bool) -> String {
        json!({"type": "Results", "channel_index": [0, 1], "duration": 1.02, "start": 0.0,
               "is_final": is_final, "speech_final": is_final,
               "channel": {"alternatives": [{"transcript": text, "confidence": 0.98, "words": []}]},
               "metadata": {"request_id": "0b6e", "model_info": {"name": "general-nova-3"}},
               "from_finalize": false})
        .to_string()
    }

    #[test]
    fn collects_the_final_results_and_the_one_in_progress() {
        let mut listen = Listen::new(Some("de".into()));
        listen.heard(&result("hallo", false));
        assert_eq!(listen.text(), "hallo");
        listen.heard(&result("Hallo Welt.", true));
        listen.heard(&result("wie", false));
        assert_eq!(listen.text(), "Hallo Welt. wie");
        assert_eq!(listen.final_text(), "Hallo Welt.");
        listen.heard(&result("Wie geht's?", true));
        listen.heard(&result("", true));
        assert_eq!(listen.final_text(), "Hallo Welt. Wie geht's?");
        // The metadata completes the transcript only after the end.
        let metadata = json!({"type": "Metadata", "request_id": "0b6e", "duration": 2.5,
                              "channels": 1})
        .to_string();
        listen.heard(&metadata);
        assert!(!listen.is_final());
        listen.ended();
        listen.heard(&metadata);
        assert!(listen.is_final());
        assert_eq!(listen.language().as_deref(), Some("de"));
        listen.heard("not json");
        assert_eq!(listen.error(), None);

        let mut multi = Listen::new(None);
        let detected = json!({"type": "Results", "is_final": true, "channel": {"alternatives": [
            {"transcript": "Bonjour.", "languages": ["fr"]}]}});
        multi.heard(&detected.to_string());
        assert_eq!(multi.language().as_deref(), Some("fr"));
        let error = json!({"type": "Error", "description": "Insufficient credits",
                           "message": "Payment required", "variant": "error"});
        multi.heard(&error.to_string());
        assert_eq!(multi.error().as_deref(), Some("Insufficient credits"));
        assert_eq!(
            multi.refused(1011, "NET-0001: no audio received"),
            Some("NET-0001: no audio received (1011)".into())
        );
        assert_eq!(multi.refused(1000, ""), None);
    }

    #[test]
    fn a_dictation_streams_and_ends_with_the_final_results() {
        use cloud::testing::{fake_live_service, stream};
        use std::time::Duration;

        let (live_url, server) = fake_live_service(|upgrade, socket| {
            let mut audio = 0;
            loop {
                match socket.read().unwrap() {
                    Message::Binary(bytes) => {
                        audio += bytes.len();
                        if audio == 3200 {
                            socket
                                .send(Message::Text(result("hallo", false).into()))
                                .unwrap();
                        }
                    }
                    Message::Text(text) if text.as_str() == r#"{"type":"CloseStream"}"# => break,
                    _ => {}
                }
            }
            for message in [
                result("Hallo Welt.", true),
                json!({"type": "Metadata"}).to_string(),
            ] {
                socket.send(Message::Text(message.into())).unwrap();
            }
            while socket.read().is_ok() {}
            (upgrade, audio)
        });
        let mut plugin = Plugin::new(Deepgram {
            live_url: Some(live_url),
            ..Deepgram::new("http://127.0.0.1:9")
        });
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "nova-3"}, "secrets": {"api-key": "dg-test"}}),
        );
        let begin = json!({"requestId": "dictation-1", "language": "de", "prompt": "TypeWhisper"});
        let (reply, notifications) =
            stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(20));
        assert_eq!(reply["result"]["text"], "Hallo Welt.", "{reply}");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            notifications[0]["params"],
            json!({"requestId": "dictation-1", "text": "hallo"})
        );
        let (upgrade, audio) = server.join().unwrap();
        assert_eq!(audio, 16000);
        assert_eq!(upgrade.header("Authorization"), Some("Token dg-test"));
        assert_eq!(upgrade.query("model"), ["nova-3"]);
        assert_eq!(upgrade.query("language"), ["de"]);
        assert_eq!(upgrade.query("keyterm"), ["TypeWhisper"]);
        assert_eq!(upgrade.query("interim_results"), ["true"]);
    }

    #[test]
    fn a_stream_that_breaks_off_leaves_the_recording_to_the_request() {
        use cloud::testing::{fake_live_service, stream};
        use std::time::Duration;

        // The session closes as soon as it opened.
        let (live_url, _server) = fake_live_service(|_, socket| {
            let _ = socket.close(None);
            while socket.read().is_ok() {}
        });
        let (url, received) = fake_service(vec![answer("Hallo aus dem Upload.", json!({}))]);
        let mut plugin = Plugin::new(Deepgram {
            live_url: Some(live_url),
            ..Deepgram::new(&url)
        });
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "nova-3"}, "secrets": {"api-key": "dg-test"}}),
        );
        let begin = json!({"requestId": "dictation-2", "language": "de"});
        let (reply, notifications) =
            stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(100));
        assert_eq!(reply["result"]["text"], "Hallo aus dem Upload.", "{reply}");
        assert!(target(&received.recv().unwrap()).starts_with("/v1/listen?model=nova-3"));
        assert_eq!(notifications.len(), 1, "{notifications:?}");
        assert_eq!(notifications[0]["method"], "transcription.interrupted");
        assert_eq!(notifications[0]["params"]["requestId"], "dictation-2");
    }

    #[test]
    fn a_stream_that_fails_after_closestream_leaves_the_recording_to_the_request() {
        use cloud::testing::{fake_live_service, stream};
        use live::tungstenite::protocol::CloseFrame;
        use live::tungstenite::protocol::frame::coding::CloseCode;
        use std::time::Duration;

        // Deepgram sends a final result, then fails before the rest.
        let (live_url, server) = fake_live_service(|_, socket| {
            loop {
                match socket.read() {
                    Ok(Message::Text(text)) if text.as_str() == r#"{"type":"CloseStream"}"# => {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => return,
                }
            }
            let first = result("Hallo", true);
            socket.send(Message::Text(first.into())).unwrap();
            let _ = socket.close(Some(CloseFrame {
                code: CloseCode::Error,
                reason: "".into(),
            }));
            while socket.read().is_ok() {}
        });
        let (url, received) = fake_service(vec![answer("Hallo Welt.", json!({}))]);
        let mut plugin = Plugin::new(Deepgram {
            live_url: Some(live_url),
            ..Deepgram::new(&url)
        });
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": "nova-3"}, "secrets": {"api-key": "dg-test"}}),
        );
        let begin = json!({"requestId": "dictation-3", "language": "de"});
        let (reply, _) = stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(10));
        assert_eq!(reply["result"]["text"], "Hallo Welt.", "{reply}");
        assert!(target(&received.recv().unwrap()).starts_with("/v1/listen?model=nova-3"));
        server.join().unwrap();
    }

    #[test]
    fn a_stream_that_ends_before_its_metadata_leaves_the_recording_to_the_request() {
        use cloud::testing::{ServerSocket, fake_live_service, stream};
        use std::time::Duration;

        // After `CloseStream`, Deepgram sends one final result and ends the
        // connection before the rest and the metadata: without a close
        // frame, or with 1000.
        let ends: [fn(&mut ServerSocket); 2] = [
            |socket| {
                let _ = socket.get_mut().shutdown(std::net::Shutdown::Both);
            },
            |socket| {
                let _ = socket.close(None);
                while socket.read().is_ok() {}
            },
        ];
        for (i, end) in ends.into_iter().enumerate() {
            let (live_url, server) = fake_live_service(move |_, socket| {
                loop {
                    match socket.read() {
                        Ok(Message::Text(text)) if text.as_str() == r#"{"type":"CloseStream"}"# => {
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => return,
                    }
                }
                let first = result("Hallo", true);
                socket.send(Message::Text(first.into())).unwrap();
                end(socket);
            });
            let (url, received) = fake_service(vec![answer("Hallo Welt.", json!({}))]);
            let mut plugin = Plugin::new(Deepgram {
                live_url: Some(live_url),
                ..Deepgram::new(&url)
            });
            configure(
                &mut plugin,
                json!({"values": {"selectedModel": "nova-3"}, "secrets": {"api-key": "dg-test"}}),
            );
            let begin = json!({"requestId": "dictation-4", "language": "de"});
            let (reply, _) = stream(&mut plugin, begin, &[0.1; 8000], Duration::from_millis(10));
            assert_eq!(reply["result"]["text"], "Hallo Welt.", "{i}: {reply}");
            assert!(target(&received.recv().unwrap()).starts_with("/v1/listen?model=nova-3"));
            server.join().unwrap();
        }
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
