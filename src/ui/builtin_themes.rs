use crate::core::config::data::CustomTheme;
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ThemeSpec {
    pub id: String,
    pub display_name: String,
    pub background: Option<String>,
    pub cursor_color: Option<String>,
    pub user_prefix: Option<String>,
    pub user_text: Option<String>,
    pub assistant_text: Option<String>,
    pub system_text: Option<String>,
    pub app_info_prefix: Option<String>,
    pub app_info_prefix_style: Option<String>,
    pub app_info_text: Option<String>,
    pub app_warning_prefix: Option<String>,
    pub app_warning_prefix_style: Option<String>,
    pub app_warning_text: Option<String>,
    pub app_error_prefix: Option<String>,
    pub app_error_prefix_style: Option<String>,
    pub app_error_text: Option<String>,
    pub app_log_prefix: Option<String>,
    pub app_log_prefix_style: Option<String>,
    pub app_log_text: Option<String>,
    pub title: Option<String>,
    pub streaming_indicator: Option<String>,
    pub selection_highlight: Option<String>,
    pub input_border: Option<String>,
    pub input_title: Option<String>,
    pub input_text: Option<String>,
    pub input_cursor_modifiers: Option<String>,
    // Markdown extensions (all optional)
    pub md_h1: Option<String>,
    pub md_h2: Option<String>,
    pub md_h3: Option<String>,
    pub md_h4: Option<String>,
    pub md_h5: Option<String>,
    pub md_h6: Option<String>,
    pub md_paragraph: Option<String>,
    pub md_inline_code: Option<String>,
    pub md_link: Option<String>,
    pub md_rule: Option<String>,
    pub md_blockquote_text: Option<String>,
    pub md_list_marker: Option<String>,
    pub md_codeblock_text: Option<String>,
    pub md_codeblock_bg: Option<String>,
    // Dialogs (all optional, derived from the other colors)
    pub accent: Option<String>,
    pub dialog_background: Option<String>,
    pub dialog_border: Option<String>,
    pub dialog_border_end: Option<String>,
    pub dialog_border_style: Option<String>,
    pub dialog_selection: Option<String>,
    /// How much the chat behind a dialog fades, in percent.
    pub dialog_backdrop: Option<u8>,
}

#[derive(Debug, Deserialize)]
struct BuiltinThemesConfig {
    themes: Vec<ThemeSpec>,
}

pub fn load_builtin_themes() -> Vec<ThemeSpec> {
    const CONFIG_CONTENT: &str = include_str!("../builtins/themes.toml");
    let config: BuiltinThemesConfig =
        toml::from_str(CONFIG_CONTENT).expect("Failed to parse builtins/themes.toml");
    config.themes
}

pub fn find_builtin_theme(id: &str) -> Option<ThemeSpec> {
    load_builtin_themes()
        .into_iter()
        .find(|t| t.id.eq_ignore_ascii_case(id))
}

/// Convert a `CustomTheme` from config into a `ThemeSpec` compatible with UI theming.
pub fn theme_spec_from_custom(ct: &CustomTheme) -> ThemeSpec {
    ThemeSpec {
        id: ct.id.clone(),
        display_name: ct.display_name.clone(),
        background: ct.background.clone(),
        cursor_color: ct.cursor_color.clone(),
        user_prefix: ct.user_prefix.clone(),
        user_text: ct.user_text.clone(),
        assistant_text: ct.assistant_text.clone(),
        system_text: ct.system_text.clone(),
        app_info_prefix: ct.app_info_prefix.clone(),
        app_info_prefix_style: ct.app_info_prefix_style.clone(),
        app_info_text: ct.app_info_text.clone(),
        app_warning_prefix: ct.app_warning_prefix.clone(),
        app_warning_prefix_style: ct.app_warning_prefix_style.clone(),
        app_warning_text: ct.app_warning_text.clone(),
        app_error_prefix: ct.app_error_prefix.clone(),
        app_error_prefix_style: ct.app_error_prefix_style.clone(),
        app_error_text: ct.app_error_text.clone(),
        app_log_prefix: ct.app_log_prefix.clone(),
        app_log_prefix_style: ct.app_log_prefix_style.clone(),
        app_log_text: ct.app_log_text.clone(),
        title: ct.title.clone(),
        streaming_indicator: ct.streaming_indicator.clone(),
        selection_highlight: ct.selection_highlight.clone(),
        input_border: ct.input_border.clone(),
        input_title: ct.input_title.clone(),
        input_text: ct.input_text.clone(),
        input_cursor_modifiers: ct.input_cursor_modifiers.clone(),
        md_h1: ct.md_h1.clone(),
        md_h2: ct.md_h2.clone(),
        md_h3: ct.md_h3.clone(),
        md_h4: ct.md_h4.clone(),
        md_h5: ct.md_h5.clone(),
        md_h6: ct.md_h6.clone(),
        md_paragraph: ct.md_paragraph.clone(),
        md_inline_code: ct.md_inline_code.clone(),
        md_link: ct.md_link.clone(),
        md_rule: ct.md_rule.clone(),
        md_blockquote_text: ct.md_blockquote_text.clone(),
        md_list_marker: ct.md_list_marker.clone(),
        md_codeblock_text: ct.md_codeblock_text.clone(),
        md_codeblock_bg: ct.md_codeblock_bg.clone(),
        accent: ct.accent.clone(),
        dialog_background: ct.dialog_background.clone(),
        dialog_border: ct.dialog_border.clone(),
        dialog_border_end: ct.dialog_border_end.clone(),
        dialog_border_style: ct.dialog_border_style.clone(),
        dialog_selection: ct.dialog_selection.clone(),
        dialog_backdrop: ct.dialog_backdrop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_has_expected_builtins() {
        let themes = load_builtin_themes();
        let ids: Vec<String> = themes.iter().map(|t| t.id.clone()).collect();
        assert!(ids.contains(&"dark".to_string()));
        assert!(ids.contains(&"light".to_string()));
        assert!(ids.contains(&"dracula".to_string()));
        assert!(ids.contains(&"solarized-dark".to_string()));
        assert!(ids.contains(&"solarized-light".to_string()));
        assert!(ids.contains(&"high-contrast-dark".to_string()));
        assert!(ids.contains(&"paper".to_string()));
        assert!(ids.contains(&"high-contrast-light".to_string()));
        assert!(ids.contains(&"amber".to_string()));
        assert!(ids.contains(&"phosphor".to_string()));
    }

    #[test]
    fn find_builtin_theme_works_case_insensitive() {
        let t = find_builtin_theme("DaRk").expect("should find 'dark'");
        assert_eq!(t.id, "dark");
    }

    #[test]
    fn custom_themes_can_set_markdown_and_dialog_keys() {
        let sample = include_str!("../../examples/config.toml.sample");
        let config: crate::core::config::data::Config =
            toml::from_str(sample).expect("sample config");
        let spec = theme_spec_from_custom(&config.custom_themes[0]);
        assert_eq!(spec.md_h1.as_deref(), Some("#4fc1ff,bold"));
        assert_eq!(spec.accent.as_deref(), Some("#4fc1ff"));
        assert_eq!(spec.dialog_border_style.as_deref(), Some("rounded"));
        assert_eq!(spec.dialog_backdrop, Some(55));
    }

    #[test]
    fn high_contrast_light_is_easy_to_read_everywhere() {
        use crate::ui::theme::Theme;
        use crate::utils::color::contrast;

        let spec = find_builtin_theme("high-contrast-light").expect("theme");
        let theme = Theme::from_spec(&spec);
        let messages = [
            &theme.app_messages.info,
            &theme.app_messages.warning,
            &theme.app_messages.error,
            &theme.app_messages.log,
        ];
        let texts = [
            theme.user_text_style,
            theme.assistant_text_style,
            theme.system_text_style,
            theme.input_text_style,
            theme.dialog.accent_style(),
            theme.dialog.muted,
        ];
        let texts = texts.into_iter().chain(messages.map(|it| it.text_style));
        for text in texts {
            let color = text.fg.expect("color");
            for background in [theme.background_color, theme.dialog.background] {
                assert!(contrast(color, background) >= Some(7.0), "{color:?}");
            }
        }
    }
}
