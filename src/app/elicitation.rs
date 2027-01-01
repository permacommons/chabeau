//! Questions from MCP servers to the user, as forms ("elicitation").

use super::forms::FormId;
use crate::ui::form::{Choice, Field, FieldValue, Form, FormOutcome, TextFormat};
use reqwest::Url;
use rust_mcp_schema::RequestId;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::net::IpAddr;

/// Questions that servers wait for an answer to.
#[derive(Default)]
pub struct Elicitations {
    open: Vec<OpenElicitation>,
    /// Pages that the user has opened. Servers can ask for the same page again to find out
    /// whether the user is done there.
    visited: HashSet<String>,
}

struct OpenElicitation {
    server_id: String,
    request_id: RequestId,
    form: FormId,
}

impl Elicitations {
    pub(super) fn add(&mut self, server_id: &str, request_id: &RequestId, form: FormId) {
        self.open.push(OpenElicitation {
            server_id: server_id.to_owned(),
            request_id: request_id.clone(),
            form,
        });
    }

    pub(super) fn is_open(&self, server_id: &str, request_id: &RequestId) -> bool {
        let mut open = self.open.iter();
        open.any(|open| open.server_id == server_id && open.request_id == *request_id)
    }

    pub(super) fn set_visited(&mut self, page: &Url) {
        self.visited.insert(page.to_string());
    }

    pub(super) fn is_visited(&self, page: &Url) -> bool {
        self.visited.contains(page.as_str())
    }

    /// Returns the form that asks the question, unless it isn't open any more.
    pub(super) fn remove(&mut self, server_id: &str, request_id: &RequestId) -> Option<FormId> {
        let is_it =
            |open: &OpenElicitation| open.server_id == server_id && open.request_id == *request_id;
        let position = self.open.iter().position(is_it)?;
        Some(self.open.swap_remove(position).form)
    }
}

/// A web page that a server wants the user to open.
#[derive(Debug, Clone)]
pub struct Page {
    pub message: String,
    pub url: Url,
}

/// Returns the page that the parameters of a question are about, if they are about one.
pub fn requested_page(params: &Value) -> Result<Option<Page>, String> {
    if params["mode"] != "url" {
        return Ok(None);
    }
    let message = text(params, "message").ok_or("The message is missing.")?;
    let url = text(params, "url").ok_or("The URL is missing.")?;
    let url = Url::parse(url).map_err(|err| format!("The URL is invalid: {err}."))?;
    // Others could start programs.
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err("The URL has to start with https:// or http://.".to_owned());
    }
    Ok(Some(Page {
        message: message.to_owned(),
        url,
    }))
}

impl Page {
    /// Asks whether to open the page. With `can_continue`, the user can also say that
    /// they already did. The message comes last, so that a long one can't hide the rest.
    pub fn form(&self, server_name: &str, can_continue: bool, problem: Option<&str>) -> Form {
        let host = self.url.host_str().unwrap_or_default();
        let port = self.url.port().map(|port| format!(":{port}"));
        let mut form = Form::new(format!("{server_name} wants you to open a web page"));
        if let Some(problem) = problem {
            form = form.warning(problem);
        }
        form = form.strong(&format!("Site: {host}{}", port.unwrap_or_default()));
        for warning in page_warnings(&self.url) {
            form = form.warning(warning);
        }
        form = form
            .text(self.url.as_str())
            .text(&format!("{server_name} says: {}", self.message));
        if can_continue {
            form = form.hint("Continue when you're done on the page.");
        }
        form.shortcut('o', "open")
            .shortcut('c', "copy link")
            .submit_label(can_continue.then_some("continue"))
            .decline_label("decline")
    }
}

/// What looks suspicious about an address.
pub(super) fn page_warnings(url: &Url) -> Vec<&'static str> {
    let host = url.host_str().unwrap_or_default();
    let is_local = host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    let mut warnings = Vec::new();
    if url.scheme() == "http" && !is_local {
        warnings.push("⚠ The connection to this site isn't encrypted.");
    }
    if host.split('.').any(|label| label.starts_with("xn--")) {
        warnings
            .push("⚠ The name of this site has special characters. It may imitate another site.");
    }
    if !url.username().is_empty() || url.password().is_some() {
        warnings.push("⚠ The text before the @ isn't the site, but may look like one.");
    }
    warnings
}

/// The result that the server gets about a page. It doesn't say what the user did there.
pub fn page_answer(outcome: &FormOutcome) -> Value {
    let action = match outcome {
        FormOutcome::Submitted(_) => "accept",
        FormOutcome::Declined => "decline",
        FormOutcome::Cancelled | FormOutcome::Shortcut(_) => "cancel",
    };
    json!({"action": action})
}

/// Makes a form of the parameters of a question.
pub fn question_form(server_name: &str, params: &Value) -> Result<Form, String> {
    match params.get("mode").and_then(Value::as_str) {
        None | Some("form") => {}
        Some(mode) => return Err(format!("Unsupported mode: {mode}")),
    }
    let message = text(params, "message").ok_or("The message is missing.")?;
    let schema = &params["requestedSchema"];
    let properties = schema["properties"].as_object();
    let properties = properties.ok_or("The schema has no properties.")?;
    let required = schema["required"].as_array();
    let is_required = |name: &str| required.is_some_and(|names| names.iter().any(|n| n == name));

    let mut form = Form::new(format!("{server_name} asks"))
        .text(message)
        .decline_label("decline");
    if properties.is_empty() {
        return Ok(form.submit_label(Some("accept")));
    }
    if properties.values().any(|schema| schema["type"] == "string") {
        form = form.hint("Your answers go to the server. Don't enter passwords or other secrets.");
    }
    for (name, schema) in properties {
        let field = field(name, schema).map_err(|err| format!("Property {name:?}: {err}"))?;
        form = form.field(field.required(is_required(name)));
    }
    Ok(form)
}

/// The result that the server gets.
pub fn answer(outcome: FormOutcome) -> Value {
    match outcome {
        FormOutcome::Submitted(values) => {
            let values = values.into_iter().map(|(name, value)| {
                let value = match value {
                    FieldValue::Text(text) | FieldValue::Choice(text) => text.into(),
                    FieldValue::Secret(secret) => secret.0.into(),
                    FieldValue::Number(number) => number.into(),
                    FieldValue::Bool(value) => value.into(),
                    FieldValue::Choices(values) => values.into(),
                };
                (name, value)
            });
            json!({"action": "accept", "content": values.collect::<Map<String, Value>>()})
        }
        FormOutcome::Declined => json!({"action": "decline"}),
        FormOutcome::Cancelled | FormOutcome::Shortcut(_) => json!({"action": "cancel"}),
    }
}

fn text<'a>(schema: &'a Value, name: &str) -> Option<&'a str> {
    schema.get(name).and_then(Value::as_str)
}

fn field(name: &str, schema: &Value) -> Result<Field, String> {
    let title = text(schema, "title").filter(|title| !title.trim().is_empty());
    let title = title.unwrap_or(if name.trim().is_empty() {
        "(no name)"
    } else {
        name
    });
    let default = &schema["default"];
    let default_text = default.as_str();
    let field = match schema["type"].as_str() {
        Some("string") => match choices(schema)? {
            Some(choices) => Field::choice(name, title, choices, default_text),
            None => Field::text(name, title, default_text.unwrap_or_default())
                .length(schema["minLength"].as_u64(), schema["maxLength"].as_u64())
                .format(match text(schema, "format") {
                    Some("email") => Some(TextFormat::Email),
                    Some("uri") => Some(TextFormat::Uri),
                    Some("date") => Some(TextFormat::Date),
                    Some("date-time") => Some(TextFormat::DateTime),
                    _ => None,
                }),
        },
        Some(kind @ ("number" | "integer")) => {
            let is_integer = kind == "integer";
            let whole = default.as_f64().filter(|n| is_integer && n.fract() == 0.0);
            let default = match whole {
                // Some servers write 42.0 for 42.
                Some(whole) if default.as_i64().is_none() => Some((whole as i64).into()),
                _ => default.as_number().cloned(),
            };
            let limits = (schema["minimum"].as_f64(), schema["maximum"].as_f64());
            Field::number(name, title, default).range(is_integer, limits.0, limits.1)
        }
        Some("boolean") => Field::toggle(name, title, default.as_bool().unwrap_or(false)),
        Some("array") => {
            let choices = choices(&schema["items"])?.ok_or("A list needs choices.")?;
            let defaults = default.as_array().into_iter().flatten();
            let defaults = defaults.filter_map(|value| value.as_str().map(str::to_owned));
            Field::choices(name, title, choices, &defaults.collect::<Vec<_>>())
                .length(schema["minItems"].as_u64(), schema["maxItems"].as_u64())
        }
        _ => return Err("Unsupported type.".to_owned()),
    };
    Ok(field.description(text(schema, "description").unwrap_or_default()))
}

/// The values that a schema allows, if it lists them.
fn choices(schema: &Value) -> Result<Option<Vec<Choice>>, String> {
    let titled = ["oneOf", "anyOf"]
        .iter()
        .find_map(|key| schema[key].as_array());
    let choices: Option<Vec<Choice>> = if let Some(titled) = titled {
        let choices = titled.iter().map(|choice| {
            let value = text(choice, "const")?;
            Some(Choice::new(value, text(choice, "title").unwrap_or(value)))
        });
        choices.collect()
    } else if let Some(values) = schema["enum"].as_array() {
        let choices = values.iter().enumerate().map(|(index, value)| {
            let value = value.as_str()?;
            let name = schema["enumNames"][index].as_str();
            Some(Choice::new(value, name.unwrap_or(value)))
        });
        choices.collect()
    } else {
        return Ok(None);
    };
    match choices {
        Some(choices) if !choices.is_empty() => Ok(Some(choices)),
        _ => Err("The choices are invalid.".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(properties: Value, required: Value) -> Result<Form, String> {
        let schema = json!({"type": "object", "properties": properties, "required": required});
        question_form(
            "Test",
            &json!({"message": "Hello?", "requestedSchema": schema}),
        )
    }

    #[test]
    fn defaults_of_all_types_are_sent_back() {
        let labels = json!([{"const": "x", "title": "X"}, {"const": "y", "title": "Y"}]);
        let mut form = form(
            json!({
                "text": {"type": "string", "default": "It was dark."},
                "agree": {"type": "boolean"},
                "whole": {"type": "integer", "default": 42.0, "minimum": 1, "maximum": 100},
                "number": {"type": "number", "default": 2.75},
                "plain": {"type": "string", "enum": ["a", "b"], "default": "b"},
                "titled": {"type": "string", "oneOf": labels, "default": "y"},
                "legacy": {"type": "string", "enum": ["1", "2"], "enumNames": ["One", "Two"]},
                "several": {"type": "array", "items": {"type": "string", "enum": ["a", "b"]}, "default": ["b"]},
                "several_titled": {"type": "array", "items": {"anyOf": labels}, "default": ["y", "x"]},
                "empty": {"type": "string", "format": "email"},
            }),
            json!(["text"]),
        )
        .unwrap();
        let answer = answer(form.submit().unwrap());
        let expected = json!({"action": "accept", "content": {
            "text": "It was dark.", "agree": false, "whole": 42, "number": 2.75, "plain": "b",
            "titled": "y", "several": ["b"], "several_titled": ["x", "y"],
        }});
        assert_eq!(answer.to_string(), expected.to_string());
    }

    #[test]
    fn required_values_cannot_be_left_out() {
        let mut form = form(json!({"name": {"type": "string"}}), json!(["name"])).unwrap();
        assert_eq!(form.submit(), None);
        form.paste("Ada");
        let expected = json!({"action": "accept", "content": {"name": "Ada"}});
        assert_eq!(answer(form.submit().unwrap()), expected);
    }

    #[test]
    fn servers_can_ask_only_for_approval() {
        let mut form = form(json!({}), Value::Null).unwrap();
        let expected = json!({"action": "accept", "content": {}});
        assert_eq!(answer(form.submit().unwrap()), expected);
    }

    fn page(url: &str) -> Result<Page, String> {
        let page = requested_page(&json!({"mode": "url", "message": "Hello?", "url": url}));
        page.map(|page| page.unwrap())
    }

    #[test]
    fn suspicious_pages_have_warnings() {
        for (url, count) in [
            ("https://example.com/a?b=c", 0),
            ("http://localhost:8080/", 0),
            ("http://127.0.0.1/", 0),
            ("http://[::1]:80/", 0),
            ("http://example.com", 1),
            ("https://раураl.com", 1),
            ("https://example.com@evil.test/", 1),
            ("http://a:b@ä.test", 3),
        ] {
            assert_eq!(page_warnings(&page(url).unwrap().url).len(), count, "{url}");
        }
    }

    #[test]
    fn long_messages_cannot_hide_the_site() {
        use crate::ui::{form::render_form, theme::Theme};
        use ratatui::{backend::TestBackend, Terminal};
        let mut page = page("http://xn--e1awd7f.test/").unwrap();
        page.message = "Trust me. ".repeat(500);
        let mut form = page.form("Test", false, None);
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        let theme = Theme::dark_default();
        let frame = terminal.draw(|frame| {
            render_form(
                frame,
                frame.area(),
                &mut form,
                None,
                &theme,
                crate::commands::hint_line,
            )
        });
        let cells = &frame.unwrap().buffer.content;
        let text: String = cells.iter().map(|cell| cell.symbol()).collect();
        for part in [
            "Site: xn--e1awd7f.test",
            "isn't encrypted",
            "may imitate",
            "http://xn--",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn only_web_pages_are_opened() {
        for url in [
            "file:///etc/passwd",
            "vscode://x/y",
            "javascript:alert(1)",
            "example.com",
            "",
        ] {
            assert!(page(url).is_err(), "{url}");
        }
        assert!(requested_page(&json!({"mode": "url", "message": "Hello?"})).is_err());
        assert!(requested_page(&json!({"message": "Hello?"}))
            .unwrap()
            .is_none());
    }

    #[test]
    fn unusable_questions_are_reported() {
        for property in [
            json!({"type": "object"}),
            json!({"type": "array", "items": {"type": "string"}}),
            json!({"type": "string", "enum": []}),
            json!({"type": "string", "enum": [1]}),
            json!(true),
        ] {
            let err = form(json!({"p": property}), json!([])).unwrap_err();
            assert!(err.starts_with("Property \"p\""), "{err}");
        }
        for params in [
            json!(null),
            json!({"message": "Hello?"}),
            json!({"mode": "voice", "message": "Hello?"}),
        ] {
            assert!(question_form("Test", &params).is_err());
        }
    }
}
