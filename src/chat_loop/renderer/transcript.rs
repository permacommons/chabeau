//! The chat itself, with the highlights of select modes.

use super::input::activity_frame;
use crate::app::App;
use crate::chat_loop::title::build_main_title;
use crate::core::message::TranscriptRole;
use crate::core::tool_history::ToolEntry;
use crate::ui::highlight::SelectionHighlight;
use crate::ui::osc_state::{compute_render_state, set_render_state, OscRenderState};
use crate::ui::scroll::ScrollCalculator;
use crate::ui::span::SpanKind;
use crate::ui::tool_calls::{call_line, CallState, ToolResults};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};
use std::collections::HashMap;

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

    let first_line = scroll_offset.min(layout.lines.len());
    let end_line = (first_line + rows).min(layout.lines.len());
    let mut lines = layout.lines[first_line..end_line].to_vec();
    let metadata = &layout.span_metadata[first_line..end_line];

    show_running_calls(app, &mut lines, first_line, usize::from(width));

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

    let messages_paragraph = Paragraph::new(lines)
        .style(Style::default().bg(theme.background_color))
        .block(block)
        .scroll((0, app.ui.horizontal_scroll_offset));
    f.render_widget(messages_paragraph, transcript_area);

    let mut state = OscRenderState::default();
    if !suppress_links {
        let uncovered = rows.saturating_sub(usize::from(covered));
        let area = Rect {
            height: uncovered as u16,
            ..inner_area
        };
        state = compute_render_state(
            area,
            &layout.lines,
            &layout.span_metadata,
            first_line,
            app.ui.horizontal_scroll_offset,
        );
    }
    set_render_state(state);
}

fn suppress_link_rendering(app: &App) -> bool {
    app.picker_state().is_some() || app.inspect_state().is_some() || app.forms.is_open()
}

/// Draws the calls that are not done yet with what is happening to them. The layout
/// doesn't know, so that it can be kept while only this changes.
fn show_running_calls(app: &App, lines: &mut [Line<'static>], first_line: usize, width: usize) {
    let pipeline = &app.session.tool_pipeline;
    let active = pipeline.active_tool_request.as_ref();
    let mut waiting: HashMap<&str, CallState> = pipeline
        .pending_tool_queue
        .iter()
        .filter_map(|request| Some((request.tool_call_id.as_deref()?, CallState::Queued)))
        .collect();
    if let Some(id) = active.and_then(|request| request.tool_call_id.as_deref()) {
        let is_asking = app
            .ui
            .tool_prompt()
            .is_some_and(|prompt| prompt.tool_name != crate::mcp::MCP_SAMPLING_TOOL);
        let state = if is_asking {
            CallState::Asking
        } else {
            CallState::Running(activity_frame(&app.ui))
        };
        waiting.insert(id, state);
    }
    let Some(layout) = app.ui.prewrap_cache().filter(|_| !waiting.is_empty()) else {
        return;
    };
    let results = ToolResults::new(&app.ui.messages);
    let messages = app.ui.messages.iter().zip(&layout.message_spans).rev();
    for (message, span) in messages {
        let call = match message.tool.as_deref() {
            Some(ToolEntry::Call(call)) => call,
            Some(ToolEntry::Recall(recall)) => &recall.call,
            _ => continue,
        };
        let Some(state) = waiting.remove(call.id.as_str()) else {
            continue;
        };
        let row = span.start.checked_sub(first_line);
        if let Some(line) = row.and_then(|row| lines.get_mut(row)) {
            *line = call_line(call, state, &results, width, &app.ui.theme).0;
        }
        if waiting.is_empty() {
            break;
        }
    }
}

/// Highlights a code block over the full width.
fn apply_code_block_highlight(
    lines: &mut [Line],
    metadata: &[Vec<SpanKind>],
    block_index: usize,
    theme: &crate::ui::theme::Theme,
    terminal_width: usize,
) {
    let highlight = SelectionHighlight::new(theme);
    for (line, kinds) in lines.iter_mut().zip(metadata) {
        let is_selected = |kind: &SpanKind| {
            let meta = kind.code_block_meta();
            meta.is_some_and(|meta| meta.block_index() == block_index)
        };
        if !kinds.iter().any(is_selected) {
            continue;
        }
        let spans = line.spans.iter_mut().zip(kinds);
        highlight.mark(spans.filter_map(|(span, kind)| is_selected(kind).then_some(span)));
        highlight.fill(line, terminal_width);
    }
}
