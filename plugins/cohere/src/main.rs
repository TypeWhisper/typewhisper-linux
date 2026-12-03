//! Cohere Transcribe as a TypeWhisper plugin process.
//!
//! Cohere's audio API reads a multipart form like OpenAI's, with the file
//! after the other fields, as the Windows plugin sends it. Cohere Transcribe
//! knows 14 languages and cannot detect them: a dictation without a chosen
//! language uses the plugin's default language, as on Windows. It takes no
//! dictionary terms and does not translate, so the manifest declares no
//! `dictionaryTerms`, as the macOS plugin reports them unsupported.
//!
//! The answer holds only the text, without times, so the host gets the
//! language that was sent, as a code, and no segments, as on macOS.
//!
//! Each request carries a 16 kHz WAV file. Cohere takes at most 25 MB, so
//! recordings longer than ten minutes go in parts, as on macOS.

use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Transcript, chunks};
use tw_openai_transcription as openai;

const PLUGIN_ID: &str = "com.typewhisper.cohere";
const URL: &str = "https://api.cohere.com/v2/audio/transcriptions";
/// Cohere's limit for an uploaded file, 25 MiB.
const MAXIMUM_UPLOAD_BYTES: usize = 25 * 1024 * 1024;
/// The setting with the language of dictations without one, as Windows names
/// it, and its default.
const DEFAULT_LANGUAGE: &str = "language";
const ENGLISH: &str = "en";

/// The languages of Cohere Transcribe.
/// <https://docs.cohere.com/docs/transcribe>
const LANGUAGES: &[&str] = &[
    "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
];

static COHERE_TRANSCRIBE: Model = Model::new("cohere-transcribe-03-2026", "Cohere Transcribe");

struct Cohere {
    url: String,
}

impl Cohere {
    fn transcribe_part(
        &self,
        job: &Job<'_>,
        language: &str,
        samples: &[f32],
    ) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(samples, MAXIMUM_UPLOAD_BYTES)?;
        let fields = [("model", job.model.id), ("language", language)];
        let body = openai::form_file_last(&fields, &wav);
        let mut transcript = openai::send(&self.url, Some(job.api_key), &body, job.time_left()?)?;
        transcript
            .language
            .get_or_insert_with(|| language.to_owned());
        Ok(transcript)
    }
}

impl Engine for Cohere {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "Cohere"
    }

    fn models(&self) -> Vec<&'static Model> {
        vec![&COHERE_TRANSCRIBE]
    }

    fn model(&self, _id: &str) -> Option<&'static Model> {
        Some(&COHERE_TRANSCRIBE)
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let language = language(job)?;
        let samples = chunks::padded(job.samples);
        chunks::transcribe(&samples, chunks::DEFAULT_LENGTH, |part| {
            self.transcribe_part(job, language, part)
        })
    }
}

/// The spoken language as Cohere names it: its base code, such as `de` for
/// `de-CH`. Without one, the default language of the settings, or English
/// when the saved one is not Cohere's, as the page shows it.
fn language(job: &Job<'_>) -> Result<&'static str, Error> {
    let supported = |code: &str| {
        let base = code.split(['-', '_']).next().unwrap_or_default();
        LANGUAGES
            .iter()
            .copied()
            .find(|l| l.eq_ignore_ascii_case(base))
    };
    match job.language() {
        Some(spoken) => supported(spoken).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidRequest,
                format!("Cohere Transcribe does not know the language {spoken}."),
            )
        }),
        None => Ok(job
            .setting(DEFAULT_LANGUAGE)
            .and_then(supported)
            .unwrap_or(ENGLISH)),
    }
}

fn main() -> std::io::Result<()> {
    cloud::run(Cohere {
        url: URL.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{configure, dictate, fake_service, initialize};
    use serde_json::{Value, json};

    fn configured(url: &str, values: Value) -> Plugin<Cohere> {
        let mut plugin = Plugin::new(Cohere {
            url: url.to_owned(),
        });
        configure(
            &mut plugin,
            json!({"values": values, "secrets": {"api-key": "co-test"}}),
        );
        plugin
    }

    fn said(text: &str) -> (&'static str, String) {
        ("200 OK", json!({"text": text}).to_string())
    }

    /// The language field of the form, and that it comes before the file.
    fn sent_language(form: &str) -> &str {
        let (fields, file) = form.split_once("filename=\"audio.wav\"").unwrap();
        assert!(!file.contains("name=\"language\""));
        fields
            .split("name=\"language\"\r\n\r\n")
            .nth(1)
            .unwrap()
            .split("\r\n")
            .next()
            .unwrap()
    }

    #[test]
    fn offers_cohere_transcribe_with_its_languages() {
        let mut plugin = Plugin::new(Cohere {
            url: URL.to_owned(),
        });
        let info = initialize(&mut plugin);
        let models = info["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "cohere-transcribe-03-2026");
        assert!(models[0]["acceptsLanguageHints"] != true);
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 14);
        assert_eq!(info["supportsTranslation"], false);
    }

    #[test]
    fn sends_the_spoken_language_before_the_file() {
        let (url, received) = fake_service(vec![said(" Hallo Welt. ")]);
        let mut plugin = configured(&url, json!({"language": "fr"}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de-CH", "prompt": "TypeWhisper"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["result"]["text"], "Hallo Welt.");
        assert_eq!(reply["result"]["language"], "de");
        // Cohere's answer has no times.
        assert_eq!(reply["result"]["segments"], json!([]));
        let request = received.recv().unwrap();
        assert!(request.head.starts_with("POST / "));
        assert_eq!(request.header("Authorization"), Some("Bearer co-test"));
        let form = request.text();
        assert_eq!(sent_language(&form), "de");
        assert!(form.contains("name=\"model\"\r\n\r\ncohere-transcribe-03-2026\r\n"));
        assert!(!form.contains("name=\"prompt\""));
    }

    #[test]
    fn uses_the_default_language_without_a_spoken_one() {
        for (values, expected) in [
            (json!({"language": "ja"}), "ja"),
            (json!({}), "en"),
            (json!({"language": "xx"}), "en"),
        ] {
            let (url, received) = fake_service(vec![said("Text.")]);
            let mut plugin = configured(&url, values);
            let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
            assert_eq!(reply["result"]["language"], expected);
            assert_eq!(sent_language(&received.recv().unwrap().text()), expected);
        }
    }

    #[test]
    fn refuses_a_language_cohere_does_not_know() {
        let (url, received) = fake_service(Vec::new());
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "sv"}),
            &[0.1; 1600],
        );
        assert_eq!(reply["error"]["data"]["kind"], "invalidRequest");
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn reports_a_wrong_key() {
        let refusal = json!({"message": "invalid api token"});
        let (url, _received) = fake_service(vec![("401 Unauthorized", refusal.to_string())]);
        let mut plugin = configured(&url, json!({}));
        let reply = dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        assert_eq!(reply["error"]["data"]["kind"], "authentication");
    }

    #[test]
    fn the_manifest_offers_the_languages_of_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-cohere");
        let setting = &manifest["settings"][0];
        assert_eq!(setting["key"], DEFAULT_LANGUAGE);
        assert_eq!(setting["default"], ENGLISH);
        let mut offered: Vec<&str> = setting["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["value"].as_str().unwrap())
            .collect();
        offered.sort_unstable();
        assert_eq!(offered, LANGUAGES);
    }
}
