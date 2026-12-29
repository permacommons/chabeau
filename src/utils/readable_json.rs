//! Shows JSON the way people read it: text with its line breaks, and without quotes and
//! escapes.
//!
//! The result is not meant to be parsed again. It doesn't tell `true` from `"true"`.

use serde_json::Value;

const INDENT: &str = "  ";
/// How often JSON can be the text inside of other JSON.
const MAX_EMBEDDED: usize = 4;

pub fn readable_json(value: &Value) -> String {
    lines(value, MAX_EMBEDDED).join("\n")
}

fn lines(value: &Value, embedded: usize) -> Vec<String> {
    match value {
        Value::String(text) => match embedded_json(text, embedded) {
            Some(value) => lines(&value, embedded - 1),
            None if text.is_empty() => vec!["\"\"".to_owned()],
            None => text.split('\n').map(str::to_owned).collect(),
        },
        Value::Array(items) if has_parts(value) => items
            .iter()
            .flat_map(|item| indented(lines(item, embedded), "- "))
            .collect(),
        Value::Object(fields) if has_parts(value) => fields
            .iter()
            .flat_map(|(name, value)| field_lines(name, value, embedded))
            .collect(),
        value => vec![value.to_string()],
    }
}

fn field_lines(name: &str, value: &Value, embedded: usize) -> Vec<String> {
    if let Value::String(text) = value {
        if let Some(value) = embedded_json(text, embedded) {
            return field_lines(name, &value, embedded - 1);
        }
    }
    let name = name.escape_debug();
    match lines(value, embedded).as_slice() {
        [line] if !has_parts(value) => vec![format!("{name}: {line}")],
        content => std::iter::once(format!("{name}:"))
            .chain(indented(content.to_vec(), INDENT))
            .collect(),
    }
}

/// Whether the lines of a value have names or dashes of their own.
fn has_parts(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(has_text),
        Value::Object(fields) => !fields.is_empty(),
        _ => false,
    }
}

/// Whether a value in a list needs a line of its own.
fn has_text(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Array(_) | Value::Object(_))
}

fn indented(lines: Vec<String>, first: &str) -> impl Iterator<Item = String> + '_ {
    lines.into_iter().enumerate().map(move |(index, line)| {
        let indent = if index == 0 { first } else { INDENT };
        match line.is_empty() && index > 0 {
            true => line,
            false => format!("{indent}{line}"),
        }
    })
}

fn embedded_json(text: &str, embedded: usize) -> Option<Value> {
    let text = text.trim();
    let is_wrapped = |start, end| text.starts_with(start) && text.ends_with(end);
    if embedded == 0 || (!is_wrapped('{', '}') && !is_wrapped('[', ']')) {
        return None;
    }
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_keeps_its_lines() {
        let value = json!({"command": "for i in a b; do\n  echo \"$i\"\n\ndone", "timeout": 5});
        let expected = "command:\n  for i in a b; do\n    echo \"$i\"\n\n  done\ntimeout: 5";
        assert_eq!(readable_json(&value), expected);
        assert_eq!(readable_json(&json!("a\nb")), "a\nb");
    }

    #[test]
    fn lists_and_objects_are_indented() {
        let value = json!({
            "content": [{"type": "text", "text": "a\nb"}, "c", []],
            "numbers": [1, 2],
            "none": {},
            "empty": "",
            "one": {"x": null},
        });
        let expected = "content:\n  - type: text\n    text:\n      a\n      b\n  - c\n  - []\n\
                        numbers: [1,2]\nnone: {}\nempty: \"\"\none:\n  x: null";
        assert_eq!(readable_json(&value), expected);
    }

    #[test]
    fn json_inside_of_text_is_decoded() {
        let value = json!({"text": "{\"ok\": true}", "other": "{broken}"});
        assert_eq!(readable_json(&value), "text:\n  ok: true\nother: {broken}");
    }

    #[test]
    fn names_cannot_look_like_other_fields() {
        let value = json!({"a\nb": 1});
        assert_eq!(readable_json(&value), "a\\nb: 1");
    }
}
