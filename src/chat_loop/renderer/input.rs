//! The input area: text, title, activity and status.

use super::is_dialog_open;
use crate::app::ui_state::{EditSelectTarget, FilePromptKind, ToolPrompt, UiFocus, UiState};
use crate::app::{App, ExitPrompt};
use crate::chat_loop::compose::is_composing;
use crate::core::attachments::Attachment;
use crate::core::message::AppMessageKind;
use crate::core::text_wrapping::display_text;
use crate::mcp::progress::Progress;
use crate::mcp::tools::McpToolHint;
use crate::ui::key_bar::{Key, KeyBar, Message};
use crate::ui::text_editor::EditorStyles;
use crate::utils::text::truncate_to_width;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
    Frame,
};
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;

/// The current frame of the pulsing indicator.
pub(super) fn activity_frame(ui: &UiState) -> &'static str {
    const FRAMES: [&str; 8] = ["○", "◔", "◑", "◕", "●", "◕", "◑", "◔"];
    const ROTATIONS_PER_SECOND: f32 = 0.5;
    let elapsed = ui.pulse_start.elapsed().as_secs_f32();
    FRAMES[(elapsed * ROTATIONS_PER_SECOND * FRAMES.len() as f32) as usize % FRAMES.len()]
}

pub(super) fn render_input(f: &mut Frame, app: &mut App, input_area: Rect) {
    let indicator = if app.ui.is_activity_indicator_visible() {
        activity_frame(&app.ui)
    } else {
        ""
    };
    let rejected = app.rejected_attachments();
    let warning = attachment_warning(app, &rejected, input_area.width);
    let title_style = if warning.is_some() {
        app.ui.theme.error_text_style
    } else {
        app.ui.theme.input_title_style
    };
    let mode = input_mode(app, input_area.width);
    let base_title = warning.map_or(mode.title, Cow::Owned);
    let progress = tool_progress(app).and_then(|progress| {
        let used = UnicodeWidthStr::width(&*base_title) + TITLE_EXTRA_WIDTH;
        progress_label(&progress, usize::from(input_area.width).checked_sub(used)?)
    });
    let indicator_label = match progress {
        Some(label) => Cow::Owned(label),
        None => {
            let label = activity_indicator_label(app);
            Cow::Borrowed(fitting_label(label, &base_title, input_area.width))
        }
    };

    let mut title = vec![Span::styled(format!(" {base_title} "), title_style)];
    if !indicator.is_empty() {
        let label = format!("{indicator}{indicator_label} ");
        let style = app.ui.theme.streaming_indicator_style;
        title.push(Span::styled(label, style));
    }
    let mut input_block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().bg(app.ui.theme.background_color))
        .border_style(app.ui.theme.input_border_style)
        .title(Line::from(title));
    // The dialog has the keys then.
    let is_quiet = app.ui.exit_prompt.is_none() && is_dialog_open(app);
    let bar = KeyBar {
        keys: if is_quiet { Vec::new() } else { mode.keys },
        message: status_message(app).filter(|_| !is_dialog_open(app)),
        keys_first: mode.keys_first,
    };
    input_block = bar.add_to(input_block, input_area.width, &app.ui.theme);

    let area = input_area;
    let inner = input_block.inner(area);
    f.render_widget(input_block, area);

    // Reserve a column for the focus indicator and render it
    let mut text_area = inner;
    let mut consumed_columns = 0;
    if inner.width > 0 {
        let indicator = if app.ui.is_input_focused() {
            "›"
        } else {
            "·"
        };
        let indicator_style = app
            .ui
            .theme
            .system_text_style
            .patch(Style::default().bg(app.ui.theme.background_color));
        let indicator_line = Line::from(Span::styled(indicator.to_string(), indicator_style));
        let indicator_paragraph = Paragraph::new(indicator_line)
            .style(Style::default().bg(app.ui.theme.background_color));
        let indicator_area = Rect {
            x: inner.x,
            y: inner.y,
            width: 1,
            height: inner.height,
        };
        f.render_widget(indicator_paragraph, indicator_area);
        consumed_columns += 1;

        if inner.width > 1 {
            let spacer_line = Line::from(Span::styled(" ".to_string(), indicator_style));
            let spacer_paragraph = Paragraph::new(spacer_line)
                .style(Style::default().bg(app.ui.theme.background_color));
            let spacer_area = Rect {
                x: inner.x.saturating_add(1),
                y: inner.y,
                width: 1,
                height: inner.height,
            };
            f.render_widget(spacer_paragraph, spacer_area);
            consumed_columns += 1;
        }
    }

    if consumed_columns > 0 {
        text_area.x = text_area.x.saturating_add(consumed_columns);
        text_area.width = text_area.width.saturating_sub(consumed_columns);
    }

    if app.ui.tool_prompt().is_some() {
        let width = UiState::input_text_width(input_area.width);
        let lines = question_lines(app, width, text_area.height);
        f.render_widget(Paragraph::new(lines), text_area);
        return;
    }

    // Render wrapped input text with a one-column right margin
    // Wrap one character earlier to avoid cursor touching the border
    let available_width = text_area.width.saturating_sub(1);
    if available_width > 0 && text_area.height > 0 {
        let terminal_width = input_area.width;
        app.ui.update_input_scroll(text_area.height, terminal_width);
        let width = UiState::input_text_width(terminal_width);
        let scroll = app.ui.input_scroll_offset;
        let style = app
            .ui
            .theme
            .input_text_style
            .patch(Style::default().bg(app.ui.theme.background_color));
        let styles = EditorStyles {
            text: style,
            selection: Style::default().add_modifier(Modifier::REVERSED),
            placeholder: app.ui.theme.md_link_style(),
        };
        let rows = scroll..scroll + usize::from(text_area.height);
        let lines = app.ui.input().lines(width, rows, &styles);
        f.render_widget(Paragraph::new(lines).style(style), text_area);

        // Suppress cursor when picker is open (as when selecting messages or code)
        if app.ui.is_input_active()
            && app.ui.is_input_focused()
            && app.active_picker().is_none()
            && !app.forms.is_open()
        {
            let (line, col) = app.ui.input().cursor_place(width);
            f.set_cursor_position((
                text_area.x.saturating_add(col as u16),
                text_area.y.saturating_add((line - scroll) as u16),
            ));
        }
    } else if text_area.width > 0 && text_area.height > 0 {
        let blank = Paragraph::new("")
            .style(Style::default().bg(app.ui.theme.background_color))
            .wrap(Wrap { trim: false });
        f.render_widget(blank, text_area);
    }
}

/// The part of a question that fits, with a note if there is more below.
fn question_lines(app: &mut App, width: usize, height: u16) -> Vec<Line<'static>> {
    let is_focused = app.ui.is_input_focused();
    let theme = app.ui.theme.clone();
    let Some(prompt) = app.ui.tool_prompt_mut() else {
        return Vec::new();
    };
    let height = usize::from(height);
    let (layout, scroll) = prompt.fit(width, height);
    let ranges: Vec<_> = layout
        .lines()
        .iter()
        .skip(scroll)
        .take(height)
        .map(|line| line.range.clone())
        .collect();
    let hidden = layout.line_count().saturating_sub(scroll + height);
    let text = &prompt.question;
    let mut lines: Vec<_> = ranges
        .into_iter()
        .map(|range| Line::styled(display_text(&text[range]), theme.input_text_style))
        .collect();
    if hidden > 0 {
        let how = if is_focused {
            "↓ to scroll"
        } else {
            "Tab and ↓ to scroll"
        };
        // The note takes the place of a line.
        let note = format!("… {} more lines, {how}", hidden + 1);
        let style = theme.app_message_style(AppMessageKind::Warning).text_style;
        lines.pop();
        lines.push(Line::styled(truncate_to_width(&note, width), style));
    }
    lines
}

/// The status, brighter while it is new.
pub(super) fn status_message(app: &App) -> Option<Message> {
    let text = app.ui.status.clone()?;
    let lower = text.to_ascii_lowercase();
    let is_error = ["error", "exists", "failed", "denied", "cancelled"]
        .iter()
        .any(|word| lower.contains(word));
    let style = if is_error {
        app.ui.theme.error_text_style
    } else {
        app.ui.theme.system_text_style
    };
    let age = app
        .ui
        .status_set_at
        .map(|set_at| set_at.elapsed().as_millis());
    let style = match age {
        Some(0..300) => style.add_modifier(Modifier::BOLD),
        Some(300..900) => style.add_modifier(Modifier::DIM),
        _ => style,
    };
    Some(Message {
        text,
        style,
        render: crate::commands::hint_line,
    })
}

pub(super) fn activity_indicator_label(app: &App) -> &'static str {
    match app.ui.activity_kind() {
        Some(crate::app::ActivityKind::Compaction) => " [compacting]",
        Some(crate::app::ActivityKind::Thinking) => " [thinking]",
        Some(crate::app::ActivityKind::McpOperation) => " [MCP]",
        Some(crate::app::ActivityKind::BuiltinOperation) => " [tool]",
        Some(crate::app::ActivityKind::ImageGeneration) => " [image]",
        _ => "",
    }
}

/// The progress of the MCP tool call that runs now.
fn tool_progress(app: &App) -> Option<Progress> {
    if app.ui.activity_kind() != Some(crate::app::ActivityKind::McpOperation) {
        return None;
    }
    let request = app.session.tool_pipeline.active_tool_request.as_ref()?;
    app.mcp.server(&request.server_id)?.progress.latest()
}

/// Shortens the server's message if there is little room. Returns nothing if there is
/// nothing useful to show.
pub(super) fn progress_label(progress: &Progress, room: usize) -> Option<String> {
    const MIN_MESSAGE_WIDTH: usize = 8;
    let amount = progress.amount();
    if let Some(message) = progress.message() {
        let start = match &amount {
            Some(amount) => format!(" [MCP {amount}: "),
            None => " [MCP: ".to_owned(),
        };
        let room = room.saturating_sub(UnicodeWidthStr::width(start.as_str()) + 1);
        if room >= MIN_MESSAGE_WIDTH.min(UnicodeWidthStr::width(message)) {
            return Some(format!("{start}{}]", truncate_to_width(message, room)));
        }
    }
    let label = format!(" [MCP {}]", amount?);
    (UnicodeWidthStr::width(label.as_str()) <= room).then_some(label)
}

/// Two border corners, the space around the title, and the indicator with a space.
const TITLE_EXTRA_WIDTH: usize = 6;

/// Leaves the label out if it would be cut off after the title and indicator.
pub(super) fn fitting_label<'a>(label: &'a str, title: &str, input_width: u16) -> &'a str {
    let used = UnicodeWidthStr::width(title) + UnicodeWidthStr::width(label) + TITLE_EXTRA_WIDTH;
    if used <= usize::from(input_width) {
        label
    } else {
        ""
    }
}

/// Replaces the title of the input while it has attachments that won't be sent.
fn attachment_warning(
    app: &App,
    rejected: &[(String, String)],
    input_width: u16,
) -> Option<String> {
    let (first, reason) = rejected.first()?;
    if app.ui.exit_prompt.is_some()
        || is_composing(app)
        || app.active_picker().is_some()
        || app.forms.is_open()
    {
        return None;
    }
    let what = match rejected.len() {
        1 => first.clone(),
        count => format!("{first} and {} more", count - 1),
    };
    let warning = format!("⚠ {what} won't be sent: {reason}");
    let room = usize::from(input_width.saturating_sub(3));
    Some(crate::utils::text::truncate_chars(&warning, room))
}

/// What the input is for right now.
pub(super) struct InputMode {
    pub title: Cow<'static, str>,
    pub keys: Vec<Key>,
    /// Whether the keys answer a question, so that they matter more than a message.
    pub keys_first: bool,
}

impl InputMode {
    fn new(title: impl Into<Cow<'static, str>>, keys: impl IntoIterator<Item = Key>) -> Self {
        Self {
            title: title.into(),
            keys: keys.into_iter().collect(),
            keys_first: true,
        }
    }
}

pub(super) fn input_mode(app: &App, input_width: u16) -> InputMode {
    let cancel = || Key::main("Esc", "cancel");
    if let Some(prompt) = app.ui.exit_prompt {
        return match prompt {
            ExitPrompt::Save => InputMode::new(
                "Save session before quitting?",
                [
                    Key::main("Y", "save"),
                    Key::main("N", "don't save"),
                    cancel(),
                ],
            ),
            ExitPrompt::ConfirmDiscard => InputMode::new(
                "Quit without saving?",
                [Key::main("Ctrl+C", "quit"), cancel()],
            ),
        };
    }
    let mut mode = base_mode(app, input_width);
    if is_composing(app) {
        mode.keys = vec![Key::main("Ctrl+X", "then a key"), cancel()];
        mode.keys_first = true;
    }
    mode
}

fn base_mode(app: &App, input_width: u16) -> InputMode {
    let cancel = || Key::main("Esc", "cancel");
    if let Some(index) = app.ui.selected_edit_message_index() {
        let is_user = app.ui.messages.get(index).is_some_and(|it| it.is_user());
        let image_count = if is_user {
            app.ui.messages[index].images.len()
        } else {
            app.ui.assistant_turn_image_count(index)
        };
        // The letter steps on to the next message, as the arrow keys do.
        let (title, step) = match app.ui.edit_select_target() {
            Some(EditSelectTarget::User) => ("Select user message", "↑/↓/P"),
            Some(EditSelectTarget::Assistant) => ("Select assistant message", "↑/↓/R"),
            _ if is_user => ("Select user message", "↑/↓/M"),
            _ => ("Select assistant message", "↑/↓/M"),
        };
        let mut keys = vec![
            Key::new(step, "step"),
            Key::main("Enter", "edit"),
            Key::new("E", "in place"),
            Key::new("C", "copy"),
        ];
        match image_count {
            0 => {}
            1 => keys.push(Key::new("S", "save image")),
            _ => keys.push(Key::new("S", "save images")),
        }
        keys.push(Key::new("Del", "truncate"));
        keys.push(cancel());
        return InputMode::new(title, keys);
    }
    if app.ui.in_block_select_mode() {
        let keys = [Key::main("C", "copy"), Key::new("S", "save"), cancel()];
        return InputMode::new("Select a code block", keys);
    }
    if let Some(prompt) = app.ui.tool_prompt() {
        return tool_prompt_mode(app, prompt, input_width);
    }
    if let Some(prompt) = app.ui.file_prompt() {
        let is_image = |attachment: &Attachment| matches!(attachment, Attachment::Image(_));
        let title = match prompt.kind {
            FilePromptKind::SaveAttachments if prompt.attachments.iter().all(is_image) => {
                "Save image as"
            }
            FilePromptKind::SaveAttachments => "Save attachment as",
            _ => "Save as",
        };
        let overwrite = Key::new("Alt+Enter", "overwrite");
        return InputMode::new(title, [Key::main("Enter", "save"), overwrite, cancel()]);
    }

    let (enter, alt_enter) = if app.ui.compose_mode {
        ("Alt+Enter", "Enter")
    } else {
        ("Enter", "Alt+Enter")
    };
    if app.ui.in_place_edit_index().is_some() {
        let keys = [
            Key::main(enter, "apply"),
            Key::new(alt_enter, "new line"),
            cancel(),
        ];
        return InputMode::new("Edit in place", keys);
    }
    if app.ui.is_completing_command() {
        return InputMode::new("Complete the command", [Key::main(enter, "run"), cancel()]);
    }

    let is_image_mode = app.session.is_image_mode();
    let title = match app.ui.compose_mode {
        _ if app.ui.is_editing_assistant_message() => "Edit message",
        true if is_image_mode => "Image description (compose mode)",
        false if is_image_mode => "Image description",
        true => "Message (compose mode)",
        false => "Message",
    };
    let mut keys = Vec::new();
    if app.has_interruptible_activity() {
        keys.push(Key::main("Esc", "stop"));
        keys.push(Key::new("Ctrl+R", "retry"));
    } else if app.ui.focus != UiFocus::Input {
        keys.push(Key::new("↑/↓", "scroll"));
    } else {
        let send = if is_image_mode { "generate" } else { "send" };
        keys.push(Key::main(enter, send));
        keys.push(Key::new(alt_enter, "new line"));
    }
    keys.push(Key::new("Ctrl+P", "commands"));
    if app.ui.compose_mode {
        keys.push(Key::new("F4", "leave compose mode"));
    }
    keys.push(Key::new("Ctrl+C", "quit"));
    InputMode {
        keys_first: false,
        ..InputMode::new(title, keys)
    }
}

fn tool_prompt_mode(app: &App, prompt: &ToolPrompt, width: u16) -> InputMode {
    let tool = &prompt.tool_name;
    let server = if prompt.server_name.trim().is_empty() {
        &prompt.server_id
    } else {
        &prompt.server_name
    };
    let mut titles: Vec<String> = Vec::new();
    titles.extend(prompt.display_name.clone());
    titles.extend([
        format!("Allow {tool} on {server}?"),
        format!("{tool} on {server}?"),
        format!("{tool}?"),
        "Tool permission".to_owned(),
    ]);
    let position = call_position(app)
        .filter(|_| *tool != crate::mcp::MCP_SAMPLING_TOOL)
        .map_or_else(String::new, |(number, count)| {
            format!(" · {number} of {count}")
        });
    // The corners and the space around the title.
    let room = usize::from(width.saturating_sub(4)).saturating_sub(position.width());
    let title = titles
        .into_iter()
        .find(|title| UnicodeWidthStr::width(title.as_str()) <= room)
        .unwrap_or_default();

    let mut keys = vec![Key::main("A", "once"), Key::main("S", "session")];
    if prompt.hint == Some(McpToolHint::ReadOnly) {
        keys.push(Key::new("R", "all read-only"));
    }
    keys.extend([
        Key::main("D", "deny"),
        Key::new("B", "block"),
        Key::new("Ctrl+O", "inspect"),
    ]);
    InputMode::new(format!("{title}{position}"), keys)
}

/// The place of the current call among those that were made together.
fn call_position(app: &App) -> Option<(usize, usize)> {
    let pipeline = &app.session.tool_pipeline;
    let id = pipeline
        .active_tool_request
        .as_ref()?
        .tool_call_id
        .as_ref()?;
    let calls = &pipeline.tool_call_records;
    let index = calls.iter().position(|call| call.id == *id)?;
    let count = calls.len();
    (count > 1).then_some((index + 1, count))
}
