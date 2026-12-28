//! The inspect window and the plain picker.

use super::{position_label, recent_message};
use crate::app::picker::{is_special_entry, NEW_ENTRY_ID};
use crate::app::{App, InspectMode, PickerMode, ToolInspectKind, ToolInspectView};
use crate::core::text_wrapping::{TextWrapper, WrapConfig};
use crate::ui::detail_modal::{render_detail_list, LIST_MARKER_WIDTH};
use crate::ui::dialog::{dialog_block, render_dialog_block};
use crate::ui::key_bar::{Key, KeyBar};
use crate::ui::picker::PickerState;
use crate::utils::text::collapse_whitespace;
use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{ListItem, Padding, Paragraph, Wrap},
    Frame,
};
use unicode_width::UnicodeWidthStr;

const LIST_WIDTH: u16 = 72;

pub(super) fn render_inspect(f: &mut Frame, app: &mut App, modal_space: Rect) {
    let theme = app.ui.theme.clone();
    let inspect_title = app
        .inspect_state()
        .map(|state| state.title.clone())
        .unwrap_or_else(|| "Inspect".to_string());
    let area = centered_rect(80, 80, modal_space);

    let block = dialog_block(&inspect_title, &theme).padding(Padding::horizontal(1));
    let bar = KeyBar::new(inspect_keys(app)).message(recent_message(app));
    let block = bar.add_to(block, area.width, &theme);
    let content_area = render_dialog_block(f, area, block, &theme);

    let body_area = inset_rect(content_area, 0, 1);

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
}

fn inspect_keys(app: &App) -> Vec<Key> {
    let Some(state) = app.inspect_state() else {
        return Vec::new();
    };
    let InspectMode::ToolCalls { view, kind, .. } = state.mode else {
        let close = if app.active_picker().is_some() {
            "back"
        } else {
            "close"
        };
        return vec![Key::new("↑/↓", "scroll"), Key::main("Esc", close)];
    };
    let mut keys = vec![Key::new("←/→", "other calls")];
    if kind == ToolInspectKind::Result {
        let other = match view {
            ToolInspectView::Result => "show request",
            ToolInspectView::Request => "show result",
        };
        keys.push(Key::new("Tab", other));
    }
    keys.push(Key::new("C", "copy"));
    keys.push(Key::new("D", if state.decoded { "raw" } else { "decode" }));
    keys.push(Key::main("Esc", "close"));
    keys
}

pub(super) fn render_picker(f: &mut Frame, app: &App, picker: &PickerState, modal_space: Rect) {
    let area = list_area(modal_space);

    let theme = &app.ui.theme;
    let block = dialog_block(&picker.title, theme)
        .padding(Padding::horizontal(1))
        .title_top(Line::styled(position_label(picker), theme.dialog.muted).right_aligned());
    let bar = KeyBar::new(picker_keys(app)).message(recent_message(app));
    let block = bar.add_to(block, area.width, theme);
    let content_area = render_dialog_block(f, area, block, theme);

    let is_mcp = app.current_picker_mode() == Some(PickerMode::Mcp);
    let server = picker.selected_id().filter(|_| is_mcp);
    let server = server.and_then(|id| app.mcp.server(id));
    let details = server.map(|server| collapse_whitespace(&app.mcp_server_details(server)));
    let details = details
        .as_deref()
        .or(picker.get_selected_metadata())
        .unwrap_or("No metadata available");
    let (details, details_style) = match server.and_then(|server| server.last_error.as_ref()) {
        // Errors say what to do, so they have to be readable.
        Some(_) => {
            let limit = usize::from(content_area.height / 2).max(1);
            let width = usize::from(content_area.width).max(1);
            let lines = TextWrapper::wrap_lines(details, width, limit);
            (lines.join("\n"), theme.error_text_style)
        }
        None => (details.to_owned(), theme.dialog.muted),
    };
    let details_height = details.lines().count().max(1) as u16;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1), // List area
            Constraint::Length(details_height),
        ])
        .split(content_area);
    // Add an extra inset for whitespace inside list area
    let list_area = inset_rect(chunks[0], 0, 1);
    let metadata_area = chunks[1];

    // Items styled to match theme; we render inside inner content area to create whitespace
    let width = usize::from(list_area.width.saturating_sub(LIST_MARKER_WIDTH));
    let items: Vec<ListItem> = picker
        .items
        .iter()
        .map(|it| {
            let text = theme.assistant_text_style;
            let server = is_mcp.then(|| app.mcp.server(&it.id)).flatten();
            let (label, note) = match (it.label.strip_suffix('*'), server) {
                (_, Some(server)) => (it.label.as_str(), app.mcp_server_status(server)),
                (Some(label), None) => (label, "default"),
                (None, None) => return ListItem::new(Line::styled(it.label.clone(), text)),
            };
            let gap = width.saturating_sub(label.width() + note.len());
            ListItem::new(Line::from(vec![
                Span::styled(label.to_owned(), text),
                Span::raw(" ".repeat(gap.max(1))),
                Span::styled(note, theme.dialog.muted),
            ]))
        })
        .collect();

    render_detail_list(f, list_area, items, picker.selected, theme);

    f.render_widget(Paragraph::new(details).style(details_style), metadata_area);
}

/// Wide enough for the keys at the bottom, if possible.
fn list_area(space: Rect) -> Rect {
    let area = centered_rect(60, 60, space);
    let width = area
        .width
        .max(LIST_WIDTH)
        .min(space.width.saturating_sub(4));
    Rect {
        x: space.x + (space.width - width) / 2,
        width,
        ..area
    }
}

pub(super) fn picker_keys(app: &App) -> Vec<Key> {
    let Some(picker) = app.active_picker() else {
        return Vec::new();
    };
    let mode = app.current_picker_mode();
    let close = match mode {
        Some(PickerMode::Provider) if app.picker.startup_requires_provider => "quit",
        Some(PickerMode::Model) if app.picker.startup_requires_model => {
            if app.picker.startup_multiple_providers_available {
                "back"
            } else {
                "quit"
            }
        }
        _ => "close",
    };
    let close = Key::main("Esc", close);
    let selected = picker.state.get_selected_item();
    let id = selected.map_or("", |item| item.id.as_str());
    if id == NEW_ENTRY_ID {
        return vec![Key::main("Enter", "create"), close];
    }

    let is_mcp = mode == Some(PickerMode::Mcp);
    let mut keys = vec![Key::main("Enter", if is_mcp { "show" } else { "use" })];
    let is_special = is_special_entry(id);
    if matches!(
        mode,
        Some(PickerMode::Persona | PickerMode::Preset | PickerMode::Provider | PickerMode::Mcp)
    ) && !is_special
    {
        keys.push(Key::new("F2", "edit"));
    }
    // Settings from the environment have no place in the config file.
    let can_save = !is_mcp && !(app.session.startup_env_only && mode == Some(PickerMode::Model));
    if !is_mcp && selected.is_some_and(|item| item.label.ends_with('*')) {
        keys.push(Key::new("Del", "remove default"));
    } else if can_save && !is_special {
        keys.push(Key::new("Alt+Enter", "make default"));
    }
    if picker.search_filter().is_empty() {
        keys.push(Key::new("Type", "to search"));
    }
    keys.push(Key::new("Ctrl+O", "read"));
    keys.push(close);
    keys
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
