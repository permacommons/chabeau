//! Built-in toolbox: lightweight, in-process tools alongside MCP.
//!
//! Built-in tools reuse the MCP tool-call pipeline for permissions, transcript
//! results, inspection, and persistence, but skip MCP transport, handshakes,
//! caching, resources, and prompts.

mod memory;
mod operations;

use std::sync::LazyLock;

use serde_json::{json, Value};

use crate::api::{ChatToolDefinition, ChatToolFunction};
use crate::core::app::session::ToolCallRequest;
use crate::core::config::data::Config;

pub const BUILTIN_TOOLS_SERVER_ID: &str = "builtin";
pub const BUILTIN_TOOL_PREFIX: &str = "builtin_";

pub const READ_FILE_TOOL: &str = "builtin_read_file";
pub const REPLACE_TEXT_TOOL: &str = "builtin_replace_text";
pub const EXECUTE_COMMAND_TOOL: &str = "builtin_execute_command";
pub const FETCH_URL_TOOL: &str = "builtin_fetch_url";
pub const LIST_PROVIDERS_TOOL: &str = "builtin_list_providers";
pub const LIST_MODELS_TOOL: &str = "builtin_list_models";
pub const RUN_PROMPT_TOOL: &str = "builtin_run_prompt";
pub const MEMORY_READ_TOOL: &str = "builtin_memory_read";
pub const MEMORY_WRITE_TOOL: &str = "builtin_memory_write";
pub const MEMORY_LIST_TOOL: &str = "builtin_memory_list";

pub(crate) const MAX_TOOL_OUTPUT_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone)]
pub struct BuiltinToolSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub label: &'static str,
    pub group: &'static str,
    pub summary: &'static str,
    pub description: &'static str,
    pub warning: Option<&'static str>,
    pub parameters: Value,
}

impl BuiltinToolSpec {
    pub fn inspect_text(&self) -> String {
        let warning = self
            .warning
            .map(|warning| format!("⚠ {warning}\n\n"))
            .unwrap_or_default();
        format!(
            "{warning}Tool: {} ({})\nModel name: {}\nGroup: {}\n\n{}\n\nArguments schema:\n{}",
            self.label,
            self.id,
            self.name,
            self.group,
            self.description,
            serde_json::to_string_pretty(&self.parameters)
                .unwrap_or_else(|_| self.parameters.to_string())
        )
    }
}

static TOOL_SPECS: LazyLock<Vec<BuiltinToolSpec>> = LazyLock::new(|| {
    vec![
        BuiltinToolSpec {
            id: "read_file",
            name: READ_FILE_TOOL,
            label: "Read file",
            group: "Files",
            summary: "Read a local text file, optionally limited with head or tail lines.",
            warning: None,
            description: "Read a text file from the local filesystem. Use `head` or `tail` to limit the number of returned lines.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the file to read (relative paths resolve from the session working directory)."
                    },
                    "head": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 10000,
                        "description": "Return only the first N lines."
                    },
                    "tail": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 10000,
                        "description": "Return only the last N lines."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "replace_text",
            name: REPLACE_TEXT_TOOL,
            label: "Replace text",
            group: "Files",
            summary: "Replace exact text in a local file.",
            warning: None,
            description: "Replace exact text in a local text file. Fails if the old text is missing or matches more than once unless `replace_all` is true.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["path", "old_text", "new_text"],
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to the file to edit."
                    },
                    "old_text": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Exact text to find."
                    },
                    "new_text": {
                        "type": "string",
                        "description": "Replacement text."
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "Replace every occurrence instead of requiring exactly one match."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "execute_command",
            name: EXECUTE_COMMAND_TOOL,
            label: "Execute command",
            group: "System & web",
            summary: "Run a shell command and return its exit code, stdout, and stderr.",
            warning: Some("DANGEROUS: Runs arbitrary shell commands with your user permissions."),
            description: "Run a shell command in the session working directory and return its exit code, stdout, and stderr. Set interactive=true for commands that need a terminal (such as sudo or ssh); this hands the terminal to the command and uses the normal tool permission policy.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["command"],
                "properties": {
                    "command": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Shell command to execute."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Optional working directory (relative paths resolve from the session working directory)."
                    },
                    "interactive": {
                        "type": "boolean",
                        "description": "Hand over the terminal and run the command in an interactive PTY. Use for sudo, ssh, or other TTY prompts; the user interacts directly and normal tool approval/YOLO rules apply."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "fetch_url",
            name: FETCH_URL_TOOL,
            label: "Fetch URL",
            group: "System & web",
            summary: "Fetch an HTTP(S) URL and return its response as text.",
            warning: None,
            description: "Fetch an HTTP(S) URL and return its response body as text. HTML responses are reduced to readable text.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["url"],
                "properties": {
                    "url": {
                        "type": "string",
                        "minLength": 1,
                        "description": "HTTP or HTTPS URL to fetch."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "list_providers",
            name: LIST_PROVIDERS_TOOL,
            label: "List providers",
            group: "Models",
            summary: "List configured model providers and mark the active provider.",
            warning: None,
            description: "List model providers configured in Chabeau and mark the active provider.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }),
        },
        BuiltinToolSpec {
            id: "list_models",
            name: LIST_MODELS_TOOL,
            label: "List models",
            group: "Models",
            summary: "List models available from a configured provider, with limit/offset pagination.",
            warning: None,
            description: "List models available from a configured provider. Defaults to the current provider; marks the default and current model and supports limit/offset pagination.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "provider": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Optional provider id to query. Defaults to the current provider."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200,
                        "description": "Maximum models to return in this page (default: 50, max: 200)."
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Number of models to skip for pagination (default: 0)."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "run_prompt",
            name: RUN_PROMPT_TOOL,
            label: "Run prompt",
            group: "Models",
            summary: "Send a one-shot prompt to another provider/model and return its response or image.",
            warning: None,
            description: "Send a one-shot prompt to another configured provider/model and return the text response. If the target is an image model, generate images with the prompt and attach them to the tool result. The nested call has no tools and no conversation history.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["provider", "model", "prompt"],
                "properties": {
                    "provider": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Provider id to use."
                    },
                    "model": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Model id to use."
                    },
                    "prompt": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Prompt text to send, or image description for image models."
                    },
                    "model_kind": {
                        "type": "string",
                        "enum": ["auto", "chat", "image"],
                        "description": "Optional model kind override. Defaults to auto, which detects image models from config and the provider model list."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "memory_read",
            name: MEMORY_READ_TOOL,
            label: "Read memory",
            group: "Memory",
            summary: "Read a value from global key/value memory.",
            warning: None,
            description: "Read a value from Chabeau's global key/value memory.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["key"],
                "properties": {
                    "key": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Memory key to read."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "memory_write",
            name: MEMORY_WRITE_TOOL,
            label: "Write memory",
            group: "Memory",
            summary: "Add or replace a value in global key/value memory.",
            warning: None,
            description: "Add or replace a value in Chabeau's global key/value memory.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["key", "value"],
                "properties": {
                    "key": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Memory key to store."
                    },
                    "value": {
                        "type": "string",
                        "description": "Value to store for the key."
                    }
                }
            }),
        },
        BuiltinToolSpec {
            id: "memory_list",
            name: MEMORY_LIST_TOOL,
            label: "List memory keys",
            group: "Memory",
            summary: "List keys stored in global memory.",
            warning: None,
            description: "List the keys currently stored in Chabeau's global key/value memory.",
            parameters: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {}
            }),
        },
    ]
});

pub fn tool_specs() -> &'static [BuiltinToolSpec] {
    TOOL_SPECS.as_slice()
}

pub fn find_spec_by_id(id: &str) -> Option<&'static BuiltinToolSpec> {
    tool_specs()
        .iter()
        .find(|spec| spec.id.eq_ignore_ascii_case(id.trim()))
}

pub fn find_spec_by_model_name(name: &str) -> Option<&'static BuiltinToolSpec> {
    tool_specs()
        .iter()
        .find(|spec| spec.name.eq_ignore_ascii_case(name.trim()))
}

pub fn is_builtin_tool_name(name: &str) -> bool {
    find_spec_by_model_name(name).is_some()
}

pub fn canonical_enabled_ids(enabled: &[String]) -> Vec<String> {
    tool_specs()
        .iter()
        .filter(|spec| {
            enabled
                .iter()
                .any(|candidate| candidate.trim().eq_ignore_ascii_case(spec.id))
        })
        .map(|spec| spec.id.to_string())
        .collect()
}

pub fn is_id_enabled(enabled: &[String], id: &str) -> bool {
    enabled
        .iter()
        .any(|candidate| candidate.trim().eq_ignore_ascii_case(id.trim()))
}

pub fn enabled_specs(enabled: &[String]) -> Vec<&'static BuiltinToolSpec> {
    tool_specs()
        .iter()
        .filter(|spec| is_id_enabled(enabled, spec.id))
        .collect()
}

pub fn definitions(enabled: &[String]) -> Vec<ChatToolDefinition> {
    enabled_specs(enabled)
        .into_iter()
        .map(|spec| ChatToolDefinition {
            kind: "function".to_string(),
            function: ChatToolFunction {
                name: spec.name.to_string(),
                description: Some(match spec.warning {
                    Some(warning) => format!("[Built-in] {warning} {}", spec.description),
                    None => format!("[Built-in] {}", spec.description),
                }),
                parameters: spec.parameters.clone(),
            },
        })
        .collect()
}

pub fn enabled_for_config(config: &Config) -> Vec<&'static BuiltinToolSpec> {
    enabled_specs(&config.builtin_tools.enabled)
}

pub fn validate_arguments(spec: &BuiltinToolSpec, arguments: &Value) -> Result<(), String> {
    let validator = crate::mcp::client::build_tool_schema_validator(&spec.parameters)?;
    let errors: Vec<String> = validator
        .iter_errors(arguments)
        .map(|error| error.to_string())
        .collect();
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    if spec.id == "read_file"
        && arguments.get("head").is_some_and(|value| !value.is_null())
        && arguments.get("tail").is_some_and(|value| !value.is_null())
    {
        return Err("Specify either head or tail, not both.".to_string());
    }
    Ok(())
}

pub fn builtin_preamble() -> &'static str {
    include_str!("../../builtins/builtin-tools-preamble.md")
}

pub fn error_payload(message: &str) -> String {
    json!({
        "isError": true,
        "error": message,
    })
    .to_string()
}

#[derive(Clone)]
pub struct BuiltinToolContext {
    pub config: Config,
    pub client: reqwest::Client,
    pub provider_name: String,
    pub model: String,
    pub model_kind: crate::api::ModelKind,
    pub active_provider: crate::core::providers::ProviderSession,
}

pub async fn execute_tool(context: &BuiltinToolContext, request: &ToolCallRequest) -> String {
    let Some(spec) = find_spec_by_model_name(&request.tool_name) else {
        return error_payload(&format!("Unknown built-in tool: {}", request.tool_name));
    };
    let arguments = request.arguments.clone().unwrap_or_default();
    let result = match spec.id {
        "read_file" => operations::read_file(&arguments).await,
        "replace_text" => operations::replace_text(&arguments).await,
        "execute_command" => operations::execute_command(&arguments).await,
        "fetch_url" => operations::fetch_url(context, &arguments).await,
        "list_providers" => operations::list_providers(context, &arguments).await,
        "list_models" => operations::list_models(context, &arguments).await,
        "run_prompt" => operations::run_prompt(context, &arguments).await,
        "memory_read" => memory::memory_read(&arguments).await,
        "memory_write" => memory::memory_write(&arguments).await,
        "memory_list" => memory::memory_list(&arguments).await,
        _ => Err(format!("Unknown built-in tool: {}", spec.name)),
    };
    match result {
        Ok(output) => output,
        Err(error) => error_payload(&error),
    }
}

/// Parse an execute_command request that asks for interactive terminal handoff.
pub fn interactive_command_request(
    request: &ToolCallRequest,
) -> Result<Option<crate::utils::interactive_command::InteractiveCommandRequest>, String> {
    if !request.tool_name.eq_ignore_ascii_case(EXECUTE_COMMAND_TOOL) {
        return Ok(None);
    }
    let Some(arguments) = request.arguments.as_ref() else {
        return Ok(None);
    };
    let interactive = arguments
        .get("interactive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !interactive {
        return Ok(None);
    }
    let command = arguments
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "interactive command requires a non-empty command.".to_string())?;
    let cwd = arguments
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    Ok(Some(
        crate::utils::interactive_command::InteractiveCommandRequest {
            command: command.to_string(),
            cwd,
        },
    ))
}

pub fn is_interactive_command_request(request: &ToolCallRequest) -> bool {
    interactive_command_request(request)
        .ok()
        .flatten()
        .is_some()
}

pub fn format_interactive_command_result(
    outcome: &crate::utils::interactive_command::InteractiveCommandOutcome,
) -> Result<String, String> {
    let exit_code = outcome
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "terminated by signal".to_string());
    let output = if outcome.output.trim().is_empty() {
        "(no output captured)".to_string()
    } else {
        outcome.output.trim_end().to_string()
    };
    let mut result = format!(
        "Exit code: {exit_code}\nInteractive terminal session completed.\nOutput (sanitized; may contain prompts or echoed terminal input):\n{output}"
    );
    if outcome.output_truncated {
        result.push_str("\n…(interactive output truncated)");
    }
    let result = truncate_output(&result, MAX_TOOL_OUTPUT_BYTES);
    if outcome.success {
        Ok(result)
    } else {
        Err(result)
    }
}

#[cfg(test)]
mod tests;

pub(crate) fn truncate_output(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…(output truncated)", &text[..end])
}
