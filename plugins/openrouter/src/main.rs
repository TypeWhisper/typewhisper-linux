//! Speech to text through OpenRouter as a TypeWhisper plugin process, and
//! the language models OpenRouter passes on, for workflows.
//!
//! OpenRouter passes a recording on to the provider of the chosen model. As
//! the macOS and Windows plugins do, the plugin posts JSON to OpenRouter's
//! `/audio/transcriptions` with the recording as a base64 WAV file, the model
//! and the spoken language. The models are those the Windows plugin offers
//! until it has fetched OpenRouter's list.
//!
//! OpenRouter gives a provider 60 seconds per request, so recordings longer
//! than five minutes go in parts, as on macOS. Google's Chirp 3 takes less
//! than a minute per request and gets parts of 55 seconds.
//!
//! A workflow's text goes to the model the macOS plugin would use, see
//! [`language_models`]; the plugin keeps OpenRouter's model list in its data
//! folder.

mod language_models;

use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use tw_cloud_plugin::{self as cloud, Engine, Error, ErrorKind, Job, Model, Transcript, chunks};
use tw_openai_transcription as openai;

const PLUGIN_ID: &str = "com.typewhisper.openrouter";
const URL: &str = "https://openrouter.ai/api/v1/audio/transcriptions";
/// A part of five minutes is less than 10 MB as WAV.
const MAXIMUM_UPLOAD_BYTES: usize = 25_000_000;
/// The longest part the macOS plugin sends, and the one for Chirp 3, which
/// Google's synchronous recognition limits to a minute.
const PART: Duration = Duration::from_secs(300);
const CHIRP_PART: Duration = Duration::from_secs(55);

static WHISPER_LARGE_V3_TURBO: Model = Model::new(
    "openai/whisper-large-v3-turbo",
    "OpenAI: Whisper Large V3 Turbo",
);
static WHISPER_LARGE_V3: Model = Model::new("openai/whisper-large-v3", "OpenAI: Whisper Large V3");
static WHISPER_1: Model = Model::new("openai/whisper-1", "OpenAI: Whisper 1");
static GPT_4O_MINI_TRANSCRIBE: Model = Model::new(
    "openai/gpt-4o-mini-transcribe",
    "OpenAI: GPT-4o Mini Transcribe",
);
static GPT_4O_TRANSCRIBE: Model =
    Model::new("openai/gpt-4o-transcribe", "OpenAI: GPT-4o Transcribe");
static CHIRP_3: Model = Model::new("google/chirp-3", "Google: Chirp 3");

/// The Windows plugin's list before it fetches OpenRouter's, in its order.
const MODELS: [&Model; 6] = [
    &WHISPER_LARGE_V3_TURBO,
    &WHISPER_LARGE_V3,
    &WHISPER_1,
    &GPT_4O_MINI_TRANSCRIBE,
    &GPT_4O_TRANSCRIBE,
    &CHIRP_3,
];

/// The languages OpenAI documents for its speech to text, which the Windows
/// plugin offers.
const LANGUAGES: &[&str] = &[
    "af", "ar", "hy", "az", "be", "bs", "bg", "ca", "zh", "hr", "cs", "da", "nl", "en", "et", "fi",
    "fr", "gl", "de", "el", "he", "hi", "hu", "is", "id", "it", "ja", "kn", "kk", "ko", "lv", "lt",
    "mk", "ms", "mi", "mr", "ne", "no", "fa", "pl", "pt", "ro", "ru", "sr", "sk", "sl", "es", "sw",
    "sv", "tl", "ta", "th", "tr", "uk", "ur", "vi", "cy",
];

struct OpenRouter {
    url: String,
}

impl OpenRouter {
    fn new(url: &str) -> Self {
        Self {
            url: url.to_owned(),
        }
    }

    /// One request for `samples`, a part of the job's recording.
    fn transcribe_part(&self, job: &Job<'_>, samples: &[f32]) -> Result<Transcript, Error> {
        let wav = openai::encode_wav(samples, MAXIMUM_UPLOAD_BYTES)?;
        let body = request_body(job.model.id, &wav, job.language());
        let authorization = format!("Bearer {}", job.api_key);
        let headers = [("Authorization", authorization.as_str())];
        let answer = openai::post(
            &self.url,
            &headers,
            "application/json",
            &body,
            job.time_left()?,
        )?;
        parse_answer(&answer)
    }
}

impl Engine for OpenRouter {
    fn plugin_id(&self) -> &'static str {
        PLUGIN_ID
    }

    fn name(&self) -> &'static str {
        "OpenRouter"
    }

    fn models(&self) -> Vec<&'static Model> {
        MODELS.to_vec()
    }

    fn languages(&self) -> &'static [&'static str] {
        LANGUAGES
    }

    fn transcribe(&self, job: &Job<'_>) -> Result<Transcript, Error> {
        let part = if job.model.id.starts_with("google/chirp") {
            CHIRP_PART
        } else {
            PART
        };
        let samples = chunks::padded(job.samples);
        chunks::transcribe(&samples, part, |part| self.transcribe_part(job, part))
    }
}

/// The JSON for one request. Whisper answers with segments, as the macOS and
/// Windows plugins ask OpenAI, Groq and Together for them.
fn request_body(model: &str, wav: &[u8], language: Option<&str>) -> Vec<u8> {
    let mut body = json!({
        "model": model,
        "input_audio": {
            "data": base64::engine::general_purpose::STANDARD.encode(wav),
            "format": "wav"
        }
    });
    if answers_with_segments(model) {
        body["response_format"] = json!("verbose_json");
        body["timestamp_granularities"] = json!(["segment"]);
    }
    if let Some(language) = language {
        body["language"] = json!(language);
    }
    serde_json::to_vec(&body).expect("JSON of strings")
}

/// Whether the model takes `verbose_json`: the Whisper models of OpenAI, Groq
/// and Together. The macOS and Windows plugins ask every model of these
/// providers for it, but OpenRouter refuses it for GPT-4o Transcribe and GPT-4o
/// Mini Transcribe with status 400, as for Chirp 3.
fn answers_with_segments(model: &str) -> bool {
    model.split_once('/').is_some_and(|(provider, name)| {
        matches!(provider, "openai" | "groq" | "together") && name.starts_with("whisper")
    })
}

/// Reads OpenRouter's answer, which may report a provider's failure with
/// status 200, as the Windows plugin checks.
fn parse_answer(body: &str) -> Result<Transcript, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| {
        Error::new(
            ErrorKind::Server,
            "The service answered with something other than JSON.",
        )
    })?;
    if json.get("error").is_some() {
        let code = json["error"]["code"]
            .as_u64()
            .and_then(|c| u16::try_from(c).ok());
        let status = code.filter(|c| (400..600).contains(c)).unwrap_or(502);
        return Err(openai::status_error(status, body));
    }
    if !json["text"].is_string() {
        return Err(Error::new(
            ErrorKind::Server,
            "OpenRouter sent no transcript.",
        ));
    }
    openai::parse_response(body)
}

fn main() -> std::io::Result<()> {
    cloud::run_plugin(cloud::Plugin::with_language_models(
        OpenRouter::new(URL),
        tw_cloud_llm::LanguageModels::new(language_models::OpenRouterModels::default()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloud::Plugin;
    use cloud::testing::{Received, configure, dictate, fake_service, initialize};

    fn plugin(url: &str, model: &str) -> Plugin<OpenRouter> {
        let mut plugin = Plugin::new(OpenRouter::new(&format!(
            "{url}/api/v1/audio/transcriptions"
        )));
        configure(
            &mut plugin,
            json!({"values": {"selectedModel": model}, "secrets": {"api-key": "sk-or-test"}}),
        );
        plugin
    }

    fn sent(request: &Received) -> Value {
        serde_json::from_slice(&request.body).unwrap()
    }

    fn ok(body: Value) -> (&'static str, String) {
        ("200 OK", body.to_string())
    }

    #[test]
    fn offers_the_windows_models_and_openais_languages() {
        let mut plugin = Plugin::new(OpenRouter::new(URL));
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
                "openai/whisper-large-v3-turbo",
                "openai/whisper-large-v3",
                "openai/whisper-1",
                "openai/gpt-4o-mini-transcribe",
                "openai/gpt-4o-transcribe",
                "google/chirp-3"
            ]
        );
        assert_eq!(info["models"][0]["recommended"], true);
        assert_eq!(info["supportsTranslation"], false);
        assert_eq!(info["supportedLanguages"].as_array().unwrap().len(), 57);
    }

    #[test]
    fn posts_the_wav_as_base64_json_with_the_language() {
        // Whisper names the language, as on OpenAI.
        let answer = json!({"text": " Hallo Welt. ", "language": "german",
                            "segments": [{"text": "Hallo Welt.", "start": 0, "end": 1,
                                          "no_speech_prob": 0.05}]});
        let (url, received) = fake_service(vec![ok(answer)]);
        let mut plugin = plugin(&url, "openai/whisper-large-v3-turbo");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation", "language": "de", "prompt": "TypeWhisper"}),
            &[0.1; 32000],
        );
        assert_eq!(reply["result"]["text"], "Hallo Welt.");
        assert_eq!(reply["result"]["language"], "de");
        assert_eq!(reply["result"]["noSpeechProbability"], 0.05);
        assert_eq!(
            reply["result"]["segments"],
            json!([{"text": "Hallo Welt.", "start": 0.0, "end": 1.0}])
        );
        let request = received.recv().unwrap();
        assert!(
            request
                .head
                .starts_with("POST /api/v1/audio/transcriptions ")
        );
        assert_eq!(request.header("Authorization"), Some("Bearer sk-or-test"));
        assert_eq!(request.header("Content-Type"), Some("application/json"));
        let body = sent(&request);
        assert_eq!(body["model"], "openai/whisper-large-v3-turbo");
        assert_eq!(body["response_format"], "verbose_json");
        assert_eq!(body["timestamp_granularities"], json!(["segment"]));
        assert_eq!(body["language"], "de");
        // No dictionary terms: neither plugin sends them to OpenRouter.
        assert!(body.get("prompt").is_none());
        assert_eq!(body["input_audio"]["format"], "wav");
        let wav = base64::engine::general_purpose::STANDARD
            .decode(body["input_audio"]["data"].as_str().unwrap())
            .unwrap();
        assert_eq!(wav.len(), 44 + 64000);
        assert_eq!(&wav[..4], b"RIFF");
    }

    #[test]
    fn asks_other_providers_for_plain_json_and_pads_short_recordings() {
        let (url, received) = fake_service(vec![ok(json!({"text": "Ja."}))]);
        let mut plugin = plugin(&url, "google/chirp-3");
        dictate(&mut plugin, json!({"requestId": "dictation"}), &[0.1; 1600]);
        let body = sent(&received.recv().unwrap());
        assert!(body.get("response_format").is_none());
        assert!(body.get("language").is_none());
        let wav = base64::engine::general_purpose::STANDARD
            .decode(body["input_audio"]["data"].as_str().unwrap())
            .unwrap();
        assert_eq!(wav.len(), 44 + 32000);
    }

    #[test]
    fn asks_gpt_4o_models_for_plain_json() {
        for model in ["openai/gpt-4o-transcribe", "openai/gpt-4o-mini-transcribe"] {
            let (url, received) = fake_service(vec![ok(json!({"text": "Hello."}))]);
            let mut plugin = plugin(&url, model);
            let reply = dictate(
                &mut plugin,
                json!({"requestId": "dictation", "language": "en"}),
                &[0.1; 16000],
            );
            assert_eq!(reply["result"]["text"], "Hello.");
            let body = sent(&received.recv().unwrap());
            assert_eq!(body["model"], model);
            assert!(body.get("response_format").is_none());
            assert!(body.get("timestamp_granularities").is_none());
            assert_eq!(body["language"], "en");
        }
        assert!(answers_with_segments("openai/whisper-1"));
        assert!(answers_with_segments("groq/whisper-large-v3"));
        assert!(!answers_with_segments("google/chirp-3"));
    }

    #[test]
    fn sends_chirp_parts_of_55_seconds() {
        let answers = vec![ok(json!({"text": "Eins."})), ok(json!({"text": "Zwei."}))];
        let (url, received) = fake_service(answers);
        let mut plugin = plugin(&url, "google/chirp-3");
        let reply = dictate(
            &mut plugin,
            json!({"requestId": "dictation"}),
            &vec![0.1; 16000 * 100],
        );
        assert_eq!(reply["result"]["text"], "Eins. Zwei.");
        for _ in 0..2 {
            let body = sent(&received.recv().unwrap());
            let data = body["input_audio"]["data"].as_str().unwrap();
            let wav = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap();
            assert!(wav.len() <= 44 + 2 * 16000 * 55);
        }
    }

    #[test]
    fn reports_a_providers_failure_in_an_answer_with_status_200() {
        let failed = json!({"error": {"code": 502, "message": "Provider returned error"}});
        assert_eq!(
            parse_answer(&failed.to_string()).unwrap_err(),
            Error {
                kind: ErrorKind::Server,
                message: "API error 502: Provider returned error".into(),
                status: Some(502),
            }
        );
        let limited = json!({"error": {"code": 429, "message": "Slow down"}});
        let error = parse_answer(&limited.to_string()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::RateLimit);
        let empty = parse_answer("{}").unwrap_err();
        assert_eq!(empty.message, "OpenRouter sent no transcript.");
    }

    #[test]
    fn the_manifest_names_the_plugin() {
        let manifest: Value = serde_json::from_str(include_str!("../manifest.json")).unwrap();
        assert_eq!(manifest["id"], PLUGIN_ID);
        assert_eq!(manifest["executable"], "bin/tw-plugin-openrouter");
        assert_eq!(manifest["categories"], json!(["transcription", "llm"]));
    }

    /// The plugin with its language models at `url`, as `main` builds it.
    fn with_language_models(url: &str) -> Plugin<OpenRouter> {
        Plugin::with_language_models(
            OpenRouter::new(&format!("{url}/api/v1/audio/transcriptions")),
            tw_cloud_llm::LanguageModels::new(language_models::OpenRouterModels::at(&format!(
                "{url}/api/v1"
            ))),
        )
    }

    /// A data folder with a model list fetched just now.
    fn data_dir(name: &str, models: Value) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-openrouter-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let kept = json!({"fetchedAt": now, "models": models});
        std::fs::write(dir.join("llm-models.json"), kept.to_string()).unwrap();
        dir
    }

    #[test]
    fn offers_openrouters_language_models_to_workflows() {
        let mut plugin = with_language_models("http://127.0.0.1:9");
        let info = initialize(&mut plugin);
        assert_eq!(
            info["capabilities"],
            json!(["transcription", "llm", "settings"])
        );
        let provider = &tw_plugin_protocol::LlmProvider::list(&info)[0];
        assert_eq!(
            (provider.id.as_str(), provider.name.as_str()),
            ("OpenRouter", "OpenRouter")
        );
        assert!(!provider.ready && provider.temperature);
        assert_eq!(provider.default_model.as_deref(), Some("openai/gpt-4o"));
        assert_eq!(provider.timeout_seconds, Some(120));
        let names: Vec<&str> = provider.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "OpenAI: GPT-4o",
                "Anthropic: Claude Sonnet 4",
                "Google: Gemini 2.5 Flash",
                "Meta: Llama 3.3 70B"
            ]
        );
        // Transcription keeps its own model.
        assert_eq!(plugin.model().id, "openai/whisper-large-v3-turbo");
    }

    #[test]
    fn sends_the_effort_the_model_list_names() {
        let dir = data_dir(
            "efforts",
            json!([
                {"id": "openai/gpt-5.5", "name": "OpenAI: GPT-5.5",
                 "efforts": ["none", "low", "medium", "high"], "defaultEffort": "medium"},
                {"id": "z-ai/glm-5", "name": "Z.ai: GLM 5", "reasons": true,
                 "maxOutputTokens": 16_384}
            ]),
        );
        let (url, received) = fake_service(vec![
            ok(
                json!({"choices": [{"message": {"content": "Hallo Welt.", "reasoning": "…"},
                                   "finish_reason": "stop"}]}),
            ),
            ok(json!({"choices": [{"message": {"content": "Hallo."}, "finish_reason": "stop"}]})),
            ok(json!({"choices": [{"message": {"content": "Hi."}, "finish_reason": "stop"}]})),
            (
                "402 Payment Required",
                json!({"error": {"code": 402, "message": "Insufficient credits"}}).to_string(),
            ),
        ]);
        let mut plugin = with_language_models(&url);
        let process = |params: Value| (tw_plugin_protocol::LLM_PROCESS, params);
        let replies = cloud::testing::exchange(
            &mut plugin,
            &[
                (
                    "initialize",
                    json!({"protocolVersion": 1, "dataDir": dir.to_str().unwrap()}),
                ),
                (
                    tw_plugin_protocol::SETTINGS_UPDATE,
                    json!({"values": {"selectedLLMModel": "openai/gpt-5.5",
                                      "reasoningEfforts": {"openai/gpt-5.5": "low"},
                                      "llmTemperatureMode": "custom", "llmTemperatureValue": 0.5},
                           "secrets": {"api-key": "sk-or-test"}}),
                ),
                process(json!({"providerId": "OpenRouter", "effort": "high",
                               "temperature": {"mode": "custom", "value": 1.1},
                               "systemPrompt": "Translate into German.", "userText": "Hello world."})),
                process(json!({"providerId": "OpenRouter", "effort": "xhigh",
                               "systemPrompt": "Fix it.", "userText": "hallo"})),
                process(
                    json!({"providerId": "OpenRouter", "model": "z-ai/glm-5", "effort": "high",
                               "systemPrompt": "Fix it.", "userText": "hi"}),
                ),
                process(
                    json!({"providerId": "com.typewhisper.openrouter", "systemPrompt": "",
                               "userText": "again"}),
                ),
            ],
        );
        let provider = &tw_plugin_protocol::LlmProvider::list(&replies[0]["result"])[0];
        let efforts: Vec<&str> = provider
            .efforts_for(Some("openai/gpt-5.5"))
            .unwrap()
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(efforts, ["none", "low", "medium", "high"]);
        assert_eq!(provider.models[0].default_effort.as_deref(), Some("medium"));
        let provider = &tw_plugin_protocol::LlmProvider::list(&replies[1]["result"])[0];
        assert_eq!(provider.default_model.as_deref(), Some("openai/gpt-5.5"));
        assert_eq!(provider.models[0].default_effort.as_deref(), Some("low"));
        assert!(provider.efforts_for(Some("z-ai/glm-5")).unwrap().is_empty());

        assert_eq!(replies[2]["result"], json!({"text": "Hallo Welt."}));
        let request = received.recv().unwrap();
        assert!(request.head.starts_with("POST /api/v1/chat/completions "));
        assert_eq!(request.header("authorization"), Some("Bearer sk-or-test"));
        assert_eq!(
            sent(&request),
            json!({"model": "openai/gpt-5.5",
                   "messages": [{"role": "system", "content": "Translate into German."},
                                {"role": "user", "content": "Hello world."}],
                   "max_tokens": 4096 + 25_000, "temperature": 1.1,
                   "reasoning": {"effort": "high"}})
        );
        // An effort the model does not take gives way to the saved one.
        let request = sent(&received.recv().unwrap());
        assert_eq!(request["reasoning"], json!({"effort": "low"}));
        assert_eq!(request["temperature"], 0.5);
        // A model without efforts gets none, and room to reason as far as
        // the list lets it write.
        let request = sent(&received.recv().unwrap());
        assert!(request.get("reasoning").is_none());
        assert_eq!(request["max_tokens"], 16_384);
        let error = &replies[5]["error"];
        assert_eq!(error["data"]["kind"], "invalidRequest");
        assert_eq!(error["data"]["detail"], "Insufficient credits");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn keeps_the_effort_of_a_model_that_takes_every_effort() {
        use tw_cloud_llm::Service;
        // OpenRouter's list says `null`: the model takes every effort.
        let listed = json!({"data": [
            {"id": "some/thinker", "name": "Some: Thinker",
             "architecture": {"modality": "text->text"},
             "reasoning": {"supported_efforts": null, "default_effort": "medium"}}
        ]});
        let (url, received) = fake_service(vec![
            ok(listed),
            ok(json!({"choices": [{"message": {"content": "Eins."}, "finish_reason": "stop"}]})),
            ok(json!({"choices": [{"message": {"content": "Zwei."}, "finish_reason": "stop"}]})),
        ]);
        let fetched = language_models::OpenRouterModels::at(&format!("{url}/api/v1"))
            .fetch_models("sk-or-test")
            .unwrap()
            .unwrap();
        received.recv().unwrap();
        let kept: Vec<Value> = fetched
            .iter()
            .map(|m| {
                json!({"id": m.id, "name": m.name, "efforts": m.efforts,
                       "defaultEffort": m.default_effort})
            })
            .collect();
        let dir = data_dir("every-effort", json!(kept));
        let mut plugin = with_language_models(&url);
        let process = |params: Value| (tw_plugin_protocol::LLM_PROCESS, params);
        let replies = cloud::testing::exchange(
            &mut plugin,
            &[
                (
                    "initialize",
                    json!({"protocolVersion": 1, "dataDir": dir.to_str().unwrap()}),
                ),
                (
                    tw_plugin_protocol::SETTINGS_UPDATE,
                    json!({"values": {"selectedLLMModel": "some/thinker",
                                      "reasoningEfforts": {"some/thinker": "xhigh"}},
                           "secrets": {"api-key": "sk-or-test"}}),
                ),
                process(json!({"providerId": "OpenRouter", "model": "some/thinker",
                               "effort": "max", "systemPrompt": "Fix it.", "userText": "eins"})),
                process(
                    json!({"providerId": "OpenRouter", "systemPrompt": "Fix it.",
                           "userText": "zwei"}),
                ),
            ],
        );
        // The host keeps a workflow's effort the model lists.
        let provider = &tw_plugin_protocol::LlmProvider::list(&replies[1]["result"])[0];
        let efforts: Vec<&str> = provider
            .efforts_for(Some("some/thinker"))
            .unwrap()
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(
            efforts,
            ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(provider.models[0].default_effort.as_deref(), Some("xhigh"));
        // The plugin sends the workflow's effort, else the saved one.
        assert_eq!(replies[2]["result"], json!({"text": "Eins."}));
        let request = sent(&received.recv().unwrap());
        assert_eq!(request["reasoning"], json!({"effort": "max"}));
        assert_eq!(replies[3]["result"], json!({"text": "Zwei."}));
        let request = sent(&received.recv().unwrap());
        assert_eq!(request["reasoning"], json!({"effort": "xhigh"}));
        let _ = std::fs::remove_dir_all(dir);
    }
}
