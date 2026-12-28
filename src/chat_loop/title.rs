use crate::app::ui_state::UiFocus;
use crate::app::{ActivityKind, App};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const SEPARATOR: &str = " • ";

#[derive(Debug, Clone)]
struct FieldVariant {
    text: String,
    width: usize,
}

impl FieldVariant {
    fn new(text: String) -> Self {
        let width = UnicodeWidthStr::width(text.as_str());
        Self { text, width }
    }
}

fn build_variants(label: &str, value: &str) -> Vec<FieldVariant> {
    let mut variants = Vec::new();
    let full_text = format!("{}{}", label, value);
    variants.push(FieldVariant::new(full_text));

    let graphemes: Vec<&str> = UnicodeSegmentation::graphemes(value, true).collect();
    if graphemes.len() > 3 {
        for keep in (3..graphemes.len()).rev() {
            let mut truncated_value = graphemes[..keep].concat();
            truncated_value.push('…');
            let text = format!("{}{}", label, truncated_value);
            if variants
                .last()
                .map(|variant| variant.text == text)
                .unwrap_or(false)
            {
                continue;
            }
            variants.push(FieldVariant::new(text));
        }
    }

    variants
}

fn compute_total_width(
    base_width: usize,
    logging: Option<&FieldVariant>,
    char_variant: Option<&FieldVariant>,
    preset_variant: Option<&FieldVariant>,
    mcp_variant: Option<&FieldVariant>,
    separator_width: usize,
) -> usize {
    let mut widths = vec![base_width];
    if let Some(char_variant) = char_variant {
        widths.push(char_variant.width);
    }
    if let Some(preset_variant) = preset_variant {
        widths.push(preset_variant.width);
    }
    if let Some(mcp_variant) = mcp_variant {
        widths.push(mcp_variant.width);
    }
    if let Some(logging) = logging {
        widths.push(logging.width);
    }

    let separators = widths.len().saturating_sub(1);
    widths.into_iter().sum::<usize>() + separators * separator_width
}

fn select_char_only(
    char_variants: &[FieldVariant],
    base_width: usize,
    logging: Option<&FieldVariant>,
    separator_width: usize,
    available_width: usize,
) -> Option<usize> {
    for (index, variant) in char_variants.iter().enumerate() {
        if compute_total_width(
            base_width,
            logging,
            Some(variant),
            None,
            None,
            separator_width,
        ) <= available_width
        {
            return Some(index);
        }
    }

    None
}

fn select_preset_only(
    preset_variants: &[FieldVariant],
    base_width: usize,
    logging: Option<&FieldVariant>,
    separator_width: usize,
    available_width: usize,
) -> Option<usize> {
    for (index, variant) in preset_variants.iter().enumerate() {
        if compute_total_width(
            base_width,
            logging,
            None,
            Some(variant),
            None,
            separator_width,
        ) <= available_width
        {
            return Some(index);
        }
    }

    None
}

fn select_char_and_preset(
    char_variants: &[FieldVariant],
    preset_variants: &[FieldVariant],
    base_width: usize,
    logging: Option<&FieldVariant>,
    separator_width: usize,
    available_width: usize,
) -> Option<(usize, usize)> {
    if char_variants.is_empty() || preset_variants.is_empty() {
        return None;
    }

    let preset_full = &preset_variants[0];
    for (index, char_variant) in char_variants.iter().enumerate() {
        if compute_total_width(
            base_width,
            logging,
            Some(char_variant),
            Some(preset_full),
            None,
            separator_width,
        ) <= available_width
        {
            return Some((index, 0));
        }
    }

    for (preset_index, preset_variant) in preset_variants.iter().enumerate().skip(1) {
        for (char_index, char_variant) in char_variants.iter().enumerate() {
            if compute_total_width(
                base_width,
                logging,
                Some(char_variant),
                Some(preset_variant),
                None,
                separator_width,
            ) <= available_width
            {
                return Some((char_index, preset_index));
            }
        }
    }

    None
}

fn assemble_title(
    base: &str,
    char_variant: Option<&FieldVariant>,
    preset_variant: Option<&FieldVariant>,
    mcp_variant: Option<&FieldVariant>,
    logging: Option<&FieldVariant>,
) -> String {
    let mut parts: Vec<&str> = Vec::new();
    parts.push(base);
    if let Some(char_variant) = char_variant {
        parts.push(char_variant.text.as_str());
    }
    if let Some(preset_variant) = preset_variant {
        parts.push(preset_variant.text.as_str());
    }
    if let Some(mcp_variant) = mcp_variant {
        parts.push(mcp_variant.text.as_str());
    }
    if let Some(logging) = logging {
        parts.push(logging.text.as_str());
    }
    parts.join(SEPARATOR)
}

fn mcp_field(app: &App) -> Option<FieldVariant> {
    let enabled_servers: Vec<_> = app
        .mcp
        .servers()
        .filter(|server| server.config.is_enabled())
        .collect();

    if enabled_servers.is_empty() {
        return None;
    }

    let is_refreshing = app.ui.activity_indicator == Some(ActivityKind::McpRefresh);
    let status = if app.session.mcp_tools_unsupported {
        "unsupported"
    } else if app.session.mcp_init.in_progress || is_refreshing {
        "loading"
    } else if enabled_servers
        .iter()
        .any(|server| server.last_error.is_some())
    {
        "error"
    } else if enabled_servers.iter().any(|server| server.connected) {
        "connected"
    } else if app.session.mcp_init.complete {
        "error"
    } else {
        "loading"
    };

    Some(FieldVariant::new(format!("MCP: {}", status)))
}

/// Token usage of the latest request, such as `Tokens: 12.3k in (90% cached), 512 out`.
fn usage_field(app: &App) -> Option<String> {
    let usage = app.session.usage.as_ref()?;
    let input = usage.input_tokens?;
    let mut text = format!("Tokens: {} in", format_token_count(input));
    if let Some(cached) = usage
        .cached_input_tokens
        .filter(|cached| *cached > 0 && input > 0)
    {
        text.push_str(&format!(" ({}% cached)", cached.min(input) * 100 / input));
    }
    if let Some(output) = usage.output_tokens {
        text.push_str(&format!(", {} out", format_token_count(output)));
    }
    Some(text)
}

fn format_token_count(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=999_949 => format!("{:.1}k", count as f64 / 1_000.0),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

/// The title of the transcript. Effort, context and token usage are only shown where they
/// fit next to everything else.
pub fn build_main_title(app: &App, available_width: u16) -> String {
    let mut title = build_session_title(app, available_width);
    if app.session.is_image_mode() {
        return title;
    }
    let effort = app
        .effort()
        .map(|effort| format!("Effort: {}", effort.as_str()));
    let context = app
        .context_percentage()
        .map(|percentage| format!("Context: {percentage}%"));
    for field in [effort, context, usage_field(app)].into_iter().flatten() {
        let width = [title.as_str(), SEPARATOR, field.as_str()]
            .into_iter()
            .map(UnicodeWidthStr::width)
            .sum::<usize>();
        if width <= available_width as usize {
            title.push_str(SEPARATOR);
            title.push_str(&field);
        }
    }
    title
}

fn build_session_title(app: &App, available_width: u16) -> String {
    let available_width = available_width as usize;

    let image_mode = app.session.is_image_mode() && !app.picker.in_provider_model_transition;
    let model_display = if app.picker.in_provider_model_transition || app.session.model.is_empty() {
        "no model selected".to_string()
    } else if image_mode {
        format!("{} • Image", app.session.model)
    } else {
        app.session.model.clone()
    };
    let provider_display = if app.session.provider_display_name.trim().is_empty() {
        "(no provider selected)".to_string()
    } else {
        app.session.provider_display_name.clone()
    };

    let focus_prefix = if app.ui.focus == UiFocus::Transcript {
        "› "
    } else {
        "· "
    };
    let base_text = format!(
        "{}Chabeau v{} - {} ({})",
        focus_prefix,
        env!("CARGO_PKG_VERSION"),
        provider_display,
        model_display
    );
    let base_width = UnicodeWidthStr::width(base_text.as_str());

    let logging = app
        .get_logging_status()
        .map(|status| FieldVariant::new(format!("Logging: {status}")));
    let logging = logging.as_ref();

    let char_variants = (!image_mode)
        .then(|| {
            app.session
                .active_character
                .as_ref()
                .map(|character| build_variants("Character: ", character.data.name.as_str()))
        })
        .flatten();
    let preset_variants = (!image_mode)
        .then(|| {
            app.preset_manager
                .get_active_preset()
                .map(|preset| build_variants("Preset: ", preset.id.as_str()))
        })
        .flatten();
    let mcp_variant = (!image_mode).then(|| mcp_field(app)).flatten();

    let separator_width = UnicodeWidthStr::width(SEPARATOR);

    let mut selected_char: Option<&FieldVariant> = None;
    let mut selected_preset: Option<&FieldVariant> = None;

    if let Some(char_variants) = char_variants.as_ref() {
        if let Some(preset_variants) = preset_variants.as_ref() {
            if let Some((char_index, preset_index)) = select_char_and_preset(
                char_variants,
                preset_variants,
                base_width,
                logging,
                separator_width,
                available_width,
            ) {
                selected_char = Some(&char_variants[char_index]);
                selected_preset = Some(&preset_variants[preset_index]);
            }
        } else if let Some(char_index) = select_char_only(
            char_variants,
            base_width,
            logging,
            separator_width,
            available_width,
        ) {
            selected_char = Some(&char_variants[char_index]);
        }
    }

    if selected_preset.is_none() {
        if let Some(preset_variants) = preset_variants.as_ref() {
            if let Some(preset_index) = select_preset_only(
                preset_variants,
                base_width,
                logging,
                separator_width,
                available_width,
            ) {
                selected_preset = Some(&preset_variants[preset_index]);
            }
        }
    }

    if let Some(mcp_variant) = mcp_variant.as_ref() {
        if compute_total_width(
            base_width,
            logging,
            selected_char,
            selected_preset,
            Some(mcp_variant),
            separator_width,
        ) <= available_width
        {
            return assemble_title(
                &base_text,
                selected_char,
                selected_preset,
                Some(mcp_variant),
                logging,
            );
        }
    }

    assemble_title(&base_text, selected_char, selected_preset, None, logging)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::neutral::Usage;
    use crate::utils::test_utils::create_test_app;

    #[test]
    fn usage_is_shown_when_it_fits() {
        let mut app = create_test_app();
        let without_usage = build_main_title(&app, 1000);
        app.session.usage = Some(Usage {
            input_tokens: Some(12_345),
            cached_input_tokens: Some(11_111),
            output_tokens: Some(512),
            total_tokens: None,
            ..Default::default()
        });

        assert_eq!(
            build_main_title(&app, 1000),
            format!("{without_usage} • Tokens: 12.3k in (90% cached), 512 out")
        );
        app.session.provider_protocol.max_context_tokens = Some(50_000);
        assert!(build_main_title(&app, 1000).contains(" • Context: 25% • Tokens: "));
        app.session.provider_protocol.max_context_tokens = None;

        let narrow = UnicodeWidthStr::width(without_usage.as_str()) as u16 + 5;
        assert_eq!(build_main_title(&app, narrow), without_usage);
    }

    #[test]
    fn logging_is_shown_once_there_is_a_log_file() {
        let mut app = create_test_app();
        let without_logging = build_main_title(&app, 1000);
        assert!(!without_logging.contains("Logging"));

        let folder = tempfile::tempdir().expect("temporary folder");
        let path = folder.path().join("chat.log").display().to_string();
        app.session.logging.set_log_file(path).expect("log file");
        assert_eq!(
            build_main_title(&app, 1000),
            format!("{without_logging} • Logging: active (chat.log)")
        );
        app.session.logging.toggle_logging("paused").expect("pause");
        assert_eq!(
            build_main_title(&app, 1000),
            format!("{without_logging} • Logging: paused (chat.log)")
        );
    }

    #[test]
    fn requested_effort_is_shown() {
        let mut app = create_test_app();
        assert!(!build_main_title(&app, 1000).contains("Effort"));
        app.set_effort(Some(crate::api::neutral::Effort::High));
        assert!(build_main_title(&app, 1000).ends_with(" • Effort: high"));
    }

    #[test]
    fn token_counts_are_shortened() {
        for (count, expected) in [
            (999, "999"),
            (1_000, "1.0k"),
            (999_949, "999.9k"),
            (999_950, "1.0M"),
        ] {
            assert_eq!(format_token_count(count), expected);
        }
    }
}
