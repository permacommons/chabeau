//! The chat itself, with the highlights of select modes.

use crate::app::ui_state::ToolPrompt;
use crate::app::App;
use crate::chat_loop::title::build_main_title;
use crate::core::message::{AppMessageKind, TranscriptRole};
use crate::ui::layout::{LayoutConfig, LayoutEngine, TableOverflowPolicy};
use crate::ui::osc_state::{compute_render_state, set_render_state, OscRenderState};
use crate::ui::span::SpanKind;
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
    Frame,
};
use std::collections::VecDeque;

pub(super) fn render_transcript(
    f: &mut Frame,
    app: &mut App,
    transcript_area: Rect,
    available_height: u16,
) {
    // Use cached prewrapped lines in normal mode for faster redraws.
    // Otherwise, build lines with selection/highlight and prewrap on the fly.
    let tool_prompt = app.ui.tool_prompt().cloned();
    let use_prompt_layout =
        tool_prompt.is_some() && !app.ui.in_edit_select_mode() && !app.ui.in_block_select_mode();

    let (mut lines, mut span_metadata, message_spans) = if use_prompt_layout {
        let layout_cfg = LayoutConfig {
            width: Some(transcript_area.width as usize),
            markdown_enabled: app.ui.markdown_enabled,
            syntax_enabled: app.ui.syntax_enabled,
            table_overflow_policy: TableOverflowPolicy::WrapCells,
            user_display_name: Some(app.ui.user_display_name.clone()),
            inline_images: app.ui.inline_images_enabled,
        };
        let layout = LayoutEngine::layout_messages(&app.ui.messages, &app.ui.theme, &layout_cfg);
        (
            layout.lines,
            layout.span_metadata,
            Some(layout.message_spans),
        )
    } else if !app.ui.in_edit_select_mode() && !app.ui.in_block_select_mode() {
        let lines = app
            .get_prewrapped_lines_cached(transcript_area.width)
            .clone();
        let metadata = app
            .get_prewrapped_span_metadata_cached(transcript_area.width)
            .clone();
        (lines, metadata, None)
    } else if app.ui.in_edit_select_mode() {
        let mut lines = app
            .get_prewrapped_lines_cached(transcript_area.width)
            .clone();
        let metadata = app
            .get_prewrapped_span_metadata_cached(transcript_area.width)
            .clone();
        let message_spans = app
            .get_prewrapped_message_spans_cached(transcript_area.width)
            .clone();
        let selected_index = app.ui.selected_edit_message_index().filter(|&sel| {
            app.ui.messages.get(sel).is_some_and(|message| {
                message.role == crate::core::message::TranscriptRole::User
                    || message.role == crate::core::message::TranscriptRole::Assistant
            })
        });
        crate::ui::scroll::ScrollCalculator::apply_edit_selection_highlight(
            &mut lines,
            &metadata,
            &message_spans,
            selected_index,
            Style::default(),
            Some(transcript_area.width as usize),
            &app.ui.theme,
        );
        (lines, metadata, None)
    } else if app.ui.in_block_select_mode() {
        // Use cache with highlighting applied in-place
        let mut lines = app
            .get_prewrapped_lines_cached(transcript_area.width)
            .clone();
        let metadata = app
            .get_prewrapped_span_metadata_cached(transcript_area.width)
            .clone();

        if let Some(selected_idx) = app.ui.selected_block_index() {
            apply_code_block_highlight(
                &mut lines,
                &metadata,
                selected_idx,
                &app.ui.theme,
                transcript_area.width as usize,
            );
        }

        (lines, metadata, None)
    } else {
        unreachable!()
    };

    if let (Some(prompt), Some(spans)) = (tool_prompt.as_ref(), message_spans.as_ref()) {
        if let Some(insert_at) =
            tool_prompt_insert_index(&app.ui.messages, prompt, spans, lines.len())
        {
            let info_style = app.ui.theme.app_message_style(AppMessageKind::Info);
            let text_style = info_style
                .text_style
                .add_modifier(Modifier::DIM | Modifier::ITALIC);
            let line = Line::from(Span::styled(
                "(waiting for permission)".to_string(),
                text_style,
            ));
            lines.insert(insert_at, line);
            span_metadata.insert(insert_at, vec![SpanKind::Text]);
        }
    }

    // Compute maximum scroll via UiState helper
    let max_offset = app
        .ui
        .calculate_max_scroll_offset(available_height, transcript_area.width);

    // Clamp the user-controlled scroll offset
    let scroll_offset = app.ui.scroll_offset.min(max_offset);

    // Create enhanced title with version, provider, model name and logging status
    let title_text = build_main_title(app, transcript_area.width);
    let block = Block::default().title(Span::styled(title_text, app.ui.theme.title_style));
    let inner_area = block.inner(transcript_area);
    let suppress_links = suppress_link_rendering(app);

    let mut messages_lines = lines.clone();
    if suppress_links {
        for (line, kinds) in messages_lines.iter_mut().zip(span_metadata.iter()) {
            for (span, kind) in line.spans.iter_mut().zip(kinds.iter()) {
                if matches!(kind, SpanKind::Link(_)) {
                    span.style = span.style.remove_modifier(
                        Modifier::UNDERLINED | Modifier::SLOW_BLINK | Modifier::RAPID_BLINK,
                    );
                }
            }
        }
    }

    let messages_paragraph = Paragraph::new(messages_lines)
        .style(Style::default().bg(app.ui.theme.background_color))
        .block(block)
        .scroll((scroll_offset, app.ui.horizontal_scroll_offset));

    f.render_widget(messages_paragraph, transcript_area);

    if suppress_links {
        set_render_state(OscRenderState::default());
    } else {
        let state = compute_render_state(
            inner_area,
            &lines,
            &span_metadata,
            scroll_offset as usize,
            app.ui.horizontal_scroll_offset,
        );
        set_render_state(state);
    }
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
