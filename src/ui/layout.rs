use std::collections::VecDeque;

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::image::render_image_block;
use super::span::SpanKind;
use super::theme::Theme;
use super::tool_calls::{call_line, ToolResults};
use crate::core::message::Message;
use crate::core::tool_history::{RecallRecord, ToolEntry};

/// Policy for how tables should behave when they cannot reasonably fit within the terminal width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableOverflowPolicy {
    /// Try to wrap cells according to balanced column widths. Borders must remain intact.
    WrapCells,
}

/// Layout configuration used by the unified layout engine.
#[derive(Clone, Debug)]
pub struct LayoutConfig {
    pub width: Option<usize>,
    pub markdown_enabled: bool,
    pub syntax_enabled: bool,
    pub table_overflow_policy: TableOverflowPolicy,
    pub user_display_name: Option<String>,
    pub inline_images: bool,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            width: None,
            markdown_enabled: true,
            syntax_enabled: true,
            table_overflow_policy: TableOverflowPolicy::WrapCells,
            user_display_name: None,
            inline_images: false,
        }
    }
}

/// Mapping for a single message's contribution to the flattened line stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageLineSpan {
    pub start: usize,
    pub len: usize,
}

/// Result of a layout pass. Carries the flattened lines along with metadata
/// describing each message's contribution.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub lines: Vec<Line<'static>>,
    pub span_metadata: Vec<Vec<SpanKind>>,
    pub message_spans: Vec<MessageLineSpan>,
}

/// Numbering at a message boundary, so a suffix can be laid out independently.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutIds {
    block: usize,
    image: u32,
}

impl LayoutIds {
    pub(crate) const INITIAL: Self = Self { block: 0, image: 1 };
}

pub struct LayoutEngine;

impl LayoutEngine {
    /// Perform a layout pass over the messages using the supplied theme and configuration.
    /// This is the single, width-aware pipeline that downstream systems (renderer, scroll math)
    /// should consume. No additional wrapping should be performed after this step.
    pub fn layout_messages(
        messages: &VecDeque<Message>,
        theme: &Theme,
        cfg: &LayoutConfig,
    ) -> Layout {
        Self::layout_from(messages, theme, cfg, LayoutIds::INITIAL).0
    }

    /// Also return the starting IDs for redrawing just the last message.
    pub(crate) fn layout_from(
        messages: &VecDeque<Message>,
        theme: &Theme,
        cfg: &LayoutConfig,
        mut ids: LayoutIds,
    ) -> (Layout, LayoutIds) {
        let mut last_ids = ids;
        let mut lines = Vec::new();
        let mut span_metadata = Vec::new();
        let mut message_spans = Vec::with_capacity(messages.len());
        let available_width = cfg.width.unwrap_or(80).max(1);

        let boundary = crate::core::compaction::active(messages);
        let results = ToolResults::new(messages);
        for (index, msg) in messages.iter().enumerate() {
            last_ids = ids;
            let start = lines.len();
            let render_cfg = crate::ui::markdown::MessageRenderConfig::markdown(
                cfg.markdown_enabled,
                cfg.syntax_enabled,
            )
            .with_span_metadata()
            .with_terminal_width(cfg.width, cfg.table_overflow_policy)
            .with_user_display_name(cfg.user_display_name.clone())
            .with_inline_images(cfg.inline_images)
            .with_image_placement_start(ids.image);
            let crate::ui::markdown::RenderedMessageDetails {
                lines: mut msg_lines,
                span_metadata: msg_meta,
            } = match msg.tool.as_deref() {
                Some(ToolEntry::Call(call) | ToolEntry::Recall(RecallRecord { call, .. })) => {
                    let (line, kinds) =
                        call_line(call, results.state(call), &results, available_width, theme);
                    let mut lines = vec![line];
                    let mut kinds = vec![kinds];
                    if !continues_with_call(messages, index, &results) {
                        lines.push(Line::default());
                        kinds.push(Vec::new());
                    }
                    crate::ui::markdown::RenderedMessageDetails {
                        lines,
                        span_metadata: Some(kinds),
                    }
                }
                Some(ToolEntry::Result(result)) if results.is_shown_by_call(result) => {
                    crate::ui::markdown::RenderedMessageDetails {
                        lines: Vec::new(),
                        span_metadata: Some(Vec::new()),
                    }
                }
                _ => crate::ui::markdown::render_message_with_config(msg, theme, render_cfg),
            };
            let mut msg_metadata = msg_meta.unwrap_or_else(|| {
                msg_lines
                    .iter()
                    .map(|line| vec![SpanKind::Text; line.spans.len()])
                    .collect()
            });

            let markdown_image_count = msg_metadata
                .iter()
                .flatten()
                .filter_map(|kind| kind.image_meta())
                .map(|meta| meta.placement_id())
                .filter(|id| *id >= ids.image)
                .max()
                .map(|max| max - ids.image + 1)
                .unwrap_or(0);
            let attachment_image_start = ids.image.saturating_add(markdown_image_count);
            let image_text_style = match msg.role {
                crate::core::message::TranscriptRole::User => theme.user_text_style,
                crate::core::message::TranscriptRole::Assistant => theme.md_paragraph_style(),
                crate::core::message::TranscriptRole::ToolCall
                | crate::core::message::TranscriptRole::ToolResult => {
                    theme
                        .app_message_style(crate::core::message::AppMessageKind::Info)
                        .text_style
                }
                _ => {
                    theme
                        .app_message_style(crate::core::message::AppMessageKind::Info)
                        .text_style
                }
            };
            for (index, attachment) in msg.images.iter().enumerate() {
                let placement_id = attachment_image_start.saturating_add(index as u32);
                let (image_lines, image_metadata) = render_image_block(
                    attachment,
                    None,
                    available_width,
                    cfg.inline_images,
                    true,
                    image_text_style,
                    placement_id,
                );
                msg_lines.extend(image_lines);
                msg_metadata.extend(image_metadata);
            }
            if !msg.images.is_empty() {
                msg_lines.push(Line::from(""));
                msg_metadata.push(Vec::new());
            }
            ids.image = attachment_image_start.saturating_add(msg.images.len() as u32);

            // Renumber code block indices to be globally unique across all messages
            let mut blocks_in_message = std::collections::HashSet::new();
            for line_meta in &msg_metadata {
                for kind in line_meta {
                    if let Some(meta) = kind.code_block_meta() {
                        blocks_in_message.insert(meta.block_index());
                    }
                }
            }
            let block_count = blocks_in_message.len();

            if block_count > 0 {
                // Build a mapping from per-message index to global index
                // Sort local indices to ensure deterministic, sequential global indices
                let mut sorted_indices: Vec<usize> = blocks_in_message.iter().copied().collect();
                sorted_indices.sort_unstable();

                let mut index_map = std::collections::HashMap::new();
                for (i, local_idx) in sorted_indices.iter().enumerate() {
                    index_map.insert(*local_idx, ids.block + i);
                }

                // Renumber all code block spans
                for line_meta in &mut msg_metadata {
                    for kind in line_meta {
                        if let crate::ui::span::SpanKind::CodeBlock(ref mut meta) = kind {
                            if let Some(&new_idx) = index_map.get(&meta.block_index()) {
                                meta.set_block_index(new_idx);
                            }
                        }
                    }
                }

                ids.block += block_count;
            }

            if boundary == Some(index) {
                let checkpoint = msg.checkpoint.as_ref().unwrap();
                let (divider, kinds) = compaction_divider(checkpoint, theme, available_width);
                lines.extend(divider);
                span_metadata.extend(kinds);
            }
            let len = lines.len() - start + msg_lines.len();
            span_metadata.extend(msg_metadata);
            lines.append(&mut msg_lines);
            message_spans.push(MessageLineSpan { start, len });
        }

        (
            Layout {
                lines,
                span_metadata,
                message_spans,
            },
            last_ids,
        )
    }
}

fn compaction_divider(
    checkpoint: &crate::core::compaction::Checkpoint,
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Vec<SpanKind>>) {
    let time = checkpoint
        .compacted_at
        .map(|utc| format!(" at {}", utc.with_timezone(&chrono::Local).format("%H:%M")))
        .unwrap_or_default();
    let label =
        format!("Messages above this line were compacted{time}. The model only sees a summary.");
    let style = theme.dialog.accent_style().add_modifier(Modifier::BOLD);
    let width = width.min(u16::MAX as usize);
    let (mut lines, mut metadata) = super::scroll::ScrollCalculator::prewrap_lines_with_metadata(
        &[Line::from(Span::styled(label, style))],
        None,
        width as u16,
    );
    lines.insert(0, Line::from(Span::styled("─".repeat(width), style)));
    metadata.insert(0, vec![SpanKind::Text]);
    lines.push(Line::default());
    metadata.push(Vec::new());
    (lines, metadata)
}

/// Whether the next thing on the screen is another call, so that no space is needed.
fn continues_with_call(messages: &VecDeque<Message>, index: usize, results: &ToolResults) -> bool {
    for message in messages.iter().skip(index + 1) {
        match message.tool.as_deref() {
            Some(ToolEntry::Call(_) | ToolEntry::Recall(_)) => return true,
            Some(ToolEntry::Result(result))
                if message.images.is_empty() && results.is_shown_by_call(result) => {}
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{LayoutConfig, LayoutEngine, Theme};
    use crate::core::message::Message;
    #[cfg(test)]
    use crate::core::message::TranscriptRole;
    use std::collections::VecDeque;

    #[test]
    fn only_the_active_divider_wraps_with_its_local_time_and_metadata() {
        let theme = Theme::dark_default();
        let now = chrono::Utc::now();
        let mut messages = VecDeque::from([Message::new(TranscriptRole::User, "First")]);
        for (i, time) in [None, Some(now)].into_iter().enumerate() {
            let mut message = Message::new(TranscriptRole::User, "Next");
            message.checkpoint = Some(Box::new(crate::core::compaction::Checkpoint {
                through_turn: i + 1,
                compacted_at: time,
                summary: "Earlier turns".into(),
            }));
            messages.push_back(message);
        }
        for markdown_enabled in [true, false] {
            let config = LayoutConfig {
                width: Some(12),
                markdown_enabled,
                ..Default::default()
            };
            let layout = LayoutEngine::layout_messages(&messages, &theme, &config);
            let start = layout.message_spans[2].start;
            assert_eq!(layout.lines[start].width(), 12);
            let style = layout.lines[start + 1].spans[0].style;
            assert_eq!(style.fg, Some(theme.dialog.accent));
            assert!(style.add_modifier.contains(super::Modifier::BOLD));
            assert_eq!(layout.lines.len(), layout.span_metadata.len());
            for (line, kinds) in layout.lines.iter().zip(&layout.span_metadata) {
                assert!(line.width() <= 12, "{line:?}");
                assert_eq!(line.spans.len(), kinds.len());
            }
            let text = layout
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ");
            let text = crate::utils::text::collapse_whitespace(&text);
            assert_eq!(text.matches("compacted").count(), 1);
            let time = now
                .with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string();
            assert!(text.contains(&format!("Messages above this line were compacted at {time}. The model only sees a summary.")), "{text}");
            assert!(text.ends_with("Next"));
        }
    }

    #[test]
    fn calls_are_one_line_each_and_results_do_not_move_them() {
        use crate::core::tool_history::*;
        let call = |id: &str| {
            Message::tool_call("").with_tool(ToolEntry::Call(ToolCallRecord {
                id: id.into(),
                name: "lookup".into(),
                arguments: format!(r#"{{"q": "{id}"}}"#),
                provider: "p".into(),
            }))
        };
        let result = |id: &str| {
            Message::tool_result("the title").with_tool(ToolEntry::Result(ToolResultRecord {
                tool_name: "lookup".into(),
                server_name: None,
                server_id: None,
                status: ToolResultStatus::Success,
                failure_kind: None,
                content: "found".into(),
                tool_call_id: Some(id.into()),
                files: Vec::new(),
            }))
        };
        let lines = |messages: &VecDeque<Message>| -> Vec<String> {
            let config = LayoutConfig::default();
            let layout = LayoutEngine::layout_messages(messages, &Theme::dark_default(), &config);
            assert_eq!(layout.message_spans.len(), messages.len());
            let words = |line: &ratatui::text::Line| {
                crate::utils::text::collapse_whitespace(&line.to_string())
            };
            layout.lines.iter().map(words).collect()
        };

        let mut messages = VecDeque::from([call("a"), call("b")]);
        let unfinished = ["– lookup a cancelled", "– lookup b cancelled", ""];
        assert_eq!(lines(&messages), unfinished);
        messages.push_back(result("b"));
        let half = ["– lookup a cancelled", "✓ lookup b found", ""];
        assert_eq!(lines(&messages), half);
        messages.push_back(result("a"));
        // The next round belongs to the same list.
        messages.extend([
            call("c"),
            result("c"),
            Message::new(TranscriptRole::Assistant, "Done"),
        ]);
        let all = [
            "✓ lookup a found",
            "✓ lookup b found",
            "✓ lookup c found",
            "",
            "Done",
            "",
        ];
        assert_eq!(lines(&messages), all);

        // A call that was stopped while it was running.
        let stopped = format!("Tool call failure: {CALL_INTERRUPTED}");
        if let Some(ToolEntry::Result(result)) = messages[3].tool.as_deref_mut() {
            result.content = stopped;
        }
        assert_eq!(lines(&messages)[0], "– lookup a cancelled");

        // Results without their call are shown in the old way.
        messages.drain(..2);
        assert_eq!(lines(&messages)[0], "Tool result: the title");
    }

    #[test]
    fn markdown_layout_populates_span_metadata() {
        let mut messages = VecDeque::new();
        messages.push_back(Message::new(
            TranscriptRole::Assistant,
            "Testing a [link](https://example.com) span.",
        ));
        let theme = Theme::dark_default();
        let layout = LayoutEngine::layout_messages(&messages, &theme, &LayoutConfig::default());

        assert_eq!(layout.lines.len(), layout.span_metadata.len());
        let mut saw_link = false;
        for kinds in &layout.span_metadata {
            if kinds.iter().any(|k| k.is_link()) {
                saw_link = true;
                break;
            }
        }
        assert!(saw_link, "expected at least one link span kind");
    }

    #[test]
    fn plain_text_layout_synthesizes_metadata() {
        let mut messages = VecDeque::new();
        messages.push_back(Message::new(TranscriptRole::User, "Hello there"));
        let theme = Theme::dark_default();
        let layout = LayoutEngine::layout_messages(
            &messages,
            &theme,
            &LayoutConfig {
                width: Some(10),
                markdown_enabled: false,
                ..Default::default()
            },
        );

        assert_eq!(layout.lines.len(), layout.span_metadata.len());
        let mut saw_prefix = false;
        for kinds in &layout.span_metadata {
            for kind in kinds {
                assert!(kind.is_text() || kind.is_prefix());
                if kind.is_prefix() {
                    saw_prefix = true;
                }
            }
        }
        assert!(saw_prefix, "expected at least one prefix span kind");
    }

    #[test]
    fn layout_lines_can_be_encoded_with_osc_links() {
        let mut messages = VecDeque::new();
        messages.push_back(Message::new(
            TranscriptRole::Assistant,
            "[Rust](https://www.rust-lang.org) and [Go](https://go.dev)",
        ));
        let theme = Theme::dark_default();
        let layout = LayoutEngine::layout_messages(&messages, &theme, &LayoutConfig::default());
        let encoded = crate::ui::osc::encode_lines_with_links_with_underline(
            &layout.lines,
            &layout.span_metadata,
        );
        let joined = encoded
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Rust"));
        assert!(joined.contains("Go"));
        assert!(joined.matches("\x1b]8;;").count() >= 4);
        assert!(joined.matches("\x1b]8;;\x1b\\").count() >= 2);
    }

    #[test]
    fn link_metadata_spans_cover_spaces_within_link_text() {
        let mut messages = VecDeque::new();
        messages.push_back(Message::new(
            TranscriptRole::Assistant,
            "[associative trails](https://example.com)",
        ));
        let theme = Theme::dark_default();
        let layout = LayoutEngine::layout_messages(&messages, &theme, &LayoutConfig::default());

        let first_line = layout.lines.first().expect("line");
        let first_meta = layout.span_metadata.first().expect("meta");
        assert_eq!(first_line.spans.len(), first_meta.len());
        assert!(first_meta.iter().all(|kind| kind.is_link()));
    }
    #[test]
    fn inline_images_get_unique_placement_ids_across_messages() {
        use crate::utils::test_utils::{test_data_uri_png, test_png_attachment};

        let uri = test_data_uri_png(64, 32);
        let mut messages = VecDeque::new();
        messages.push_back(
            Message::new(TranscriptRole::Assistant, format!("![chart]({uri})"))
                .with_images(vec![test_png_attachment(32, 16)]),
        );
        messages.push_back(
            Message::new(TranscriptRole::User, "Here is another")
                .with_images(vec![test_png_attachment(16, 16)]),
        );
        let theme = Theme::dark_default();
        let cfg = LayoutConfig {
            width: Some(80),
            markdown_enabled: true,
            syntax_enabled: false,
            table_overflow_policy: super::TableOverflowPolicy::WrapCells,
            user_display_name: None,
            inline_images: true,
        };
        let layout = LayoutEngine::layout_messages(&messages, &theme, &cfg);
        let mut ids: Vec<u32> = layout
            .span_metadata
            .iter()
            .flatten()
            .filter_map(|kind| kind.image_meta())
            .map(|meta| meta.placement_id())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids, vec![1, 2, 3]);

        let cfg_no_inline = LayoutConfig {
            inline_images: false,
            ..cfg
        };
        let layout = LayoutEngine::layout_messages(&messages, &theme, &cfg_no_inline);
        assert!(layout
            .span_metadata
            .iter()
            .flatten()
            .all(|kind| kind.image_meta().is_none()));
    }
}
