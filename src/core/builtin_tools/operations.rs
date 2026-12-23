//! Implementations for local, network, and model-backed built-in tools.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::{truncate_output, BuiltinToolContext, MAX_TOOL_OUTPUT_BYTES};
use crate::api::models::{fetch_models_for_provider, sort_models};
use crate::api::{ChatMessage, ChatRequest, ModelKind};
use crate::auth::AuthManager;
use crate::core::builtin_providers::load_builtin_providers;
use crate::core::chat_stream::request_chat_completion;
use crate::core::image_generation::{request_image_generation, ImageGenerationParams};
use tokio_util::sync::CancellationToken;

const READ_DEFAULT_LINES: usize = 200;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FETCH_READ_BYTES: usize = 128 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_MODEL_LIST_LIMIT: usize = 50;
const MAX_MODEL_LIST_LIMIT: usize = 200;
const MAX_MODEL_DESCRIPTION_CHARS: usize = 100;
const PROMPT_TIMEOUT: Duration = Duration::from_secs(120);
const PROMPT_MAX_TOKENS: i64 = 2048;

fn require_string<'a>(arguments: &'a Map<String, Value>, name: &str) -> Result<&'a str, String> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Tool requires string argument '{name}'."))
}

fn optional_positive_u64(
    arguments: &Map<String, Value>,
    name: &str,
) -> Result<Option<u64>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .map(Some)
            .ok_or_else(|| format!("Argument '{name}' must be a positive integer.")),
    }
}

fn optional_u64(arguments: &Map<String, Value>, name: &str) -> Result<Option<u64>, String> {
    match arguments.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("Argument '{name}' must be a non-negative integer.")),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn resolve_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Path cannot be empty.".to_string());
    }
    let path = PathBuf::from(trimmed);
    if path.is_absolute() {
        return Ok(path);
    }
    let cwd = std::env::current_dir()
        .map_err(|err| format!("Unable to determine working directory: {err}"))?;
    Ok(cwd.join(path))
}

pub(crate) async fn read_file(arguments: &Map<String, Value>) -> Result<String, String> {
    let raw_path = require_string(arguments, "path")?;
    let head = optional_positive_u64(arguments, "head")?.map(|value| value as usize);
    let tail = optional_positive_u64(arguments, "tail")?.map(|value| value as usize);
    if head.is_some() && tail.is_some() {
        return Err("Specify either head or tail, not both.".to_string());
    }
    let path = resolve_path(raw_path)?;
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|err| format!("Failed to read file metadata for {}: {err}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("Not a regular file: {}", path.display()));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "File is too large ({} bytes; maximum {}).",
            metadata.len(),
            MAX_FILE_BYTES
        ));
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;
    if bytes.contains(&0) {
        return Err(format!("Refusing to read binary file: {}", path.display()));
    }
    let content = String::from_utf8(bytes)
        .map_err(|_| format!("File is not valid UTF-8 text: {}", path.display()))?;
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return Ok(format!("File: {}\n(empty)", path.display()));
    }
    let total = lines.len();
    let (start, end) = if let Some(count) = head {
        (0, count.min(total))
    } else if let Some(count) = tail {
        let start = total.saturating_sub(count);
        (start, total)
    } else {
        (0, READ_DEFAULT_LINES.min(total))
    };
    let mut output = format!(
        "File: {}\nLines {}-{} of {}\n\n",
        path.display(),
        start + 1,
        end,
        total
    );
    for line in &lines[start..end] {
        output.push_str(line);
        output.push('\n');
    }
    Ok(truncate_output(&output, MAX_TOOL_OUTPUT_BYTES))
}

pub(crate) async fn replace_text(arguments: &Map<String, Value>) -> Result<String, String> {
    let raw_path = require_string(arguments, "path")?;
    let old_text = require_string(arguments, "old_text")?;
    let new_text = require_string(arguments, "new_text")?;
    let replace_all = arguments
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if old_text.is_empty() {
        return Err("old_text cannot be empty.".to_string());
    }
    let path = resolve_path(raw_path)?;
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|err| format!("Failed to read file metadata for {}: {err}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("Not a regular file: {}", path.display()));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "File is too large ({} bytes; maximum {}).",
            metadata.len(),
            MAX_FILE_BYTES
        ));
    }
    let content = tokio::fs::read_to_string(&path)
        .await
        .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;
    let matches = content.matches(old_text).count();
    if matches == 0 {
        return Err(format!("old_text was not found in {}.", path.display()));
    }
    if matches > 1 && !replace_all {
        return Err(format!(
            "old_text matched {matches} times in {}; provide more context or set replace_all to true.",
            path.display()
        ));
    }
    let updated = if replace_all {
        content.replace(old_text, new_text)
    } else {
        content.replacen(old_text, new_text, 1)
    };
    tokio::fs::write(&path, updated)
        .await
        .map_err(|err| format!("Failed to write {}: {err}", path.display()))?;
    Ok(format!(
        "Replaced {matches} occurrence(s) in {}.",
        path.display()
    ))
}

pub(crate) async fn execute_command(arguments: &Map<String, Value>) -> Result<String, String> {
    if arguments
        .get("interactive")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err("interactive commands require terminal handoff from the UI.".to_string());
    }
    let command = require_string(arguments, "command")?;
    if command.trim().is_empty() {
        return Err("command cannot be empty.".to_string());
    }
    let cwd = match arguments.get("cwd").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => Some(resolve_path(raw)?),
        _ => None,
    };
    let mut process = {
        #[cfg(windows)]
        {
            let mut process = tokio::process::Command::new("cmd");
            process.arg("/C").arg(command);
            process
        }
        #[cfg(not(windows))]
        {
            let mut process = tokio::process::Command::new("sh");
            process.arg("-c").arg(command);
            process
        }
    };
    if let Some(cwd) = cwd.as_ref() {
        process.current_dir(cwd);
    }
    process
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = match tokio::time::timeout(COMMAND_TIMEOUT, process.output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => return Err(format!("Failed to execute command: {err}")),
        Err(_) => {
            return Err(format!(
                "Command timed out after {} seconds.",
                COMMAND_TIMEOUT.as_secs()
            ))
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut result = format!(
        "Exit code: {}\nStdout:\n{}\nStderr:\n{}",
        output
            .status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "terminated by signal".to_string()),
        if stdout.trim().is_empty() {
            "(empty)".to_string()
        } else {
            stdout.trim_end().to_string()
        },
        if stderr.trim().is_empty() {
            "(empty)".to_string()
        } else {
            stderr.trim_end().to_string()
        },
    );
    result = truncate_output(&result, MAX_TOOL_OUTPUT_BYTES);
    if !output.status.success() {
        return Err(result);
    }
    Ok(result)
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn html_to_text(html: &str) -> String {
    let mut output = String::with_capacity(html.len());
    let mut index = 0usize;
    let bytes = html.as_bytes();
    while index < bytes.len() {
        if bytes[index] == b'<' {
            if let Some(relative_end) = html[index..].find('>') {
                let tag_end = index + relative_end;
                let tag = html[index + 1..tag_end].trim().to_ascii_lowercase();
                let closing_name = tag
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                if !tag.starts_with('/') && matches!(closing_name, "script" | "style" | "noscript")
                {
                    let closing = format!("</{closing_name}");
                    if let Some(close_offset) =
                        html[tag_end + 1..].to_ascii_lowercase().find(&closing)
                    {
                        if let Some(close_end) = html[tag_end + 1 + close_offset..].find('>') {
                            index = tag_end + 1 + close_offset + close_end + 1;
                            continue;
                        }
                    }
                }
                if matches!(
                    closing_name,
                    "p" | "br" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                ) {
                    output.push('\n');
                }
                index = tag_end + 1;
                continue;
            }
            output.push('<');
            index += 1;
            continue;
        }
        let next_tag = html[index..]
            .find('<')
            .map(|offset| index + offset)
            .unwrap_or(html.len());
        if next_tag > index {
            output.push_str(&html[index..next_tag]);
            index = next_tag;
        } else {
            output.push_str(&html[index..]);
            break;
        }
    }
    let decoded = decode_html_entities(&output);
    let mut cleaned = String::with_capacity(decoded.len());
    let mut blank_lines = 0;
    for line in decoded.lines() {
        let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            blank_lines += 1;
            if blank_lines > 1 {
                continue;
            }
        } else {
            blank_lines = 0;
        }
        if !cleaned.is_empty() {
            cleaned.push('\n');
        }
        cleaned.push_str(&collapsed);
    }
    cleaned.trim().to_string()
}

pub(crate) async fn fetch_url(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let raw_url = require_string(arguments, "url")?.trim();
    let url = reqwest::Url::parse(raw_url).map_err(|err| format!("Invalid URL: {err}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Only http and https URLs are allowed.".to_string());
    }
    let mut response = context
        .client
        .get(url.clone())
        .timeout(FETCH_TIMEOUT)
        .send()
        .await
        .map_err(|err| format!("Failed to fetch {url}: {err}"))?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !status.is_success() {
        return Err(format!("Request failed: HTTP {status}"));
    }
    let mut body = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| format!("Failed to read response body: {err}"))?
    {
        let remaining = MAX_FETCH_READ_BYTES.saturating_sub(body.len());
        if chunk.len() > remaining {
            body.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&body).to_string();
    let body_text = if content_type.to_ascii_lowercase().contains("html") {
        html_to_text(&text)
    } else {
        text
    };
    let mut output = format!(
        "URL: {url}\nStatus: {}\nContent-Type: {}\n\n{}",
        status.as_u16(),
        if content_type.is_empty() {
            "(unknown)"
        } else {
            content_type.as_str()
        },
        body_text.trim()
    );
    if truncated {
        output.push_str("\n…(response body truncated)");
    }
    Ok(truncate_output(&output, MAX_TOOL_OUTPUT_BYTES))
}

pub(crate) async fn list_providers(
    context: &BuiltinToolContext,
    _arguments: &Map<String, Value>,
) -> Result<String, String> {
    let mut lines = vec!["Available providers:".to_string()];
    let active = context.provider_name.trim();
    let default_provider = context
        .config
        .default_provider
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    for provider in load_builtin_providers() {
        let mut markers = Vec::new();
        if provider.id.eq_ignore_ascii_case(active) {
            markers.push("active");
        }
        if default_provider.is_some_and(|id| provider.id.eq_ignore_ascii_case(id)) {
            markers.push("default");
        }
        let marker = if markers.is_empty() {
            String::new()
        } else {
            format!(" [{}]", markers.join(", "))
        };
        lines.push(format!(
            "- {} — {} ({}){}",
            provider.id, provider.display_name, provider.base_url, marker
        ));
    }
    for provider in context.config.list_custom_providers() {
        let mut markers = Vec::new();
        if provider.id.eq_ignore_ascii_case(active) {
            markers.push("active");
        }
        if default_provider.is_some_and(|id| provider.id.eq_ignore_ascii_case(id)) {
            markers.push("default");
        }
        let marker = if markers.is_empty() {
            String::new()
        } else {
            format!(" [{}]", markers.join(", "))
        };
        lines.push(format!(
            "- {} — {} ({}) (custom){}",
            provider.id, provider.display_name, provider.base_url, marker
        ));
    }
    Ok(truncate_output(&lines.join("\n"), MAX_TOOL_OUTPUT_BYTES))
}

fn resolve_provider(
    context: &BuiltinToolContext,
    provider: &str,
) -> Result<crate::core::providers::ProviderSession, String> {
    if provider.eq_ignore_ascii_case(&context.provider_name) {
        return Ok(context.active_provider.clone());
    }
    let auth = AuthManager::from_config(context.config.clone(), true);
    auth.resolve_provider_session(Some(provider), &context.config)
        .map_err(|err| format!("Provider '{provider}' is not available: {err}"))
}

pub(crate) async fn list_models(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let provider = match arguments
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(provider) => provider.to_string(),
        None => {
            if !context.provider_name.trim().is_empty() {
                context.provider_name.trim().to_string()
            } else if let Some(default) = context
                .config
                .default_provider
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                default.to_string()
            } else {
                return Err(
                    "provider is required when no current or default provider is selected."
                        .to_string(),
                );
            }
        }
    };
    let limit = optional_u64(arguments, "limit")?
        .map(|value| usize::try_from(value).unwrap_or(MAX_MODEL_LIST_LIMIT))
        .unwrap_or(DEFAULT_MODEL_LIST_LIMIT)
        .clamp(1, MAX_MODEL_LIST_LIMIT);
    let offset = optional_u64(arguments, "offset")?
        .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
        .unwrap_or(0);

    let session = resolve_provider(context, &provider)?;
    let response = tokio::time::timeout(
        MODELS_TIMEOUT,
        fetch_models_for_provider(
            &context.client,
            &session.base_url,
            &session.api_key,
            &session.protocol.auth_mode,
            session.protocol.image_protocol,
        ),
    )
    .await
    .map_err(|_| format!("Timed out listing models for provider '{provider}'."))?
    .map_err(|err| format!("Failed to list models for provider '{provider}': {err}"))?;
    let mut models = response.data;
    sort_models(&mut models);
    let total = models.len();
    let default_model = context.config.get_default_model(&session.provider_id);
    let current_model = if context
        .provider_name
        .eq_ignore_ascii_case(&session.provider_id)
        && !context.model.trim().is_empty()
    {
        Some(context.model.as_str())
    } else {
        None
    };

    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let mut lines = Vec::new();
    for model in &models[start..end] {
        let mut line = format!("- {}", model.id);
        if let Some(display) = model
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != model.id)
        {
            line.push_str(&format!(
                " ({})",
                truncate_chars(display, MAX_MODEL_DESCRIPTION_CHARS)
            ));
        }
        if model.kind().is_image() {
            line.push_str(" [image]");
        }
        if default_model.is_some_and(|default| default.eq_ignore_ascii_case(&model.id)) {
            line.push_str(" (default)");
        }
        if current_model.is_some_and(|current| current.eq_ignore_ascii_case(&model.id)) {
            line.push_str(" (current)");
        }
        if let Some(description) = model.description() {
            let description = truncate_chars(description, MAX_MODEL_DESCRIPTION_CHARS);
            line.push_str(&format!(" — {description}"));
        }
        lines.push(line);
    }

    let header_budget = 512usize;
    let mut selected = Vec::new();
    let mut used = header_budget;
    for line in lines {
        let separator = usize::from(!selected.is_empty());
        if used + separator + line.len() > MAX_TOOL_OUTPUT_BYTES {
            break;
        }
        used += separator + line.len();
        selected.push(line);
    }
    let returned = selected.len();
    let next_offset = start.saturating_add(returned);
    let has_more = next_offset < total;

    let mut output = format!(
        "Models for {} ({}): {} total\nDefault model: {}\nPage: offset {} • limit {} (default {}) • returning {}\n",
        session.provider_id,
        session.provider_display_name,
        total,
        default_model
            .map(String::as_str)
            .unwrap_or("(none configured)"),
        start,
        limit,
        DEFAULT_MODEL_LIST_LIMIT,
        returned,
    );
    if selected.is_empty() {
        if start >= total {
            output.push_str(&format!(
                "\nNo models at offset {} (total {}).\n",
                start, total
            ));
        } else {
            output.push_str("\nNo models fit in the output budget; lower the limit.\n");
        }
    } else {
        output.push('\n');
        output.push_str(&selected.join("\n"));
        output.push('\n');
    }
    if has_more {
        output.push_str(&format!(
            "Next page: offset={} ({} remaining).\n",
            next_offset,
            total.saturating_sub(next_offset)
        ));
    } else if start < total || total == 0 {
        output.push_str("No more models.\n");
    }
    Ok(truncate_output(&output, MAX_TOOL_OUTPUT_BYTES))
}
fn requested_model_kind(arguments: &Map<String, Value>) -> Result<Option<ModelKind>, String> {
    match arguments.get("model_kind").and_then(Value::as_str) {
        None | Some("") | Some("auto") => Ok(None),
        Some(value) if value.eq_ignore_ascii_case("chat") => Ok(Some(ModelKind::Chat)),
        Some(value) if value.eq_ignore_ascii_case("image") => Ok(Some(ModelKind::Image)),
        Some(value) => Err(format!(
            "model_kind must be one of: auto, chat, image (got '{value}')."
        )),
    }
}

fn looks_like_image_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains("image")
        || model.contains("dall-e")
        || model.contains("flux")
        || model.contains("stable-diffusion")
        || model.contains("sd3")
        || model.contains("sd35")
}

async fn resolve_model_kind(
    context: &BuiltinToolContext,
    session: &crate::core::providers::ProviderSession,
    model: &str,
    requested_kind: Option<ModelKind>,
) -> Result<ModelKind, String> {
    if let Some(kind) = requested_kind {
        return Ok(kind);
    }
    if context
        .provider_name
        .eq_ignore_ascii_case(&session.provider_id)
        && context.model.eq_ignore_ascii_case(model)
    {
        return Ok(context.model_kind);
    }
    if context
        .config
        .get_default_model(&session.provider_id)
        .is_some_and(|default| default.eq_ignore_ascii_case(model))
    {
        return Ok(context.config.get_default_model_kind(&session.provider_id));
    }
    if session.protocol.image_protocol.is_none() {
        return Ok(ModelKind::Chat);
    }

    if let Ok(Ok(response)) = tokio::time::timeout(
        MODELS_TIMEOUT,
        fetch_models_for_provider(
            &context.client,
            &session.base_url,
            &session.api_key,
            &session.protocol.auth_mode,
            session.protocol.image_protocol,
        ),
    )
    .await
    {
        if let Some(info) = response
            .data
            .iter()
            .find(|info| info.id.eq_ignore_ascii_case(model))
        {
            return Ok(info.kind());
        }
    }

    if looks_like_image_model(model) {
        Ok(ModelKind::Image)
    } else {
        Ok(ModelKind::Chat)
    }
}

async fn run_image_prompt(
    context: &BuiltinToolContext,
    session: &crate::core::providers::ProviderSession,
    provider: &str,
    model: &str,
    prompt: &str,
) -> Result<String, String> {
    let protocol = session.protocol.image_protocol.ok_or_else(|| {
        format!("Provider '{provider}' does not support image generation for model '{model}'.")
    })?;
    let params = ImageGenerationParams {
        client: context.client.clone(),
        base_url: session.base_url.clone(),
        api_key: session.api_key.clone(),
        auth_mode: session.protocol.auth_mode.clone(),
        protocol,
        model: model.to_string(),
        prompt: prompt.to_string(),
        cancel_token: CancellationToken::new(),
        stream_id: 0,
    };
    let images = tokio::time::timeout(PROMPT_TIMEOUT, request_image_generation(&params))
        .await
        .map_err(|_| format!("Timed out waiting for image model {provider}/{model}."))?
        .map_err(|err| format!("Image generation with {provider}/{model} failed: {err}"))?;
    let mut content = vec![json!({
        "type": "text",
        "text": format!(
            "Generated {} image(s) with {}/{}; images are attached to this tool result and shown in the transcript.",
            images.len(),
            provider,
            model
        )
    })];
    for image in images {
        content.push(json!({
            "type": "image",
            "data": image.data,
            "mimeType": image.mime_type,
            "alt": image.alt.unwrap_or_else(|| format!("generated with {model}")),
        }));
    }
    Ok(json!({
        "content": content,
        "isError": false,
    })
    .to_string())
}

pub(crate) async fn run_prompt(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let provider = require_string(arguments, "provider")?.trim();
    let model = require_string(arguments, "model")?.trim();
    let prompt = require_string(arguments, "prompt")?;
    if provider.is_empty() || model.is_empty() || prompt.trim().is_empty() {
        return Err("provider, model, and prompt cannot be empty.".to_string());
    }
    let session = resolve_provider(context, provider)?;
    let kind =
        resolve_model_kind(context, &session, model, requested_model_kind(arguments)?).await?;
    if kind.is_image() {
        return run_image_prompt(context, &session, provider, model, prompt).await;
    }
    let request = ChatRequest {
        model: model.to_string(),
        messages: vec![ChatMessage {
            anthropic_replay: None,
            tool_result_is_error: false,
            role: "user".to_string(),
            content: prompt.to_string(),
            name: None,
            tool_call_id: None,
            tool_calls: None,
        }],
        stream: false,
        tools: None,
        max_tokens: Some(PROMPT_MAX_TOKENS),
        temperature: None,
        stop: None,
    };
    let completion = tokio::time::timeout(
        PROMPT_TIMEOUT,
        request_chat_completion(
            &context.client,
            &session.base_url,
            &session.api_key,
            &session.protocol.auth_mode,
            session.protocol.adapter,
            request,
        ),
    )
    .await
    .map_err(|_| format!("Timed out waiting for {provider}/{model}."))?
    .map_err(|err| format!("Provider {provider}/{model} failed: {err}"))?;
    let content = completion.content.trim();
    if content.is_empty() {
        return Err(format!(
            "Provider {provider}/{model} returned an empty response."
        ));
    }
    Ok(truncate_output(content, MAX_TOOL_OUTPUT_BYTES))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::Config;
    use crate::utils::test_utils::reply_to_mock_http_get;
    use serde_json::json;
    use tempfile::TempDir;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[tokio::test]
    async fn read_file_supports_head_tail_and_rejects_both() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("sample.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\n").expect("write");

        let head = read_file(&args(json!({"path": file, "head": 2})))
            .await
            .expect("head");
        assert!(head.contains("Lines 1-2 of 4"));
        assert!(head.contains("one\ntwo"));
        assert!(!head.contains("three"));

        let tail = read_file(&args(json!({"path": file, "tail": 2})))
            .await
            .expect("tail");
        assert!(tail.contains("Lines 3-4 of 4"));
        assert!(tail.contains("three\nfour"));

        let both = read_file(&args(json!({"path": file, "head": 2, "tail": 2})))
            .await
            .unwrap_err();
        assert!(both.contains("either head or tail"));
    }

    #[tokio::test]
    async fn replace_text_requires_single_match_unless_replace_all() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("sample.txt");
        std::fs::write(&file, "cat cat\n").expect("write");

        let err = replace_text(&args(json!({
            "path": file,
            "old_text": "cat",
            "new_text": "dog"
        })))
        .await
        .unwrap_err();
        assert!(err.contains("matched 2 times"));

        replace_text(&args(json!({
            "path": file,
            "old_text": "cat",
            "new_text": "dog",
            "replace_all": true
        })))
        .await
        .expect("replace all");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "dog dog\n");

        let missing = replace_text(&args(json!({
            "path": file,
            "old_text": "bird",
            "new_text": "fish"
        })))
        .await
        .unwrap_err();
        assert!(missing.contains("not found"));
    }

    #[tokio::test]
    async fn execute_command_returns_output_and_exit_code() {
        let result = execute_command(&args(json!({"command": "printf hello; printf oops >&2"})))
            .await
            .expect("command");
        assert!(result.contains("Exit code: 0"));
        assert!(result.contains("hello"));
        assert!(result.contains("oops"));

        let failed = execute_command(&args(json!({"command": "exit 7"})))
            .await
            .unwrap_err();
        assert!(failed.contains("Exit code: 7"));
    }

    #[tokio::test]
    async fn resolve_model_kind_auto_uses_provider_model_list() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let base_url = format!("http://{}/v1", listener.local_addr().expect("addr"));
        let body = r#"{"data":[{"id":"custom-image-model","type":"image"},{"id":"custom-chat-model","type":"text"}]}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });

        let config = Config::default();
        let context = BuiltinToolContext {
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
        };
        let session = crate::core::providers::ProviderSession {
            api_key: "test-key".to_string(),
            base_url,
            provider_id: "image-list-provider".to_string(),
            provider_display_name: "Image List".to_string(),
            protocol: crate::core::providers::ProviderProtocol {
                auth_mode: "openai".to_string(),
                adapter: Default::default(),
                image_protocol: Some(
                    crate::core::image_generation::ImageGenerationProtocol::OpenAiImages,
                ),
            },
        };

        let image_kind = resolve_model_kind(&context, &session, "custom-image-model", None)
            .await
            .expect("image kind");
        assert_eq!(image_kind, crate::api::ModelKind::Image);
        server.await.expect("server");
    }

    #[test]
    fn html_to_text_strips_tags_scripts_and_styles() {
        let html = "<html><head><style>body{}</style></head><body><h1>Title</h1><p>Hello &amp; welcome</p><script>alert(1)</script></body></html>";
        let text = html_to_text(html);
        assert!(text.contains("Title"));
        assert!(text.contains("Hello & welcome"));
        assert!(!text.contains("alert"));
        assert!(!text.contains("body{}"));
    }
}
