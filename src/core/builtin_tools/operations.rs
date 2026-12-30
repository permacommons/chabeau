//! Implementations for local, network, and model-backed built-in tools.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::{truncate_output, BuiltinToolContext, MAX_TOOL_OUTPUT_BYTES};
use crate::api::models::{fetch_models_for_provider, sort_models};
use crate::api::neutral::FinishReason;
use crate::api::{ChatMessage, ChatRequest, ModelInfo, ModelKind};
use crate::auth::AuthManager;
use crate::core::builtin_providers::load_builtin_providers;
use crate::core::chat_stream::request_chat_completion;
use crate::core::config::data::Config;
use crate::core::image::{fit_image_for_model, inspect_image, ImageAttachment};
use crate::core::image_generation::options::ImageOptions;
use crate::core::image_generation::{
    openrouter, request_image_generation, venice, ImageGenerationParams, ImageGenerationProtocol,
};
use crate::core::model_info::ModelTarget;
use crate::core::tool_call::ToolCallOutput;
use crate::core::usage::RequestKind;
use crate::utils::path::expand_home;
use crate::utils::text::{collapse_whitespace, truncate_chars};
use tokio_util::sync::CancellationToken;

const READ_DEFAULT_LINES: usize = 500;
pub(super) const TAIL_WITH_RANGE: &str = "Specify either tail or a range of lines, not both.";
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FETCH_READ_BYTES: usize = 128 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// Identifies Chabeau to the sites it fetches. Some refuse requests without this.
const FETCH_USER_AGENT: &str = concat!(
    env!("CARGO_PKG_NAME"),
    "/",
    env!("CARGO_PKG_VERSION"),
    " (+",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);
const MAX_FETCH_ERROR_CHARS: usize = 500;
const BRAVE_OBJECTIVE_NOTE: &str =
    "[Searched with Brave, which ignores the objective. Put what matters in the query.]";
const EXA_MCP_ENDPOINT: &str = "https://mcp.exa.ai/mcp";
const BRAVE_SEARCH_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const WEB_SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
const WEB_SEARCH_DEFAULT_RESULTS: u64 = 5;
const WEB_SEARCH_MAX_RESULTS: u64 = 20;
const MAX_WEB_SEARCH_RESPONSE_BYTES: usize = 256 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_MODEL_LIST_LIMIT: usize = 50;
const MAX_MODEL_LIST_LIMIT: usize = 200;
const MAX_MODEL_DESCRIPTION_CHARS: usize = 100;
const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);
const IMAGE_TIMEOUT: Duration = Duration::from_secs(300);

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

fn resolve_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Path cannot be empty.".to_string());
    }
    let path = expand_home(trimmed);
    if path.is_absolute() {
        return Ok(path);
    }
    let cwd = std::env::current_dir()
        .map_err(|err| format!("Unable to determine working directory: {err}"))?;
    Ok(cwd.join(path))
}

pub(crate) async fn read_file(arguments: &Map<String, Value>) -> Result<String, String> {
    let raw_path = require_string(arguments, "path")?;
    let start_line = optional_positive_u64(arguments, "start_line")?.map(|value| value as usize);
    let end_line = optional_positive_u64(arguments, "end_line")?.map(|value| value as usize);
    let tail = optional_positive_u64(arguments, "tail")?.map(|value| value as usize);
    if tail.is_some() && (start_line.is_some() || end_line.is_some()) {
        return Err(TAIL_WITH_RANGE.to_string());
    }
    if let (Some(start), Some(end)) = (start_line, end_line) {
        if end < start {
            return Err(format!("end_line {end} is before start_line {start}."));
        }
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
    let (start, end) = match tail {
        Some(count) => (total.saturating_sub(count), total),
        None => {
            let start = start_line.unwrap_or(1) - 1;
            if start >= total {
                return Err(format!(
                    "start_line {} is after the end of {}, which has {total} lines.",
                    start + 1,
                    path.display()
                ));
            }
            let end = end_line.unwrap_or(start.saturating_add(READ_DEFAULT_LINES));
            (start, end.min(total))
        }
    };
    let (text, end) = whole_lines(&lines, start, end);
    let mut output = format!(
        "File: {}\nLines {}-{end} of {total}\n\n{text}",
        path.display(),
        start + 1,
    );
    if end < total && end_line != Some(end) {
        output.push_str(&format!(
            "\n[More lines follow. Continue with start_line={}.]",
            end + 1
        ));
    }
    Ok(truncate_output(&output, MAX_TOOL_OUTPUT_BYTES))
}

/// As many of these lines as fit into a result, and where they end. A single line that is too
/// long is included anyway, and cut off later.
fn whole_lines(lines: &[&str], start: usize, end: usize) -> (String, usize) {
    // Leaves space for the path and the note about the rest.
    const MAX_BYTES: usize = MAX_TOOL_OUTPUT_BYTES - 5 * 1024;
    let mut text = String::new();
    for (index, line) in lines.iter().enumerate().take(end).skip(start) {
        if index > start && text.len() + line.len() >= MAX_BYTES {
            return (text, index);
        }
        text.push_str(line);
        text.push('\n');
    }
    (text, end)
}

async fn write_file_atomic(
    path: &Path,
    content: &str,
    permissions: Option<std::fs::Permissions>,
) -> Result<(), String> {
    use std::io::Write;

    let path = path.to_path_buf();
    let content = content.to_string();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.is_dir() {
            return Err(format!(
                "Parent directory does not exist: {}",
                parent.display()
            ));
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|err| {
            format!(
                "Failed to create temporary file in {}: {err}",
                parent.display()
            )
        })?;
        temp.write_all(content.as_bytes())
            .map_err(|err| format!("Failed to write {}: {err}", path.display()))?;
        temp.as_file_mut()
            .sync_all()
            .map_err(|err| format!("Failed to sync {}: {err}", path.display()))?;
        if let Some(permissions) = permissions {
            temp.as_file().set_permissions(permissions).map_err(|err| {
                format!("Failed to set permissions for {}: {err}", path.display())
            })?;
        }
        temp.persist(&path)
            .map_err(|err| format!("Failed to write {}: {}", path.display(), err.error))?;
        Ok(())
    })
    .await
    .map_err(|err| format!("File write task failed: {err}"))?
}

async fn existing_file_metadata(path: &Path) -> Result<Option<std::fs::Metadata>, String> {
    match tokio::fs::metadata(path).await {
        Ok(metadata) => {
            if !metadata.is_file() {
                return Err(format!("Not a regular file: {}", path.display()));
            }
            Ok(Some(metadata))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!(
            "Failed to read file metadata for {}: {err}",
            path.display()
        )),
    }
}

pub(crate) async fn write_text(arguments: &Map<String, Value>) -> Result<String, String> {
    let raw_path = require_string(arguments, "path")?;
    let mode = require_string(arguments, "mode")?
        .trim()
        .to_ascii_lowercase();
    let path = resolve_path(raw_path)?;
    match mode.as_str() {
        "write" => {
            let content = require_string(arguments, "content")?;
            if content.len() > MAX_FILE_BYTES as usize {
                return Err(format!(
                    "Content is too large ({} bytes; maximum {}).",
                    content.len(),
                    MAX_FILE_BYTES
                ));
            }
            let overwrite = arguments
                .get("overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let existing = existing_file_metadata(&path).await?;
            if existing.is_some() && !overwrite {
                return Err(format!(
                    "File already exists: {} (set overwrite=true to replace it).",
                    path.display()
                ));
            }
            let existed = existing.is_some();
            let permissions = existing.map(|metadata| metadata.permissions());
            write_file_atomic(&path, content, permissions).await?;
            Ok(format!(
                "{} {} ({} bytes).",
                if existed { "Overwrote" } else { "Created" },
                path.display(),
                content.len()
            ))
        }
        "append" => {
            let content = require_string(arguments, "content")?;
            let existing = existing_file_metadata(&path).await?;
            if let Some(metadata) = existing {
                if metadata.len().saturating_add(content.len() as u64) > MAX_FILE_BYTES {
                    return Err(format!(
                        "Resulting file is too large ({} bytes; maximum {}).",
                        metadata.len().saturating_add(content.len() as u64),
                        MAX_FILE_BYTES
                    ));
                }
                let original = tokio::fs::read_to_string(&path)
                    .await
                    .map_err(|err| format!("Failed to read {}: {err}", path.display()))?;
                if original.contains('\0') {
                    return Err(format!(
                        "Refusing to append to binary file: {}",
                        path.display()
                    ));
                }
                let mut updated = original;
                updated.push_str(content);
                write_file_atomic(&path, &updated, Some(metadata.permissions())).await?;
                Ok(format!(
                    "Appended {} bytes to {} ({} bytes total).",
                    content.len(),
                    path.display(),
                    updated.len()
                ))
            } else {
                if content.len() > MAX_FILE_BYTES as usize {
                    return Err(format!(
                        "Content is too large ({} bytes; maximum {}).",
                        content.len(),
                        MAX_FILE_BYTES
                    ));
                }
                write_file_atomic(&path, content, None).await?;
                Ok(format!(
                    "Created {} ({} bytes).",
                    path.display(),
                    content.len()
                ))
            }
        }
        "replace" => {
            let old_text = require_string(arguments, "old_text")?;
            let new_text = require_string(arguments, "new_text")?;
            let replace_all = arguments
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if old_text.is_empty() {
                return Err("old_text cannot be empty.".to_string());
            }
            let metadata = existing_file_metadata(&path)
                .await?
                .ok_or_else(|| format!("File does not exist: {}", path.display()))?;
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
            if content.contains('\0') {
                return Err(format!("Refusing to edit binary file: {}", path.display()));
            }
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
            if updated.len() > MAX_FILE_BYTES as usize {
                return Err(format!(
                    "Resulting file is too large ({} bytes; maximum {}).",
                    updated.len(),
                    MAX_FILE_BYTES
                ));
            }
            write_file_atomic(&path, &updated, Some(metadata.permissions())).await?;
            Ok(format!(
                "Replaced {matches} occurrence(s) in {}.",
                path.display()
            ))
        }
        other => Err(format!("Unsupported write_text mode '{other}'.")),
    }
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
        let collapsed = collapse_whitespace(line);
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

/// The User-Agent sent when fetching URLs, or `None` if the user wants none sent.
pub(super) fn fetch_user_agent(config: &Config) -> Option<&str> {
    let configured = config.builtin_tools.fetch_user_agent.as_deref();
    Some(configured.unwrap_or(FETCH_USER_AGENT).trim()).filter(|agent| !agent.is_empty())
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
    let mut request = context.client.get(url.clone()).timeout(FETCH_TIMEOUT);
    if let Some(user_agent) = fetch_user_agent(&context.config) {
        let value = reqwest::header::HeaderValue::from_str(user_agent)
            .map_err(|_| "fetch_user_agent in config.toml is not a valid header value.")?;
        request = request.header(reqwest::header::USER_AGENT, value);
    }
    let mut response = request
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
    let mut body = Vec::new();
    let mut truncated = false;
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            // The status alone still explains a failed request.
            Err(_) if !status.is_success() => break,
            Err(err) => return Err(format!("Failed to read response body: {err}")),
        };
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
    if !status.is_success() {
        let mut error = format!("Request failed: HTTP {status}");
        let reason = truncate_chars(&collapse_whitespace(&body_text), MAX_FETCH_ERROR_CHARS);
        if !reason.is_empty() {
            error.push_str(&format!(". The site responded: {reason}"));
        }
        return Err(error);
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum WebSearchBackend {
    Exa,
    Brave(String),
}

fn choose_web_search_backend(arguments: &Map<String, Value>) -> Result<WebSearchBackend, String> {
    let requested = arguments
        .get("service")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("auto");
    match requested.to_ascii_lowercase().as_str() {
        "exa" => Ok(WebSearchBackend::Exa),
        "brave" => {
            let key = crate::core::services::resolve_service_api_key("brave")?
                .filter(|key| !key.trim().is_empty())
                .ok_or_else(|| {
                    "Brave Search API key is not configured. Set BRAVE_SEARCH_API_KEY or BRAVE_API_KEY, or add a key in Chabeau: /tools, then F2 on Web search."
                        .to_string()
                })?;
            Ok(WebSearchBackend::Brave(key))
        }
        "auto" | "" => match crate::core::services::resolve_service_api_key("brave") {
            Ok(Some(key)) if !key.trim().is_empty() => Ok(WebSearchBackend::Brave(key)),
            _ => Ok(WebSearchBackend::Exa),
        },
        other => Err(format!(
            "Unknown web search service '{other}' (use auto, exa, or brave)."
        )),
    }
}

pub(crate) async fn web_search(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    match choose_web_search_backend(arguments)? {
        WebSearchBackend::Exa => web_search_at_endpoint(context, arguments, EXA_MCP_ENDPOINT).await,
        WebSearchBackend::Brave(api_key) => {
            brave_search_at_endpoint(context, arguments, &api_key, BRAVE_SEARCH_ENDPOINT).await
        }
    }
}

pub(crate) async fn brave_search_at_endpoint(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
    api_key: &str,
    endpoint: &str,
) -> Result<String, String> {
    let query = require_string(arguments, "query")?.trim();
    if query.is_empty() {
        return Err("query cannot be empty.".to_string());
    }
    let num_results = optional_u64(arguments, "num_results")?
        .unwrap_or(WEB_SEARCH_DEFAULT_RESULTS)
        .clamp(1, WEB_SEARCH_MAX_RESULTS);
    let count = num_results.to_string();
    let response = context
        .client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/json")
        .header("X-Subscription-Token", api_key)
        .query(&[("q", query), ("count", count.as_str())])
        .timeout(WEB_SEARCH_TIMEOUT)
        .send()
        .await
        .map_err(|err| format!("Brave web search request failed: {err}"))?;
    let status = response.status();
    let body_text = response
        .text()
        .await
        .map_err(|err| format!("Failed to read Brave web search response: {err}"))?;
    if !status.is_success() {
        return Err(match status.as_u16() {
            401 | 403 => format!(
                "Brave Search rejected the API key (HTTP {}). Change it in Chabeau (/tools, then F2 on Web search) or in BRAVE_SEARCH_API_KEY.",
                status.as_u16()
            ),
            429 => format!(
                "Brave Search rate limit exceeded (HTTP {}). Try again later or reduce usage.",
                status.as_u16()
            ),
            _ => format!("Brave web search failed: HTTP {status}"),
        });
    }
    if body_text.len() > MAX_WEB_SEARCH_RESPONSE_BYTES {
        return Err(format!(
            "Brave web search response is too large ({} bytes; maximum {}).",
            body_text.len(),
            MAX_WEB_SEARCH_RESPONSE_BYTES
        ));
    }
    let results = parse_brave_search_response(&body_text, num_results)?;
    // With `auto`, the model doesn't know in advance which service it gets.
    let has_objective = arguments
        .get("objective")
        .and_then(Value::as_str)
        .is_some_and(|objective| !objective.trim().is_empty());
    Ok(if has_objective {
        format!("{BRAVE_OBJECTIVE_NOTE}\n\n{results}")
    } else {
        results
    })
}

fn parse_brave_search_response(body: &str, limit: u64) -> Result<String, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| format!("Invalid Brave web search response: {err}"))?;
    let results = value
        .pointer("/web/results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if results.is_empty() {
        return Err("Brave web search returned no results.".to_string());
    }
    let mut rendered = Vec::new();
    for result in results.iter().take(limit as usize) {
        let title = result
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("(untitled)");
        let url = result
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("(no url)");
        let mut lines = vec![format!("Title: {title}"), format!("URL: {url}")];
        if let Some(age) = result
            .get("page_age")
            .and_then(Value::as_str)
            .or_else(|| result.get("age").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("Published: {age}"));
        }
        if let Some(description) = result
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            lines.push(format!("Description: {description}"));
        }
        rendered.push(lines.join("\n"));
    }
    if rendered.is_empty() {
        return Err("Brave web search returned no results.".to_string());
    }
    Ok(truncate_output(
        &rendered.join("\n\n---\n\n"),
        MAX_TOOL_OUTPUT_BYTES,
    ))
}

pub(crate) async fn web_search_at_endpoint(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
    endpoint: &str,
) -> Result<String, String> {
    let query = require_string(arguments, "query")?.trim();
    if query.is_empty() {
        return Err("query cannot be empty.".to_string());
    }
    let objective = arguments
        .get("objective")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            format!("Find authoritative, relevant, up-to-date sources for: {query}")
        });
    let num_results = optional_u64(arguments, "num_results")?
        .unwrap_or(WEB_SEARCH_DEFAULT_RESULTS)
        .clamp(1, WEB_SEARCH_MAX_RESULTS);
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "web_search_exa",
            "arguments": {
                "query": query,
                "objective": objective,
                "numResults": num_results,
            }
        }
    });
    let response = context
        .client
        .post(endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .timeout(WEB_SEARCH_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|err| format!("Exa web search request failed: {err}"))?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body_text = response
        .text()
        .await
        .map_err(|err| format!("Failed to read Exa web search response: {err}"))?;
    if !status.is_success() {
        if status.as_u16() == 403 {
            return Err(
                "Exa anonymous web search was refused (HTTP 403). Keyless Exa access requires a direct IPv4 connection without a proxy; otherwise configure an API key or use another search method."
                    .to_string(),
            );
        }
        return Err(format!("Exa web search failed: HTTP {status}"));
    }
    if body_text.len() > MAX_WEB_SEARCH_RESPONSE_BYTES {
        return Err(format!(
            "Exa web search response is too large ({} bytes; maximum {}).",
            body_text.len(),
            MAX_WEB_SEARCH_RESPONSE_BYTES
        ));
    }
    extract_exa_search_text(&body_text, &content_type)
}

fn process_exa_rpc_value(value: &Value) -> Result<String, String> {
    if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| error.as_str())
            .unwrap_or("unknown error");
        return Err(format!("Exa web search error: {message}"));
    }
    let result = value
        .get("result")
        .ok_or_else(|| "Exa web search response has no result.".to_string())?;
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for block in content {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    parts.push(text.to_string());
                }
            }
        }
    }
    if parts.is_empty() {
        if let Some(text) = result.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                parts.push(text.to_string());
            }
        }
    }
    let text = parts.join("\n\n").trim().to_string();
    if is_error {
        return Err(if text.is_empty() {
            "Exa web search returned an error.".to_string()
        } else {
            text
        });
    }
    if text.is_empty() {
        return Err("Exa web search returned no results.".to_string());
    }
    Ok(truncate_output(&text, MAX_TOOL_OUTPUT_BYTES))
}

fn extract_exa_search_text(body: &str, content_type: &str) -> Result<String, String> {
    if content_type
        .to_ascii_lowercase()
        .contains("text/event-stream")
    {
        let normalized = body.replace("\r\n", "\n");
        for event in normalized.split("\n\n") {
            let mut data_lines = Vec::new();
            for line in event.lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    data_lines.push(data.trim_start());
                }
            }
            if data_lines.is_empty() {
                continue;
            }
            let payload = data_lines.join("\n");
            let payload = payload.trim();
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(payload) {
                if value.get("result").is_some() || value.get("error").is_some() {
                    return process_exa_rpc_value(&value);
                }
            }
        }
        return Err("Exa web search returned no JSON-RPC result in its event stream.".to_string());
    }
    let value: Value = serde_json::from_str(body)
        .map_err(|err| format!("Invalid Exa web search response: {err}"))?;
    process_exa_rpc_value(&value)
}

fn current_or_default_provider(context: &BuiltinToolContext) -> Option<String> {
    if !context.provider_name.trim().is_empty() {
        Some(context.provider_name.trim().to_string())
    } else {
        context
            .config
            .default_provider
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }
}

fn parse_pagination(arguments: &Map<String, Value>) -> Result<(usize, usize), String> {
    let limit = optional_u64(arguments, "limit")?
        .map(|value| usize::try_from(value).unwrap_or(MAX_MODEL_LIST_LIMIT))
        .unwrap_or(DEFAULT_MODEL_LIST_LIMIT)
        .clamp(1, MAX_MODEL_LIST_LIMIT);
    let offset = optional_u64(arguments, "offset")?
        .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
        .unwrap_or(0);
    Ok((limit, offset))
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

pub(crate) async fn models(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    if !context.config.builtin_tools.cross_provider_access {
        if arguments.contains_key("resource") || arguments.contains_key("provider") {
            return Err(
                "Cross-provider access is not enabled; only the current provider is available."
                    .to_string(),
            );
        }
        let provider = current_or_default_provider(context)
            .ok_or_else(|| "No current or default provider is selected.".to_string())?;
        return list_models_for_provider(context, &provider, arguments).await;
    }

    let resource = arguments
        .get("resource")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("models");
    match resource.to_ascii_lowercase().as_str() {
        "models" => {
            let provider = arguments
                .get("provider")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .or_else(|| current_or_default_provider(context))
                .ok_or_else(|| "No current or default provider is selected.".to_string())?;
            list_models_for_provider(context, &provider, arguments).await
        }
        "providers" => {
            if arguments
                .get("provider")
                .and_then(Value::as_str)
                .map(str::trim)
                .is_some_and(|value| !value.is_empty())
            {
                return Err("provider cannot be used with resource=\"providers\".".to_string());
            }
            list_providers_page(context, arguments)
        }
        other => Err(format!(
            "Unknown models resource '{other}' (use models or providers)."
        )),
    }
}

fn list_providers_page(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let (limit, offset) = parse_pagination(arguments)?;
    let mut providers: Vec<(String, String, String, bool)> = Vec::new();
    for provider in load_builtin_providers() {
        providers.push((provider.id, provider.display_name, provider.base_url, false));
    }
    for provider in context.config.list_custom_providers() {
        providers.push((
            provider.id.clone(),
            provider.display_name.clone(),
            provider.base_url.clone(),
            true,
        ));
    }
    let total = providers.len();
    let active = context.provider_name.trim();
    let default_provider = context
        .config
        .default_provider
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let selected = &providers[start..end];
    let returned = selected.len();

    let mut output = format!(
        "Available providers: {} total\nDefault provider: {}\nPage: offset {} • limit {} (default {}) • returning {}\n",
        total,
        default_provider.unwrap_or("(none configured)"),
        start,
        limit,
        DEFAULT_MODEL_LIST_LIMIT,
        returned,
    );
    if selected.is_empty() {
        if start >= total {
            output.push_str(&format!(
                "\nNo providers at offset {} (total {}).\n",
                start, total
            ));
        }
    } else {
        output.push('\n');
        for (id, display_name, base_url, custom) in selected {
            let mut markers = Vec::new();
            if id.eq_ignore_ascii_case(active) {
                markers.push("current");
            }
            if default_provider.is_some_and(|default| id.eq_ignore_ascii_case(default)) {
                markers.push("default");
            }
            let mut line = format!("- {id} — {display_name} ({base_url})");
            if *custom {
                line.push_str(" (custom)");
            }
            if !markers.is_empty() {
                line.push_str(&format!(" [{}]", markers.join(", ")));
            }
            if let Some(default_model) = context.config.get_default_model(id) {
                line.push_str(&format!(" — default model: {default_model}"));
            }
            output.push_str(&line);
            output.push('\n');
        }
    }
    output.push_str(&page_footer("providers", start, returned, total));
    Ok(truncate_output(&output, MAX_TOOL_OUTPUT_BYTES))
}

/// Closing line of a paginated listing of `noun`.
fn page_footer(noun: &str, start: usize, returned: usize, total: usize) -> String {
    let next_offset = start.saturating_add(returned);
    if next_offset < total {
        format!(
            "Next page: offset={next_offset} ({} remaining).\n",
            total - next_offset
        )
    } else if start < total || total == 0 {
        format!("No more {noun}.\n")
    } else {
        String::new()
    }
}

/// Fetch a provider's model list, bounded by [`MODELS_TIMEOUT`].
async fn fetch_models(
    context: &BuiltinToolContext,
    session: &crate::core::providers::ProviderSession,
) -> Result<Vec<ModelInfo>, String> {
    let provider = &session.provider_id;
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
    Ok(response.data)
}

async fn list_models_for_provider(
    context: &BuiltinToolContext,
    provider: &str,
    arguments: &Map<String, Value>,
) -> Result<String, String> {
    let (limit, offset) = parse_pagination(arguments)?;
    let session = resolve_provider(context, provider)?;
    let mut models = fetch_models(context, &session).await?;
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
    let needs_image_options = session.protocol.image_protocol
        == Some(ImageGenerationProtocol::OpenRouterImages)
        && models[start..end]
            .iter()
            .any(|model| model.kind().is_image());
    let image_options = if needs_image_options {
        openrouter::fetch_model_options(&context.client, &session).await
    } else {
        Some(Default::default())
    };
    let options_note = match image_options {
        Some(_) => "",
        None => "The options of image models couldn't be loaded.\n",
    };
    let image_options = image_options.unwrap_or_default();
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
        if session
            .protocol
            .image_protocol
            .is_some_and(|protocol| protocol.supports_editing(model))
        {
            line.push_str(" [image-edit]");
        }
        let options = match session.protocol.image_protocol {
            Some(ImageGenerationProtocol::Venice) => venice::describe_model_options(model),
            _ => image_options.get(&model.id).cloned(),
        };
        if let Some(options) = options {
            line.push_str(&format!(" {{{options}}}"));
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

    let mut output = format!(
        "Models for {} ({}): {} total\nDefault model: {}\nPage: offset {} • limit {} (default {}) • returning {}\n{options_note}",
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
    output.push_str(&page_footer("models", start, returned, total));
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
}

/// Find a model in its provider's model list. Returns `None` when it is not
/// listed or the list cannot be fetched.
async fn fetch_model_info(
    context: &BuiltinToolContext,
    session: &crate::core::providers::ProviderSession,
    model: &str,
) -> Option<ModelInfo> {
    fetch_models(context, session)
        .await
        .ok()?
        .into_iter()
        .find(|info| info.id.eq_ignore_ascii_case(model))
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
    let Some(image_protocol) = session.protocol.image_protocol else {
        return Ok(ModelKind::Chat);
    };

    if let Some(info) = fetch_model_info(context, session, model).await {
        if image_protocol.requires_source_image(&info) {
            return Err(format!(
                "Model '{model}' only edits existing images; pass their ids in input_images."
            ));
        }
        return Ok(info.kind());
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
    options: Option<&Map<String, Value>>,
) -> Result<ToolCallOutput, String> {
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
        input_images: context.input_images.clone(),
        options: ImageOptions {
            venice_safe_mode: context.config.venice_safe_mode.unwrap_or(false),
            values: options.cloned().unwrap_or_default(),
            style_references: context.style_references.clone(),
        },
        cancel_token: CancellationToken::new(),
        stream_id: 0,
    };
    let operation = if params.input_images.is_empty() {
        "generation"
    } else {
        "editing"
    };
    let images = tokio::time::timeout(IMAGE_TIMEOUT, request_image_generation(&params))
        .await
        .map_err(|_| format!("Timed out waiting for image model {provider}/{model}."))?
        .map_err(|err| format!("Image {operation} with {provider}/{model} failed: {err}"))?;
    let summary = if params.input_images.is_empty() {
        format!("Generated {} image(s)", images.len())
    } else {
        format!(
            "Edited {} source image(s) into {} new image(s)",
            params.input_images.len(),
            images.len()
        )
    };
    let mut content = vec![json!({
        "type": "text",
        "text": format!(
            "{summary} with {provider}/{model}; images are attached to this tool result and shown in the transcript."
        )
    })];
    for image in images {
        content.push(json!({
            "type": "image",
            "data": image.data,
            "mimeType": image.mime_type,
            "alt": image.alt,
        }));
    }
    Ok(ToolCallOutput::Structured(
        json!({
            "content": content,
            "isError": false,
        })
        .to_string(),
    ))
}

pub(crate) async fn view_image(context: &BuiltinToolContext) -> Result<ToolCallOutput, String> {
    let images = context.input_images.clone();
    if images.is_empty() {
        return Err("images must name at least one image id.".to_string());
    }
    let model_info = fetch_model_info(context, &context.active_provider, &context.model).await;
    match model_info.and_then(|info| info.image_input_limit()) {
        Some(0) => {
            return Err(format!(
                "The current model '{}' cannot view images.",
                context.model
            ));
        }
        Some(limit) if context.images_in_context + images.len() > limit => {
            return Err(format!(
                "The current model '{}' accepts at most {limit} image(s) per turn; {} already shown.",
                context.model, context.images_in_context
            ));
        }
        _ => {}
    }

    tokio::task::spawn_blocking(move || {
        let mut text = format!("Showing {} image(s):", images.len());
        let mut fitted_images = Vec::with_capacity(images.len());
        for image in &images {
            let (id, fitted) = fit_viewed_image(image)?;
            text.push_str(&format!("\n- {id}"));
            if let (Ok(source), Ok(shown)) = (inspect_image(image), inspect_image(&fitted)) {
                text.push_str(&format!(" ({}x{}", source.width, source.height));
                if (source.width, source.height) != (shown.width, shown.height) {
                    text.push_str(&format!(
                        ", scaled to {}x{} for viewing",
                        shown.width, shown.height
                    ));
                }
                text.push(')');
            }
            // Scaling changes the content hash, so label the copy with the
            // original id.
            fitted_images.push(fitted.with_alt(id));
        }
        Ok(ToolCallOutput::ModelImages {
            text,
            images: fitted_images,
        })
    })
    .await
    .map_err(|err| format!("Preparing images failed: {err}"))?
}

fn fit_viewed_image(image: &ImageAttachment) -> Result<(String, ImageAttachment), String> {
    let id = image
        .reference_id()
        .ok_or_else(|| "Image could not be read.".to_string())?;
    let fitted = fit_image_for_model(image)
        .map_err(|err| format!("Image '{id}' could not be prepared for viewing: {err}"))?;
    Ok((id, fitted))
}

pub(crate) async fn run_prompt(
    context: &BuiltinToolContext,
    arguments: &Map<String, Value>,
) -> Result<ToolCallOutput, String> {
    let provider = match arguments
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(provider) => {
            if !context.config.builtin_tools.cross_provider_access {
                return Err(
                    "Cross-provider access is not enabled; only the current provider can be used."
                        .to_string(),
                );
            }
            provider.to_string()
        }
        None => current_or_default_provider(context)
            .ok_or_else(|| "No current or default provider is selected.".to_string())?,
    };
    let model = require_string(arguments, "model")?.trim();
    let prompt = require_string(arguments, "prompt")?;
    if model.is_empty() || prompt.trim().is_empty() {
        return Err("model and prompt cannot be empty.".to_string());
    }
    let session = resolve_provider(context, &provider)?;
    let requested_kind = requested_model_kind(arguments)?;
    let kind = if context.input_images.is_empty() {
        resolve_model_kind(context, &session, model, requested_kind).await?
    } else if requested_kind == Some(ModelKind::Chat) {
        return Err("input_images requires an image model, not model_kind=\"chat\".".to_string());
    } else {
        ModelKind::Image
    };
    let options = arguments.get("image_options").and_then(Value::as_object);
    let options = options.filter(|options| !options.is_empty());
    if kind.is_image() {
        return run_image_prompt(context, &session, &provider, model, prompt, options).await;
    }
    if options.is_some() {
        return Err(format!(
            "image_options need an image model, which '{model}' isn't."
        ));
    }
    let request = ChatRequest {
        model: model.to_string(),
        messages: vec![ChatMessage::user(prompt)],
        max_tokens: session.protocol.max_output_tokens.map(i64::from),
        ..Default::default()
    };
    let target = ModelTarget {
        client: context.client.clone(),
        base_url: session.base_url,
        api_key: session.api_key,
        auth_mode: session.protocol.auth_mode,
        adapter: session.protocol.adapter,
        model: model.to_string(),
    };
    let completion = tokio::time::timeout(
        PROMPT_TIMEOUT,
        request_chat_completion(
            &target,
            request,
            context
                .usage_log
                .track(&provider, model, RequestKind::RunPrompt),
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
    let mut output = truncate_output(content, MAX_TOOL_OUTPUT_BYTES);
    if let Some(notice) = completion
        .finish_reason
        .as_deref()
        .and_then(|reason| FinishReason::parse(reason).incomplete_notice())
    {
        output.push_str(&format!("\n\n[{notice}]"));
    }
    Ok(ToolCallOutput::Text(output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::builtin_tools::tests::test_context;
    use crate::core::config::data::Config;
    use crate::utils::test_utils::{mock_http_ok, reply_to_mock_http_get, TestEnvVarGuard};
    use serde_json::json;
    use tempfile::TempDir;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[tokio::test]
    async fn read_file_returns_the_requested_lines() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("sample.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\n").expect("write");
        let read = |options: Value| {
            let mut arguments = args(options);
            arguments.insert("path".into(), json!(file));
            async move { read_file(&arguments).await }
        };

        for (options, expected) in [
            (json!({}), "Lines 1-4 of 4\n\none\ntwo\nthree\nfour\n"),
            (json!({"end_line": 2}), "Lines 1-2 of 4\n\none\ntwo\n"),
            (
                json!({"start_line": 2, "end_line": 3}),
                "Lines 2-3 of 4\n\ntwo\nthree\n",
            ),
            (
                json!({"start_line": 3, "end_line": 99}),
                "Lines 3-4 of 4\n\nthree\nfour\n",
            ),
            (json!({"tail": 2}), "Lines 3-4 of 4\n\nthree\nfour\n"),
        ] {
            let output = read(options).await.unwrap();
            assert!(output.ends_with(expected), "{output}");
        }
        for (options, problem) in [
            (json!({"start_line": 2, "tail": 2}), TAIL_WITH_RANGE),
            (
                json!({"start_line": 3, "end_line": 2}),
                "before start_line 3",
            ),
            (json!({"start_line": 5}), "has 4 lines"),
        ] {
            let err = read(options).await.unwrap_err();
            assert!(err.contains(problem), "{err}");
        }
    }

    #[tokio::test]
    async fn long_files_can_be_read_in_parts() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("long.txt");
        let line_count = 2 * READ_DEFAULT_LINES;
        // The second half is too large for one result.
        let lines: Vec<String> = (1..=line_count)
            .map(|n| match n > READ_DEFAULT_LINES {
                true => format!("{n} {}", "ä".repeat(100)),
                false => n.to_string(),
            })
            .collect();
        std::fs::write(&file, lines.join("\n")).unwrap();

        let (mut start, mut seen, mut parts) = (1, Vec::new(), 0);
        loop {
            let arguments = args(json!({"path": file, "start_line": start}));
            let output = read_file(&arguments).await.unwrap();
            assert!(output.len() <= MAX_TOOL_OUTPUT_BYTES && !output.contains("truncated"));
            let (_, text) = output.split_once("\n\n").unwrap();
            let (text, note) = text.split_once("\n\n[").unwrap_or((text.trim_end(), ""));
            seen.extend(text.lines().map(str::to_owned));
            parts += 1;
            match note.split_once("start_line=") {
                Some((_, next)) => start = next.trim_end_matches(".]").parse().unwrap(),
                None => break,
            }
        }
        assert_eq!(seen, lines);
        assert!(parts > 2);
    }

    #[test]
    fn paths_can_start_at_the_home_directory() {
        let home = directories::BaseDirs::new()
            .unwrap()
            .home_dir()
            .to_path_buf();
        assert_eq!(resolve_path("~/a/b.txt").unwrap(), home.join("a/b.txt"));
        assert_eq!(resolve_path("~").unwrap(), home);
        assert!(resolve_path("~other/a").unwrap().ends_with("~other/a"));
    }

    #[tokio::test]
    async fn write_text_handles_write_overwrite_append_and_replace() {
        let dir = TempDir::new().expect("tempdir");
        let file = dir.path().join("sample.txt");

        write_text(&args(json!({
            "path": file,
            "mode": "write",
            "content": "first\n"
        })))
        .await
        .expect("create");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first\n");

        let exists = write_text(&args(json!({
            "path": file,
            "mode": "write",
            "content": "second\n"
        })))
        .await
        .unwrap_err();
        assert!(exists.contains("already exists"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first\n");

        write_text(&args(json!({
            "path": file,
            "mode": "write",
            "content": "second\n",
            "overwrite": true
        })))
        .await
        .expect("overwrite");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second\n");

        write_text(&args(json!({
            "path": file,
            "mode": "append",
            "content": "third\n"
        })))
        .await
        .expect("append");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "second\nthird\n");

        write_text(&args(json!({
            "path": &dir.path().join("new.txt"),
            "mode": "append",
            "content": "created\n"
        })))
        .await
        .expect("append creates");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("new.txt")).unwrap(),
            "created\n"
        );

        std::fs::write(&file, "cat cat\n").expect("write");
        let ambiguous = write_text(&args(json!({
            "path": file,
            "mode": "replace",
            "old_text": "cat",
            "new_text": "dog"
        })))
        .await
        .unwrap_err();
        assert!(ambiguous.contains("matched 2 times"));

        write_text(&args(json!({
            "path": file,
            "mode": "replace",
            "old_text": "cat",
            "new_text": "dog",
            "replace_all": true
        })))
        .await
        .expect("replace all");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "dog dog\n");

        let missing = write_text(&args(json!({
            "path": file,
            "mode": "replace",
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
        let reply = mock_http_ok("application/json", body);
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });

        let context = test_context(Config::default());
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
                max_output_tokens: None,
                max_context_tokens: None,
                caching: Default::default(),
            },
        };

        let image_kind = resolve_model_kind(&context, &session, "custom-image-model", None)
            .await
            .expect("image kind");
        assert_eq!(image_kind, crate::api::ModelKind::Image);
        server.await.expect("server");
    }

    #[test]
    fn exa_search_response_handles_json_errors_and_empty_results() {
        let error = extract_exa_search_text(
            r#"{"jsonrpc":"2.0","id":1,"error":{"message":"rate limited"}}"#,
            "application/json",
        )
        .unwrap_err();
        assert!(error.contains("rate limited"));

        let is_error = extract_exa_search_text(
            r#"{"jsonrpc":"2.0","id":1,"result":{"isError":true,"content":[{"type":"text","text":"bad query"}]}}"#,
            "application/json",
        )
        .unwrap_err();
        assert_eq!(is_error, "bad query");

        let empty = extract_exa_search_text(
            r#"{"jsonrpc":"2.0","id":1,"result":{"content":[]}}"#,
            "application/json",
        )
        .unwrap_err();
        assert!(empty.contains("no results"));
    }

    #[test]
    fn web_search_backend_auto_prefers_configured_brave() {
        let mut env = TestEnvVarGuard::new();
        env.remove_var("BRAVE_SEARCH_API_KEY");
        env.remove_var("BRAVE_API_KEY");
        let empty = Map::new();
        assert_eq!(
            choose_web_search_backend(&empty).unwrap(),
            WebSearchBackend::Exa
        );
        let exa_args = Map::from_iter([("service".to_string(), Value::String("exa".to_string()))]);
        assert_eq!(
            choose_web_search_backend(&exa_args).unwrap(),
            WebSearchBackend::Exa
        );
        let brave_args =
            Map::from_iter([("service".to_string(), Value::String("brave".to_string()))]);
        assert!(choose_web_search_backend(&brave_args).is_err());

        env.set_var("BRAVE_SEARCH_API_KEY", "secret-key");
        assert_eq!(
            choose_web_search_backend(&empty).unwrap(),
            WebSearchBackend::Brave("secret-key".to_string())
        );
        assert_eq!(
            choose_web_search_backend(&brave_args).unwrap(),
            WebSearchBackend::Brave("secret-key".to_string())
        );
        assert_eq!(
            choose_web_search_backend(&exa_args).unwrap(),
            WebSearchBackend::Exa
        );
    }

    #[tokio::test]
    async fn brave_search_sends_api_key_and_parses_results() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener");
        let address = listener.local_addr().expect("addr");
        let body = r#"{"web":{"results":[
            {"title":"Result A","url":"https://a.example","description":"Desc A","page_age":"2026-01-01"},
            {"title":"Result B","url":"https://b.example","description":"Desc B"}
        ]}}"#;
        let reply = mock_http_ok("application/json", body);
        let server = tokio::spawn(async move { reply_to_mock_http_get(&listener, &reply).await });
        let context = test_context(Config::default());
        let arguments = json!({"query": "rust search", "num_results": 2});
        let endpoint = format!("http://{address}/res/v1/web/search");
        let output = brave_search_at_endpoint(
            &context,
            arguments.as_object().expect("object"),
            "test-key",
            &endpoint,
        )
        .await
        .expect("brave result");
        let headers = server.await.expect("server");
        assert!(headers.starts_with("GET /res/v1/web/search?"));
        assert!(headers.contains("q=rust"));
        assert!(headers.contains("count=2"));
        assert!(headers
            .to_ascii_lowercase()
            .contains("x-subscription-token: test-key"));
        assert!(output.contains("Title: Result A"));
        assert!(output.contains("URL: https://a.example"));
        assert!(output.contains("Published: 2026-01-01"));
        assert!(output.contains("Desc B"));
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
