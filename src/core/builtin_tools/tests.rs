use super::*;
use crate::api::Tool;
use crate::core::config::data::CustomProvider;
use crate::core::image::extract_mcp_images_from_payload;
use crate::core::image_generation::ImageGenerationProtocol;
use crate::core::tool_call::ToolCallRequest;
use crate::utils::test_utils::{
    mock_http_ok, mock_json_http, reply_to_mock_http_get, test_png_attachment, TestEnvVarGuard,
};
use serde_json::json;
use std::time::Duration;
use tempfile::TempDir;

fn definitions_for_single(name: &str, config: &Config) -> Tool {
    let spec = find_spec_by_model_name(name).expect("spec");
    let mut config = config.clone();
    config.builtin_tools.enabled = vec![spec.id.to_string()];
    definitions(&config, None)
        .into_iter()
        .next()
        .expect("definition")
}

fn tool_request(name: &str, args: Value) -> ToolCallRequest {
    ToolCallRequest {
        server_id: BUILTIN_TOOLS_SERVER_ID.to_string(),
        tool_name: name.to_string(),
        arguments: args.as_object().cloned(),
        raw_arguments: args.to_string(),
        tool_call_id: Some("call-1".to_string()),
    }
}

pub(super) fn test_context(config: Config) -> BuiltinToolContext {
    BuiltinToolContext {
        config,
        client: reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("client"),
        provider_name: "test-provider".to_string(),
        model: "test-model".to_string(),
        model_kind: crate::api::ModelKind::Chat,
        active_provider: crate::core::providers::ProviderSession {
            api_key: "test-key".to_string(),
            base_url: "https://example.invalid/v1".to_string(),
            provider_id: "test-provider".to_string(),
            provider_display_name: "Test Provider".to_string(),
            protocol: crate::core::providers::ProviderProtocol::default(),
        },
        input_images: Vec::new(),
        style_references: Vec::new(),
        images_in_context: 0,
        usage_log: Default::default(),
    }
}

async fn run_tool(context: &BuiltinToolContext, request: &ToolCallRequest) -> String {
    execute_tool(context, request).await.into_parts().payload
}

#[test]
fn specs_cover_toolbox_and_defaults_are_off() {
    let specs = tool_specs();
    assert_eq!(specs.len(), 11);
    for spec in specs {
        assert!(spec.name.starts_with("builtin_"));
        assert!(find_spec_by_model_name(spec.name).is_some());
        assert!(find_spec_by_id(spec.id).is_some());
    }
    let config = Config::default();
    assert!(definitions(&config, None).is_empty());
    assert!(!config.builtin_tools.cross_provider_access);
    assert!(!config.builtin_tools.allow_interactive_commands);

    let execute = find_spec_by_model_name(EXECUTE_COMMAND_TOOL).expect("execute spec");
    assert!(execute
        .warning
        .expect("execute command warning")
        .contains("DANGEROUS"));
    assert!(execute.inspect_text(&config).starts_with("⚠ DANGEROUS:"));
    assert!(tool_specs()
        .iter()
        .filter(|spec| !matches!(spec.id, "execute_command" | "manage_mcp"))
        .all(|spec| spec.warning.is_none()));
}

#[test]
fn definitions_include_only_enabled_tools_in_canonical_order() {
    let mut config = Config::default();
    config.builtin_tools.enabled = vec![
        "memory_read".to_string(),
        "read_file".to_string(),
        "unknown".to_string(),
        "read_file".to_string(),
    ];
    let definitions: Vec<Tool> = definitions(&config, None);
    let names: Vec<&str> = definitions
        .iter()
        .map(|definition| definition.name.as_str())
        .collect();
    assert_eq!(names, vec![READ_FILE_TOOL, MEMORY_READ_TOOL]);
    assert!(definitions[0]
        .description
        .as_deref()
        .expect("description")
        .starts_with("[Built-in]"));
    let execute_definition = definitions_for_single(EXECUTE_COMMAND_TOOL, &Config::default());
    assert!(execute_definition
        .description
        .as_deref()
        .expect("execute description")
        .contains("DANGEROUS"));

    let canonical = canonical_enabled_ids(&[
        "Memory_Read".to_string(),
        "memory_list".to_string(),
        "read_file".to_string(),
        "unknown".to_string(),
    ]);
    assert_eq!(canonical, vec!["read_file", "memory_read"]);
    assert!(find_spec_by_model_name("builtin_memory_list").is_none());
    let mut legacy_config = Config::default();
    legacy_config.builtin_tools.enabled = vec!["memory_list".to_string()];
    assert!(super::definitions(&legacy_config, None).is_empty());
}

#[test]
fn schemas_adapt_to_permission_scopes() {
    let default = Config::default();
    let models = find_spec_by_model_name(MODELS_TOOL).expect("models spec");
    let restricted = parameters_for_config(models, &default);
    assert!(restricted["properties"].get("provider").is_none());
    assert!(restricted["properties"].get("resource").is_none());
    assert!(restricted["properties"].get("limit").is_some());

    let mut cross = Config::default();
    cross.builtin_tools.cross_provider_access = true;
    let expanded = parameters_for_config(models, &cross);
    assert!(expanded["properties"].get("provider").is_some());
    assert!(expanded["properties"].get("resource").is_some());

    let run = find_spec_by_model_name(RUN_PROMPT_TOOL).expect("run prompt spec");
    let run_restricted = parameters_for_config(run, &default);
    assert!(run_restricted["properties"].get("provider").is_none());
    assert_eq!(run_restricted["required"], json!(["model", "prompt"]));
    let run_cross = parameters_for_config(run, &cross);
    assert!(run_cross["properties"].get("provider").is_some());

    let execute = find_spec_by_model_name(EXECUTE_COMMAND_TOOL).expect("execute spec");
    assert!(parameters_for_config(execute, &default)["properties"]
        .get("interactive")
        .is_none());
    let mut interactive = Config::default();
    interactive.builtin_tools.allow_interactive_commands = true;
    assert!(parameters_for_config(execute, &interactive)["properties"]
        .get("interactive")
        .is_some());

    let models_definition = definitions_for_single(MODELS_TOOL, &cross);
    assert!(models_definition.description.unwrap().contains("resource"));
    let interactive_definition = definitions_for_single(EXECUTE_COMMAND_TOOL, &interactive);
    assert!(interactive_definition
        .description
        .unwrap()
        .contains("interactive=true"));
}

#[test]
fn validation_rejects_unknown_arguments_and_respects_permission_scopes() {
    let default = Config::default();
    let read = find_spec_by_model_name(READ_FILE_TOOL).expect("read spec");
    assert!(validate_arguments(read, &json!({"path": "a.txt"}), &default).is_ok());
    assert!(validate_arguments(read, &json!({"path": "a.txt", "end_line": 2}), &default).is_ok());
    assert!(validate_arguments(
        read,
        &json!({"path": "a.txt", "end_line": 2, "tail": 2}),
        &default
    )
    .is_err());
    assert!(
        validate_arguments(read, &json!({"path": "a.txt", "unknown": true}), &default).is_err()
    );

    let memory_write = find_spec_by_model_name(MEMORY_WRITE_TOOL).expect("memory write spec");
    assert!(validate_arguments(memory_write, &json!({"key": "a"}), &default).is_err());
    let memory_read = find_spec_by_model_name(MEMORY_READ_TOOL).expect("memory read spec");
    assert!(validate_arguments(memory_read, &json!({}), &default).is_ok());
    assert!(validate_arguments(memory_read, &json!({"key": "a"}), &default).is_ok());
    assert!(validate_arguments(memory_read, &json!({"key": ""}), &default).is_err());

    let models = find_spec_by_model_name(MODELS_TOOL).expect("models spec");
    assert!(validate_arguments(models, &json!({}), &default).is_ok());
    assert!(validate_arguments(models, &json!({"limit": 5, "offset": 10}), &default).is_ok());
    assert!(validate_arguments(models, &json!({"provider": "openai"}), &default).is_err());
    assert!(validate_arguments(models, &json!({"resource": "providers"}), &default).is_err());
    assert!(validate_arguments(models, &json!({"limit": 0}), &default).is_err());
    assert!(validate_arguments(models, &json!({"limit": 201}), &default).is_err());
    assert!(validate_arguments(models, &json!({"offset": -1}), &default).is_err());

    let mut cross = Config::default();
    cross.builtin_tools.cross_provider_access = true;
    assert!(validate_arguments(
        models,
        &json!({"resource": "providers", "limit": 5}),
        &cross
    )
    .is_ok());
    assert!(validate_arguments(
        models,
        &json!({"resource": "providers", "provider": "openai"}),
        &cross
    )
    .is_err());
    assert!(validate_arguments(
        models,
        &json!({"resource": "models", "provider": "openai"}),
        &cross
    )
    .is_ok());
    assert!(validate_arguments(models, &json!({"provider": "openai"}), &cross).is_ok());
    assert!(validate_arguments(models, &json!({"resource": "unknown"}), &cross).is_err());

    let run_prompt = find_spec_by_model_name(RUN_PROMPT_TOOL).expect("run prompt spec");
    assert!(
        validate_arguments(run_prompt, &json!({"model": "m", "prompt": "hi"}), &default).is_ok()
    );
    assert!(validate_arguments(
        run_prompt,
        &json!({"provider": "x", "model": "m", "prompt": "hi"}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        run_prompt,
        &json!({"provider": "x", "model": "m", "prompt": "hi"}),
        &cross
    )
    .is_ok());

    let execute = find_spec_by_model_name(EXECUTE_COMMAND_TOOL).expect("execute spec");
    assert!(validate_arguments(execute, &json!({"command": "id"}), &default).is_ok());
    assert!(validate_arguments(
        execute,
        &json!({"command": "sudo apt update", "interactive": true}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        execute,
        &json!({"command": "id", "interactive": "yes"}),
        &default
    )
    .is_err());

    let mut interactive = Config::default();
    interactive.builtin_tools.allow_interactive_commands = true;
    assert!(validate_arguments(
        execute,
        &json!({"command": "sudo apt update", "interactive": true}),
        &interactive
    )
    .is_ok());
    assert!(validate_arguments(
        execute,
        &json!({"command": "id", "interactive": "yes"}),
        &interactive
    )
    .is_err());

    let write_text = find_spec_by_model_name(WRITE_TEXT_TOOL).expect("write text spec");
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "write", "content": "hello"}),
        &default
    )
    .is_ok());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "write"}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "write", "content": "hello", "old_text": "x"}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "append", "content": "more", "overwrite": true}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "append", "content": "more"}),
        &default
    )
    .is_ok());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "replace", "old_text": "a"}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "replace", "old_text": "a", "new_text": "b"}),
        &default
    )
    .is_ok());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "replace", "old_text": "a", "new_text": "b", "content": "c"}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        write_text,
        &json!({"path": "new.txt", "mode": "invalid", "content": "x"}),
        &default
    )
    .is_err());

    let search = find_spec_by_model_name(WEB_SEARCH_TOOL).expect("web search spec");
    assert!(validate_arguments(search, &json!({"query": "rust release notes"}), &default).is_ok());
    assert!(validate_arguments(
        search,
        &json!({"query": "rust release notes", "service": "brave", "num_results": 3}),
        &default
    )
    .is_ok());
    assert!(validate_arguments(
        search,
        &json!({"query": "x", "service": "unknown"}),
        &default
    )
    .is_err());
    assert!(validate_arguments(
        search,
        &json!({"query": "rust release notes", "num_results": 10, "objective": "find latest"}),
        &default
    )
    .is_ok());
    assert!(validate_arguments(search, &json!({}), &default).is_err());
    assert!(validate_arguments(search, &json!({"query": ""}), &default).is_err());
    assert!(
        validate_arguments(search, &json!({"query": "x", "num_results": 0}), &default).is_err()
    );
    assert!(
        validate_arguments(search, &json!({"query": "x", "num_results": 21}), &default).is_err()
    );
}

#[tokio::test]
async fn fetch_url_returns_text_and_reports_errors_as_tool_payloads() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("addr");
    let body = "<html><body><h1>Hello</h1><p>World &amp; more</p></body></html>";
    let reply = mock_http_ok("text/html", body);
    let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });

    let mut config = Config::default();
    let request = tool_request(FETCH_URL_TOOL, json!({"url": format!("http://{address}/")}));
    let refused = run_tool(&test_context(config.clone()), &request).await;
    assert!(refused.contains("Allow local addresses"), "{refused}");

    config.builtin_tools.allow_local_addresses = true;
    let context = test_context(config);
    let output = run_tool(&context, &request).await;
    let headers = server.await.expect("server").to_ascii_lowercase();
    assert!(headers.contains("user-agent: chabeau/"), "{headers}");
    assert!(output.contains("Status: 200"));
    assert!(output.contains("Hello"));
    assert!(output.contains("World & more"));

    let rejected = run_tool(
        &context,
        &tool_request(FETCH_URL_TOOL, json!({"url": "file:///etc/passwd"})),
    )
    .await;
    let payload: Value = serde_json::from_str(&rejected).expect("error payload");
    assert_eq!(payload["isError"], Value::Bool(true));
    assert!(payload["error"].as_str().unwrap_or("").contains("http"));
}

#[test]
fn inspector_shows_the_user_agent_of_fetch_url_only() {
    let mut config = Config::default();
    for (configured, shown) in [
        (None, "\nUser-Agent: chabeau/"),
        (Some("Example/1.0"), "\nUser-Agent: Example/1.0\n"),
        (Some(" "), "\nUser-Agent: none sent\n"),
    ] {
        config.builtin_tools.fetch_user_agent = configured.map(str::to_string);
        for spec in tool_specs() {
            let text = spec.inspect_text(&config);
            if spec.name == FETCH_URL_TOOL {
                assert!(text.contains(shown), "{text}");
            } else {
                assert!(!text.contains("User-Agent"), "{text}");
            }
        }
    }
}

#[tokio::test]
async fn fetch_url_sends_the_configured_user_agent() {
    for (configured, expected) in [
        (r#"fetch_user_agent = "Example/1.0""#, Some("Example/1.0")),
        (r#"fetch_user_agent = """#, None),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let url = format!("http://{}/", listener.local_addr().expect("addr"));
        let reply = mock_http_ok("text/plain", "ok");
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
        let config = toml::from_str(&format!(
            "[builtin_tools]\nallow_local_addresses = true\n{configured}"
        ))
        .expect("config");
        run_tool(
            &test_context(config),
            &tool_request(FETCH_URL_TOOL, json!({ "url": url })),
        )
        .await;
        let headers = server.await.expect("server");
        let sent = headers
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
            .map(|(_, value)| value.trim());
        assert_eq!(sent, expected);
    }

    let mut config = Config::default();
    config.builtin_tools.fetch_user_agent = Some("line\nbreak".to_string());
    let output = run_tool(
        &test_context(config),
        &tool_request(FETCH_URL_TOOL, json!({"url": "http://192.0.2.1/"})),
    )
    .await;
    assert!(output.contains("fetch_user_agent"), "{output}");
}

#[tokio::test]
async fn fetch_url_passes_on_a_short_reason_for_failure() {
    async fn fetch_error(body: String, content_length: usize) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let url = format!("http://{}/", listener.local_addr().expect("addr"));
        let reply = format!(
            "HTTP/1.1 403 Forbidden\r\nContent-Type: text/html\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n{body}"
        );
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
        let mut config = Config::default();
        config.builtin_tools.allow_local_addresses = true;
        let output = run_tool(
            &test_context(config),
            &tool_request(FETCH_URL_TOOL, json!({ "url": url })),
        )
        .await;
        server.await.expect("server");
        let payload: Value = serde_json::from_str(&output).expect("error payload");
        payload["error"].as_str().expect("error").to_string()
    }

    let body = "<h1>Error</h1>\n<p>Please  slow down.</p>";
    assert_eq!(
        fetch_error(body.into(), body.len()).await,
        "Request failed: HTTP 403 Forbidden. The site responded: Error Please slow down."
    );

    let long = "é".repeat(5000);
    let error = fetch_error(long.clone(), long.len()).await;
    assert!(error.ends_with("é…"));
    assert!(error.chars().count() < 600);

    let plain = "Request failed: HTTP 403 Forbidden";
    assert_eq!(fetch_error(String::new(), 0).await, plain);
    assert_eq!(fetch_error(String::new(), 100).await, plain);
}

#[tokio::test]
async fn list_models_and_run_prompt_use_configured_provider_credentials() {
    let _token_cache_guard = TestEnvVarGuard::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let base_url = format!("http://{}/v1", listener.local_addr().expect("addr"));
    let body = r#"{"data":[{"id":"model-b"},{"id":"model-a"}]}"#;
    let reply = mock_http_ok("application/json", body);
    let models_server =
        tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
    let provider_id = "builtin-models-test";
    crate::auth::set_test_token(provider_id, "test-key");
    let mut config = Config::default();
    config.builtin_tools.cross_provider_access = true;
    config.custom_providers.push(CustomProvider::new(
        provider_id.to_string(),
        "Models Test".to_string(),
        base_url,
        None,
    ));
    let context = test_context(config);

    let output = run_tool(
        &context,
        &tool_request(MODELS_TOOL, json!({"provider": provider_id})),
    )
    .await;
    models_server.await.expect("models server");
    assert!(output.contains("model-a"));
    assert!(output.contains("model-b"));

    let (base_url, prompt_server) = mock_json_http(
        "application/json",
        r#"{"choices":[{"message":{"content":"PONG"},"finish_reason":"stop"}]}"#,
    )
    .await;
    let provider_id = "builtin-prompt-test";
    crate::auth::set_test_token(provider_id, "test-key");
    let mut config = Config::default();
    config.builtin_tools.cross_provider_access = true;
    config.custom_providers.push(CustomProvider::new(
        provider_id.to_string(),
        "Prompt Test".to_string(),
        base_url,
        None,
    ));
    let context = test_context(config);
    let output = run_tool(
        &context,
        &tool_request(
            RUN_PROMPT_TOOL,
            json!({"provider": provider_id, "model": "model-x", "prompt": "ping"}),
        ),
    )
    .await;
    let (headers, body) = prompt_server.await.expect("prompt server");
    assert!(headers.starts_with("POST /v1/chat/completions"));
    assert_eq!(body["stream"], Value::Bool(false));
    assert!(body.get("tools").is_none());
    assert_eq!(output, "PONG");
}

#[tokio::test]
async fn tools_operate_on_temp_files_and_global_memory() {
    let temp = TempDir::new().expect("tempdir");
    let file = temp.path().join("note.txt");
    std::fs::write(&file, "first\nsecond\nthird\n").expect("write");

    let context = test_context(Config::default());
    let read = run_tool(
        &context,
        &tool_request(READ_FILE_TOOL, json!({"path": file, "tail": 1})),
    )
    .await;
    assert!(read.contains("third"));
    assert!(!read.contains("first"));

    let replace = run_tool(
        &context,
        &tool_request(
            WRITE_TEXT_TOOL,
            json!({"path": file, "mode": "replace", "old_text": "second", "new_text": "SECOND"}),
        ),
    )
    .await;
    assert!(replace.contains("Replaced 1"));
    assert!(std::fs::read_to_string(&file)
        .expect("read")
        .contains("SECOND"));

    let data_dir = TempDir::new().expect("data dir");
    let mut env = TestEnvVarGuard::new();
    env.set_var("CHABEAU_DATA_DIR", data_dir.path());
    let write = run_tool(
        &context,
        &tool_request(
            MEMORY_WRITE_TOOL,
            json!({"key": "favorite.color", "value": "blue"}),
        ),
    )
    .await;
    assert!(write.contains("Stored"));
    let list = run_tool(&context, &tool_request(MEMORY_READ_TOOL, json!({}))).await;
    assert!(list.contains("favorite.color"));
    let value = run_tool(
        &context,
        &tool_request(MEMORY_READ_TOOL, json!({"key": "favorite.color"})),
    )
    .await;
    assert_eq!(value, "blue");

    let stored_json = r#"{"isError":true}"#;
    run_tool(
        &context,
        &tool_request(
            MEMORY_WRITE_TOOL,
            json!({"key": "json", "value": stored_json}),
        ),
    )
    .await;
    let output = execute_tool(
        &context,
        &tool_request(MEMORY_READ_TOOL, json!({"key": "json"})),
    )
    .await;
    assert_eq!(output, ToolCallOutput::Text(stored_json.to_string()));
}

#[tokio::test]
async fn run_prompt_supports_image_models_and_returns_image_blocks() {
    let _token_cache_guard = TestEnvVarGuard::new();
    let image = test_png_attachment(16, 16);
    let payload = json!({
        "created": 1,
        "output_format": "png",
        "data": [{"b64_json": image.data}],
    })
    .to_string();
    let payload: &'static str = Box::leak(payload.into_boxed_str());
    let (base_url, image_server) = mock_json_http("application/json", payload).await;

    let provider_id = "builtin-image-test";
    crate::auth::set_test_token(provider_id, "test-key");
    let mut config = Config::default();
    config.builtin_tools.cross_provider_access = true;
    let mut provider = CustomProvider::new(
        provider_id.to_string(),
        "Image Test".to_string(),
        base_url,
        None,
    );
    provider.image_protocol = Some(ImageGenerationProtocol::OpenAiImages);
    config.custom_providers.push(provider);
    config.set_default_model(provider_id.to_string(), "gpt-image-test".to_string());
    config.set_default_model_kind(provider_id.to_string(), crate::api::ModelKind::Image);
    let context = test_context(config);

    let output = run_tool(
        &context,
        &tool_request(
            RUN_PROMPT_TOOL,
            json!({
                "provider": provider_id,
                "model": "gpt-image-test",
                "prompt": "a quiet canal",
            }),
        ),
    )
    .await;
    let (headers, body) = image_server.await.expect("image server");
    assert!(headers.starts_with("POST /v1/images/generations"));
    assert_eq!(body["prompt"], "a quiet canal");
    assert_eq!(body["model"], "gpt-image-test");

    let parsed: Value = serde_json::from_str(&output).expect("image result payload");
    assert_eq!(parsed["isError"], Value::Bool(false));
    assert_eq!(
        parsed["content"][1]["type"],
        Value::String("image".to_string())
    );
    assert_eq!(
        parsed["content"][1]["mimeType"],
        Value::String("image/png".to_string())
    );
    let images = extract_mcp_images_from_payload(&output);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].data, image.data);

    let no_protocol_provider = "builtin-text-only-test";
    crate::auth::set_test_token(no_protocol_provider, "test-key");
    let mut config = Config::default();
    config.builtin_tools.cross_provider_access = true;
    config.custom_providers.push(CustomProvider::new(
        no_protocol_provider.to_string(),
        "Text Only".to_string(),
        "https://example.invalid/v1".to_string(),
        None,
    ));
    let context = test_context(config);
    let rejected = run_tool(
        &context,
        &tool_request(
            RUN_PROMPT_TOOL,
            json!({
                "provider": no_protocol_provider,
                "model": "some-image-model",
                "prompt": "a quiet canal",
                "model_kind": "image",
            }),
        ),
    )
    .await;
    let parsed: Value = serde_json::from_str(&rejected).expect("error payload");
    assert_eq!(parsed["isError"], Value::Bool(true));
    assert!(parsed["error"]
        .as_str()
        .unwrap_or("")
        .contains("does not support image generation"));
}

#[tokio::test]
async fn list_models_defaults_to_current_provider_and_paginates() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("addr");
    let base_url = format!("http://{address}/v1");
    let body = r#"{"data":[{"id":"m1"},{"id":"m2"},{"id":"m3"}]}"#;
    let reply = mock_http_ok("application/json", body);
    let server = tokio::spawn(async move {
        let first = reply_to_mock_http_get(&listener, &reply).await;
        let second = reply_to_mock_http_get(&listener, &reply).await;
        (first, second)
    });

    let provider_id = "paged-test-provider";
    let mut config = Config::default();
    config.set_default_model(provider_id.to_string(), "m2".to_string());
    let mut context = test_context(config);
    context.provider_name = provider_id.to_string();
    context.model = "m1".to_string();
    context.active_provider = crate::core::providers::ProviderSession {
        api_key: "test-key".to_string(),
        base_url,
        provider_id: provider_id.to_string(),
        provider_display_name: "Paged Test".to_string(),
        protocol: crate::core::providers::ProviderProtocol::default(),
    };

    let first_page = run_tool(
        &context,
        &tool_request(MODELS_TOOL, json!({"limit": 1, "offset": 0})),
    )
    .await;
    assert!(first_page.contains(&format!("Models for {provider_id}")));
    assert!(first_page.contains("Default model: m2"));
    assert!(first_page.contains("Page: offset 0 • limit 1 (default 50) • returning 1"));
    assert!(first_page.contains("Next page: offset=1 (2 remaining)."));
    assert_eq!(
        first_page
            .lines()
            .filter(|line| line.starts_with("- "))
            .count(),
        1
    );

    let second_page = run_tool(
        &context,
        &tool_request(MODELS_TOOL, json!({"limit": 1, "offset": 2})),
    )
    .await;
    assert!(second_page.contains("Page: offset 2 • limit 1 (default 50) • returning 1"));
    assert!(second_page.contains("- m1 (current)"));
    assert!(second_page.contains("No more models."));
    assert!(!second_page.contains("Next page:"));

    let (first_headers, second_headers) = server.await.expect("server");
    assert!(first_headers.starts_with("GET /v1/models HTTP/1.1"));
    assert!(second_headers.starts_with("GET /v1/models HTTP/1.1"));
}

#[tokio::test]
async fn models_lists_providers_without_fetching_models_in_cross_scope() {
    let mut config = Config::default();
    config.builtin_tools.cross_provider_access = true;
    config.default_provider = Some("openai".to_string());
    config.set_default_model("openai".to_string(), "model-x".to_string());
    config.custom_providers.push(CustomProvider::new(
        "my-custom".to_string(),
        "My Custom".to_string(),
        "https://custom.invalid/v1".to_string(),
        None,
    ));
    let mut context = test_context(config);
    context.provider_name = "openai".to_string();

    let output = run_tool(
        &context,
        &tool_request(MODELS_TOOL, json!({"resource": "providers", "limit": 20})),
    )
    .await;
    assert!(output.contains("Available providers:"));
    assert!(output.contains("Default provider: openai"));
    assert!(output.contains("- openai"));
    assert!(output.contains("[current, default]"));
    assert!(output.contains("default model: model-x"));
    assert!(output.contains("- my-custom — My Custom (https://custom.invalid/v1) (custom)"));

    let restricted = test_context(Config::default());
    let rejected = run_tool(
        &restricted,
        &tool_request(MODELS_TOOL, json!({"resource": "providers"})),
    )
    .await;
    let payload: Value = serde_json::from_str(&rejected).expect("error payload");
    assert_eq!(payload["isError"], Value::Bool(true));
    assert!(payload["error"]
        .as_str()
        .unwrap_or("")
        .contains("Cross-provider access is not enabled"));
}

#[test]
fn interactive_command_request_parses_flag_and_cwd() {
    let request = tool_request(
        EXECUTE_COMMAND_TOOL,
        json!({"command": "sudo apt update", "cwd": "subdir", "interactive": true}),
    );
    let parsed = interactive_command_request(&request)
        .expect("parse")
        .expect("interactive request");
    assert_eq!(parsed.command, "sudo apt update");
    assert_eq!(parsed.cwd.as_deref(), Some("subdir"));

    let noninteractive = tool_request(EXECUTE_COMMAND_TOOL, json!({"command": "id"}));
    assert!(interactive_command_request(&noninteractive)
        .expect("parse")
        .is_none());
    assert!(!is_interactive_command_request(&noninteractive));
    assert!(is_interactive_command_request(&request));
}

#[test]
fn interactive_command_result_includes_exit_status_and_sanitized_output() {
    let outcome = crate::utils::interactive_command::InteractiveCommandOutcome {
        exit_code: Some(0),
        success: true,
        output: "prompt\nresult".to_string(),
        output_truncated: false,
    };
    let result = format_interactive_command_result(&outcome).expect("success result");
    assert!(result.contains("Exit code: 0"));
    assert!(result.contains("prompt\nresult"));

    let failed = crate::utils::interactive_command::InteractiveCommandOutcome {
        exit_code: Some(1),
        success: false,
        output: "failed".to_string(),
        output_truncated: true,
    };
    let result = format_interactive_command_result(&failed).expect_err("failure result");
    assert!(result.contains("Exit code: 1"));
    assert!(result.contains("interactive output truncated"));
}

#[tokio::test]
async fn brave_results_say_when_the_objective_was_ignored() {
    let body = r#"{"web": {"results": [{"title": "Example", "url": "https://example.com"}]}}"#;
    for (arguments, has_note) in [
        (json!({"query": "rust"}), false),
        (json!({"query": "rust", "objective": " "}), false),
        (json!({"query": "rust", "objective": "no forums"}), true),
    ] {
        let (base_url, _server) = mock_json_http("application/json", body).await;
        let output = super::operations::brave_search_at_endpoint(
            &test_context(Config::default()),
            arguments.as_object().expect("object"),
            "key",
            &base_url,
        )
        .await
        .expect("search result");
        assert_eq!(output.contains("ignores the objective"), has_note);
        assert!(output.ends_with("Title: Example\nURL: https://example.com"));
    }
}

#[tokio::test]
async fn web_search_calls_exa_mcp_endpoint_and_parses_sse_result() {
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "content": [{
                "type": "text",
                "text": "Title: Example Result\nURL: https://example.com\nHighlights:\nUseful details."
            }]
        }
    });
    let response_body: &'static str =
        Box::leak(format!("event: message\ndata: {rpc}\n\n").into_boxed_str());
    let (base_url, server) = mock_json_http("text/event-stream", response_body).await;
    let context = test_context(Config::default());
    let endpoint = format!("{base_url}/mcp");
    let arguments = json!({
        "query": "rust async examples",
        "num_results": 3
    });
    let output = super::operations::web_search_at_endpoint(
        &context,
        arguments.as_object().expect("object"),
        &endpoint,
    )
    .await
    .expect("search result");
    let (headers, body) = server.await.expect("server");
    assert!(headers.starts_with("POST /v1/mcp HTTP/1.1"));
    assert_eq!(body["method"], Value::String("tools/call".to_string()));
    assert_eq!(
        body["params"]["name"],
        Value::String("web_search_exa".to_string())
    );
    assert_eq!(
        body["params"]["arguments"]["query"],
        Value::String("rust async examples".to_string())
    );
    assert_eq!(body["params"]["arguments"]["numResults"], json!(3));
    assert!(body["params"]["arguments"]["objective"]
        .as_str()
        .unwrap_or("")
        .contains("rust async examples"));
    assert!(output.contains("Title: Example Result"));
    assert!(output.contains("https://example.com"));
}

#[tokio::test]
async fn run_prompt_defaults_to_current_provider_without_cross_access() {
    let (base_url, prompt_server) = mock_json_http(
        "application/json",
        r#"{"choices":[{"message":{"content":"PONG"},"finish_reason":"stop"}]}"#,
    )
    .await;
    let provider_id = "active-prompt-test";
    let mut context = test_context(Config::default());
    context.provider_name = provider_id.to_string();
    context.active_provider = crate::core::providers::ProviderSession {
        api_key: "test-key".to_string(),
        base_url,
        provider_id: provider_id.to_string(),
        provider_display_name: "Active Prompt Test".to_string(),
        protocol: crate::core::providers::ProviderProtocol::default(),
    };

    let output = run_tool(
        &context,
        &tool_request(
            RUN_PROMPT_TOOL,
            json!({"model": "model-x", "prompt": "ping"}),
        ),
    )
    .await;
    let (headers, body) = prompt_server.await.expect("prompt server");
    assert!(headers.starts_with("POST /v1/chat/completions"));
    assert_eq!(body["model"], Value::String("model-x".to_string()));
    assert_eq!(output, "PONG");
}

#[test]
fn input_images_resolve_by_reference_id() {
    let images = [test_png_attachment(4, 4), test_png_attachment(5, 5)];
    let ids: Vec<String> = images
        .iter()
        .map(|image| image.reference_id().expect("id"))
        .collect();
    let request = |value: Value| {
        tool_request(
            RUN_PROMPT_TOOL,
            json!({"model": "m", "prompt": "p", "input_images": value}),
        )
    };

    let requested = json!([format!(" {} ", ids[1].to_uppercase()), ids[0]]);
    let resolved = resolve_input_images(&request(requested), images.iter()).expect("images");
    assert_eq!(resolved, vec![images[1].clone(), images[0].clone()]);

    for empty in [json!([]), Value::Null] {
        assert!(resolve_input_images(&request(empty), images.iter())
            .expect("no images")
            .is_empty());
    }
    let other_tool = tool_request(READ_FILE_TOOL, json!({"input_images": ["img_missing"]}));
    assert!(resolve_input_images(&other_tool, images.iter())
        .expect("ignored")
        .is_empty());

    let missing = request(json!(["img_missing"]));
    let error = resolve_input_images(&missing, images.iter()).unwrap_err();
    assert!(error.contains("'img_missing'") && error.contains(&ids.join(", ")));
    let error = resolve_input_images(&missing, [].iter()).unwrap_err();
    assert!(error.contains("no usable images"));
}

#[test]
fn recent_images_are_distinct_valid_and_bounded() {
    let mut images: Vec<_> = (1..=MAX_LISTED_IMAGES as u32 + 5)
        .map(|width| test_png_attachment(width, 1))
        .collect();
    images.push(images[10].clone());
    images.push(crate::core::image::ImageAttachment::new(
        "image/gif",
        "AAAA",
    ));
    let recent = recent_images(images.iter());
    assert_eq!(recent.len(), MAX_LISTED_IMAGES);
    let last = recent.last().expect("last");
    assert_eq!(Some(&last.0), images[10].reference_id().as_ref());
    assert_eq!(
        recent.iter().filter(|(id, _)| *id == last.0).count(),
        1,
        "duplicates are listed once"
    );
}

#[tokio::test]
async fn run_prompt_edits_input_images_without_model_lookup() {
    let source = test_png_attachment(4, 4);
    let edited = test_png_attachment(8, 8);
    let payload = json!({"data": [{"b64_json": edited.data}]}).to_string();
    let (base_url, server) = mock_json_http("application/json", payload).await;
    let mut context = test_context(Config::default());
    context.active_provider.base_url = base_url;
    context.active_provider.protocol.image_protocol = Some(ImageGenerationProtocol::OpenAiImages);
    context.input_images = vec![source.clone()];
    let arguments = json!({
        "model": "gpt-image-test",
        "prompt": "make it red",
        "input_images": [source.reference_id().expect("id")],
    });

    let output = run_tool(&context, &tool_request(RUN_PROMPT_TOOL, arguments.clone())).await;
    let (headers, body) = server.await.expect("server");
    assert!(headers.starts_with("POST /v1/images/edits"), "{headers}");
    assert_eq!(body["images"][0]["image_url"], source.to_data_uri());
    assert_eq!(
        extract_mcp_images_from_payload(&output)[0].data,
        edited.data
    );
    let model_view = crate::core::image::sanitize_tool_payload_images(&output);
    assert!(model_view.contains(&edited.reference_id().expect("id")));
    assert!(!model_view.contains(edited.data.as_ref()));

    let mut as_chat = arguments;
    as_chat["model_kind"] = json!("chat");
    let rejected = run_tool(&context, &tool_request(RUN_PROMPT_TOOL, as_chat)).await;
    assert!(rejected.contains("requires an image model"), "{rejected}");
}

#[tokio::test]
async fn venice_edit_models_are_labelled_and_need_source_images() {
    let body = r#"{"data":[{"id":"flux-edit","type":"inpaint"},{"id":"flux","type":"image"}]}"#;
    let reply = mock_http_ok("application/json", body);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let mut context = test_context(Config::default());
    context.active_provider.base_url =
        format!("http://{}/v1", listener.local_addr().expect("addr"));
    context.active_provider.protocol.image_protocol = Some(ImageGenerationProtocol::Venice);
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            reply_to_mock_http_get(&listener, &reply).await;
        }
    });

    let listing = run_tool(&context, &tool_request(MODELS_TOOL, json!({}))).await;
    assert!(listing.contains("- flux-edit [image-edit]"), "{listing}");
    assert!(listing.contains("- flux [image]\n"), "{listing}");

    let arguments = json!({"model": "flux-edit", "prompt": "a canal"});
    let rejected = run_tool(&context, &tool_request(RUN_PROMPT_TOOL, arguments)).await;
    assert!(
        rejected.contains("only edits existing images"),
        "{rejected}"
    );
    server.await.expect("server");
}

#[tokio::test]
async fn view_image_shows_images_within_the_models_limit() {
    use base64::Engine as _;

    let png = crate::core::image::encode_png_rgba(&crate::core::image::DecodedImage {
        width: 2000,
        height: 10,
        pixels: vec![255; 2000 * 10 * 4],
    })
    .expect("png");
    let image = crate::core::image::ImageAttachment::new(
        "image/png",
        base64::prelude::BASE64_STANDARD.encode(png),
    );
    let id = image.reference_id().expect("id");
    let request = tool_request(VIEW_IMAGE_TOOL, json!({"images": [id]}));
    let view = |capabilities: Value, images_in_context: usize| {
        let (image, request) = (image.clone(), &request);
        async move {
            let models = json!({"data": [
                {"id": "test-model", "model_spec": {"capabilities": capabilities}}
            ]})
            .to_string();
            let reply = mock_http_ok("application/json", &models);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("listener");
            let mut context = test_context(Config::default());
            context.active_provider.base_url =
                format!("http://{}/v1", listener.local_addr().expect("addr"));
            context.input_images = vec![image];
            context.images_in_context = images_in_context;
            let (_, output) = tokio::join!(
                reply_to_mock_http_get(&listener, &reply),
                execute_tool(&context, request)
            );
            output.into_parts()
        }
    };

    let single = json!({"supportsVision": true, "supportsMultipleImages": false});
    for capabilities in [single.clone(), json!({})] {
        let shown = view(capabilities, 0).await;
        assert!(!shown.is_error, "{}", shown.payload);
        assert!(shown.images.is_empty(), "already in the transcript");
        assert!(shown
            .payload
            .contains(&format!("{id} (2000x10, scaled to 1568x8 for viewing)")));
        assert_eq!(shown.model_images.len(), 1);
        assert_eq!(shown.model_images[0].alt.as_deref(), Some(id.as_str()));
    }

    let full = view(single, 1).await;
    assert!(full.is_error && full.model_images.is_empty());
    assert!(
        full.payload.contains("at most 1 image(s)"),
        "{}",
        full.payload
    );
    let blind = view(json!({"supportsVision": false}), 0).await;
    assert!(blind.is_error);
    assert!(
        blind.payload.contains("cannot view images"),
        "{}",
        blind.payload
    );
}

#[test]
fn view_image_suggests_checking_edits_only_with_run_prompt() {
    let spec = find_spec_by_id("view_image").expect("spec");
    let mut config = Config::default();
    config.builtin_tools.enabled = vec!["view_image".to_string()];
    assert!(!description_for_config(spec, &config).contains(RUN_PROMPT_TOOL));
    config.builtin_tools.enabled.push("run_prompt".to_string());
    assert!(description_for_config(spec, &config).contains(RUN_PROMPT_TOOL));

    let valid = json!({"images": ["img_1"]});
    assert!(validate_arguments(spec, &valid, &config).is_ok());
    for invalid in [
        json!({}),
        json!({"images": []}),
        json!({"images": vec!["i"; 5]}),
    ] {
        assert!(validate_arguments(spec, &invalid, &config).is_err());
    }
}

#[tokio::test]
async fn image_options_are_offered_and_sent_where_supported() {
    use super::{resolve_style_references, validate_arguments};

    let mut config = Config::default();
    config.builtin_tools.enabled = vec!["run_prompt".into()];
    let offers = |config: &Config, protocol| {
        let tool = definitions(config, protocol).remove(0);
        tool.input_schema["properties"]
            .get("image_options")
            .is_some()
    };
    assert!(offers(&config, Some(ImageGenerationProtocol::Venice)));
    assert!(offers(
        &config,
        Some(ImageGenerationProtocol::OpenRouterImages)
    ));
    assert!(offers(&config, Some(ImageGenerationProtocol::OpenAiImages)));
    assert!(!offers(&config, None));
    config.builtin_tools.cross_provider_access = true;
    assert!(offers(&config, None));

    let image = test_png_attachment(4, 4);
    let id = image.reference_id().expect("id");
    let arguments = json!({
        "model": "m", "prompt": "a canal", "model_kind": "image",
        "image_options": {"seed": 7, "style_references": [{"image": id}]},
    });
    let spec = find_spec_by_model_name(RUN_PROMPT_TOOL).expect("spec");
    assert!(validate_arguments(spec, &arguments, &config).is_ok());
    for invalid in [
        json!({"variants": 11}),
        json!({"safe_mode": true}),
        json!({"hide_watermark": false}),
    ] {
        let mut arguments = arguments.clone();
        arguments["image_options"] = invalid;
        assert!(validate_arguments(spec, &arguments, &config).is_err());
    }

    let request = tool_request(RUN_PROMPT_TOOL, arguments);
    let payload = json!({"images": [image.data]}).to_string();
    let (base_url, server) = mock_json_http("application/json", payload).await;
    config.venice_safe_mode = Some(true);
    let mut context = test_context(config);
    context.active_provider.base_url = base_url;
    context.active_provider.protocol.image_protocol = Some(ImageGenerationProtocol::Venice);
    let images = [image.clone()];
    context.style_references = resolve_style_references(&request, images.iter()).expect("images");
    assert!(resolve_style_references(&request, [].iter()).is_err());
    run_tool(&context, &request).await;
    let (_, body) = server.await.expect("server");
    assert_eq!(body["seed"], 7);
    assert_eq!(body["safe_mode"], true);
    assert_eq!(body["style_references"][0]["image"], image.to_data_uri());

    context.active_provider.protocol.image_protocol = Some(ImageGenerationProtocol::OpenAiImages);
    let rejected = run_tool(&context, &request).await;
    assert!(
        rejected.contains("can't be used with this provider"),
        "{rejected}"
    );
}

#[tokio::test]
async fn openrouter_image_models_are_listed_with_their_options() {
    use crate::core::oauth::tests::MockServer;

    let server = MockServer::start().await;
    let model = json!({"id": "a/b", "architecture": {
        "input_modalities": ["text"], "output_modalities": ["image"]}});
    server.set(
        "/v1/models?output_modalities=text,image",
        200,
        json!({"data": [model]}),
    );
    server.set(
        "/v1/images/models",
        200,
        json!({"data": [{"id": "a/b", "supported_parameters": {
            "resolution": {"type": "enum", "values": ["1K", "2K"]}}}]}),
    );
    let mut context = test_context(Config::default());
    context.active_provider.base_url = format!("{}/v1", server.url);
    context.active_provider.protocol.image_protocol =
        Some(ImageGenerationProtocol::OpenRouterImages);
    let request = tool_request(MODELS_TOOL, json!({}));
    let listed = run_tool(&context, &request).await;
    assert!(
        listed.contains("- a/b [image] {resolution: 1K 2K}"),
        "{listed}"
    );

    server.set("/v1/images/models", 500, json!({}));
    let listed = run_tool(&context, &request).await;
    assert!(listed.contains("couldn't be loaded"), "{listed}");
    assert!(listed.contains("- a/b [image]"), "{listed}");
}

#[test]
fn run_prompt_mentions_the_models_tool_only_if_enabled() {
    let mut config = Config::default();
    let text = |config: &Config, protocol| {
        let tools = definitions(config, Some(protocol));
        let tool = tools.into_iter().find(|tool| tool.name == RUN_PROMPT_TOOL);
        let tool = tool.expect("run_prompt");
        format!("{:?} {}", tool.description, tool.input_schema)
    };
    config.builtin_tools.enabled = vec!["run_prompt".into()];
    assert!(!text(&config, ImageGenerationProtocol::Venice).contains(MODELS_TOOL));
    config.builtin_tools.enabled.push("models".into());
    let lists_values = "builtin_models lists the values";
    assert!(text(&config, ImageGenerationProtocol::Venice).contains(lists_values));
    let openai = text(&config, ImageGenerationProtocol::OpenAiImages);
    assert!(openai.contains("[image-edit]") && !openai.contains(lists_values));
}
