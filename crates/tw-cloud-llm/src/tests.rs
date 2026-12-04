use std::sync::{Arc, Mutex};

use super::*;
use crate::testing::exchange;

/// A service that records the requests it would send.
#[derive(Clone, Default)]
struct Fake {
    sent: Arc<Mutex<Vec<String>>>,
    fetched: Arc<Mutex<u32>>,
    /// Like OpenAI: workflows set no temperature, the plugin's setting does,
    /// and the model and effort decide what goes out.
    own_temperature: bool,
    /// What the list names, instead of the usual one.
    listed: Option<Vec<FetchedModel>>,
}

const FAKE_MODELS: &[Model] = &[
    Model {
        id: "small",
        name: "Small",
    },
    Model {
        id: "thinker",
        name: "Thinker",
    },
];

impl Service for Fake {
    fn plugin_id(&self) -> &'static str {
        "com.example.fake"
    }
    fn provider_id(&self) -> &'static str {
        "Fake"
    }
    fn name(&self) -> &'static str {
        "Fake AI"
    }
    fn models(&self) -> &'static [Model] {
        FAKE_MODELS
    }
    fn default_model(&self) -> &'static str {
        "thinker"
    }
    fn successor(&self, model: &str) -> Option<&'static str> {
        (model == "retired").then_some("small")
    }
    fn efforts(&self, model: &str) -> Efforts {
        match model {
            "thinker" => Efforts {
                ids: &["none", "low", "high"],
                service_default: Some("low"),
            },
            _ => Efforts {
                ids: &[],
                service_default: None,
            },
        }
    }
    fn max_temperature(&self) -> f64 {
        1.0
    }
    fn takes_temperature(&self) -> bool {
        !self.own_temperature
    }
    fn temperature(&self, _model: &str, effort: Option<&str>, chosen: Option<f64>) -> Option<f64> {
        if !self.own_temperature {
            return chosen;
        }
        match chosen {
            Some(value) => (effort != Some("high")).then_some(value),
            None => Some(0.3),
        }
    }
    fn request_timeout(&self, _model: &str, effort: Option<&str>) -> Duration {
        Duration::from_secs(if effort == Some("high") { 120 } else { 60 })
    }
    fn timeout(&self) -> Duration {
        Duration::from_secs(120)
    }
    fn fetch_models(&self, api_key: &str) -> Option<Result<Vec<FetchedModel>, Error>> {
        assert_eq!(api_key, "secret");
        *self.fetched.lock().unwrap() += 1;
        if let Some(listed) = &self.listed {
            return Some(Ok(listed.clone()));
        }
        Some(Ok(vec![
            FetchedModel::new("new", "New"),
            FetchedModel::new("thinker", "Thinker 2"),
        ]))
    }
    fn send(&self, request: &Request<'_>) -> Result<String, Error> {
        self.sent.lock().unwrap().push(format!(
            "{} {:?} {:?} {}s {}",
            request.model,
            request.temperature,
            request.effort,
            request.timeout.as_secs(),
            request.user_text
        ));
        if request.user_text == "fail" {
            return Err(Error::from_status(
                401,
                r#"{"error":{"message":"bad key"}}"#,
            ));
        }
        Ok(format!("done: {}", request.user_text))
    }
}

fn configured(values: Value) -> LanguageModels<Fake> {
    let mut models = LanguageModels::new(Fake::default());
    let settings = json!({"values": values, "secrets": {"api-key": "secret"}});
    models.configure(&serde_json::from_value(settings).unwrap());
    models
}

fn process(models: &LanguageModels<Fake>, params: Value) -> Result<Value, Error> {
    let mut params = params;
    params["providerId"] = json!("Fake");
    params["systemPrompt"] = json!("Fix it.");
    if params.get("userText").is_none() {
        params["userText"] = json!("hello");
    }
    models.process(&params)
}

fn last_sent(models: &LanguageModels<Fake>) -> String {
    models
        .service()
        .sent
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap()
}

#[test]
fn lists_the_provider_with_the_efforts_of_each_model() {
    let mut models = LanguageModels::new(Fake::default());
    let provider = models.provider();
    assert_eq!(provider.id, "Fake");
    assert_eq!(provider.name, "Fake AI");
    assert!(!provider.ready && provider.temperature);
    assert_eq!(provider.timeout_seconds, Some(120));
    assert_eq!(provider.default_model.as_deref(), Some("thinker"));
    assert!(provider.efforts.is_empty());
    assert_eq!(
        provider.models[0],
        LlmModel {
            id: "small".into(),
            name: "Small".into(),
            efforts: Some(Vec::new()),
            default_effort: None,
        }
    );
    let thinker = &provider.models[1];
    let ids: Vec<&str> = thinker
        .efforts
        .iter()
        .flatten()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(ids, ["none", "low", "high"]);
    assert_eq!(thinker.efforts.as_ref().unwrap()[0].name, "Off");
    assert_eq!(thinker.default_effort.as_deref(), Some("low"));
    // What the app reads back.
    let listed = LlmProvider::list(&json!({"llmProviders": [provider]}));
    assert_eq!(listed[0].efforts_for(None).unwrap().len(), 3);
    assert!(listed[0].efforts_for(Some("small")).unwrap().is_empty());

    let settings = json!({"values": {"selectedLLMModel": "small",
                                     "reasoningEfforts": {"thinker": "high", "small": "high"}},
                          "secrets": {"api-key": "secret"}});
    models.configure(&serde_json::from_value(settings).unwrap());
    let provider = models.provider();
    assert!(provider.ready);
    assert_eq!(provider.default_model.as_deref(), Some("small"));
    assert_eq!(provider.models[1].default_effort.as_deref(), Some("high"));
    assert_eq!(provider.models[0].default_effort, None);
}

#[test]
fn sends_the_requested_model_effort_and_temperature() {
    let models = configured(json!({}));
    let answer = process(&models, json!({})).unwrap();
    assert_eq!(answer, json!({"text": "done: hello"}));
    // The default model, the service's temperature and effort.
    assert_eq!(last_sent(&models), "thinker None None 60s hello");
    process(
        &models,
        json!({"model": "thinker", "effort": "high", "temperature": {"mode": "custom", "value": 1.7}}),
    )
    .unwrap();
    assert_eq!(
        last_sent(&models),
        "thinker Some(1.0) Some(\"high\") 120s hello"
    );
    // An effort the model does not take stays out.
    process(&models, json!({"model": "small", "effort": "high"})).unwrap();
    assert_eq!(last_sent(&models), "small None None 60s hello");
    // A retired model goes to its successor.
    process(&models, json!({"model": "retired"})).unwrap();
    assert_eq!(last_sent(&models), "small None None 60s hello");
    // A model the plugin does not list is sent as it is.
    process(&models, json!({"model": "preview-x"})).unwrap();
    assert_eq!(last_sent(&models), "preview-x None None 60s hello");
}

#[test]
fn falls_back_on_the_plugin_settings() {
    let models = configured(json!({
        "selectedLLMModel": "retired",
        "llmTemperatureMode": "custom", "llmTemperatureValue": 0.4,
        "reasoningEfforts": {"thinker": "none"}
    }));
    process(&models, json!({})).unwrap();
    // The saved model's successor is offered.
    assert_eq!(last_sent(&models), "small Some(0.4) None 60s hello");
    process(&models, json!({"model": "thinker"})).unwrap();
    assert_eq!(
        last_sent(&models),
        "thinker Some(0.4) Some(\"none\") 60s hello"
    );
    // The workflow's choices win; its provider default sends none.
    process(
        &models,
        json!({"model": "thinker", "effort": "low", "temperature": {"mode": "providerDefault"}}),
    )
    .unwrap();
    assert_eq!(last_sent(&models), "thinker None Some(\"low\") 60s hello");
    // A saved model the list no longer offers counts no more.
    let gone = configured(json!({"selectedLLMModel": "gone"}));
    assert_eq!(gone.provider().default_model.as_deref(), Some("thinker"));
}

#[test]
fn lets_the_service_decide_the_temperature_it_sends() {
    let configure = |values: Value| {
        let mut models = LanguageModels::new(Fake {
            own_temperature: true,
            ..Fake::default()
        });
        let settings = json!({"values": values, "secrets": {"api-key": "secret"}});
        models.configure(&serde_json::from_value(settings).unwrap());
        models
    };
    let models = configure(json!({}));
    assert!(!models.provider().temperature);
    // The workflow's temperature counts not; the service's choice does.
    let custom = json!({"model": "thinker", "temperature": {"mode": "custom", "value": 0.9}});
    process(&models, custom.clone()).unwrap();
    assert_eq!(last_sent(&models), "thinker Some(0.3) None 60s hello");
    // The plugin's setting goes to the service, which drops it for a high effort.
    let models = configure(json!({"llmTemperatureMode": "custom", "llmTemperatureValue": 1.5}));
    process(&models, custom).unwrap();
    assert_eq!(last_sent(&models), "thinker Some(1.0) None 60s hello");
    process(&models, json!({"model": "thinker", "effort": "high"})).unwrap();
    assert_eq!(last_sent(&models), "thinker None Some(\"high\") 120s hello");
}

#[test]
fn offers_the_efforts_a_fetched_list_names() {
    let dir = std::env::temp_dir().join(format!("tw-cloud-llm-listed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let listed = vec![
        FetchedModel {
            efforts: vec!["minimal".into(), "low".into(), "high".into()],
            default_effort: Some("low".into()),
            ..FetchedModel::new("router/reasoner", "Reasoner")
        },
        FetchedModel {
            // A default the model does not list counts as none.
            efforts: vec!["high".into()],
            default_effort: Some("max".into()),
            ..FetchedModel::new("router/odd", "Odd")
        },
        FetchedModel::new("router/plain", "Plain"),
        // The plugin's own efforts win over the list's.
        FetchedModel {
            efforts: vec!["max".into()],
            ..FetchedModel::new("thinker", "Thinker")
        },
    ];
    let mut models = LanguageModels::new(Fake {
        listed: Some(listed),
        ..Fake::default()
    });
    models.initialize(&json!({"dataDir": dir}));
    let settings = json!({"values": {"reasoningEfforts": {"router/odd": "high", "router/plain": "high"}},
                          "secrets": {"api-key": "secret"}});
    models.configure(&serde_json::from_value(settings).unwrap());
    models.refresh_models();
    models.models.wait();
    let provider = models.provider();
    let efforts = |i: usize| -> Vec<String> {
        provider.models[i]
            .efforts
            .iter()
            .flatten()
            .map(|e| e.id.clone())
            .collect()
    };
    assert_eq!(efforts(0), ["minimal", "low", "high"]);
    assert_eq!(provider.models[0].default_effort.as_deref(), Some("low"));
    assert_eq!(efforts(1), ["high"]);
    assert_eq!(provider.models[1].default_effort.as_deref(), Some("high"));
    assert!(efforts(2).is_empty());
    assert_eq!(provider.models[2].default_effort, None);
    assert_eq!(efforts(3), ["none", "low", "high"]);

    // A listed effort goes out; one the model does not list stays out, and
    // without one the request leaves the model's default to the service.
    process(
        &models,
        json!({"model": "router/reasoner", "effort": "minimal"}),
    )
    .unwrap();
    assert_eq!(
        last_sent(&models),
        "router/reasoner None Some(\"minimal\") 60s hello"
    );
    process(
        &models,
        json!({"model": "router/reasoner", "effort": "max"}),
    )
    .unwrap();
    assert_eq!(last_sent(&models), "router/reasoner None None 60s hello");
    process(&models, json!({"model": "router/odd"})).unwrap();
    assert_eq!(
        last_sent(&models),
        "router/odd None Some(\"high\") 120s hello"
    );
    process(&models, json!({"model": "router/plain", "effort": "high"})).unwrap();
    assert_eq!(last_sent(&models), "router/plain None None 60s hello");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn reports_a_missing_key_and_service_errors_by_kind() {
    let models = LanguageModels::new(Fake::default());
    let error = process(&models, json!({})).unwrap_err();
    assert_eq!(error.kind, error_kind::NOT_CONFIGURED);
    let models = configured(json!({}));
    let error = process(&models, json!({"userText": "fail"})).unwrap_err();
    assert_eq!(error.kind, error_kind::AUTHENTICATION);
    assert_eq!(error.to_rpc()["data"]["detail"], "bad key");
    let error = models.process(&json!({"userText": 3})).unwrap_err();
    assert_eq!(error.kind, error_kind::INVALID_REQUEST);
}

#[test]
fn keeps_a_fetched_model_list_in_the_data_folder() {
    let dir = std::env::temp_dir().join(format!("tw-cloud-llm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let init = json!({"dataDir": dir});
    let mut models = configured(json!({}));
    models.initialize(&init);
    assert_eq!(models.provider().models.len(), 2);
    models.refresh_models();
    models.models.wait();
    assert_eq!(*models.service().fetched.lock().unwrap(), 1);
    let provider = models.provider();
    let ids: Vec<&str> = provider.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["new", "thinker"]);
    assert_eq!(provider.models[1].name, "Thinker 2");
    // The default stays the plugin's while the list offers it.
    assert_eq!(provider.default_model.as_deref(), Some("thinker"));
    // A fresh list is not fetched again, and a new process reads it from disk.
    models.refresh_models();
    models.models.wait();
    assert_eq!(*models.service().fetched.lock().unwrap(), 1);
    let mut again = LanguageModels::new(Fake::default());
    again.initialize(&init);
    assert_eq!(again.provider().models[0].id, "new");
    // Without a key, nothing is fetched.
    again.refresh_models();
    again.models.wait();
    assert_eq!(*again.service().fetched.lock().unwrap(), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn offers_the_successor_of_a_retired_model_in_a_fetched_list() {
    let dir = std::env::temp_dir().join(format!("tw-cloud-llm-retired-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Fetched before the service retired a model, and listing its successor
    // after it.
    let kept = json!({"fetchedAt": 1, "models": [
        {"id": "new", "name": "New"}, {"id": "retired", "name": "Retired"},
        {"id": "small", "name": "Small 2"}, {"id": "other", "name": "Other"}
    ]});
    std::fs::write(dir.join("llm-models.json"), kept.to_string()).unwrap();
    let mut models = LanguageModels::new(Fake::default());
    models.initialize(&json!({"dataDir": dir}));
    let listed: Vec<(String, String)> = models
        .provider()
        .models
        .into_iter()
        .map(|m| (m.id, m.name))
        .collect();
    let pair = |id: &str, name: &str| (id.to_owned(), name.to_owned());
    assert_eq!(
        listed,
        [
            pair("new", "New"),
            pair("small", "Small"),
            pair("other", "Other")
        ]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn keeps_the_api_key_out_of_debug_output() {
    let values = Values::new();
    let request = Request {
        api_key: "sk-ant-secret",
        model: "thinker",
        system_prompt: "Fix it.",
        user_text: "hello",
        temperature: None,
        effort: Some("low"),
        timeout: Duration::from_secs(60),
        settings: &values,
        listed: None,
    };
    let printed = format!("{request:?}");
    assert!(!printed.contains("sk-ant-secret"), "{printed}");
    assert!(printed.contains("thinker"), "{printed}");
}

#[test]
fn answers_the_host_through_its_own_loop() {
    let replies = exchange(
        Fake::default(),
        &[
            ("initialize", json!({"protocolVersion": PROTOCOL_VERSION})),
            (
                SETTINGS_UPDATE,
                json!({"values": {}, "secrets": {"api-key": "secret"}}),
            ),
            (
                LLM_PROCESS,
                json!({"providerId": "Fake", "systemPrompt": "", "userText": "hi"}),
            ),
            (
                LLM_PROCESS,
                json!({"providerId": "Fake", "systemPrompt": "", "userText": "fail"}),
            ),
            ("transcription.begin", json!({})),
            ("shutdown", json!({})),
            ("never", json!({})),
        ],
    );
    assert_eq!(replies.len(), 6);
    let info = &replies[0]["result"];
    assert_eq!(info["pluginId"], "com.example.fake");
    assert_eq!(info["capabilities"], json!(["llm", "settings"]));
    assert!(!LlmProvider::list(info)[0].ready);
    let configured = &replies[1]["result"];
    assert_eq!(configured["configured"], true);
    assert!(LlmProvider::list(configured)[0].ready);
    assert_eq!(replies[2]["result"]["text"], "done: hi");
    assert_eq!(replies[3]["error"]["code"], REQUEST_FAILED);
    assert_eq!(replies[3]["error"]["data"]["kind"], "authentication");
    assert_eq!(replies[4]["error"]["code"], -32601);
    assert_eq!(replies[5]["result"], json!({}));
    let unsupported = exchange(
        Fake::default(),
        &[("initialize", json!({"protocolVersion": 99}))],
    );
    assert_eq!(unsupported[0]["error"]["code"], -32000);
}

#[test]
fn budgets_output_tokens_as_windows_does() {
    assert_eq!(output_token_budget("short", "text"), MIN_OUTPUT_TOKENS);
    let long = "x".repeat(4 * 3000);
    assert_eq!(output_token_budget("", &long), 5120);
    let huge = "x".repeat(4 * 100_000);
    assert_eq!(output_token_budget("", &huge), MAX_OUTPUT_TOKENS);
}
