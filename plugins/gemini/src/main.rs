//! Google's Gemini Transcribe as a TypeWhisper plugin process, and Gemini's
//! language models for workflows.
//!
//! As the macOS and Windows plugins do with a finished recording, the plugin
//! uploads it as a 16 kHz WAV file to the Files API in a resumable upload,
//! asks the Interactions API for its transcript and deletes the file again.
//! The spoken languages go as BCP-47 codes, the dictionary terms as custom
//! vocabulary. Recordings over 30 minutes go in parts, as on macOS.
//!
//! A workflow's text goes to the model the macOS plugin would use, see
//! [`language_models`]; the plugin keeps Google's model list in its data
//! folder.

mod language_models;

use std::hash::{BuildHasher, Hasher, RandomState};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Transcript, chunks};
use tw_openai_transcription::{self as openai, Method};

const PLUGIN_ID: &str = "com.typewhisper.gemini";
const BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// The Files API's limit for a file, 2 GB.
const MAXIMUM_UPLOAD_BYTES: usize = 2_000_000_000;
/// The length of a part, as the macOS plugin splits recordings.
const PART: Duration = Duration::from_secs(1_800);
/// The setting with the transcription mode.
const MODE: &str = "transcriptionMode";
/// The Windows plugin's limits for custom vocabulary: 100 terms, 4000
/// characters together with a separator of two between them.
const MAXIMUM_TERMS: usize = 100;
const MAXIMUM_TERM_CHARACTERS: usize = 4_000;
/// The longest a deletion may take, as on Windows.
const CLEANUP_TIME: Duration = Duration::from_secs(10);

static GEMINI_35_TRANSCRIBE: Model =
    Model::new("gemini-3.5-transcribe", "Gemini 3.5 Transcribe").with_language_hints();

/// The languages of Gemini Transcribe with the BCP-47 code the plugin sends
/// for each, as the Windows plugin maps them.
/// <https://ai.google.dev/gemini-api/docs/transcribe#supported-languages>
const LANGUAGE_CODES: &[(&str, &str)] = &[
    ("af", "af-ZA"),
    ("am", "am-ET"),
    ("ar", "ar-EG"),
    ("as", "as-IN"),
    ("az", "az-AZ"),
    ("be", "be-BY"),
    ("bg", "bg-BG"),
    ("bn", "bn-BD"),
    ("bs", "bs-BA"),
    ("ca", "ca-ES"),
    ("ceb", "ceb"),
    ("cs", "cs-CZ"),
    ("da", "da-DK"),
    ("de", "de-DE"),
    ("el", "el-GR"),
    ("en", "en-US"),
    ("es", "es-419"),
    ("et", "et-EE"),
    ("fa", "fa-IR"),
    ("fi", "fi-FI"),
    ("fil", "fil-PH"),
    ("fr", "fr-FR"),
    ("gl", "gl-ES"),
    ("gu", "gu-IN"),
    ("ha", "ha-NG"),
    ("he", "he-IL"),
    ("hi", "hi-IN"),
    ("hr", "hr-HR"),
    ("hu", "hu-HU"),
    ("hy", "hy-AM"),
    ("id", "id-ID"),
    ("is", "is-IS"),
    ("it", "it-IT"),
    ("ja", "ja-JP"),
    ("jv", "jv-ID"),
    ("ka", "ka-GE"),
    ("kea", "kea-CV"),
    ("kk", "kk-KZ"),
    ("km", "km-KH"),
    ("kn", "kn-IN"),
    ("ko", "ko-KR"),
    ("ky", "ky-KG"),
    ("ln", "ln-CD"),
    ("lt", "lt-LT"),
    ("lv", "lv-LV"),
    ("mk", "mk-MK"),
    ("ml", "ml-IN"),
    ("mn", "mn-MN"),
    ("mr", "mr-IN"),
    ("ms", "ms-MY"),
    ("mt", "mt-MT"),
    ("my", "my-MM"),
    ("nb", "nb-NO"),
    ("ne", "ne-NP"),
    ("nl", "nl-NL"),
    ("no", "nb-NO"),
    ("or", "or-IN"),
    ("pa", "pa-IN"),
    ("pl", "pl-PL"),
    ("pt", "pt-BR"),
    ("ro", "ro-RO"),
    ("ru", "ru-RU"),
    ("rup", "rup-BG"),
    ("sd", "sd-Arab-IN"),
    ("sk", "sk-SK"),
    ("sl", "sl-SI"),
    ("sr", "sr-RS"),
    ("sv", "sv-SE"),
    ("sw", "sw-KE"),
    ("te", "te-IN"),
    ("tg", "tg-TJ"),
    ("th", "th-TH"),
    ("tr", "tr-TR"),
    ("uk", "uk-UA"),
    ("uz", "uz-UZ"),
    ("vi", "vi-VN"),
    ("yue", "yue-Hant-HK"),
    ("zh", "cmn-Hans-CN"),
];

const LANGUAGES: &[&str] = &{
    let mut codes = [""; LANGUAGE_CODES.len()];
    let mut i = 0;
    while i < codes.len() {
        codes[i] = LANGUAGE_CODES[i].0;
        i += 1;
    }
    codes
};

struct Gemini {
    base_url: String,
    /// The name of the next uploaded file.
    file_name: fn() -> String,
}

impl Gemini {
    fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_owned(),
            file_name: random_file_name,
        }
    }

    /// One part: upload, transcript, and the deletion of the file once
    /// Gemini has accepted the upload, whatever happens after.
    fn transcribe_part(&self, job: &Job<'_>, samples: &[f32]) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(samples, MAXIMUM_UPLOAD_BYTES)?;
        let name = (self.file_name)();
        let upload_url = self.start_upload(job, &name, wav.len())?;
        let text = self
            .finish_upload(job, &upload_url, &name, &wav)
            .and_then(|uri| self.interact(job, &uri));
        self.delete(job, &name);
        Ok(Transcript {
            text: text?,
            // Gemini does not say which language it heard.
            language: match job.languages().as_slice() {
                [one] => Some((*one).to_owned()),
                _ => None,
            },
            duration: Some(cloud::audio_length(samples.len()).as_secs_f64()),
            segments: Vec::new(),
        })
    }

    /// Starts a resumable upload under `name` and returns the address for
    /// the audio.
    fn start_upload(&self, job: &Job<'_>, name: &str, bytes: usize) -> Result<String, Error> {
        let url = format!("{}/upload/v1beta/files", self.base_url);
        let length = bytes.to_string();
        let headers = [
            ("x-goog-api-key", job.api_key),
            ("X-Goog-Upload-Protocol", "resumable"),
            ("X-Goog-Upload-Command", "start"),
            ("X-Goog-Upload-Header-Content-Length", length.as_str()),
            ("X-Goog-Upload-Header-Content-Type", "audio/wav"),
        ];
        let body = json!({"file": {"name": name, "display_name": "typewhisper-audio.wav"}});
        let answer = openai::request(
            Method::Post,
            &url,
            &headers,
            Some(("application/json", body.to_string().as_bytes())),
            job.time_left()?,
        )?;
        if !(200..300).contains(&answer.status) {
            return Err(gemini_error(answer.status, &answer.text));
        }
        // The audio goes only to Gemini's own server.
        let origin = format!("{}/", self.base_url);
        answer
            .header("X-Goog-Upload-URL")
            .filter(|url| url.starts_with(&origin))
            .map(str::to_owned)
            .ok_or_else(|| invalid_response("an upload address"))
    }

    /// Sends the audio and returns the file's URI.
    fn finish_upload(
        &self,
        job: &Job<'_>,
        upload_url: &str,
        name: &str,
        wav: &[u8],
    ) -> Result<String, Error> {
        let headers = [
            ("X-Goog-Upload-Offset", "0"),
            ("X-Goog-Upload-Command", "upload, finalize"),
        ];
        let answer = openai::request(
            Method::Post,
            upload_url,
            &headers,
            Some(("audio/wav", wav)),
            job.time_left()?,
        )?;
        let json = parse(&checked(answer)?)?;
        let file = &json["file"];
        if file["name"].as_str() != Some(name) {
            return Err(invalid_response("the uploaded file"));
        }
        file["uri"]
            .as_str()
            .filter(|uri| !uri.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| invalid_response("the uploaded file"))
    }

    fn interact(&self, job: &Job<'_>, uri: &str) -> Result<String, Error> {
        let url = format!("{}/v1beta/interactions", self.base_url);
        let body = interaction(job, uri).to_string();
        let headers = [("x-goog-api-key", job.api_key)];
        let answer = openai::request(
            Method::Post,
            &url,
            &headers,
            Some(("application/json", body.as_bytes())),
            job.time_left()?,
        )?;
        parse_interaction(&checked(answer)?)
    }

    /// Deletes the file at once rather than after Gemini's 48 hours. A
    /// failure only goes to the log.
    fn delete(&self, job: &Job<'_>, name: &str) {
        let url = format!("{}/v1beta/{name}", self.base_url);
        let headers = [("x-goog-api-key", job.api_key)];
        // A little past the deadline, within the host's own limit.
        let left = job.deadline.saturating_duration_since(Instant::now());
        let timeout = (left + Duration::from_secs(4)).min(CLEANUP_TIME);
        match openai::request(Method::Delete, &url, &headers, None, timeout) {
            Ok(answer) if (200..300).contains(&answer.status) || answer.status == 404 => {}
            Ok(answer) => eprintln!(
                "Gemini: could not delete the uploaded audio (HTTP {}).",
                answer.status
            ),
            Err(error) => eprintln!("Gemini: could not delete the uploaded audio ({error})."),
        }
    }
}

impl Engine for Gemini {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "Gemini"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&GEMINI_35_TRANSCRIBE]
    }

    /// Gemini 3.5 Transcribe is the one transcription model of both platforms.
    fn model(&self, _id: &str) -> Option<&'static Model> {
        Some(&GEMINI_35_TRANSCRIBE)
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let samples = chunks::padded(job.samples);
        chunks::transcribe(&samples, PART, |part| self.transcribe_part(job, part))
    }
}

/// The spoken languages as BCP-47 codes, each once: a listed code becomes
/// the Windows plugin's code, any other goes as it is.
fn languages(job: &Job<'_>) -> Vec<String> {
    let mut codes: Vec<String> = Vec::new();
    for language in job.languages() {
        let language = language.replace('_', "-");
        let code = LANGUAGE_CODES
            .iter()
            .find(|(code, _)| code.eq_ignore_ascii_case(&language))
            .map_or(language, |(_, bcp47)| (*bcp47).to_owned());
        if !codes.iter().any(|c| c.eq_ignore_ascii_case(&code)) {
            codes.push(code);
        }
    }
    codes
}

/// The dictionary terms within the Windows plugin's limits.
fn terms<'a>(job: &'a Job<'_>) -> Vec<&'a str> {
    let mut terms = Vec::new();
    let mut characters = 0;
    for term in job.terms().into_iter().take(MAXIMUM_TERMS) {
        let separator = if terms.is_empty() { 0 } else { 2 };
        characters += separator + term.chars().count();
        if characters > MAXIMUM_TERM_CHARACTERS {
            break;
        }
        terms.push(term);
    }
    terms
}

/// The interaction for the uploaded file. Verbatim keeps filler words,
/// repetitions and self-corrections; Smart cleans up and formats the text.
/// Gemini keeps nothing of it.
fn interaction(job: &Job<'_>, uri: &str) -> Value {
    let mode = match job.setting(MODE) {
        Some("smart") => json!("smart"),
        _ => json!({"type": "verbatim"}),
    };
    let mut config = json!({"language_codes": languages(job), "mode": mode});
    let terms = terms(job);
    if !terms.is_empty() {
        config["custom_vocabulary"] = json!(terms);
    }
    json!({
        "model": job.model.id,
        "input": [{"type": "audio", "uri": uri, "mime_type": "audio/wav"}],
        "generation_config": {"transcription_config": config},
        "store": false,
    })
}

/// The text of a finished interaction: `output_text`, or else the text of
/// the last model output.
fn parse_interaction(body: &str) -> Result<String, Error> {
    let json = parse(body)?;
    if let Some(status) = json["status"].as_str()
        && !status.eq_ignore_ascii_case("completed")
    {
        return Err(Error::new(
            ErrorKind::Server,
            format!("The Gemini transcription ended as {status}."),
        ));
    }
    if let Some(text) = json["output_text"]
        .as_str()
        .filter(|t| !t.trim().is_empty())
    {
        return Ok(text.trim().to_owned());
    }
    let steps = json["steps"]
        .as_array()
        .or(json["outputs"].as_array())
        .ok_or_else(|| invalid_response("a transcript"))?;
    for step in steps.iter().rev() {
        if step["type"].as_str().is_some_and(|t| t != "model_output") {
            continue;
        }
        let text: String = step["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"].as_str().is_none_or(|t| t == "text"))
            .filter_map(|part| part["text"].as_str())
            .collect();
        if !text.trim().is_empty() {
            return Ok(text.trim().to_owned());
        }
    }
    // Silence: Gemini answers without any text.
    Ok(String::new())
}

/// The text of an answer, or the error its status stands for.
fn checked(answer: openai::Answer) -> Result<String, Error> {
    if (200..300).contains(&answer.status) {
        Ok(answer.text)
    } else {
        Err(gemini_error(answer.status, &answer.text))
    }
}

/// Gemini answers a wrong key with 400 and the reason `API_KEY_INVALID`;
/// that counts as a wrong key, the rest as its status says.
fn gemini_error(status: u16, body: &str) -> Error {
    if status == 400 && body.contains("API_KEY_INVALID") {
        return openai::status_error(401, body);
    }
    openai::status_error(status, body)
}

fn parse(body: &str) -> Result<Value, Error> {
    serde_json::from_str::<Value>(body)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| invalid_response("JSON"))
}

fn invalid_response(missing: &str) -> Error {
    Error::new(
        ErrorKind::Server,
        format!("Gemini answered without {missing}."),
    )
}

/// A file name with 32 random hexadecimal digits, as on Windows. Each
/// `RandomState` has its own random keys, so this needs no RNG crate.
fn random_file_name() -> String {
    let random = || RandomState::new().build_hasher().finish();
    format!("files/tw-{:016x}{:016x}", random(), random())
}

fn main() -> std::io::Result<()> {
    cloud::run_plugin(cloud::Plugin::with_language_models(
        Gemini::new(BASE_URL),
        tw_cloud_llm::LanguageModels::new(language_models::GeminiModels::default()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{
        Received, configure, dictate, fake_service, fake_service_with, initialize,
    };
    use std::sync::mpsc::Receiver;

    const FILE: &str = "files/tw-0123456789abcdef0123456789abcdef";
    const URI: &str = "https://generativelanguage.googleapis.com/v1beta/files/tw-abc";

    fn configured(url: &str, values: Value) -> Plugin<Gemini> {
        let mut plugin = Plugin::new(Gemini {
            base_url: url.to_owned(),
            file_name: || FILE.to_owned(),
        });
        configure(
            &mut plugin,
            json!({"values": values, "secrets": {"api-key": "gemini-test"}}),
        );
        plugin
    }

    /// Gemini's answer to the start of an upload, with the address for the
    /// audio in a header.
    fn started(upload_url: &str) -> (&'static str, String) {
        let status = format!("200 OK\r\nX-Goog-Upload-URL: {upload_url}");
        (Box::leak(status.into_boxed_str()), "{}".into())
    }

    fn uploaded(name: &str) -> (&'static str, String) {
        let file = json!({"file": {"name": name, "uri": URI, "mimeType": "audio/wav"}});
        ("200 OK", file.to_string())
    }

    fn answered(interaction: Value) -> (&'static str, String) {
        ("200 OK", interaction.to_string())
    }

    fn deleted() -> (&'static str, String) {
        ("200 OK", "{}".into())
    }

    fn completed(text: &str) -> (&'static str, String) {
        answered(json!({"id": "i1", "status": "completed", "output_text": text}))
    }

    /// The answers of one part that Gemini transcribes as `text`.
    fn one_part(url: &str, text: &str) -> Vec<(&'static str, String)> {
        vec![
            started(&format!("{url}/upload/v1beta/files?upload_id=abc")),
            uploaded(FILE),
            completed(text),
            deleted(),
        ]
    }

    fn body(request: &Received) -> Value {
        serde_json::from_slice(&request.body).unwrap()
    }

    /// The transcription config of the interaction, the third request.
    fn transcription_config(received: &Receiver<Received>) -> Value {
        received.recv().unwrap();
        received.recv().unwrap();
        let interaction = body(&received.recv().unwrap());
        interaction["generation_config"]["transcription_config"].clone()
    }

    #[test]
    fn offers_gemini_transcribe_with_its_languages() {
        let mut plugin = Plugin::new(Gemini::new(BASE_URL));
        let info = initialize(&mut plugin);
        let models = info["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "gemini-3.5-transcribe");
        assert_eq!(models[0]["acceptsLanguageHints"], true);
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 78);
        assert_eq!(info["supportsTranslation"], false);
        assert_eq!(
            Gemini::new(BASE_URL).model("gemini-3-flash"),
            Some(&GEMINI_35_TRANSCRIBE)
        );
        let name = random_file_name();
        assert_eq!(name.len(), "files/tw-".len() + 32);
        assert_ne!(name, random_file_name());
    }

    #[test]
    fn uploads_the_audio_asks_for_the_transcript_and_deletes_the_file() {
        let (url, received) = fake_service_with(|url| one_part(url, " Hallo Welt. "));
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de"}),
            &[0.1; 16_000],
        );
        assert_eq!(reply["result"]["text"], "Hallo Welt.");
        assert_eq!(reply["result"]["language"], "de");
        // Gemini's answer has no times, so there are no segments, as on macOS.
        assert_eq!(reply["result"]["segments"], json!([]));

        let start = received.recv().unwrap();
        assert!(start.head.starts_with("POST /upload/v1beta/files "));
        assert_eq!(start.header("x-goog-api-key"), Some("gemini-test"));
        assert_eq!(start.header("X-Goog-Upload-Protocol"), Some("resumable"));
        assert_eq!(start.header("X-Goog-Upload-Command"), Some("start"));
        let wav_bytes = (44 + 16_000 * 2).to_string();
        assert_eq!(
            start.header("X-Goog-Upload-Header-Content-Length"),
            Some(wav_bytes.as_str())
        );
        assert_eq!(
            start.header("X-Goog-Upload-Header-Content-Type"),
            Some("audio/wav")
        );
        assert_eq!(
            body(&start),
            json!({"file": {"name": FILE, "display_name": "typewhisper-audio.wav"}})
        );

        let upload = received.recv().unwrap();
        assert!(
            upload
                .head
                .starts_with("POST /upload/v1beta/files?upload_id=abc ")
        );
        assert_eq!(upload.header("X-Goog-Upload-Offset"), Some("0"));
        assert_eq!(
            upload.header("X-Goog-Upload-Command"),
            Some("upload, finalize")
        );
        assert_eq!(upload.header("Content-Type"), Some("audio/wav"));
        assert!(upload.body.starts_with(b"RIFF"));
        assert_eq!(upload.body.len().to_string(), wav_bytes);

        let interaction = received.recv().unwrap();
        assert!(interaction.head.starts_with("POST /v1beta/interactions "));
        assert_eq!(interaction.header("x-goog-api-key"), Some("gemini-test"));
        assert_eq!(
            body(&interaction),
            json!({"model": "gemini-3.5-transcribe",
                   "input": [{"type": "audio", "uri": URI, "mime_type": "audio/wav"}],
                   "generation_config": {"transcription_config": {
                       "language_codes": ["de-DE"], "mode": {"type": "verbatim"}}},
                   "store": false})
        );

        let deletion = received.recv().unwrap();
        assert!(
            deletion
                .head
                .starts_with(&format!("DELETE /v1beta/{FILE} "))
        );
        assert_eq!(deletion.header("x-goog-api-key"), Some("gemini-test"));
    }

    #[test]
    fn sends_the_languages_as_bcp_47_codes_with_the_terms_and_the_mode() {
        let (url, received) = fake_service_with(|url| one_part(url, "Hallo."));
        let mut plugin = configured(&url, json!({"transcriptionMode": "smart"}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de",
                   "languageHints": ["en", "zh", "pt_PT", "DE", "xx"],
                   "prompt": "TypeWhisper, Groq, typewhisper"}),
            &[0.1; 1600],
        );
        // With several languages Gemini does not say which one it heard.
        assert!(reply["result"]["language"].is_null());
        assert_eq!(
            transcription_config(&received),
            json!({"language_codes": ["de-DE", "en-US", "cmn-Hans-CN", "pt-PT", "xx"],
                   "mode": "smart",
                   "custom_vocabulary": ["TypeWhisper", "Groq"]})
        );
    }

    #[test]
    fn leaves_the_language_to_gemini_without_one() {
        let (url, received) = fake_service_with(|url| one_part(url, "Hello."));
        let mut plugin = configured(&url, json!({"transcriptionMode": "verbatim"}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["result"]["text"], "Hello.");
        assert!(reply["result"]["language"].is_null());
        assert_eq!(
            transcription_config(&received),
            json!({"language_codes": [], "mode": {"type": "verbatim"}})
        );
    }

    #[test]
    fn keeps_the_terms_within_the_windows_limits() {
        let many: Vec<String> = (0..150).map(|i| format!("Term{i}")).collect();
        let long: Vec<String> = (0..50).map(|i| format!("{i:0>100}")).collect();
        for (terms, expected) in [(many, 100), (long, 39)] {
            let (url, received) = fake_service_with(|url| one_part(url, "Hallo."));
            let mut plugin = configured(&url, json!({}));
            dictate(
                &mut plugin,
                json!({"requestId": "dictation", "prompt": terms.join(", ")}),
                &[0.1; 1600],
            );
            let config = transcription_config(&received);
            assert_eq!(
                config["custom_vocabulary"].as_array().unwrap().len(),
                expected
            );
        }
    }

    #[test]
    fn reads_the_last_model_output_without_output_text() {
        let steps = json!({"status": "completed", "steps": [
            {"type": "user_input", "content": [{"type": "text", "text": "Transcribe."}]},
            {"type": "model_output", "content": [
                {"type": "text", "text": "Hallo "}, {"type": "thought", "text": "hm"},
                {"type": "text", "text": "Welt."}]}]});
        assert_eq!(
            parse_interaction(&steps.to_string()).unwrap(),
            "Hallo Welt."
        );
        let outputs = json!({"outputs": [{"type": "model_output",
                                          "content": [{"type": "text", "text": " Ja. "}]}]});
        assert_eq!(parse_interaction(&outputs.to_string()).unwrap(), "Ja.");
        let silence = json!({"status": "completed", "steps": []});
        assert_eq!(parse_interaction(&silence.to_string()).unwrap(), "");
        let failed = json!({"status": "failed", "output_text": "Hallo."});
        let error = parse_interaction(&failed.to_string()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Server);
        assert!(parse_interaction("[]").is_err());
    }

    #[test]
    fn a_wrong_key_is_an_authentication_error() {
        let refusal = json!({"error": {"code": 400, "message": "API key not valid. Please pass a valid API key.",
                                       "status": "INVALID_ARGUMENT",
                                       "details": [{"reason": "API_KEY_INVALID"}]}});
        let (url, received) = fake_service(vec![("400 Bad Request", refusal.to_string())]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "authentication");
        // Nothing was uploaded, so nothing is deleted.
        received.recv().unwrap();
        assert!(received.recv().is_err());
    }

    #[test]
    fn sends_the_audio_only_to_gemini() {
        for elsewhere in [
            "https://example.com/upload/v1beta/files?upload_id=abc".to_owned(),
            String::new(),
        ] {
            let (url, received) = fake_service_with(|url| {
                let upload_url = if elsewhere.is_empty() {
                    // The host's name followed by user information.
                    format!("{url}@example.com/upload")
                } else {
                    elsewhere.clone()
                };
                vec![started(&upload_url)]
            });
            let mut plugin = configured(&url, json!({}));
            let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
            assert_eq!(reply["error"]["data"]["kind"], "server");
            received.recv().unwrap();
            assert!(received.recv().is_err());
        }
    }

    #[test]
    fn deletes_the_file_when_the_transcript_fails() {
        let (url, received) = fake_service_with(|url| {
            vec![
                started(&format!("{url}/upload/v1beta/files?upload_id=abc")),
                uploaded(FILE),
                (
                    "500 Internal Server Error",
                    json!({"error": {"message": "Internal error"}}).to_string(),
                ),
                ("404 Not Found", "{}".into()),
            ]
        });
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "server");
        let requests: Vec<Received> = received.iter().collect();
        assert_eq!(requests.len(), 4);
        assert!(
            requests[3]
                .head
                .starts_with(&format!("DELETE /v1beta/{FILE} "))
        );
    }

    #[test]
    fn refuses_an_upload_under_another_name_and_deletes_it() {
        let (url, received) = fake_service_with(|url| {
            vec![
                started(&format!("{url}/upload/v1beta/files?upload_id=abc")),
                uploaded("files/other"),
                deleted(),
            ]
        });
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "server");
        let requests: Vec<Received> = received.iter().collect();
        assert_eq!(requests.len(), 3);
        assert!(requests[2].head.starts_with("DELETE "));
    }

    #[test]
    fn the_manifest_names_the_plugin_and_its_mode() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-gemini");
        // The host sends the dictionary terms only to a plugin that asks
        // for them; they become the custom vocabulary.
        assert_eq!(manifest["dictionaryTerms"], json!({"support": "supported"}));
        let mode = &manifest["settings"][0];
        assert_eq!(mode["key"], MODE);
        assert_eq!(mode["default"], "verbatim");
        assert_eq!(manifest["categories"], json!(["transcription", "llm"]));
    }

    /// The plugin with its language models at `url`, as `main` builds it.
    fn with_language_models(url: &str) -> Plugin<Gemini> {
        Plugin::with_language_models(
            Gemini::new(url),
            tw_cloud_llm::LanguageModels::new(language_models::GeminiModels::at(&format!(
                "{url}/v1beta"
            ))),
        )
    }

    #[test]
    fn offers_geminis_language_models_to_workflows() {
        let mut plugin = with_language_models("http://127.0.0.1:9");
        let info = initialize(&mut plugin);
        assert_eq!(
            info["capabilities"],
            json!(["transcription", "llm", "settings"])
        );
        let provider = &tw_plugin_protocol::LlmProvider::list(&info)[0];
        assert_eq!(
            (provider.id.as_str(), provider.name.as_str()),
            ("Gemini", "Gemini")
        );
        assert!(!provider.ready && provider.temperature);
        assert_eq!(
            provider.default_model.as_deref(),
            Some("gemini-flash-latest")
        );
        assert_eq!(provider.timeout_seconds, Some(30));
        let ids: Vec<&str> = provider.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "gemini-flash-latest",
                "gemini-pro-latest",
                "gemini-flash-lite-latest"
            ]
        );
        assert!(
            provider
                .models
                .iter()
                .all(|m| m.efforts.as_ref().is_some_and(Vec::is_empty))
        );
        let answer = configure(
            &mut plugin,
            json!({"values": {"selectedLLMModel": "gemini-pro-latest"},
                   "secrets": {"api-key": "gemini-test"}}),
        );
        let provider = &tw_plugin_protocol::LlmProvider::list(&answer)[0];
        assert!(provider.ready);
        assert_eq!(provider.default_model.as_deref(), Some("gemini-pro-latest"));
    }

    #[test]
    fn sends_a_workflows_text_to_geminis_chat_endpoint() {
        let refusal = json!([{"error": {"code": 400, "message": "API key not valid. Please pass a valid API key.",
                                        "status": "INVALID_ARGUMENT",
                                        "details": [{"reason": "API_KEY_INVALID"}]}}]);
        let (url, received) = fake_service(vec![
            answered(json!({"choices": [{"message": {"content": " Hallo Welt. "}, "finish_reason": "stop"}]})),
            answered(json!({"choices": [{"message": {"content": "Hal"}, "finish_reason": "length"}]})),
            ("400 Bad Request", refusal.to_string()),
            (
                "400 Bad Request",
                json!([{"error": {"code": 400, "message": "Model not found", "status": "INVALID_ARGUMENT"}}])
                    .to_string(),
            ),
        ]);
        let mut plugin = with_language_models(&url);
        let process = |params: Value| (tw_plugin_protocol::LLM_PROCESS, params);
        let replies = cloud::testing::exchange(
            &mut plugin,
            &[
                ("initialize", json!({"protocolVersion": 1})),
                (
                    tw_plugin_protocol::SETTINGS_UPDATE,
                    json!({"values": {"llmTemperatureMode": "custom", "llmTemperatureValue": 0.4},
                           "secrets": {"api-key": "gemini-test"}}),
                ),
                process(
                    json!({"providerId": "Gemini", "systemPrompt": "Translate into German.",
                               "userText": "Hello world.", "effort": "high"}),
                ),
                process(json!({"providerId": "Gemini", "model": "gemini-pro-latest",
                               "temperature": {"mode": "custom", "value": 3.5},
                               "systemPrompt": "Fix it.", "userText": "hallo"})),
                process(
                    json!({"providerId": "com.typewhisper.gemini", "systemPrompt": "",
                               "temperature": {"mode": "providerDefault"}, "userText": "again"}),
                ),
                process(json!({"providerId": "Gemini", "model": "gemini-gone",
                               "systemPrompt": "", "userText": "again"})),
            ],
        );
        assert_eq!(replies[2]["result"], json!({"text": "Hallo Welt."}));
        let sent = received.recv().unwrap();
        assert!(
            sent.head
                .starts_with("POST /v1beta/openai/chat/completions ")
        );
        assert_eq!(sent.header("authorization"), Some("Bearer gemini-test"));
        // Gemini takes no effort.
        assert_eq!(
            body(&sent),
            json!({"model": "gemini-flash-latest",
                   "messages": [{"role": "system", "content": "Translate into German."},
                                {"role": "user", "content": "Hello world."}],
                   "temperature": 0.4, "max_tokens": 4096})
        );
        // A cut-off answer fails; the workflow's temperature stops at 2.
        assert_eq!(replies[3]["error"]["data"]["kind"], "outputTruncated");
        let sent = body(&received.recv().unwrap());
        assert_eq!(
            (sent["model"].as_str(), sent["temperature"].as_f64()),
            (Some("gemini-pro-latest"), Some(2.0))
        );
        assert_eq!(replies[4]["error"]["data"]["kind"], "authentication");
        assert!(body(&received.recv().unwrap()).get("temperature").is_none());
        let error = &replies[5]["error"];
        assert_eq!(error["data"]["kind"], "invalidRequest");
        assert_eq!(error["data"]["detail"], "Model not found");
    }

    #[test]
    fn reads_all_pages_of_the_model_list() {
        let page = |models: Value, token: Option<&str>| {
            answered(json!({"models": models, "nextPageToken": token}))
        };
        let generate = json!(["generateContent"]);
        let (url, received) = fake_service(vec![
            page(
                json!([{"name": "models/gemini-3-flash", "displayName": "Gemini 3 Flash",
                        "supportedGenerationMethods": generate}]),
                Some("next/page=="),
            ),
            page(
                json!([{"name": "models/gemini-2.5-pro", "displayName": "Gemini 2.5 Pro",
                        "supportedGenerationMethods": generate},
                       {"name": "models/text-embedding-004", "supportedGenerationMethods": ["embedContent"]}]),
                None,
            ),
            page(json!([]), Some("again")),
            page(json!([]), Some("again")),
        ]);
        let models = language_models::GeminiModels::at(&format!("{url}/v1beta"));
        let listed = tw_cloud_llm::Service::fetch_models(&models, "gemini-test")
            .unwrap()
            .unwrap();
        let ids: Vec<&str> = listed.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gemini-2.5-pro", "gemini-3-flash"]);
        let first = received.recv().unwrap();
        assert!(first.head.starts_with("GET /v1beta/models?pageSize=1000 "));
        assert_eq!(first.header("x-goog-api-key"), Some("gemini-test"));
        let second = received.recv().unwrap();
        assert!(
            second
                .head
                .starts_with("GET /v1beta/models?pageSize=1000&pageToken=next%2Fpage%3D%3D ")
        );
        // A list that names the same page again fails.
        assert!(
            tw_cloud_llm::Service::fetch_models(&models, "gemini-test")
                .unwrap()
                .is_err()
        );
    }
}
