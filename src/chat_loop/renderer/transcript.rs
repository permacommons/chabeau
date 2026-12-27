//! The chat itself, with the highlights of select modes.

use crate::app::ui_state::ToolPrompt;
use crate::app::App;
use crate::chat_loop::title::build_main_title;
use crate::core::message::{AppMessageKind, TranscriptRole};
use crate::ui::osc_state::{compute_render_state, set_render_state, OscRenderState};
use crate::ui::scroll::ScrollCalculator;
use crate::ui::span::SpanKind;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};
use std::collections::VecDeque;

/// Draws the visible lines only, so that long chats don't make each frame slower.
/// Something else is drawn over the last `covered` rows.
pub(super) fn render_transcript(
    f: &mut Frame,
    app: &mut App,
    transcript_area: Rect,
    available_height: u16,
    covered: u16,
) {
    let width = transcript_area.width;
    let max_offset = app.ui.calculate_max_scroll_offset(available_height, width);
    let scroll_offset = app.ui.scroll_offset.min(max_offset);
    app.ui.get_prewrapped_lines_cached(width);
    let Some(layout) = app.ui.prewrap_cache() else {
        return;
    };
    let theme = &app.ui.theme;

    // Create enhanced title with version, provider, model name and logging status
    let title_text = build_main_title(app, width);
    let block = Block::default().title(Span::styled(title_text, theme.title_style));
    let inner_area = block.inner(transcript_area);
    let rows = usize::from(inner_area.height);

    let is_selecting = app.ui.in_edit_select_mode() || app.ui.in_block_select_mode();
    let waiting_at = app
        .ui
        .tool_prompt()
        .filter(|_| !is_selecting)
        .and_then(|prompt| {
            let line_count = layout.lines.len();
            tool_prompt_insert_index(&app.ui.messages, prompt, &layout.message_spans, line_count)
        });
    let waiting_row = waiting_at
        .and_then(|line| line.checked_sub(scroll_offset))
        .filter(|row| *row < rows);

    // The note about the permission moves the lines after it down by one.
    let is_past_note = waiting_at.is_some_and(|line| line < scroll_offset);
    let first_line = scroll_offset - usize::from(is_past_note);
    let first_line = first_line.min(layout.lines.len());
    let line_count = rows - usize::from(waiting_row.is_some());
    let end_line = (first_line + line_count).min(layout.lines.len());
    let mut lines = layout.lines[first_line..end_line].to_vec();
    let metadata = &layout.span_metadata[first_line..end_line];

    if app.ui.in_edit_select_mode() {
        let selected_index = app.ui.selected_edit_message_index().filter(|&selected| {
            app.ui.messages.get(selected).is_some_and(|message| {
                matches!(
                    message.role,
                    TranscriptRole::User | TranscriptRole::Assistant
                )
            })
        });
        ScrollCalculator::apply_edit_selection_highlight(
            &mut lines,
            first_line,
            metadata,
            &layout.message_spans,
            selected_index,
            Some(usize::from(width)),
            theme,
        );
    } else if let Some(selected) = app.ui.selected_block_index() {
        apply_code_block_highlight(&mut lines, metadata, selected, theme, usize::from(width));
    }

    let suppress_links = suppress_link_rendering(app);
    if suppress_links {
        for (line, kinds) in lines.iter_mut().zip(metadata) {
            for (span, kind) in line.spans.iter_mut().zip(kinds) {
                if matches!(kind, SpanKind::Link(_)) {
                    span.style = span.style.remove_modifier(
                        Modifier::UNDERLINED | Modifier::SLOW_BLINK | Modifier::RAPID_BLINK,
                    );
                }
            }
        }
    }

    if let Some(row) = waiting_row {
        let style = theme.app_message_style(AppMessageKind::Info).text_style;
        let style = style.add_modifier(Modifier::DIM | Modifier::ITALIC);
        let note = Line::from(Span::styled("(waiting for permission)", style));
        lines.insert(row.min(lines.len()), note);
    }

    let messages_paragraph = Paragraph::new(lines)
        .style(Style::default().bg(theme.background_color))
        .block(block)
        .scroll((0, app.ui.horizontal_scroll_offset));
    f.render_widget(messages_paragraph, transcript_area);

    let mut state = OscRenderState::default();
    if !suppress_links {
        // Images are always completely above or below the note.
        let above = waiting_row.unwrap_or(rows);
        let uncovered = rows.saturating_sub(usize::from(covered));
        for (from, to, line) in [
            (0, above, first_line),
            (above + 1, rows, first_line + above),
        ] {
            let area = Rect {
                y: inner_area.y + from.min(rows) as u16,
                height: to.min(uncovered).saturating_sub(from) as u16,
                ..inner_area
            };
            let part = compute_render_state(
                area,
                &layout.lines,
                &layout.span_metadata,
                line,
                app.ui.horizontal_scroll_offset,
            );
            state.spans.extend(part.spans);
            state.images.extend(part.images);
        }
    }
    set_render_state(state);
}

fn suppress_link_rendering(app: &App) -> bool {
    app.picker_state().is_some() || app.inspect_state().is_some() || app.forms.is_open()
}

fn tool_prompt_insert_index(
    messages: &VecDeque<crate::core::message::Message>,
    prompt: &ToolPrompt,
    spans: &[crate::ui::layout::MessageLineSpan],
    line_count: usize,
) -> Option<usize> {
    if messages.len() != spans.len() {
        return None;
    }

    let mut last_tool_call = None;
    for (idx, message) in messages.iter().enumerate().rev() {
        if message.role == TranscriptRole::ToolCall {
            last_tool_call = Some(idx);
            break;
        }
    }

    let last_tool_call = last_tool_call?;
    let mut first_in_batch = last_tool_call;
    for idx in (0..=last_tool_call).rev() {
        let message = &messages[idx];
        if message.role == TranscriptRole::ToolCall {
            first_in_batch = idx;
        } else {
            break;
        }
    }

    let batch_offset = prompt.batch_index;
    let target_idx = first_in_batch
        .saturating_add(batch_offset)
        .min(last_tool_call);
    let span = spans.get(target_idx)?;
    if span.len == 0 {
        return Some(span.start.min(line_count));
    }
    let insert_at = span.start.saturating_add(span.len.saturating_sub(1));
    Some(insert_at.min(line_count))
}

/// Applies highlighting to spans belonging to a specific code block.
///
/// Modifies the style of all spans that are part of the specified
/// code block using the theme's selection highlight style. Extends each
/// line to the full terminal width with padding to create a block highlight
/// effect. On 16-color terminals, falls back to reverse-video with preserved
/// foreground colors.
///
/// # Arguments
///
/// * `lines` - Mutable reference to rendered lines
/// * `metadata` - Span metadata parallel to lines
/// * `block_index` - Zero-based index of the block to highlight
/// * `theme` - Theme containing selection highlight style
/// * `terminal_width` - Terminal width for padding lines to create block effect
fn apply_code_block_highlight(
    lines: &mut [ratatui::text::Line],
    metadata: &[Vec<crate::ui::span::SpanKind>],
    block_index: usize,
    theme: &crate::ui::theme::Theme,
    terminal_width: usize,
) {
    use crate::utils::color::ColorDepth;
    use ratatui::style::{Color, Modifier};

    let depth = crate::utils::color::detect_color_depth();
    let using_16_color = depth == ColorDepth::X16;
    let mut highlight_style = theme.selection_highlight_style;

    if using_16_color {
        highlight_style = Style::default().add_modifier(Modifier::REVERSED);
    }

    for (line, line_meta) in lines.iter_mut().zip(metadata.iter()) {
        let mut fallback_fg = theme
            .assistant_text_style
            .fg
            .or(theme.user_text_style.fg)
            .unwrap_or(Color::White);

        let mut line_belongs_to_block = false;

        for (span, kind) in line.spans.iter_mut().zip(line_meta.iter()) {
            if let Some(meta) = kind.code_block_meta() {
                if meta.block_index() == block_index {
                    line_belongs_to_block = true;
                    if using_16_color {
                        let base_fg = span.style.fg.unwrap_or(fallback_fg);
                        fallback_fg = base_fg;
                        span.style = Style::default().fg(base_fg);
                    }
                    span.style = span.style.patch(highlight_style);
                }
            }
        }

        // Extend line to full width with padding to create block highlight effect
        if line_belongs_to_block && terminal_width > 0 {
            let current_width = line.width();
            if current_width < terminal_width {
                let padding = " ".repeat(terminal_width - current_width);
                line.spans.push(Span::styled(padding, highlight_style));
            }
        }
    }
}
