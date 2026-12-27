//! The input area: text, title, activity and status.

use super::{pending_session_delete, truncate_to_width};
use crate::app::ui_state::{EditSelectTarget, FilePromptKind, ToolPrompt};
use crate::app::{App, ExitPrompt};
use crate::core::attachments::Attachment;
use crate::core::message::TranscriptRole;
use crate::core::text_wrapping::{display_text, VisualLine};
use crate::mcp::progress::Progress;
use crate::mcp::tools::McpToolHint;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Wrap},
    Frame,
};
use std::borrow::Cow;
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

pub(super) fn render_input(f: &mut Frame, app: &mut App, input_area: Rect) {
    // Pulsing indicator rendered in the title for simplicity
    const STREAMING_FRAMES: [&str; 8] = ["○", "◔", "◑", "◕", "●", "◕", "◑", "◔"];
    const ROTATIONS_PER_SECOND: f32 = 0.5;

    let indicator = if app.ui.is_activity_indicator_visible() {
        let elapsed = app.ui.pulse_start.elapsed().as_secs_f32();
        let total_frames =
            (elapsed * ROTATIONS_PER_SECOND * STREAMING_FRAMES.len() as f32).floor() as usize;
        STREAMING_FRAMES[total_frames % STREAMING_FRAMES.len()]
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
    let base_title = warning.map_or_else(|| input_title_base(app, input_area.width), Cow::Owned);
    let progress = tool_progress(app).and_then(|progress| {
        // Two border corners, and the indicator with a space before and after it.
        let used = UnicodeWidthStr::width(&*base_title) + 5;
        progress_label(&progress, usize::from(input_area.width).checked_sub(used)?)
    });
    let indicator_label = match progress {
        Some(label) => Cow::Owned(label),
        None => {
            let label = activity_indicator_label(app);
            Cow::Borrowed(fitting_label(label, &base_title, input_area.width))
        }
    };

    // Build a styled title with theme styling on base title and indicator
    let input_title: Line = if indicator.is_empty() {
        Line::from(Span::styled(base_title.to_string(), title_style))
    } else {
        Line::from(vec![
            Span::styled(base_title.to_string(), title_style),
            Span::raw(" "), // 1 space before indicator
            Span::styled(
                indicator.to_string(),
                app.ui.theme.streaming_indicator_style,
            ),
            Span::styled(
                indicator_label.to_string(),
                app.ui.theme.streaming_indicator_style,
            ),
            Span::raw("  "), // 2 spaces after indicator for a bit more padding
        ])
    };

    // Prepare optional bottom-left status message, shortened and left-aligned
    let status_bottom: Option<Line> = if let Some(status) = &app.ui.status {
        // Limit to available width minus borders and a small margin
        let input_area_width = input_area.width;
        let inner_width = input_area_width.saturating_sub(2) as usize; // exclude borders
        if inner_width < 8 {
            None
        } else {
            // Leave one space on both sides of the status text
            let max_chars = inner_width.saturating_sub(2);
            let text_raw = if status.chars().count() > max_chars {
                // Truncate and add ellipsis
                let mut s = String::new();
                for (i, ch) in status.chars().enumerate() {
                    if i + 1 >= max_chars {
                        break;
                    }
                    s.push(ch);
                }
                s.push('…');
                s
            } else {
                status.clone()
            };
            // Determine if this is an error status to use error color
            let is_error = {
                let s = text_raw.to_ascii_lowercase();
                s.contains("error")
                    || s.contains("exists")
                    || s.contains("failed")
                    || s.contains("denied")
                    || s.contains("cancelled")
            };
            let base_style = if is_error {
                app.ui.theme.error_text_style
            } else {
                app.ui.theme.system_text_style
            };
            // Build a brief highlight effect: flash brighter then dim (same timing as success)
            let style = if let Some(set_at) = app.ui.status_set_at {
                let ms = set_at.elapsed().as_millis() as u64;
                if ms < 300 {
                    // brief highlight: bold the base style
                    base_style.add_modifier(Modifier::BOLD)
                } else if ms < 900 {
                    base_style.add_modifier(Modifier::DIM)
                } else {
                    base_style
                }
            } else {
                base_style
            };

            // Compose a visual border with left-aligned status text and right filler
            // Account for one leading and one trailing space
            let status_len = text_raw.chars().count() + 2;
            let dash_count = inner_width.saturating_sub(status_len);
            let right_border = if dash_count > 0 {
                "─".repeat(dash_count)
            } else {
                String::new()
            };
            let line = Line::from(vec![
                Span::styled(" ", app.ui.theme.input_border_style),
                Span::styled(text_raw, style),
                Span::styled(" ", app.ui.theme.input_border_style),
                Span::styled(right_border, app.ui.theme.input_border_style),
            ]);
            Some(line)
        }
    } else {
        None
    };

    // Render border/title and the textarea inside
    let mut input_block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().bg(app.ui.theme.background_color))
        .border_style(app.ui.theme.input_border_style)
        .title(input_title);
    if let Some(bottom) = status_bottom {
        input_block = input_block.title_bottom(bottom);
    }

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

    // Render wrapped input text with a one-column right margin
    // Wrap one character earlier to avoid cursor touching the border
    let available_width = text_area.width.saturating_sub(1);
    if available_width > 0 && text_area.height > 0 {
        let terminal_width = input_area.width;
        app.ui.update_input_scroll(text_area.height, terminal_width);
        let layout = app.ui.input_layout(terminal_width);
        let scroll = app.ui.input_scroll_offset;
        let style = app
            .ui
            .theme
            .input_text_style
            .patch(Style::default().bg(app.ui.theme.background_color));
        let selection = app.ui.input_selection_bytes();
        let placeholders = app.ui.input_placeholder_bytes();
        let placeholder_style = style.patch(app.ui.theme.md_link_style());
        let lines: Vec<Line> = layout
            .lines()
            .iter()
            .skip(scroll)
            .take(usize::from(text_area.height))
            .map(|line| {
                input_line(
                    app.ui.get_input_text(),
                    line,
                    selection.as_ref(),
                    &placeholders,
                    style,
                    placeholder_style,
                )
            })
            .collect();
        f.render_widget(Paragraph::new(lines).style(style), text_area);

        // Suppress cursor when picker is open (like Ctrl+B/Ctrl+P modes)
        if app.ui.is_input_active()
            && app.ui.is_input_focused()
            && app.active_picker().is_none()
            && !app.forms.is_open()
        {
            let (line, col) = app.ui.input_cursor_coordinates(terminal_width);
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

pub(super) fn activity_indicator_label(app: &App) -> &'static str {
    match app.ui.activity_kind() {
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

/// Leaves the label out if it would be cut off after the title and indicator.
pub(super) fn fitting_label<'a>(label: &'a str, title: &str, input_width: u16) -> &'a str {
    // Two border corners, and the indicator with the space before it.
    let used = UnicodeWidthStr::width(title) + UnicodeWidthStr::width(label) + 4;
    if used <= usize::from(input_width) {
        label
    } else {
        ""
    }
}

/// Styles one visual line of the input, with the selected part in reverse video.
fn input_line<'a>(
    text: &'a str,
    line: &VisualLine,
    selection: Option<&Range<usize>>,
    placeholders: &[Range<usize>],
    style: Style,
    placeholder_style: Style,
) -> Line<'a> {
    let Range { start, end } = line.bytes;
    let (from, to) = selection.map_or((end, end), |selection| {
        (
            selection.start.clamp(start, end),
            selection.end.clamp(start, end),
        )
    });
    let selected_style = style.add_modifier(Modifier::REVERSED);

    let edges = placeholders
        .iter()
        .flat_map(|range| [range.start, range.end])
        .chain([from, to, end])
        .filter(|edge| (start..=end).contains(edge));
    let mut edges: Vec<usize> = edges.collect();
    edges.sort_unstable();
    let mut spans = Vec::new();
    let mut position = start;
    for edge in edges {
        if edge == position {
            continue;
        }
        let in_placeholder = placeholders.iter().any(|range| range.contains(&position));
        let mut span_style = if in_placeholder {
            placeholder_style
        } else {
            style
        };
        if (from..to).contains(&position) {
            span_style = span_style.add_modifier(Modifier::REVERSED);
        }
        spans.push(Span::styled(
            display_text(&text[position..edge]),
            span_style,
        ));
        position = edge;
    }
    // Show that a selection includes the line break, so blank lines are visible too.
    if !line.continues && selection.is_some_and(|range| range.start <= end && range.end > end) {
        spans.push(Span::styled(" ", selected_style));
    }
    Line::from(spans)
}

/// The first of the alternatives that fits in the input title.
fn exit_prompt_title(prompt: ExitPrompt, input_width: u16) -> &'static str {
    let (long, short) = match prompt {
        ExitPrompt::Save => (
            "Save session before quitting? (y=Save • n=Don't save • Esc=Cancel)",
            "Save session? (y/n • Esc)",
        ),
        ExitPrompt::ConfirmDiscard => (
            "Press Ctrl+C again to quit without saving (Esc=Cancel)",
            "Ctrl+C again: quit unsaved",
        ),
    };
    if UnicodeWidthStr::width(long) <= usize::from(input_width.saturating_sub(2)) {
        long
    } else {
        short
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
        || app.ui.input_command_pending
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

pub(super) fn input_title_base(app: &App, input_width: u16) -> Cow<'_, str> {
    if let Some(prompt) = app.ui.exit_prompt {
        Cow::Borrowed(exit_prompt_title(prompt, input_width))
    } else if app.forms.is_open() {
        Cow::Borrowed("Answer in the window (Esc=cancel • Ctrl+C=quit)")
    } else if app.ui.input_command_pending
        && app.active_picker().is_none()
        && app.ui.tool_prompt().is_none()
    {
        Cow::Borrowed("Input command: c=Copy • x=Cut • v=Paste • a=Select all • Esc=Cancel")
    } else if app.ui.in_edit_select_mode() {
        match app.ui.edit_select_target() {
            Some(EditSelectTarget::Assistant) => {
                let image_count = app
                    .ui
                    .selected_assistant_message_index()
                    .map(|index| app.ui.assistant_turn_image_count(index))
                    .unwrap_or(0);
                match image_count {
                    0 => Cow::Borrowed(
                        "Select assistant message (↑/↓ • Enter=Edit→Truncate • e=Edit in place • Del=Truncate • Esc=Cancel)",
                    ),
                    1 => Cow::Borrowed(
                        "Select assistant message (↑/↓ • Enter=Edit→Truncate • e=Edit in place • s=Save image • Del=Truncate • Esc=Cancel)",
                    ),
                    _ => Cow::Borrowed(
                        "Select assistant message (↑/↓ • Enter=Edit→Truncate • e=Edit in place • s=Save images • Del=Truncate • Esc=Cancel)",
                    ),
                }
            }
            _ => {
                let image_count = app
                    .ui
                    .selected_user_message_index()
                    .and_then(|index| app.ui.messages.get(index))
                    .map(|message| message.images.len())
                    .unwrap_or(0);
                match image_count {
                    0 => Cow::Borrowed(
                        "Select user message (↑/↓ • Enter=Edit→Truncate • e=Edit in place • Del=Truncate • c=Copy • Esc=Cancel)",
                    ),
                    1 => Cow::Borrowed(
                        "Select user message (↑/↓ • Enter=Edit→Truncate • e=Edit in place • Del=Truncate • c=Copy • s=Save image • Esc=Cancel)",
                    ),
                    _ => Cow::Borrowed(
                        "Select user message (↑/↓ • Enter=Edit→Truncate • e=Edit in place • Del=Truncate • c=Copy • s=Save images • Esc=Cancel)",
                    ),
                }
            }
        }
    } else if app.ui.in_block_select_mode() {
        Cow::Borrowed("Select code block (↑/↓ • c=Copy • s=Save • Esc=Cancel)")
    } else if app.active_picker().is_some() {
        // Show specific prompt for picker mode with global shortcuts
        match app.current_picker_mode() {
            Some(crate::app::PickerMode::Model) => {
                if app.session.provider_protocol.image_protocol.is_some() {
                    Cow::Borrowed(
                        "Select a model (image models switch to image mode • Esc=cancel • Ctrl+C=quit)",
                    )
                } else {
                    Cow::Borrowed("Select a model (Esc=cancel • Ctrl+C=quit)")
                }
            }
            Some(crate::app::PickerMode::Provider) => {
                Cow::Borrowed("Select a provider (Esc=cancel • Ctrl+C=quit)")
            }
            Some(crate::app::PickerMode::Theme) => {
                Cow::Borrowed("Select a theme (Esc=cancel • Ctrl+C=quit)")
            }
            Some(crate::app::PickerMode::Character) => {
                Cow::Borrowed("Select a character (Esc=cancel • Ctrl+C=quit)")
            }
            Some(crate::app::PickerMode::Persona) => {
                Cow::Borrowed("Select a persona (Esc=cancel • Ctrl+C=quit)")
            }
            Some(crate::app::PickerMode::Preset) => {
                Cow::Borrowed("Select a preset (Esc=cancel • Ctrl+C=quit)")
            }
            Some(crate::app::PickerMode::Effort) => {
                Cow::Borrowed("Select an effort level (Esc=cancel • Ctrl+C=quit)")
            }
            Some(crate::app::PickerMode::SavedSession) => match pending_session_delete(app) {
                Some(item) => Cow::Owned(format!(
                    "Delete session \"{}\"? This cannot be undone",
                    truncate_to_width(&item.label, 30)
                )),
                None => Cow::Borrowed("Select a session (Esc=cancel • Ctrl+C=quit)"),
            },
            Some(crate::app::PickerMode::Tools) => Cow::Borrowed(
                "Toggle built-in tools (Space=toggle • Enter=save • Esc=cancel • Ctrl+C=quit)",
            ),
            _ => Cow::Borrowed("Make a selection (Esc=cancel • Ctrl+C=quit)"),
        }
    } else if let Some(prompt) = app.ui.tool_prompt() {
        let tool_prompt_frame = {
            const TOOL_PROMPT_FRAMES: [&str; 4] = ["-", "\\", "|", "/"];
            const TOOL_PROMPT_ROTATIONS_PER_SECOND: f32 = 1.5;
            let elapsed = app.ui.pulse_start.elapsed().as_secs_f32();
            let total_frames =
                (elapsed * TOOL_PROMPT_ROTATIONS_PER_SECOND * TOOL_PROMPT_FRAMES.len() as f32)
                    .floor() as usize;
            TOOL_PROMPT_FRAMES[total_frames % TOOL_PROMPT_FRAMES.len()]
        };
        let title = tool_prompt_title(prompt, input_width, tool_prompt_frame);
        Cow::Owned(title)
    } else if let Some(prompt) = app.ui.mcp_prompt_input() {
        let label = prompt
            .pending_args
            .get(prompt.next_index)
            .and_then(|arg| arg.title.as_deref())
            .unwrap_or_else(|| {
                prompt
                    .pending_args
                    .get(prompt.next_index)
                    .map(|arg| arg.name.as_str())
                    .unwrap_or("value")
            });
        Cow::Owned(format!(
            "Prompt {} on {}: {} (Enter=Next • Esc=Cancel)",
            prompt.prompt_name, prompt.server_name, label
        ))
    } else if let Some(prompt) = app.ui.file_prompt() {
        match prompt.kind {
            FilePromptKind::SaveAttachments
                if prompt
                    .attachments
                    .iter()
                    .all(|attachment| matches!(attachment, Attachment::Image(_))) =>
            {
                Cow::Borrowed("Save image filename (Esc=Cancel • Alt+Enter=Overwrite)")
            }
            FilePromptKind::SaveAttachments => {
                Cow::Borrowed("Save attachment filename (Esc=Cancel • Alt+Enter=Overwrite)")
            }
            _ => Cow::Borrowed("Specify new filename (Esc=Cancel • Alt+Enter=Overwrite)"),
        }
    } else if let Some(index) = app.ui.in_place_edit_index() {
        let mut title = String::from("Edit in place: Enter=Apply • Esc=Cancel (no send)");
        if app.ui.compose_mode {
            if let Some(message) = app.ui.messages.get(index) {
                if message.role == TranscriptRole::Assistant {
                    title.push_str(" • F4: toggle compose mode");
                }
            }
        }
        Cow::Owned(title)
    } else if app.ui.is_editing_assistant_message() {
        if app.ui.compose_mode {
            Cow::Owned(String::from("Edit message (F4: toggle compose mode)"))
        } else {
            Cow::Borrowed("Edit message")
        }
    } else if app.session.is_image_mode() {
        if app.ui.compose_mode {
            Cow::Borrowed(
                "Describe an image (F4=toggle compose mode, Enter=new line, Alt+Enter=generate)",
            )
        } else if app.has_interruptible_activity() {
            Cow::Borrowed("Generating image (Esc=interrupt)")
        } else {
            Cow::Borrowed(
                "Describe an image to generate (Enter=generate • Alt+Enter=new line • Ctrl+R=retry • /model to switch)",
            )
        }
    } else if app.ui.compose_mode {
        Cow::Borrowed("Compose a message (F4=toggle compose mode, Enter=new line, Alt+Enter=send)")
    } else if app.has_interruptible_activity() {
        Cow::Borrowed("Type a new message (Esc=interrupt • Ctrl+R=retry)")
    } else {
        Cow::Borrowed("Type a new message (Alt+Enter=new line • Ctrl+C=quit • More: Type /help)")
    }
}

fn tool_prompt_title(prompt: &ToolPrompt, width: u16, frame: &str) -> String {
    let available = width.saturating_sub(2) as usize;
    let frame_suffix = if frame.is_empty() {
        String::new()
    } else {
        format!(" {}", frame)
    };

    let (read_only, read_only_key) = if prompt.hint == Some(McpToolHint::ReadOnly) {
        (" • R=all read-only", "/R")
    } else {
        ("", "")
    };

    if let Some(display_name) = prompt.display_name.as_deref() {
        let choices = [
            format!(" (A=once • S=session{read_only} • D/Esc=deny • B=block • Ctrl+O=inspect)"),
            format!(" (A=once • S=session{read_only} • D=deny • B=block • Ctrl+O=inspect)"),
            format!(" (A=once • S=session{read_only} • D=deny • B=block)"),
            format!(" (A/S{read_only_key}/D/B • Ctrl+O)"),
            format!(" (A/S{read_only_key}/D/B)"),
            String::new(),
        ];
        let candidates = choices.map(|choices| format!("❓ {display_name}{choices}{frame_suffix}"));
        for candidate in candidates {
            if UnicodeWidthStr::width(candidate.as_str()) <= available {
                return candidate;
            }
        }
    }

    let tool = prompt.tool_name.as_str();
    let server = if prompt.server_name.trim().is_empty() {
        prompt.server_id.as_str()
    } else {
        prompt.server_name.as_str()
    };

    let mut candidates = Vec::new();
    candidates.push(format!(
        "❓ Allow {} on {}? (A=once • S=session{read_only} • D/Esc=deny • B=block • Ctrl+O=inspect){}",
        tool, server, frame_suffix
    ));
    candidates.push(format!(
        "❓ Allow {} on {}? (A=once • S=session{read_only} • D=deny • B=block • Ctrl+O=inspect){}",
        tool, server, frame_suffix
    ));
    candidates.push(format!(
        "❓ Allow {} on {}? (A/S{read_only_key}/D/B • Ctrl+O){}",
        tool, server, frame_suffix
    ));
    candidates.push(format!(
        "❓ {} on {}? (A/S{read_only_key}/D/B • Ctrl+O){}",
        tool, server, frame_suffix
    ));
    candidates.push(format!(
        "❓ {}? (A/S{read_only_key}/D/B • Ctrl+O){}",
        tool, frame_suffix
    ));
    candidates.push(format!(
        "❓ Tool permission (A/S{read_only_key}/D/B • Ctrl+O){}",
        frame_suffix
    ));
    candidates.push(format!(
        "❓ Tool permission (A/S{read_only_key}/D/B • Ctrl+O)"
    ));
    candidates.push("❓ Tool permission".to_string());

    for candidate in candidates {
        if UnicodeWidthStr::width(candidate.as_str()) <= available {
            return candidate;
        }
    }

    truncate_to_width("❓ Tool permission", available)
}
