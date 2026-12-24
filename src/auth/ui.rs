use crate::utils::line_editor::{prompt_line_editor, LineEditorOptions, MaskMode};
use std::fmt;

const MASKED_INPUT_PROMPT: &str = "Enter your API token (press F2 to reveal last 4 chars): ";

#[derive(Debug, Clone)]
pub struct UiError {
    message: String,
}

impl UiError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for UiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for UiError {}

pub fn prompt_service_token(display_name: &str) -> Result<String, UiError> {
    println!();
    println!("Selected service: {display_name}");
    let token = prompt_masked_input()?;
    if token.is_empty() {
        return Err(UiError::new("API key cannot be empty"));
    }
    Ok(token)
}

pub fn prompt_provider_token(display_name: &str) -> Result<String, UiError> {
    println!();
    println!("Selected provider: {display_name}");
    let token = prompt_masked_input()?;
    if token.is_empty() {
        return Err(UiError::new("Token cannot be empty"));
    }
    Ok(token)
}

pub fn prompt_masked_input() -> Result<String, UiError> {
    let options = LineEditorOptions {
        initial_text: String::new(),
        allow_cancel: true,
        mask_mode: MaskMode::RevealTail { tail_chars: 4 },
    };
    prompt_line_editor(MASKED_INPUT_PROMPT, &options).map_err(|err| UiError::new(err.to_string()))
}
