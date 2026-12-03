//! ElevenLabs' Scribe models as a TypeWhisper plugin process.
//!
//! As the macOS and Windows plugins do without live text, the plugin sends a
//! recording to `/v1/speech-to-text` as a 16 kHz WAV file in a multipart form,
//! with the options of the plugin's page: a clean transcript without filler
//! words, audio events such as laughter, the number of speakers and the
//! dictionary terms as `keyterms`. ElevenLabs takes files of up to 3 GB, so
//! long recordings go in one piece.
//!
//! Scribe names the language it heard in ISO 639-3 (`deu`); the plugin
//! reports the two-letter code where one exists, as both platforms do. The
//! word timings become segments of about a sentence.

use serde_json::Value;
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Segment, Transcript};
use tw_openai_transcription::{self as openai, Method};

const PLUGIN_ID: &str = "com.typewhisper.elevenlabs";
const BASE_URL: &str = "https://api.elevenlabs.io";
/// ElevenLabs' limit for an uploaded file.
const MAXIMUM_UPLOAD_BYTES: usize = 3_000_000_000;

/// The settings of the plugin's page, as the macOS and Windows plugins name
/// them, and their defaults.
const CLEAN_TRANSCRIPT: &str = "noVerbatim";
const CLEAN_TRANSCRIPT_DEFAULT: bool = true;
const AUDIO_EVENTS: &str = "tagAudioEvents";
const AUDIO_EVENTS_DEFAULT: bool = false;
const SPEAKERS: &str = "numSpeakers";
/// `0` lets Scribe count the speakers.
const AUTOMATIC_SPEAKERS: u8 = 0;
const DEFAULT_SPEAKERS: u8 = 1;
const MAXIMUM_SPEAKERS: u8 = 32;
const DICTIONARY_TERMS: &str = "useDictionaryTerms";
const DICTIONARY_TERMS_DEFAULT: bool = true;

/// Scribe's limits for `keyterms`: fewer than 50 characters and at most five
/// words each, without these characters, at most 1000.
const MAXIMUM_TERMS: usize = 1000;
const MAXIMUM_TERM_CHARACTERS: usize = 49;
const MAXIMUM_TERM_WORDS: usize = 5;
const INVALID_TERM_CHARACTERS: [char; 7] = ['<', '>', '{', '}', '[', ']', '\\'];

static SCRIBE_V3: Model = Model::new("scribe_v3", "Scribe v3");
static SCRIBE_V2: Model = Model::new("scribe_v2", "Scribe v2");
static SCRIBE_V2_MEDICAL: Model = Model::new("scribe_v2_medical", "Scribe v2 Medical");

/// Scribe's documented languages and the further codes its API accepts, as
/// the macOS and Windows plugins list them. It rejects `jw`, `haw` and `vo`;
/// Javanese is `jv`.
const LANGUAGES: &[&str] = &[
    "af", "am", "ar", "as", "ast", "az", "ba", "be", "bg", "bn", "bo", "br", "bs", "ca", "ceb",
    "cs", "cy", "da", "de", "el", "en", "es", "et", "eu", "fa", "fi", "fo", "fr", "ga", "gl", "gu",
    "ha", "he", "hi", "hr", "ht", "hu", "hy", "id", "ig", "is", "it", "ja", "jv", "ka", "kea",
    "kk", "km", "kn", "ko", "ku", "ky", "la", "lb", "lg", "ln", "lo", "lt", "luo", "lv", "mg",
    "mi", "mk", "ml", "mn", "mr", "ms", "mt", "my", "ne", "nl", "nn", "no", "nso", "oc", "or",
    "pa", "pl", "ps", "pt", "ro", "ru", "sa", "sd", "si", "sk", "sl", "sn", "so", "sq", "sr", "su",
    "sv", "sw", "ta", "te", "tg", "th", "tk", "tl", "tr", "tt", "uk", "umb", "ur", "uz", "vi",
    "wo", "xh", "yi", "yo", "yue", "zh", "zu",
];

/// The ISO 639-3 codes of [`LANGUAGES`] with a two-letter code, and the codes
/// of single languages that Scribe may name for a macrolanguage, such as
/// `cmn` for Mandarin.
const TWO_LETTER_CODES: &[(&str, &str)] = &[
    ("afr", "af"),
    ("amh", "am"),
    ("ara", "ar"),
    ("arb", "ar"),
    ("asm", "as"),
    ("aze", "az"),
    ("azj", "az"),
    ("bak", "ba"),
    ("bel", "be"),
    ("bul", "bg"),
    ("ben", "bn"),
    ("bod", "bo"),
    ("bre", "br"),
    ("bos", "bs"),
    ("cat", "ca"),
    ("ces", "cs"),
    ("cym", "cy"),
    ("dan", "da"),
    ("deu", "de"),
    ("ell", "el"),
    ("eng", "en"),
    ("spa", "es"),
    ("est", "et"),
    ("ekk", "et"),
    ("eus", "eu"),
    ("fas", "fa"),
    ("pes", "fa"),
    ("fin", "fi"),
    ("fao", "fo"),
    ("fra", "fr"),
    ("gle", "ga"),
    ("glg", "gl"),
    ("guj", "gu"),
    ("hau", "ha"),
    ("heb", "he"),
    ("hin", "hi"),
    ("hrv", "hr"),
    ("hat", "ht"),
    ("hun", "hu"),
    ("hye", "hy"),
    ("ind", "id"),
    ("ibo", "ig"),
    ("isl", "is"),
    ("ita", "it"),
    ("jpn", "ja"),
    ("jav", "jv"),
    ("kat", "ka"),
    ("kaz", "kk"),
    ("khm", "km"),
    ("kan", "kn"),
    ("kor", "ko"),
    ("kur", "ku"),
    ("kmr", "ku"),
    ("kir", "ky"),
    ("lat", "la"),
    ("ltz", "lb"),
    ("lug", "lg"),
    ("lin", "ln"),
    ("lao", "lo"),
    ("lit", "lt"),
    ("lav", "lv"),
    ("lvs", "lv"),
    ("mlg", "mg"),
    ("mri", "mi"),
    ("mkd", "mk"),
    ("mal", "ml"),
    ("mon", "mn"),
    ("khk", "mn"),
    ("mar", "mr"),
    ("msa", "ms"),
    ("zsm", "ms"),
    ("mlt", "mt"),
    ("mya", "my"),
    ("nep", "ne"),
    ("npi", "ne"),
    ("nld", "nl"),
    ("nno", "nn"),
    ("nor", "no"),
    ("nob", "no"),
    ("oci", "oc"),
    ("ori", "or"),
    ("ory", "or"),
    ("pan", "pa"),
    ("pol", "pl"),
    ("pus", "ps"),
    ("pbt", "ps"),
    ("por", "pt"),
    ("ron", "ro"),
    ("rus", "ru"),
    ("san", "sa"),
    ("snd", "sd"),
    ("sin", "si"),
    ("slk", "sk"),
    ("slv", "sl"),
    ("sna", "sn"),
    ("som", "so"),
    ("sqi", "sq"),
    ("als", "sq"),
    ("srp", "sr"),
    ("sun", "su"),
    ("swe", "sv"),
    ("swa", "sw"),
    ("swh", "sw"),
    ("tam", "ta"),
    ("tel", "te"),
    ("tgk", "tg"),
    ("tha", "th"),
    ("tuk", "tk"),
    ("tgl", "tl"),
    ("fil", "tl"),
    ("tur", "tr"),
    ("tat", "tt"),
    ("ukr", "uk"),
    ("urd", "ur"),
    ("uzb", "uz"),
    ("uzn", "uz"),
    ("vie", "vi"),
    ("wol", "wo"),
    ("xho", "xh"),
    ("yid", "yi"),
    ("ydd", "yi"),
    ("yor", "yo"),
    ("zho", "zh"),
    ("cmn", "zh"),
    ("zul", "zu"),
];

/// A silence longer than this, in seconds, starts a new segment.
const PAUSE: f64 = 1.0;
/// A sentence end closes a segment only after this many words, so that
/// "Yes." joins the next sentence.
const MINIMUM_SENTENCE_WORDS: usize = 3;
/// Without a sentence end or a pause, a segment ends at the next word after
/// this many seconds.
const LONGEST_SEGMENT: f64 = 30.0;
const SENTENCE_ENDS: [char; 9] = ['.', '!', '?', '…', '。', '！', '？', '؟', '।'];
const CLOSING_MARKS: [char; 10] = ['"', '\'', '”', '’', '»', '«', ')', ']', '」', '』'];

struct ElevenLabs {
    base_url: String,
}

impl ElevenLabs {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
        }
    }
}

impl Engine for ElevenLabs {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "ElevenLabs"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&SCRIBE_V3, &SCRIBE_V2, &SCRIBE_V2_MEDICAL]
    }

    /// A retired model, such as Scribe v1, gives way to Scribe v3, as on
    /// Windows.
    fn model(&self, id: &str) -> Option<&'static Model> {
        let models = self.models();
        Some(
            models
                .iter()
                .copied()
                .find(|m| m.id == id)
                .unwrap_or(models[0]),
        )
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(job.samples, MAXIMUM_UPLOAD_BYTES)?;
        let fields = fields(job);
        let body = openai::form(&fields, &wav);
        let url = format!("{}/v1/speech-to-text", self.base_url);
        let headers = [("xi-api-key", job.api_key)];
        let content = Some((body.content_type.as_str(), body.bytes.as_slice()));
        let answer = openai::request(Method::Post, &url, &headers, content, job.time_left()?)?;
        if answer.status == 401 {
            return Err(unauthorized(&answer.text));
        }
        parse_answer(&answer.into_text()?, job.language())
    }
}

/// The form's fields besides the file, as the macOS and Windows plugins send
/// them.
fn fields<'a>(job: &'a Job<'_>) -> Vec<(&'static str, &'a str)> {
    let boolean = |on: bool| if on { "true" } else { "false" };
    let mut fields = vec![("model_id", job.model.id)];
    if let Some(language) = job.language() {
        fields.push(("language_code", language));
    }
    fields.push(("timestamps_granularity", "word"));
    let audio_events = job.switch(AUDIO_EVENTS, AUDIO_EVENTS_DEFAULT);
    fields.push(("tag_audio_events", boolean(audio_events)));
    let clean = job.switch(CLEAN_TRANSCRIPT, CLEAN_TRANSCRIPT_DEFAULT);
    fields.push(("no_verbatim", boolean(clean)));
    if let Some(speakers) = speakers(job) {
        fields.push(("num_speakers", speakers));
    }
    if job.switch(DICTIONARY_TERMS, DICTIONARY_TERMS_DEFAULT) {
        fields.extend(keyterms(job).into_iter().map(|term| ("keyterms", term)));
    }
    fields
}

/// The chosen number of speakers, or `None` to let Scribe count them. A
/// value outside the list counts as the default, as on Windows.
fn speakers<'a>(job: &'a Job<'_>) -> Option<&'a str> {
    const NUMBERS: [&str; MAXIMUM_SPEAKERS as usize + 1] = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
        "17", "18", "19", "20", "21", "22", "23", "24", "25", "26", "27", "28", "29", "30", "31",
        "32",
    ];
    let count = job
        .setting(SPEAKERS)
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|count| *count <= MAXIMUM_SPEAKERS)
        .unwrap_or(DEFAULT_SPEAKERS);
    (count != AUTOMATIC_SPEAKERS).then(|| NUMBERS[usize::from(count)])
}

/// The dictionary terms that Scribe takes, in their order.
fn keyterms<'a>(job: &'a Job<'_>) -> Vec<&'a str> {
    job.terms()
        .into_iter()
        .filter(|term| {
            term.chars().count() <= MAXIMUM_TERM_CHARACTERS
                && term.split_whitespace().count() <= MAXIMUM_TERM_WORDS
                && !term.contains(INVALID_TERM_CHARACTERS)
        })
        .take(MAXIMUM_TERMS)
        .collect()
}

/// ElevenLabs answers 401 not only for a wrong key but also when the key's
/// credit quota is used up or it lacks a permission. Those two are reported
/// as permission errors, as on Windows.
fn unauthorized(body: &str) -> Error {
    let status = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|json| json["detail"]["status"].as_str().map(str::to_owned));
    let (kind, message) = match status.as_deref() {
        Some("quota_exceeded") => (
            ErrorKind::Permission,
            "This ElevenLabs API key has used up its credit quota.",
        ),
        Some("missing_permissions") => (
            ErrorKind::Permission,
            "This ElevenLabs API key lacks the Speech to Text permission.",
        ),
        _ => (ErrorKind::Authentication, "Invalid API key"),
    };
    Error {
        kind,
        message: message.to_owned(),
        status: Some(401),
    }
}

/// The text, the language Scribe heard or else the requested one, and
/// segments from the word timings.
fn parse_answer(body: &str, requested: Option<&str>) -> Result<Transcript, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| {
        Error::new(
            ErrorKind::Server,
            "The service answered with something other than JSON.",
        )
    })?;
    let entries: Vec<Entry> = json["words"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(entry)
        .collect();
    let segments = segments(&entries);
    let language = json["language_code"]
        .as_str()
        .and_then(two_letter_code)
        .or_else(|| requested.map(str::to_owned));
    Ok(Transcript {
        text: json["text"].as_str().unwrap_or_default().trim().to_owned(),
        language,
        duration: segments.iter().map(|s| s.end).reduce(f64::max),
        segments,
    })
}

/// The two-letter code for an ISO 639-3 code where one exists, else the code.
fn two_letter_code(code: &str) -> Option<String> {
    let code = code.trim().to_lowercase();
    if code.is_empty() {
        return None;
    }
    let two = TWO_LETTER_CODES
        .iter()
        .find(|(three, _)| *three == code)
        .map(|(_, two)| (*two).to_owned());
    Some(two.unwrap_or(code))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Word,
    Spacing,
    AudioEvent,
}

/// One entry of Scribe's `words`: a word, the space between two words, or
/// an audio event.
struct Entry {
    kind: Kind,
    text: String,
    start: f64,
    end: f64,
}

/// An entry with usable times. Spacing keeps only its text, so that the
/// segments join to the transcript.
fn entry(value: &Value) -> Option<Entry> {
    let text = value["text"].as_str()?.to_owned();
    let kind = match value["type"].as_str() {
        Some("word") | None => Kind::Word,
        Some("spacing") => Kind::Spacing,
        Some("audio_event") => Kind::AudioEvent,
        Some(_) => return None,
    };
    if kind == Kind::Spacing {
        return Some(Entry {
            kind,
            text,
            start: 0.0,
            end: 0.0,
        });
    }
    let (start, end) = (value["start"].as_f64()?, value["end"].as_f64()?);
    let valid = start.is_finite() && end.is_finite() && start >= 0.0 && end >= start;
    (valid && !text.trim().is_empty()).then_some(Entry {
        kind,
        text,
        start,
        end,
    })
}

/// Segments of about a sentence, as the macOS and Windows plugins build
/// them: a segment ends at a sentence end once it has a few words, at a pause
/// longer than a second, or after 30 seconds.
fn segments(entries: &[Entry]) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut text = String::new();
    let mut span: Option<(f64, f64)> = None;
    let mut words = 0;
    let mut sentence_ended = false;
    let mut close = |text: &mut String, span: &mut Option<(f64, f64)>| {
        let trimmed = text.trim();
        if let (false, Some((start, end))) = (trimmed.is_empty(), *span) {
            segments.push(Segment {
                text: trimmed.to_owned(),
                start,
                end: end.max(start),
                no_speech_probability: None,
            });
        }
        text.clear();
        *span = None;
    };
    for entry in entries {
        if entry.kind == Kind::Spacing {
            text.push_str(&entry.text);
            continue;
        }
        if let Some((start, end)) = span {
            let pause = entry.start - end > PAUSE;
            let long = entry.start - start >= LONGEST_SEGMENT;
            if pause || long || (sentence_ended && words >= MINIMUM_SENTENCE_WORDS) {
                close(&mut text, &mut span);
                words = 0;
                sentence_ended = false;
            }
        }
        text.push_str(&entry.text);
        span = Some(match span {
            Some((start, end)) => (start, end.max(entry.end)),
            None => (entry.start, entry.end),
        });
        if entry.kind == Kind::Word {
            words += 1;
            sentence_ended = ends_sentence(&entry.text);
        }
    }
    close(&mut text, &mut span);
    segments
}

fn ends_sentence(word: &str) -> bool {
    word.trim()
        .trim_end_matches(CLOSING_MARKS)
        .ends_with(SENTENCE_ENDS)
}

fn main() -> std::io::Result<()> {
    cloud::run(ElevenLabs::new(BASE_URL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};
    use serde_json::json;

    fn configured(url: &str, values: Value) -> Plugin<ElevenLabs> {
        let mut plugin = Plugin::new(ElevenLabs::new(url));
        configure(
            &mut plugin,
            json!({"values": values, "secrets": {"api-key": "xi-test"}}),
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
    fn offers_the_scribe_models_and_their_languages() {
        let mut plugin = Plugin::new(ElevenLabs::new(BASE_URL));
        let info = initialize(&mut plugin);
        let ids: Vec<&str> = info["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["scribe_v3", "scribe_v2", "scribe_v2_medical"]);
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 114);
        assert_eq!(info["supportsTranslation"], false);
        let engine = ElevenLabs::new(BASE_URL);
        assert_eq!(engine.model("scribe_v1").unwrap().id, "scribe_v3");
        assert_eq!(engine.model("scribe_v2").unwrap().id, "scribe_v2");
    }

    #[test]
    fn maps_each_two_letter_language_and_keeps_the_others() {
        for code in LANGUAGES.iter().filter(|c| c.len() == 2) {
            let found = TWO_LETTER_CODES
                .iter()
                .filter(|(_, two)| two == code)
                .count();
            assert!(found > 0, "{code}");
        }
        assert_eq!(two_letter_code("DEU").as_deref(), Some("de"));
        assert_eq!(two_letter_code("cmn").as_deref(), Some("zh"));
        assert_eq!(two_letter_code("yue").as_deref(), Some("yue"));
        assert_eq!(two_letter_code("en").as_deref(), Some("en"));
        assert_eq!(two_letter_code(" "), None);
    }

    #[test]
    fn sends_the_defaults_of_the_macos_and_windows_plugins() {
        let word = |text: &str, start: f64, end: f64| json!({"text": text, "type": "word", "start": start, "end": end});
        let words = json!([word("Hallo", 0.1, 0.4),
                           {"text": " ", "type": "spacing", "start": 0.4, "end": 0.5},
                           word("TypeWhisper.", 0.5, 1.2)]);
        let body = json!({"language_code": "deu", "text": " Hallo TypeWhisper. ", "words": words});
        let (url, received) = fake_service(vec![answer(body)]);
        let mut plugin = configured(&url, json!({"selectedModel": "scribe_v3"}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de",
                   "prompt": "TypeWhisper, Groq"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hallo TypeWhisper.");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hallo TypeWhisper.", "start": 0.1, "end": 1.2}])
        );
        let request = received.recv().unwrap();
        assert_eq!(request.header("xi-api-key"), Some("xi-test"));
        assert!(request.head.starts_with("POST /v1/speech-to-text "));
        let expected = [
            ("model_id", "scribe_v3"),
            ("language_code", "de"),
            ("timestamps_granularity", "word"),
            ("tag_audio_events", "false"),
            ("no_verbatim", "true"),
            ("num_speakers", "1"),
            ("keyterms", "TypeWhisper"),
            ("keyterms", "Groq"),
        ];
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        assert_eq!(sent_fields(&request), expected);
    }

    #[test]
    fn follows_the_settings_of_the_page() {
        let (url, received) = fake_service(vec![answer(json!({"text": "Hi"}))]);
        let settings = json!({"selectedModel": "scribe_v2_medical", "noVerbatim": false,
                              "tagAudioEvents": true, "numSpeakers": "0",
                              "useDictionaryTerms": false});
        let mut plugin = configured(&url, settings);
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": "TypeWhisper"}),
            &[0.1; 1600],
        );
        assert!(reply["result"]["language"].is_null());
        let fields = sent_fields(&received.recv().unwrap());
        let names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "model_id",
                "timestamps_granularity",
                "tag_audio_events",
                "no_verbatim"
            ]
        );
        assert_eq!(fields[0].1, "scribe_v2_medical");
        assert_eq!(
            (fields[2].1.as_str(), fields[3].1.as_str()),
            ("true", "false")
        );
    }

    #[test]
    fn sends_only_the_terms_scribe_takes() {
        let mut prompt = vec![
            "a b c d e f".to_owned(),
            "x".repeat(50),
            "[tag]".to_owned(),
            "Five words are just fine".to_owned(),
        ];
        prompt.extend((0..1100).map(|i| format!("Term{i}")));
        let (url, received) = fake_service(vec![answer(json!({"text": ""}))]);
        let mut plugin = configured(&url, json!({"numSpeakers": "40"}));
        dictate(
            &mut plugin,
            json!({"requestId": "dictation", "prompt": prompt.join(", ")}),
            &[0.1; 1600],
        );
        let fields = sent_fields(&received.recv().unwrap());
        let terms: Vec<&str> = fields
            .iter()
            .filter(|(name, _)| name == "keyterms")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(terms.len(), MAXIMUM_TERMS);
        assert_eq!(terms[..2], ["Five words are just fine", "Term0"]);
        // A count outside the list falls back to one speaker.
        assert!(fields.contains(&("num_speakers".into(), "1".into())));
    }

    #[test]
    fn tells_a_used_up_quota_from_a_wrong_key() {
        let refusal = |status: &str| {
            let detail = json!({"detail": {"status": status, "message": "No."}});
            ("401 Unauthorized", detail.to_string())
        };
        let answers = vec![refusal("quota_exceeded"), refusal("invalid_api_key")];
        let (url, _received) = fake_service(answers);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "permission");
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "authentication");
    }

    #[test]
    fn reports_scribes_own_words_for_a_refused_request() {
        let detail = json!({"detail": {"status": "invalid_language", "message": "Bad code."}});
        let (url, _received) = fake_service(vec![("400 Bad Request", detail.to_string())]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert_eq!(reply["error"]["data"]["detail"], "Bad code.");
    }

    #[test]
    fn builds_segments_of_about_a_sentence_from_the_words() {
        let word = |text: &str, start: f64, end: f64| json!({"text": text, "type": "word", "start": start, "end": end});
        let space = || json!({"text": " ", "type": "spacing", "start": 9.0, "end": 9.0});
        let words = json!([
            word("Yes.", 0.0, 0.3),
            space(),
            word("That", 0.4, 0.6),
            space(),
            word("works", 0.6, 0.9),
            space(),
            word("well.", 0.9, 1.2),
            space(),
            json!({"text": "(laughs)", "type": "audio_event", "start": 1.3, "end": 1.8}),
            space(),
            word("Again", 3.0, 3.4),
            space(),
            word("now", 3.4, 3.6),
            json!({"text": "broken", "type": "word", "start": 5.0, "end": 4.0}),
            json!({"text": "?", "type": "unknown", "start": 5.0, "end": 6.0}),
        ]);
        let body = json!({"text": "Yes. That works well. (laughs) Again now", "words": words});
        let transcript = parse_answer(&body.to_string(), Some("en")).unwrap();
        let texts: Vec<&str> = transcript
            .segments
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert_eq!(texts, ["Yes. That works well.", "(laughs)", "Again now"]);
        let times: Vec<(f64, f64)> = transcript
            .segments
            .iter()
            .map(|s| (s.start, s.end))
            .collect();
        assert_eq!(times, [(0.0, 1.2), (1.3, 1.8), (3.0, 3.6)]);
        assert_eq!(transcript.duration, Some(3.6));
        assert_eq!(transcript.language.as_deref(), Some("en"));
        assert!(ends_sentence("well.»") && !ends_sentence("Dr"));
    }

    #[test]
    fn the_manifest_names_the_plugin_and_its_settings() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-elevenlabs");
        // The host sends the terms; the switch below decides whether they go
        // to Scribe.
        assert_eq!(manifest["dictionaryTerms"]["support"], "supported");
        let setting = |key: &str| {
            manifest["settings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["key"] == key)
                .unwrap()
                .clone()
        };
        assert_eq!(
            setting(CLEAN_TRANSCRIPT)["default"],
            CLEAN_TRANSCRIPT_DEFAULT
        );
        assert_eq!(setting(AUDIO_EVENTS)["default"], AUDIO_EVENTS_DEFAULT);
        assert_eq!(
            setting(DICTIONARY_TERMS)["default"],
            DICTIONARY_TERMS_DEFAULT
        );
        let speakers = setting(SPEAKERS);
        assert_eq!(speakers["default"], DEFAULT_SPEAKERS.to_string());
        let values: Vec<&str> = speakers["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap())
            .collect();
        let expected: Vec<String> = (0..=MAXIMUM_SPEAKERS).map(|n| n.to_string()).collect();
        assert_eq!(values, expected);
    }
}
