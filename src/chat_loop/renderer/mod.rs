//! Terminal UI rendering with Ratatui.
//!
//! This module composes the chat transcript, pickers, and input area using
//! Ratatui layout primitives. It caches wrapped lines for performance,
//! adapts styling when pickers are open, and projects mode-specific prompts
//! (compose, edit, streaming indicators) into the title bar.
//!
//! Scroll state and OSC hyperlink metadata are recomputed only when necessary
//! to keep redraws responsive.

mod compose;
mod input;
mod overlays;
mod palette;
mod transcript;

use self::compose::{compose_panel_area, render_compose_panel};
use self::input::render_input;
use self::overlays::{render_inspect, render_picker};
use self::palette::render_palette;
use self::transcript::render_transcript;
use crate::app::thinking::PanelPlacement;
use crate::app::ui_state::UiFocus;
use crate::app::{App, PickerMode};
use crate::chat_loop::compose::shows_compose_panel;
use crate::chat_loop::session_picker::render_session_picker_modal;
use crate::chat_loop::tools_picker::render_tools_picker_modal;
use crate::ui::dialog::fade_backdrop;
use crate::ui::form::render_form;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap},
    Frame,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn ui(f: &mut Frame, app: &mut App) {
    // Paint full-frame background based on theme to ensure readable contrast
    let bg_block = Block::default().style(Style::default().bg(app.ui.theme.background_color));
    f.render_widget(bg_block, f.area());

    // Calculate dynamic input area height based on content
    let placement = app.ui.thinking_placement(f.area().as_size());
    let chat_size = PanelPlacement::chat_size(placement, f.area().as_size());
    let input_area_height = app.ui.calculate_input_area_height(f.area().width);

    let [above_input, input_area] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(input_area_height + 2), // +2 for borders
    ])
    .areas(f.area());
    let transcript_area = match placement {
        None => above_input,
        Some(PanelPlacement::Side { width }) => {
            let [transcript, panel] =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(width)])
                    .areas(above_input);
            render_thinking_panel(f, app, panel, Borders::LEFT);
            transcript
        }
        Some(PanelPlacement::Below { height }) => {
            let [transcript, panel] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(height)])
                    .areas(above_input);
            render_thinking_panel(f, app, panel, Borders::TOP);
            transcript
        }
    };

    // Delegate available-height computation to the conversation controller
    let available_height = app
        .conversation()
        .calculate_available_height(chat_size.height, input_area_height);
    let compose_panel = shows_compose_panel(app)
        .then(|| compose_panel_area(app, above_input))
        .flatten();
    let covered = compose_panel.map_or(0, |panel| transcript_area.bottom().saturating_sub(panel.y));
    render_transcript(f, app, transcript_area, available_height, covered);
    if let Some(panel) = compose_panel.filter(|_| !app.forms.is_open()) {
        render_compose_panel(f, app, panel);
    }
    render_input(f, app, input_area);

    // An overlay could cover the exit prompt.
    if app.ui.exit_prompt.is_some() {
        return;
    }

    // The theme list shows the chat in the colors of the selected theme.
    let is_dialog_open = app.forms.is_open()
        || app.inspect_state().is_some()
        || app
            .current_picker_mode()
            .is_some_and(|mode| mode != PickerMode::Theme);
    if is_dialog_open {
        // The input stays readable, since its frame shows messages about the dialog.
        fade_backdrop(f.buffer_mut(), above_input, &app.ui.theme);
    }

    let modal_space = Rect::from((f.area().as_position(), chat_size));
    if let Some(form) = app.forms.current_mut() {
        render_form(f, modal_space, form, &app.ui.theme);
        if let Some(panel) = compose_panel {
            render_compose_panel(f, app, panel);
        }
    } else if app.inspect_state().is_some() {
        render_inspect(f, app, modal_space);
    } else if let Some(picker) = app.picker_state() {
        match app.current_picker_mode() {
            Some(PickerMode::Tools) => render_tools_picker_modal(f, app, picker, modal_space),
            Some(PickerMode::SavedSession) => {
                render_session_picker_modal(f, app, picker, modal_space);
            }
            _ => match app.command_picker_state() {
                Some(commands) => render_palette(f, app, picker, commands, modal_space),
                None => render_picker(f, app, picker, modal_space),
            },
        }
    }
}

fn render_thinking_panel(f: &mut Frame, app: &mut App, area: Rect, border: Borders) {
    let theme = &app.ui.theme;
    let background = Style::default().bg(theme.background_color);
    let focus = if app.ui.focus == UiFocus::Thinking {
        "›"
    } else {
        "·"
    };
    let position = if app.ui.thinking.is_scrolled_up() {
        " (scrolled up)"
    } else {
        ""
    };
    let block = Block::default()
        .borders(border)
        .border_style(theme.input_border_style)
        .style(background)
        .padding(Padding::horizontal(1))
        .title(Span::styled(
            format!("{focus} Thinking, not saved{position} "),
            theme.title_style,
        ));
    let style = theme.system_text_style.patch(background);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if app.ui.thinking.is_empty() {
        let hint = Paragraph::new(vec![
            Line::raw("The model's thinking appears here if the provider sends it."),
            Line::default(),
            Line::raw("Type /thinking to hide this panel."),
        ])
        .style(style.add_modifier(Modifier::DIM))
        .wrap(Wrap { trim: true });
        f.render_widget(hint, inner);
        return;
    }
    let lines = app.ui.thinking.visible_lines(inner.width, inner.height);
    let lines: Vec<Line> = lines.iter().map(|line| Line::raw(line.as_str())).collect();
    f.render_widget(Paragraph::new(lines).style(style), inner);
}

pub(super) fn truncate_to_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_width {
        return text.to_string();
    }

    let graphemes: Vec<&str> = UnicodeSegmentation::graphemes(text, true).collect();
    let mut truncated = String::new();
    for grapheme in graphemes {
        let next = format!("{}{}", truncated, grapheme);
        if UnicodeWidthStr::width(next.as_str()) > max_width.saturating_sub(1) {
            truncated.push('…');
            return truncated;
        }
        truncated.push_str(grapheme);
    }
    truncated
}

/// The saved session awaiting delete confirmation, if any.
pub(super) fn pending_session_delete(app: &App) -> Option<&crate::ui::picker::PickerItem> {
    app.saved_session_picker_state()?.pending_delete.as_ref()
}

#[cfg(test)]
mod tests;
