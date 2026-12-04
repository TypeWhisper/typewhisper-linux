use super::*;
use tw_cloud_llm::testing::{exchange, fake_service};
use tw_plugin_protocol::{LLM_PROCESS, LlmProvider, PROTOCOL_VERSION, SETTINGS_UPDATE};

fn request<'a>(model: &'a str, settings: &'a Values) -> Request<'a> {
    Request {
        api_key: "sk-ant",
        model,
        system_prompt: "Fix the text.",
        user_text: "hello",
        temperature: None,
        effort: None,
        timeout: Duration::from_secs(60),
        settings,
        listed: None,
    }
}

const OK: &str = r#"{"content":[{"type":"thinking","thinking":"…"},{"type":"text","text":" Hello. "}],"stop_reason":"end_turn"}"#;

#[test]
fn builds_the_body_as_the_macos_plugin_does() {
    let none = Values::new();
    let plain = body(&request("claude-opus-4-8", &none));
    assert_eq!(
        plain,
        json!({
            "model": "claude-opus-4-8", "max_tokens": 16000,
            "system": [{"type": "text", "text": "Fix the text.", "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": "hello"}]
        })
    );
    // An effort brings adaptive thinking, which leaves out the temperature.
    let thinking = body(&Request {
        effort: Some("high"),
        temperature: Some(0.5),
        ..request("claude-sonnet-4-6", &none)
    });
    assert_eq!(thinking["output_config"], json!({"effort": "high"}));
    assert_eq!(thinking["thinking"], json!({"type": "adaptive"}));
    assert!(thinking.get("temperature").is_none());
    // Without an effort, a model that takes a temperature gets it.
    let warm = body(&Request {
        temperature: Some(0.5),
        ..request("claude-sonnet-4-6", &none)
    });
    assert_eq!(warm["temperature"], 0.5);
    assert!(warm.get("thinking").is_none() && warm.get("output_config").is_none());
    // Newer models refuse it.
    let refused = body(&Request {
        temperature: Some(0.5),
        ..request("claude-opus-4-8", &none)
    });
    assert!(refused.get("temperature").is_none());
    // Opus 4.5 takes an effort without adaptive thinking.
    let opus45 = body(&Request {
        effort: Some("low"),
        ..request("claude-opus-4-5-20251101", &none)
    });
    assert_eq!(opus45["output_config"]["effort"], "low");
    assert!(opus45.get("thinking").is_none());
    assert_eq!(
        body(&request("claude-3-5-haiku-latest", &none))["max_tokens"],
        4096
    );
}

#[test]
fn follows_the_prompt_cache_and_fallback_settings() {
    let off: Values =
        serde_json::from_value(json!({"promptCacheTTL": "off", "refusalFallback": false})).unwrap();
    let plain = body(&request("claude-opus-5", &off));
    assert_eq!(plain["system"], "Fix the text.");
    assert!(plain.get("fallbacks").is_none());
    let hour: Values = serde_json::from_value(json!({"promptCacheTTL": "1h"})).unwrap();
    let cached = body(&request("claude-opus-5", &hour));
    assert_eq!(
        cached["system"][0]["cache_control"],
        json!({"type": "ephemeral", "ttl": "1h"})
    );
    assert_eq!(cached["fallbacks"], "default");
    // Only some models have a fallback; an empty system prompt is not cached.
    let haiku = body(&Request {
        system_prompt: " ",
        ..request("claude-haiku-4-5", &hour)
    });
    assert!(haiku.get("fallbacks").is_none());
    assert_eq!(haiku["system"], " ");
}

#[test]
fn knows_each_models_efforts_and_time() {
    let claude = Claude::default();
    assert_eq!(
        claude.efforts("claude-opus-5-5").service_default,
        Some("medium")
    );
    assert_eq!(claude.efforts("claude-opus-4-8").ids, LADDER);
    assert_eq!(
        claude.efforts("claude-sonnet-4-6").ids,
        ["low", "medium", "high", "max"]
    );
    assert!(claude.efforts("claude-haiku-4-5").ids.is_empty());
    assert_eq!(
        claude.request_timeout("claude-haiku-4-5", None).as_secs(),
        60
    );
    // The model's default effort decides without one.
    assert_eq!(
        claude.request_timeout("claude-opus-4-8", None).as_secs(),
        120
    );
    assert_eq!(
        claude
            .request_timeout("claude-opus-4-8", Some("max"))
            .as_secs(),
        300
    );
    assert_eq!(
        claude
            .request_timeout("claude-opus-4-8", Some("low"))
            .as_secs(),
        60
    );
    assert_eq!(claude.timeout().as_secs(), 300);
}

#[test]
fn refuses_declined_cut_off_and_empty_replies() {
    assert_eq!(reply_text(OK, "m").unwrap(), "Hello.");
    let declined = r#"{"content":[{"type":"text","text":"Partial"}],"stop_reason":"refusal",
        "stop_details":{"category":"cyber","explanation":"The request was declined."}}"#;
    let error = reply_text(declined, "m").unwrap_err();
    assert_eq!(error.kind, error_kind::INVALID_REQUEST);
    assert_eq!(error.detail.as_deref(), Some("The request was declined."));
    let cut = r#"{"content":[{"type":"text","text":"Hel"}],"stop_reason":"max_tokens"}"#;
    assert_eq!(
        reply_text(cut, "m").unwrap_err().kind,
        error_kind::OUTPUT_TRUNCATED
    );
    let long = r#"{"content":[],"stop_reason":"model_context_window_exceeded"}"#;
    assert_eq!(
        reply_text(long, "claude-x").unwrap_err().detail.as_deref(),
        Some("The text is too long for claude-x's context window.")
    );
    let empty = r#"{"content":[{"type":"thinking","thinking":"…"}],"stop_reason":"end_turn"}"#;
    assert_eq!(
        reply_text(empty, "m").unwrap_err().kind,
        error_kind::EMPTY_RESPONSE
    );
    assert_eq!(
        reply_text("<html>", "m").unwrap_err().kind,
        error_kind::SERVER
    );
}

#[test]
fn sends_a_workflows_text_to_the_messages_api() {
    let (url, received) = fake_service(vec![
        ("200 OK", OK.into()),
        (
            "401 Unauthorized",
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#.into(),
        ),
    ]);
    let replies = exchange(
        Claude::at(&format!("{url}/v1")),
        &[
            ("initialize", json!({"protocolVersion": PROTOCOL_VERSION})),
            (
                SETTINGS_UPDATE,
                json!({"values": {"reasoningEffort": "low"}, "secrets": {"api-key": "sk-ant-test"}}),
            ),
            (
                LLM_PROCESS,
                json!({"providerId": "Claude", "model": "claude-opus-5", "systemPrompt": "Be brief.",
                       "userText": "Hello there.", "temperature": {"mode": "custom", "value": 0.4}}),
            ),
            (
                LLM_PROCESS,
                json!({"providerId": "Claude", "systemPrompt": "", "userText": "again"}),
            ),
        ],
    );
    let provider = &LlmProvider::list(&replies[0]["result"])[0];
    assert_eq!(
        (provider.id.as_str(), provider.name.as_str()),
        ("Claude", "Claude")
    );
    assert_eq!(provider.default_model.as_deref(), Some("claude-opus-4-8"));
    assert_eq!(provider.timeout_seconds, Some(300));
    assert_eq!(replies[0]["result"]["pluginId"], PLUGIN_ID);
    assert!(LlmProvider::list(&replies[1]["result"])[0].ready);
    assert_eq!(replies[2]["result"]["text"], "Hello.");
    let sent = received.recv().unwrap();
    assert!(sent.head.starts_with("POST /v1/messages HTTP/1.1\r\n"));
    assert_eq!(sent.header("x-api-key"), Some("sk-ant-test"));
    assert_eq!(sent.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        sent.header("anthropic-beta"),
        Some("server-side-fallback-2026-07-01")
    );
    let json = sent.json();
    // The saved effort, with adaptive thinking and so without temperature.
    assert_eq!(json["output_config"]["effort"], "low");
    assert_eq!(json["thinking"]["type"], "adaptive");
    assert!(json.get("temperature").is_none());
    assert_eq!(json["fallbacks"], "default");
    let error = &replies[3]["error"];
    assert_eq!(error["data"]["kind"], "authentication");
    assert_eq!(error["data"]["detail"], "invalid x-api-key");
    let sent = received.recv().unwrap();
    assert!(sent.header("anthropic-beta").is_none());
    assert_eq!(sent.json()["model"], "claude-opus-4-8");
}

#[test]
fn lists_anthropics_models_newest_first() {
    let first = json!({"data": [
        {"type": "model", "id": "claude-sonnet-4-6", "display_name": "Claude Sonnet 4.6", "created_at": "2026-02-17T00:00:00Z"},
        {"type": "model", "id": "claude-opus-5", "display_name": "Claude Opus 5", "created_at": "2026-09-01T00:00:00Z"}
    ], "has_more": true, "last_id": "claude-opus-5"});
    let second = json!({"data": [
        {"type": "model", "id": "claude-haiku-4-5", "display_name": "Claude Haiku 4.5", "created_at": "2025-10-01T00:00:00Z"}
    ], "has_more": false, "last_id": "claude-haiku-4-5"});
    let (url, received) = fake_service(vec![
        ("200 OK", first.to_string()),
        ("200 OK", second.to_string()),
    ]);
    let models = Claude::at(&format!("{url}/v1"))
        .fetch_models("sk-ant-test")
        .unwrap()
        .unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        ["claude-opus-5", "claude-sonnet-4-6", "claude-haiku-4-5"]
    );
    assert_eq!(models[0].name, "Claude Opus 5");
    let page = received.recv().unwrap();
    assert!(
        page.head
            .starts_with("GET /v1/models?limit=1000 HTTP/1.1\r\n")
    );
    assert_eq!(page.header("x-api-key"), Some("sk-ant-test"));
    let page = received.recv().unwrap();
    assert!(
        page.head
            .starts_with("GET /v1/models?limit=1000&after_id=claude-opus-5 HTTP/1.1\r\n")
    );
}

/// Anthropic's answer to a key that the Claude Console made for a whole
/// organization, checked live.
const NO_WORKSPACE: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"This API key is not scoped to a workspace, so this request must include the anthropic-workspace-id header with the ID of the workspace to use. Add the header, or use an API key that is scoped to a workspace…"}}"#;

#[test]
fn explains_a_key_without_a_workspace() {
    let other = r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: Field required"}}"#;
    let (url, _received) = fake_service(vec![
        ("400 Bad Request", NO_WORKSPACE.into()),
        ("400 Bad Request", other.into()),
        ("400 Bad Request", NO_WORKSPACE.into()),
    ]);
    let replies = exchange(
        Claude::at(&format!("{url}/v1")),
        &[
            ("initialize", json!({"protocolVersion": PROTOCOL_VERSION})),
            (
                SETTINGS_UPDATE,
                json!({"values": {}, "secrets": {"api-key": "sk-ant-org"}}),
            ),
            (
                LLM_PROCESS,
                json!({"providerId": "Claude", "systemPrompt": "", "userText": "one"}),
            ),
            (
                LLM_PROCESS,
                json!({"providerId": "Claude", "systemPrompt": "", "userText": "two"}),
            ),
        ],
    );
    let error = &replies[2]["error"];
    assert_eq!(error["data"]["kind"], "keyWithoutWorkspace");
    assert_eq!(
        error["message"],
        "This API key isn't assigned to a workspace. In the Claude Console, create a key in a \
         workspace such as Default."
    );
    assert!(
        error["data"]["detail"]
            .as_str()
            .unwrap()
            .starts_with("This API key is not scoped to a workspace")
    );
    // Another refused request stays one.
    let error = &replies[3]["error"];
    assert_eq!(error["data"]["kind"], "invalidRequest");
    assert_eq!(
        error["message"],
        "API error 400: max_tokens: Field required"
    );
    // The model list says the same.
    let listed = Claude::at(&format!("{url}/v1"))
        .fetch_models("sk-ant-org")
        .unwrap()
        .unwrap_err();
    assert_eq!(listed.kind, error_kind::KEY_WITHOUT_WORKSPACE);
}

#[test]
fn knows_a_key_without_a_workspace_only_by_anthropics_answer() {
    assert!(names_no_workspace(NO_WORKSPACE));
    let header_only = json!({"type": "error", "error": {"type": "invalid_request_error",
        "message": "Missing ANTHROPIC-WORKSPACE-ID header."}});
    assert!(names_no_workspace(&header_only.to_string()));
    // Another type, or the words outside the error's message, do not count.
    let wrong_type = NO_WORKSPACE.replace("invalid_request_error", "permission_error");
    assert!(!names_no_workspace(&wrong_type));
    assert!(!names_no_workspace("not scoped to a workspace"));
    let answer = |status, body: &str| Answer {
        status,
        body: body.to_owned(),
    };
    // Only a 400 answer.
    assert_eq!(
        checked(answer(403, NO_WORKSPACE)).unwrap_err().kind,
        error_kind::PERMISSION
    );
    assert_eq!(checked(answer(200, "{}")).unwrap(), "{}");
}
