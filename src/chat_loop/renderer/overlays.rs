//! The inspect window and the plain picker.

use crate::app::picker::{is_special_entry, NEW_ENTRY_ID};
use crate::app::{App, InspectMode};
use crate::core::text_wrapping::{TextWrapper, WrapConfig};
use crate::ui::detail_modal::render_detail_list;
use crate::ui::dialog::{dialog_block, key_hints, render_dialog_block};
use crate::ui::picker::PickerState;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{ListItem, Padding, Paragraph, Wrap},
    Frame,
};

pub(super) fn render_inspect(f: &mut Frame, app: &mut App, modal_space: Rect) {
    let theme = app.ui.theme.clone();
    let inspect_title = app
        .inspect_state()
        .map(|state| state.title.clone())
        .unwrap_or_else(|| "Inspect".to_string());
    let area = centered_rect(80, 80, modal_space);

    let block = dialog_block(&inspect_title, &theme).padding(Padding::horizontal(1));
    let content_area = render_dialog_block(f, area, block, &theme);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(2)])
        .split(content_area);

    let body_area = inset_rect(chunks[0], 0, 1);
    let help_area = chunks[1];

    if let Some(inspect_state) = app.inspect_state_mut() {
        let wrap_width = body_area.width as usize;
        let wrap_config = WrapConfig::new(wrap_width);
        let wrapped_text = TextWrapper::wrap_text(&inspect_state.content, &wrap_config);
        let total_lines = TextWrapper::count_wrapped_lines(&inspect_state.content, &wrap_config);
        let visible_height = body_area.height.max(1) as usize;
        let max_scroll = total_lines.saturating_sub(visible_height);
        let max_scroll_u16 = max_scroll.min(u16::MAX as usize) as u16;
        if inspect_state.scroll_offset > max_scroll_u16 {
            inspect_state.scroll_offset = max_scroll_u16;
        }

        let paragraph = Paragraph::new(wrapped_text)
            .style(
                theme
                    .assistant_text_style
                    .patch(Style::default().bg(theme.dialog.background)),
            )
            .wrap(Wrap { trim: false })
            .scroll((inspect_state.scroll_offset, 0));
        f.render_widget(paragraph, body_area);
    }

    let inspect_state = app.inspect_state();
    let inspect_mode = inspect_state.map(|state| state.mode);
    let decoded = inspect_state.map(|state| state.decoded).unwrap_or(false);
    let in_picker = app.active_picker().is_some();
    let (line1, line2): (String, String) = match inspect_mode {
        Some(InspectMode::ToolCalls { view, kind, .. }) => {
            let toggle_label = match (kind, view) {
                (crate::app::ToolInspectKind::Result, crate::app::ToolInspectView::Result) => {
                    Some("Tab=Show request")
                }
                (crate::app::ToolInspectKind::Result, crate::app::ToolInspectView::Request) => {
                    Some("Tab=Show result")
                }
                _ => None,
            };
            let toggle = toggle_label
                .map(|label| format!(" • {}", label))
                .unwrap_or_default();
            (
                format!(
                    "Esc=Close • D={} • C=Copy{} • ←/→=Prev/Next",
                    if decoded { "Raw" } else { "Decode" },
                    toggle
                ),
                "↑/↓=Scroll • PgUp/PgDn=Page • Home/End=Jump".to_string(),
            )
        }
        _ if in_picker => (
            "Esc=Back to picker • ↑/↓=Scroll • PgUp/PgDn=Page".to_string(),
            "Home/End=Jump".to_string(),
        ),
        _ => (
            "Esc=Close • ↑/↓=Scroll • PgUp/PgDn=Page".to_string(),
            "Home/End=Jump".to_string(),
        ),
    };
    let help = Paragraph::new(vec![key_hints(&line1, &theme), key_hints(&line2, &theme)]);
    f.render_widget(help, help_area);
}

pub(super) fn render_picker(f: &mut Frame, app: &App, picker: &PickerState, modal_space: Rect) {
    let area = centered_rect(60, 60, modal_space);

    let theme = &app.ui.theme;
    let block = dialog_block(&picker.title, theme).padding(Padding::horizontal(1));
    let content_area = render_dialog_block(f, area, block, theme);
    // Split space to show list + metadata footer + help (2 lines)
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),    // List area
            Constraint::Length(1), // Metadata footer
            Constraint::Length(2), // Help area (2 lines)
        ])
        .split(content_area);
    // Add an extra inset for whitespace inside list area
    let list_area = inset_rect(chunks[0], 0, 1);
    let metadata_area = chunks[1];
    let help_area = chunks[2];

    // Items styled to match theme; we render inside inner content area to create whitespace
    let items: Vec<ListItem> = picker
        .items
        .iter()
        .map(|it| {
            ListItem::new(Line::from(Span::styled(
                it.label.clone(),
                app.ui.theme.assistant_text_style,
            )))
        })
        .collect();

    render_detail_list(f, list_area, items, picker.selected, theme);

    // Render metadata footer for selected item
    let metadata_text = picker
        .get_selected_metadata()
        .unwrap_or("No metadata available");
    let metadata = Paragraph::new(Span::styled(metadata_text, app.ui.theme.dialog.muted));
    f.render_widget(metadata, metadata_area);

    // Generate help text for picker
    let help_text = generate_picker_help_text(app);
    let help_lines: Vec<_> = help_text
        .lines()
        .map(|line| key_hints(line, theme))
        .collect();
    let help = Paragraph::new(help_lines);
    f.render_widget(help, help_area);
}

/// Generate help text for picker dialogs with appropriate shortcuts
pub(super) fn generate_picker_help_text(app: &App) -> String {
    // Check if current selection is a default (has asterisk)
    let selected_is_default = app
        .picker_state()
        .and_then(|picker| picker.get_selected_item())
        .map(|item| item.label.ends_with('*'))
        .unwrap_or(false);

    let del_help = if selected_is_default {
        " • Del=Remove default"
    } else {
        ""
    };

    // Get the search filter for the current picker mode
    let search_filter = match app.current_picker_mode() {
        Some(crate::app::PickerMode::Model) => app
            .model_picker_state()
            .map(|state| state.search_filter.as_str())
            .unwrap_or(""),
        Some(crate::app::PickerMode::Theme) => app
            .theme_picker_state()
            .map(|state| state.search_filter.as_str())
            .unwrap_or(""),
        Some(crate::app::PickerMode::Provider) => app
            .provider_picker_state()
            .map(|state| state.search_filter.as_str())
            .unwrap_or(""),
        Some(crate::app::PickerMode::Character) => app
            .character_picker_state()
            .map(|state| state.search_filter.as_str())
            .unwrap_or(""),
        Some(crate::app::PickerMode::Persona) => app
            .persona_picker_state()
            .map(|state| state.search_filter.as_str())
            .unwrap_or(""),
        Some(crate::app::PickerMode::Preset) => app
            .preset_picker_state()
            .map(|state| state.search_filter.as_str())
            .unwrap_or(""),
        Some(crate::app::PickerMode::Effort) => app
            .effort_picker_state()
            .map(|state| state.search_filter.as_str())
            .unwrap_or(""),
        _ => "",
    };

    let inspect_help = " • Ctrl+O=Inspect";
    let sort_help = match app.current_picker_mode() {
        Some(crate::app::PickerMode::Effort) => "",
        _ => " • F6=Sort",
    };
    let selected = app.picker_state().and_then(|picker| picker.selected_id());
    let has_form = matches!(
        app.current_picker_mode(),
        Some(crate::app::PickerMode::Persona | crate::app::PickerMode::Preset)
    );
    // It comes first, as the end of the line is cut off in narrow windows.
    let edit_help = if has_form && selected.is_some_and(|id| !is_special_entry(id)) {
        "F2=Edit • "
    } else {
        ""
    };
    let first_line = if search_filter.is_empty() {
        format!(
            "{}↑/↓=Navigate • PgUp/PgDn=Page{} • Type=Filter{}{}",
            edit_help, sort_help, inspect_help, del_help
        )
    } else {
        format!(
            "{}↑/↓=Navigate • PgUp/PgDn=Page • Backspace=Clear{}{}{}",
            edit_help, sort_help, inspect_help, del_help
        )
    };

    // Suppress persistent save option during env-only startup model selection
    let show_persist = !(app.session.startup_env_only
        && app.current_picker_mode() == Some(crate::app::PickerMode::Model));
    if selected == Some(NEW_ENTRY_ID) {
        format!("{first_line}\nEnter=Create")
    } else if show_persist {
        format!("{first_line}\nEnter=This session • Alt+Enter=As default")
    } else {
        format!("{}\nEnter=This session", first_line)
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints(
            [
                Constraint::Percentage((100 - percent_y) / 2),
                Constraint::Percentage(percent_y),
                Constraint::Percentage((100 - percent_y) / 2),
            ]
            .as_ref(),
        )
        .split(r);

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(
            [
                Constraint::Percentage((100 - percent_x) / 2),
                Constraint::Percentage(percent_x),
                Constraint::Percentage((100 - percent_x) / 2),
            ]
            .as_ref(),
        )
        .split(popup_layout[1]);

    horizontal[1]
}

fn inset_rect(r: Rect, dx: u16, dy: u16) -> Rect {
    let nx = r.x.saturating_add(dx);
    let ny = r.y.saturating_add(dy);
    let nw = r.width.saturating_sub(dx.saturating_mul(2));
    let nh = r.height.saturating_sub(dy.saturating_mul(2));
    Rect {
        x: nx,
        y: ny,
        width: nw,
        height: nh,
    }
}
