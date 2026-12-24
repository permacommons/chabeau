//! Built-in tools picker rendering (tools and permission scopes).

use crate::core::app::App;
use crate::core::message::AppMessageKind;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{List, ListItem, Paragraph, Wrap},
};
use unicode_width::UnicodeWidthStr;

fn tools_picker_section(item_id: &str) -> &'static str {
    if matches!(
        item_id,
        crate::core::builtin_tools::PERMISSION_CROSS_PROVIDER_ID
            | crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID
    ) {
        "Permission scopes"
    } else {
        crate::core::builtin_tools::find_spec_by_id(item_id)
            .map(|spec| spec.group)
            .unwrap_or("Built-in tools")
    }
}

fn tools_item_is_dangerous(item: &crate::ui::picker::PickerItem) -> bool {
    item.id == crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID
        || crate::core::builtin_tools::find_spec_by_id(&item.id)
            .is_some_and(|spec| spec.warning.is_some())
}

fn tools_item_right_spans(app: &App, item: &crate::ui::picker::PickerItem) -> Vec<Span<'static>> {
    if !tools_item_is_dangerous(item) {
        return Vec::new();
    }
    let warning_style = app
        .ui
        .theme
        .app_messages
        .style(AppMessageKind::Warning)
        .text_style
        .add_modifier(Modifier::BOLD);
    vec![Span::styled("[DANGEROUS]", warning_style)]
}

fn build_tools_picker_rows(
    app: &App,
    picker: &crate::ui::picker::PickerState,
    available_width: usize,
) -> (Vec<ListItem<'static>>, usize) {
    let mut rows = Vec::new();
    let mut selected_row = picker.selected;
    let mut current_section: Option<&'static str> = None;
    for (index, item) in picker.items.iter().enumerate() {
        let section = tools_picker_section(&item.id);
        if current_section != Some(section) {
            current_section = Some(section);
            rows.push(ListItem::new(Line::from(Span::styled(
                section.to_string(),
                app.ui
                    .theme
                    .title_style
                    .add_modifier(Modifier::BOLD | Modifier::DIM),
            ))));
        }
        if index == picker.selected {
            selected_row = rows.len();
        }
        let checked = app
            .tools_picker_state()
            .map(|state| state.is_checked(&item.id))
            .unwrap_or(false);
        let left = format!("[{}] {}", if checked { "x" } else { " " }, item.label);
        let right_spans = tools_item_right_spans(app, item);
        let right_width: usize = right_spans
            .iter()
            .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
            .sum();
        let left_width = UnicodeWidthStr::width(left.as_str());
        let max_width = available_width.max(1);
        let mut spans = Vec::new();
        let right_fits = right_width > 0 && max_width > left_width + right_width;
        if tools_item_is_dangerous(item) && !right_fits {
            let warning_style = app
                .ui
                .theme
                .app_messages
                .style(AppMessageKind::Warning)
                .text_style
                .add_modifier(Modifier::BOLD);
            spans.push(Span::styled("⚠ ", warning_style));
        }
        spans.push(Span::styled(left, app.ui.theme.assistant_text_style));
        if right_fits {
            let gap = max_width - left_width - right_width;
            spans.push(Span::raw(" ".repeat(gap)));
            spans.extend(right_spans);
        }
        rows.push(ListItem::new(Line::from(spans)));
    }
    (rows, selected_row)
}

fn tool_argument_summary(
    spec: &crate::core::builtin_tools::BuiltinToolSpec,
    config: &crate::core::config::data::Config,
) -> String {
    let parameters = crate::core::builtin_tools::parameters_for_config(spec, config);
    let Some(properties) = parameters
        .get("properties")
        .and_then(|value| value.as_object())
    else {
        return "none".to_string();
    };
    if properties.is_empty() {
        return "none".to_string();
    }
    let required: Vec<&str> = parameters
        .get("required")
        .and_then(|value| value.as_array())
        .map(|items| items.iter().filter_map(|item| item.as_str()).collect())
        .unwrap_or_default();
    properties
        .keys()
        .map(|name| {
            if required.contains(&name.as_str()) {
                name.to_string()
            } else {
                format!("{name}?")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn build_tools_detail_lines(app: &App, item: &crate::ui::picker::PickerItem) -> Vec<Line<'static>> {
    let theme = &app.ui.theme;
    let state = app.tools_picker_state();
    let cross = state
        .map(|state| state.cross_provider_access)
        .unwrap_or(app.config.builtin_tools.cross_provider_access);
    let interactive = state
        .map(|state| state.allow_interactive_commands)
        .unwrap_or(app.config.builtin_tools.allow_interactive_commands);
    let warning_style = theme
        .app_messages
        .style(AppMessageKind::Warning)
        .text_style
        .add_modifier(Modifier::BOLD);
    let meta_style = theme.system_text_style;
    let title_style = theme.title_style.add_modifier(Modifier::BOLD);
    let mut lines = Vec::new();

    match item.id.as_str() {
        crate::core::builtin_tools::PERMISSION_CROSS_PROVIDER_ID => {
            let tools_enabled = |id: &str| {
                state.map(|state| state.is_enabled(id)).unwrap_or_else(|| {
                    crate::core::builtin_tools::is_id_enabled(&app.config.builtin_tools.enabled, id)
                })
            };
            let models_enabled = tools_enabled("models");
            let run_prompt_enabled = tools_enabled("run_prompt");
            let heading_style = theme.assistant_text_style.add_modifier(Modifier::BOLD);
            let subheading_style = meta_style.add_modifier(Modifier::BOLD);

            lines.push(Line::from(Span::styled(
                "Permission scope",
                meta_style.add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                "Allow cross-provider access",
                heading_style,
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Lets enabled model tools work beyond the active provider.",
                theme.assistant_text_style,
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Current effect:",
                subheading_style,
            )));
            if !models_enabled && !run_prompt_enabled {
                lines.push(Line::from(vec![
                    Span::styled("  No effect", heading_style),
                    Span::styled(
                        " — Models and Run prompt are both off.",
                        theme.assistant_text_style,
                    ),
                ]));
            } else {
                if models_enabled {
                    lines.push(Line::from(vec![
                        Span::styled("  • ", meta_style),
                        Span::styled("Models", heading_style),
                        Span::styled(
                            if cross {
                                " — can browse providers and list models from any provider"
                            } else {
                                " — lists models for the active provider only"
                            },
                            theme.assistant_text_style,
                        ),
                    ]));
                }
                if run_prompt_enabled {
                    lines.push(Line::from(vec![
                        Span::styled("  • ", meta_style),
                        Span::styled("Run prompt", heading_style),
                        Span::styled(
                            if cross {
                                " — can target any configured provider"
                            } else {
                                " — targets the active provider only"
                            },
                            theme.assistant_text_style,
                        ),
                    ]));
                }
            }
            return lines;
        }
        crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID => {
            let execute_enabled = state
                .map(|state| state.is_enabled("execute_command"))
                .unwrap_or_else(|| {
                    crate::core::builtin_tools::is_id_enabled(
                        &app.config.builtin_tools.enabled,
                        "execute_command",
                    )
                });
            let heading_style = theme.assistant_text_style.add_modifier(Modifier::BOLD);
            let subheading_style = meta_style.add_modifier(Modifier::BOLD);
            let warning_body_style = theme.app_messages.style(AppMessageKind::Warning).text_style;

            lines.push(Line::from(Span::styled(
                "Permission scope",
                meta_style.add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                "Allow interactive commands",
                heading_style,
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("⚠ DANGEROUS", warning_style),
                Span::styled(
                    " — Allows Execute command to hand over the terminal for interactive commands.",
                    warning_body_style,
                ),
            ]));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Current effect:",
                subheading_style,
            )));
            if !execute_enabled {
                lines.push(Line::from(vec![
                    Span::styled("  No effect", heading_style),
                    Span::styled(" — Execute command is off.", theme.assistant_text_style),
                ]));
            } else if !interactive {
                lines.push(Line::from(vec![
                    Span::styled("  • ", meta_style),
                    Span::styled("Execute command", heading_style),
                    Span::styled(
                        " — runs non-interactively only; interactive: true is unavailable",
                        theme.assistant_text_style,
                    ),
                ]));
            } else {
                lines.push(Line::from(vec![
                    Span::styled("  • ", meta_style),
                    Span::styled("Execute command", heading_style),
                    Span::styled(
                        " — can run interactive terminal handoffs (sudo/ssh)",
                        theme.assistant_text_style,
                    ),
                ]));
                lines.push(Line::from(vec![
                    Span::styled("  • ", meta_style),
                    Span::styled("Approval", heading_style),
                    Span::styled(
                        if app.config.builtin_tools.yolo {
                            " — YOLO tools currently auto-approves calls"
                        } else {
                            " — each call still asks for approval"
                        },
                        theme.assistant_text_style,
                    ),
                ]));
            }
            return lines;
        }
        _ => {}
    }

    let Some(spec) = crate::core::builtin_tools::find_spec_by_id(&item.id) else {
        lines.push(Line::from(Span::styled(
            "No details available.",
            meta_style,
        )));
        return lines;
    };
    lines.push(Line::from(Span::styled(
        format!("{}  ·  {}", spec.label, spec.group),
        title_style,
    )));
    if let Some(warning) = spec.warning {
        lines.push(Line::from(Span::styled(
            format!("⚠ {warning}"),
            warning_style,
        )));
    }
    lines.push(Line::from(Span::styled(
        crate::core::builtin_tools::description_for_config(spec, &app.config),
        theme.assistant_text_style,
    )));
    lines.push(Line::from(""));
    if matches!(spec.id, "models" | "run_prompt") {
        lines.push(Line::from(Span::styled(
            format!(
                "Provider access: {}",
                if cross {
                    "all configured providers"
                } else {
                    "current provider only"
                }
            ),
            meta_style,
        )));
        if !cross {
            lines.push(Line::from(Span::styled(
                r#"  Enable "Allow cross-provider access" to change this."#,
                meta_style,
            )));
        }
    }
    if spec.id == "execute_command" {
        lines.push(Line::from(Span::styled(
            format!(
                "Interactive commands: {}",
                if interactive { "enabled" } else { "disabled" }
            ),
            meta_style,
        )));
        if !interactive {
            lines.push(Line::from(Span::styled(
                r#"  Enable "Allow interactive commands" to change this."#,
                meta_style,
            )));
        }
    }
    if spec.id == "web_search" {
        lines.push(Line::from(Span::styled(
            "Current behavior:",
            meta_style.add_modifier(Modifier::BOLD),
        )));
        let behavior = app
            .tools_picker_state()
            .map(|state| state.web_search_behavior.clone())
            .unwrap_or_else(|| "Auto chooses Brave when configured, otherwise Exa.".to_string());
        lines.push(Line::from(Span::styled(
            behavior,
            theme.assistant_text_style,
        )));
        lines.push(Line::from(Span::styled(
            r#"  Override per call with service: "exa" or "brave"."#,
            meta_style,
        )));
    }
    lines.push(Line::from(Span::styled(
        format!(
            "Approval: {}",
            if app.config.builtin_tools.yolo {
                "YOLO enabled (auto-approved)"
            } else {
                "prompts unless /yolo tools on"
            }
        ),
        meta_style,
    )));
    lines.push(Line::from(Span::styled(
        format!("Arguments: {}", tool_argument_summary(spec, &app.config)),
        meta_style,
    )));
    lines
}

fn render_tools_detail(
    f: &mut ratatui::Frame,
    app: &App,
    picker: &crate::ui::picker::PickerState,
    area: Rect,
) {
    let lines = match picker.get_selected_item() {
        Some(item) => build_tools_detail_lines(app, item),
        None => vec![Line::from(Span::styled(
            "No matches.",
            app.ui.theme.system_text_style,
        ))],
    };
    let paragraph = Paragraph::new(Text::from(lines))
        .style(Style::default().bg(app.ui.theme.background_color))
        .wrap(Wrap { trim: false });
    f.render_widget(paragraph, area);
}

fn render_tools_footer(f: &mut ratatui::Frame, app: &App, area: Rect) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let theme = &app.ui.theme;
    let width = area.width as usize;
    let full_controls = "↑↓=Move • Space=Toggle • Enter=Save • Esc=Cancel • Ctrl+O=Full schema";
    let short_controls = "↑↓ Move · Space Toggle · Enter Save · Esc Cancel";
    let controls = if UnicodeWidthStr::width(full_controls) <= width {
        full_controls
    } else {
        short_controls
    };
    let mut lines = vec![Line::from(Span::styled(controls, theme.system_text_style))];
    if area.height >= 2 {
        let warning_armed = app
            .tools_picker_state()
            .is_some_and(|state| state.esc_discard_armed);
        let warning_style = theme
            .app_messages
            .style(AppMessageKind::Warning)
            .text_style
            .add_modifier(Modifier::BOLD);
        let left = if warning_armed {
            "Unsaved changes — Esc again discards; Enter saves"
        } else if app.session.tools_disabled {
            "Disabled for this session (--disable-tools)"
        } else {
            "Scopes widen tools; they do not enable them."
        };
        let left_style = if warning_armed {
            warning_style
        } else {
            theme.system_text_style
        };
        let yolo_on = app.config.builtin_tools.yolo;
        let right = if yolo_on { "YOLO: ON" } else { "YOLO: off" };
        let right_style = if yolo_on {
            warning_style
        } else {
            theme.system_text_style
        };
        let left_width = UnicodeWidthStr::width(left);
        let right_width = UnicodeWidthStr::width(right);
        if width > left_width + right_width {
            let gap = width - left_width - right_width;
            lines.push(Line::from(vec![
                Span::styled(left.to_string(), left_style),
                Span::raw(" ".repeat(gap)),
                Span::styled(right.to_string(), right_style),
            ]));
        } else {
            lines.push(Line::from(vec![
                Span::styled(format!("{left}  "), left_style),
                Span::styled(right.to_string(), right_style),
            ]));
        }
    }
    f.render_widget(Paragraph::new(Text::from(lines)), area);
}

pub(crate) fn render_tools_picker_modal(
    f: &mut ratatui::Frame,
    app: &App,
    picker: &crate::ui::picker::PickerState,
) {
    let layout =
        crate::ui::detail_modal::render_detail_modal_frame(f, &picker.title, &app.ui.theme);
    let (items, selected_row) =
        build_tools_picker_rows(app, picker, layout.list.width.saturating_sub(2) as usize);
    let list = List::new(items)
        .style(Style::default().bg(app.ui.theme.background_color))
        .highlight_style(
            app.ui
                .theme
                .streaming_indicator_style
                .add_modifier(Modifier::BOLD | Modifier::REVERSED),
        )
        .highlight_symbol("▶ ");
    f.render_stateful_widget(list, layout.list, &mut make_list_state(selected_row));
    render_tools_detail(f, app, picker, layout.detail);
    render_tools_footer(f, app, layout.footer);
}

fn make_list_state(selected: usize) -> ratatui::widgets::ListState {
    let mut state = ratatui::widgets::ListState::default();
    state.select(Some(selected));
    state
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::create_test_app;

    #[test]
    fn web_search_detail_shows_current_backend() {
        let mut env = crate::utils::test_utils::TestEnvVarGuard::new();
        env.remove_var("BRAVE_SEARCH_API_KEY");
        env.remove_var("BRAVE_API_KEY");
        let mut app = create_test_app();
        app.config.builtin_tools.enabled = vec!["web_search".to_string()];
        app.open_tools_picker();
        let text_for = |app: &App| {
            let item = app
                .picker_state()
                .expect("picker")
                .items
                .iter()
                .find(|item| item.id == "web_search")
                .expect("web search item")
                .clone();
            build_tools_detail_lines(app, &item)
                .into_iter()
                .flat_map(|line| line.spans.into_iter())
                .map(|span| span.content.into_owned())
                .collect::<Vec<_>>()
                .join("")
        };
        let exa = text_for(&app);
        assert!(exa.contains("Current behavior:"));
        assert!(exa.contains("Auto uses Exa Search"));
        assert!(exa.contains("service: \"exa\" or \"brave\""));

        env.set_var("BRAVE_SEARCH_API_KEY", "test-key");
        app.open_tools_picker();
        let brave = text_for(&app);
        assert!(brave.contains("Auto uses Brave Search"));
        assert!(brave.contains("BRAVE_SEARCH_API_KEY"));
    }

    #[test]
    fn tools_detail_reflects_live_permission_scope_dependencies() {
        let mut app = create_test_app();
        app.config.builtin_tools.enabled =
            vec!["models".to_string(), "execute_command".to_string()];
        app.open_tools_picker();
        let text_for = |app: &App, id: &str| {
            let item = app
                .picker_state()
                .expect("picker")
                .items
                .iter()
                .find(|item| item.id == id)
                .expect("item")
                .clone();
            build_tools_detail_lines(app, &item)
                .into_iter()
                .flat_map(|line| line.spans.into_iter())
                .map(|span| span.content.into_owned())
                .collect::<Vec<_>>()
                .join("")
        };

        let models = text_for(&app, "models");
        assert!(models.contains("Provider access: current provider only"));
        assert!(models.contains("Allow cross-provider access"));
        app.tools_picker_state_mut()
            .expect("tools state")
            .cross_provider_access = true;
        let models = text_for(&app, "models");
        assert!(models.contains("Provider access: all configured providers"));
        assert!(!models.contains("to change this"));

        let execute = text_for(&app, "execute_command");
        assert!(execute.contains("DANGEROUS"));
        assert!(execute.contains("Interactive commands: disabled"));
        app.tools_picker_state_mut()
            .expect("tools state")
            .allow_interactive_commands = true;
        let execute = text_for(&app, "execute_command");
        assert!(execute.contains("Interactive commands: enabled"));
    }

    #[test]
    fn permission_scope_details_describe_current_effects() {
        let mut app = create_test_app();
        app.config.builtin_tools.enabled =
            vec!["models".to_string(), "execute_command".to_string()];
        app.open_tools_picker();
        let text_for = |app: &App, id: &str| {
            let item = app
                .picker_state()
                .expect("picker")
                .items
                .iter()
                .find(|item| item.id == id)
                .expect("item")
                .clone();
            build_tools_detail_lines(app, &item)
                .into_iter()
                .flat_map(|line| line.spans.into_iter())
                .map(|span| span.content.into_owned())
                .collect::<Vec<_>>()
                .join("")
        };

        let cross_id = crate::core::builtin_tools::PERMISSION_CROSS_PROVIDER_ID;
        let cross = text_for(&app, cross_id);
        assert!(cross.contains("Current effect:"));
        assert!(!cross.contains("Current:"));
        assert!(cross.contains("Models — lists models for the active provider only"));
        assert!(!cross.contains("Run prompt —"));

        app.tools_picker_state_mut()
            .expect("tools state")
            .cross_provider_access = true;
        let cross = text_for(&app, cross_id);
        assert!(cross.contains("Models — can browse providers and list models from any provider"));

        app.tools_picker_state_mut()
            .expect("tools state")
            .enabled
            .remove("models");
        let cross = text_for(&app, cross_id);
        assert!(cross.contains("No effect — Models and Run prompt are both off."));

        let interactive_id = crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID;
        let interactive = text_for(&app, interactive_id);
        assert!(interactive.contains("Execute command — runs non-interactively only"));

        app.tools_picker_state_mut()
            .expect("tools state")
            .allow_interactive_commands = true;
        let interactive = text_for(&app, interactive_id);
        assert!(interactive.contains("can run interactive terminal handoffs"));
        assert!(interactive.contains("each call still asks for approval"));

        app.config.builtin_tools.yolo = true;
        let interactive = text_for(&app, interactive_id);
        assert!(interactive.contains("YOLO tools currently auto-approves calls"));
    }

    #[test]
    fn tools_picker_sections_include_permission_scopes() {
        assert_eq!(
            tools_picker_section(crate::core::builtin_tools::PERMISSION_CROSS_PROVIDER_ID),
            "Permission scopes"
        );
        assert_eq!(
            tools_picker_section(crate::core::builtin_tools::PERMISSION_INTERACTIVE_COMMANDS_ID),
            "Permission scopes"
        );
        assert_eq!(tools_picker_section("models"), "Models");
        assert_eq!(tools_picker_section("execute_command"), "System & web");
    }
}
