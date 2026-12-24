//! JSON Schema validation of MCP tool arguments and model-facing error reports.

use jsonschema::error::{
    TypeKind, ValidationError as JsonSchemaValidationError, ValidationErrorKind,
};
use serde::Serialize;
use serde_json::{Map, Value};

use super::App;

fn find_mcp_tool<'a>(
    app: &'a App,
    server_id: &str,
    tool_name: &str,
) -> Option<&'a rust_mcp_schema::Tool> {
    let server = app.mcp.server(server_id)?;
    let list = server.cached_tools.as_ref()?;
    let allowed_tools = server.allowed_tools();
    list.tools.iter().find(|tool| {
        tool.name.eq_ignore_ascii_case(tool_name)
            && allowed_tools.is_none_or(|allowed| {
                allowed
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&tool.name))
            })
    })
}

fn find_mcp_tool_validator<'a>(
    app: &'a App,
    server_id: &str,
    tool_name: &str,
) -> Option<&'a crate::mcp::client::CachedToolSchemaValidator> {
    app.mcp.server(server_id)?.tool_validator(tool_name)
}

#[derive(Debug, Serialize)]
struct ToolValidationErrorPayload {
    #[serde(rename = "isError")]
    is_error: bool,
    error: ToolValidationErrorDetail,
}

#[derive(Debug, Serialize)]
struct ToolValidationErrorDetail {
    kind: &'static str,
    tool: String,
    server_id: String,
    message: &'static str,
    violations: Vec<ToolValidationViolation>,
}

#[derive(Debug, Serialize)]
struct ToolValidationViolation {
    path: String,
    expected: String,
    actual: String,
    issue: String,
    hint: String,
}

/// Check arguments against the tool's cached input schema.
///
/// Tools without a usable schema are accepted. The error is a JSON payload that
/// describes each violation to the model.
pub(super) fn validate_mcp_tool_arguments(
    app: &App,
    server_id: &str,
    tool_name: &str,
    arguments: &Value,
) -> Result<(), String> {
    let Some(tool) = find_mcp_tool(app, server_id, tool_name) else {
        return Ok(());
    };
    let Some(validation_state) = find_mcp_tool_validator(app, server_id, &tool.name) else {
        return Ok(());
    };
    let Some(validator) = validation_state.validator.as_ref() else {
        return Ok(());
    };

    let violations: Vec<_> = validator
        .iter_errors(arguments)
        .flat_map(validation_error_to_violations)
        .collect();
    if violations.is_empty() {
        return Ok(());
    }

    let payload = serde_json::to_string(&ToolValidationErrorPayload {
        is_error: true,
        error: ToolValidationErrorDetail {
            kind: "invalid_arguments",
            tool: tool.name.clone(),
            server_id: server_id.to_string(),
            message: "Tool arguments did not match the expected schema.",
            violations,
        },
    })
    .map_err(|err| err.to_string())?;
    Err(payload)
}

fn validation_error_to_violations(
    error: JsonSchemaValidationError<'_>,
) -> Vec<ToolValidationViolation> {
    let instance = error.instance();
    let kind = error.kind();
    let base_path = format_instance_path(error.instance_path());
    let actual_type = json_type_name(instance).to_string();
    let issue = error.to_string();

    match kind {
        ValidationErrorKind::Required { property } => {
            let name = property.as_str().unwrap_or("value");
            vec![build_violation(
                &join_json_path(&base_path, name),
                "present",
                "missing",
                issue,
                format!("Include `{name}` in the tool arguments object."),
            )]
        }
        ValidationErrorKind::AdditionalProperties { unexpected }
        | ValidationErrorKind::UnevaluatedProperties { unexpected } => unexpected
            .iter()
            .map(|name| {
                let actual = instance
                    .as_object()
                    .and_then(|object: &Map<String, Value>| object.get(name))
                    .map(json_type_name)
                    .unwrap_or("missing");
                build_violation(
                    &join_json_path(&base_path, name),
                    "no additional properties",
                    actual,
                    format!("Unexpected argument `{name}`."),
                    format!("Remove `{name}` or add it to the tool schema."),
                )
            })
            .collect(),
        ValidationErrorKind::Type { kind } => {
            let expected = type_kind_label(kind);
            vec![build_violation(
                &base_path,
                &expected,
                &actual_type,
                type_mismatch_issue(instance, &expected),
                type_mismatch_hint(&base_path, instance, &expected),
            )]
        }
        _ => vec![build_violation(
            &base_path,
            &expected_label_for_error(kind),
            &actual_label_for_error(instance, &actual_type, kind),
            issue,
            hint_for_error(&base_path, instance, kind),
        )],
    }
}

fn expected_label_for_error(kind: &ValidationErrorKind) -> String {
    match kind {
        ValidationErrorKind::AdditionalItems { .. }
        | ValidationErrorKind::UnevaluatedItems { .. } => "no additional items".to_string(),
        ValidationErrorKind::AnyOf { .. } => "anyOf".to_string(),
        ValidationErrorKind::Constant { expected_value } => json_value_label(expected_value),
        ValidationErrorKind::Contains => "contains".to_string(),
        ValidationErrorKind::Enum { .. } => "enum".to_string(),
        ValidationErrorKind::ExclusiveMaximum { limit } => format!("exclusiveMaximum {limit}"),
        ValidationErrorKind::ExclusiveMinimum { limit } => format!("exclusiveMinimum {limit}"),
        ValidationErrorKind::FalseSchema => "true".to_string(),
        ValidationErrorKind::Format { format } => format!("format {format}"),
        ValidationErrorKind::MaxContains { limit } => format!("maxContains {limit}"),
        ValidationErrorKind::MaxItems { limit } => format!("maxItems {limit}"),
        ValidationErrorKind::Maximum { limit } => format!("maximum {limit}"),
        ValidationErrorKind::MaxLength { limit } => format!("maxLength {limit}"),
        ValidationErrorKind::MaxProperties { limit } => format!("maxProperties {limit}"),
        ValidationErrorKind::MinContains { limit } => format!("minContains {limit}"),
        ValidationErrorKind::MinItems { limit } => format!("minItems {limit}"),
        ValidationErrorKind::Minimum { limit } => format!("minimum {limit}"),
        ValidationErrorKind::MinLength { limit } => format!("minLength {limit}"),
        ValidationErrorKind::MinProperties { limit } => format!("minProperties {limit}"),
        ValidationErrorKind::MultipleOf { multiple_of } => format!("multipleOf {multiple_of}"),
        ValidationErrorKind::Not { .. } => "not".to_string(),
        ValidationErrorKind::OneOfMultipleValid { .. }
        | ValidationErrorKind::OneOfNotValid { .. } => "oneOf".to_string(),
        ValidationErrorKind::Pattern { pattern } => format!("pattern /{pattern}/"),
        ValidationErrorKind::PropertyNames { .. } => "propertyNames".to_string(),
        ValidationErrorKind::UniqueItems => "uniqueItems".to_string(),
        ValidationErrorKind::Type { kind } => type_kind_label(kind),
        ValidationErrorKind::Custom { .. } => "custom".to_string(),
        ValidationErrorKind::BacktrackLimitExceeded { .. }
        | ValidationErrorKind::ContentEncoding { .. }
        | ValidationErrorKind::ContentMediaType { .. }
        | ValidationErrorKind::FromUtf8 { .. }
        | ValidationErrorKind::Referencing(_) => "schema".to_string(),
        ValidationErrorKind::Required { .. }
        | ValidationErrorKind::AdditionalProperties { .. }
        | ValidationErrorKind::UnevaluatedProperties { .. } => unreachable!(),
    }
}

fn actual_label_for_error(
    instance: &Value,
    actual_type: &str,
    kind: &ValidationErrorKind,
) -> String {
    match kind {
        ValidationErrorKind::MaxLength { .. } | ValidationErrorKind::MinLength { .. } => instance
            .as_str()
            .map(|text| format!("length {}", text.chars().count()))
            .unwrap_or_else(|| actual_type.to_string()),
        ValidationErrorKind::MaxItems { .. } | ValidationErrorKind::MinItems { .. } => instance
            .as_array()
            .map(|items| format!("{} items", items.len()))
            .unwrap_or_else(|| actual_type.to_string()),
        ValidationErrorKind::MaxProperties { .. } | ValidationErrorKind::MinProperties { .. } => {
            instance
                .as_object()
                .map(|object| format!("{} properties", object.len()))
                .unwrap_or_else(|| actual_type.to_string())
        }
        ValidationErrorKind::UniqueItems => "duplicate items".to_string(),
        _ => actual_type.to_string(),
    }
}

fn hint_for_error(path: &str, value: &Value, kind: &ValidationErrorKind) -> String {
    match kind {
        ValidationErrorKind::AdditionalItems { .. }
        | ValidationErrorKind::UnevaluatedItems { .. } => {
            "Remove the extra item or update the tool schema.".to_string()
        }
        ValidationErrorKind::AnyOf { .. } => {
            "Update the value to match one of the schema alternatives.".to_string()
        }
        ValidationErrorKind::Constant { .. } => {
            "Use the exact value required by the tool schema.".to_string()
        }
        ValidationErrorKind::Contains => {
            "Include at least one item that matches the schema in `contains`.".to_string()
        }
        ValidationErrorKind::Enum { .. } => {
            "Choose one of the enum values declared in the tool schema.".to_string()
        }
        ValidationErrorKind::ExclusiveMaximum { .. } | ValidationErrorKind::Maximum { .. } => {
            "Reduce the value to satisfy the maximum.".to_string()
        }
        ValidationErrorKind::ExclusiveMinimum { .. } | ValidationErrorKind::Minimum { .. } => {
            "Increase the value to satisfy the minimum.".to_string()
        }
        ValidationErrorKind::Format { format } => {
            format!("Provide a value that satisfies the `{format}` format.")
        }
        ValidationErrorKind::MaxContains { .. } => {
            "Remove items that match the schema in `contains`.".to_string()
        }
        ValidationErrorKind::MaxItems { .. } => "Remove items from the array.".to_string(),
        ValidationErrorKind::MaxLength { .. } => "Shorten the string value.".to_string(),
        ValidationErrorKind::MaxProperties { .. } => {
            "Remove properties from the object.".to_string()
        }
        ValidationErrorKind::MinContains { .. } => {
            "Add more items that match the schema in `contains`.".to_string()
        }
        ValidationErrorKind::MinItems { .. } => "Add more items to the array.".to_string(),
        ValidationErrorKind::MinLength { .. } => "Provide a longer string value.".to_string(),
        ValidationErrorKind::MinProperties { .. } => {
            "Add more properties to the object.".to_string()
        }
        ValidationErrorKind::MultipleOf { .. } => {
            "Adjust the value to match the required step size.".to_string()
        }
        ValidationErrorKind::OneOfMultipleValid { .. }
        | ValidationErrorKind::OneOfNotValid { .. } => {
            "Update the value to satisfy exactly one schema alternative.".to_string()
        }
        ValidationErrorKind::Pattern { .. } => {
            "Update the value to satisfy the pattern declared in the tool schema.".to_string()
        }
        ValidationErrorKind::PropertyNames { .. } => {
            "Rename the object keys to satisfy the schema.".to_string()
        }
        ValidationErrorKind::Type { kind } => {
            let expected = type_kind_label(kind);
            type_mismatch_hint(path, value, &expected)
        }
        ValidationErrorKind::UniqueItems => "Remove duplicate items from the array.".to_string(),
        _ => "Update the value to satisfy the tool schema.".to_string(),
    }
}

fn format_instance_path(path: &impl std::fmt::Display) -> String {
    let text = path.to_string();
    if text.is_empty() {
        "/".to_string()
    } else {
        text
    }
}

fn type_kind_label(kind: &TypeKind) -> String {
    match kind {
        TypeKind::Single(kind) => kind.to_string(),
        TypeKind::Multiple(kinds) => kinds
            .iter()
            .map(|kind| kind.to_string())
            .collect::<Vec<_>>()
            .join(" | "),
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn json_value_label(value: &Value) -> String {
    match value {
        Value::String(text) => format!("const {text:?}"),
        _ => format!("const {}", value),
    }
}

fn type_mismatch_issue(value: &Value, expected_types: &str) -> String {
    if expected_types
        .split('|')
        .map(str::trim)
        .any(|kind| kind == "object")
        && is_serialized_json_object(value)
    {
        "Expected a JSON object, but received a serialized JSON string.".to_string()
    } else {
        format!(
            "Expected {}, but received {}.",
            expected_types,
            json_type_name(value)
        )
    }
}

fn type_mismatch_hint(path: &str, value: &Value, expected_types: &str) -> String {
    let field_name = path.rsplit('/').find(|segment| !segment.is_empty());
    if expected_types
        .split('|')
        .map(str::trim)
        .any(|kind| kind == "object")
        && is_serialized_json_object(value)
    {
        return field_name.map_or_else(
            || "Send tool arguments as a JSON object, not as a quoted JSON string.".to_string(),
            |field| format!("Pass `{field}` as an object, not as a quoted JSON string."),
        );
    }

    field_name.map_or_else(
        || {
            format!(
                "Send tool arguments using the expected JSON types: {}.",
                expected_types
            )
        },
        |field| {
            format!(
                "Update `{field}` to use the expected JSON type: {}.",
                expected_types
            )
        },
    )
}

fn is_serialized_json_object(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    matches!(serde_json::from_str::<Value>(text), Ok(Value::Object(_)))
}

fn build_violation(
    path: &str,
    expected: &str,
    actual: &str,
    issue: String,
    hint: String,
) -> ToolValidationViolation {
    ToolValidationViolation {
        path: if path.is_empty() {
            "/".to_string()
        } else {
            path.to_string()
        },
        expected: expected.to_string(),
        actual: actual.to_string(),
        issue,
        hint,
    }
}

fn join_json_path(base: &str, segment: &str) -> String {
    if base.is_empty() || base == "/" {
        format!("/{segment}")
    } else {
        format!("{base}/{segment}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn violation_for(schema: Value, arguments: Value) -> ToolValidationViolation {
        let validator =
            crate::mcp::client::build_tool_schema_validator(&schema).expect("valid schema");
        let mut violations: Vec<_> = validator
            .iter_errors(&arguments)
            .flat_map(validation_error_to_violations)
            .collect();
        assert_eq!(violations.len(), 1);
        violations.remove(0)
    }

    #[test]
    fn contains_count_violations_report_limits_and_hints() {
        let schema = json!({
            "type": "object",
            "properties": {
                "tags": {
                    "type": "array",
                    "contains": { "type": "string" },
                    "minContains": 2,
                    "maxContains": 3
                }
            }
        });

        let too_few = violation_for(schema.clone(), json!({ "tags": ["a", 1] }));
        assert_eq!(too_few.path, "/tags");
        assert_eq!(too_few.expected, "minContains 2");
        assert!(too_few.hint.starts_with("Add more items"));

        let too_many = violation_for(schema, json!({ "tags": ["a", "b", "c", "d"] }));
        assert_eq!(too_many.path, "/tags");
        assert_eq!(too_many.expected, "maxContains 3");
        assert!(too_many.hint.starts_with("Remove items"));
    }
}
