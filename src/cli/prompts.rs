//! Interactive line prompts shared by the provider and MCP subcommands.

use std::error::Error;
use std::io::{self, IsTerminal, Write};

use crate::core::ids::is_id_char;
use crate::utils::line_editor::{prompt_line_editor, LineEditorOptions, MaskMode};

pub(super) fn prompt_required(prompt: &str) -> Result<String, Box<dyn Error>> {
    loop {
        let value = prompt_optional(prompt)?;
        if value.is_empty() {
            println!("Value cannot be empty.");
            continue;
        }
        return Ok(value);
    }
}

pub(super) fn prompt_optional(prompt: &str) -> Result<String, Box<dyn Error>> {
    prompt_line(prompt, MaskMode::None)
}

/// Like `prompt_optional`, but only shows the end of what is typed.
pub(super) fn prompt_optional_secret(prompt: &str) -> Result<String, Box<dyn Error>> {
    prompt_line(prompt, MaskMode::RevealTail { tail_chars: 4 })
}

fn prompt_line(prompt: &str, mask_mode: MaskMode) -> Result<String, Box<dyn Error>> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        let options = LineEditorOptions {
            initial_text: String::new(),
            allow_cancel: true,
            mask_mode,
        };
        return prompt_line_editor(prompt, &options)
            .map(|value| value.trim().to_string())
            .map_err(|err| Box::new(err) as Box<dyn Error>);
    }

    print!("{prompt}");
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(input.trim().to_string())
}

pub(super) fn prompt_bool_with_default(label: &str, default: bool) -> Result<bool, Box<dyn Error>> {
    let default_hint = if default { "Y/n" } else { "y/N" };
    loop {
        let input = prompt_optional(&format!("{label} [{default_hint}]: "))?;
        if input.is_empty() {
            return Ok(default);
        }
        match input.to_ascii_lowercase().as_str() {
            "y" | "yes" | "on" | "true" => return Ok(true),
            "n" | "no" | "off" | "false" => return Ok(false),
            _ => println!("Please enter yes or no."),
        }
    }
}

/// Checks an ID that was typed in. `kind` starts the error message.
pub(super) fn valid_id(kind: &str, input: &str) -> Result<String, Box<dyn Error>> {
    if !input.chars().all(is_id_char) {
        return Err(format!("{kind} id must contain only letters, numbers, '-' or '_'.").into());
    }
    Ok(input.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_ids_may_have_letters_of_all_languages() {
        assert_eq!(valid_id("Provider", "Zoë-AI_2").unwrap(), "zoë-ai_2");
        for id in ["zoë ai", "a.b", "a/b"] {
            assert!(valid_id("Provider", id).is_err(), "{id}");
        }
    }
}
