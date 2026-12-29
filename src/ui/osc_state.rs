use ratatui::{layout::Rect, text::Line};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::core::image::ImageAttachment;
use crate::ui::span::{ImageMeta, LinkMeta, SpanKind};

#[derive(Clone, Debug)]
pub struct OscSpan {
    pub href: Arc<LinkMeta>,
    pub y: u16,
    pub x_range: RangeInclusive<u16>,
}

#[derive(Clone, Debug)]
pub struct OscImage {
    pub placement_id: u32,
    pub content_hash: u64,
    pub attachment: Arc<ImageAttachment>,
    /// Visible rectangle origin and size in screen cells.
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
    /// Full placeholder size reserved in the transcript.
    pub full_cols: u16,
    pub full_rows: u16,
    /// Portion of the full image clipped above/left of the visible rectangle.
    pub crop_left: u16,
    pub crop_top: u16,
}

#[cfg(test)]
impl OscImage {
    pub fn is_cropped(&self) -> bool {
        self.crop_left > 0
            || self.crop_top > 0
            || self.cols != self.full_cols
            || self.rows != self.full_rows
    }
}

#[derive(Clone, Debug, Default)]
pub struct OscRenderState {
    pub spans: Vec<OscSpan>,
    pub images: Vec<OscImage>,
}

#[derive(Clone)]
struct ImageBlock {
    meta: ImageMeta,
    start_line: usize,
    start_col: usize,
    rows: usize,
    cols: usize,
}

#[derive(Clone, Copy)]
struct ImageSpanInfo {
    start_col: usize,
    width: usize,
}

thread_local! {
    /// What the frame being drawn contains. A frame is rendered and written to the
    /// terminal on one thread, so frames drawn on other threads can't interfere.
    static OSC_RENDER_STATE: RefCell<OscRenderState> = RefCell::default();
}

pub fn set_render_state(state: OscRenderState) {
    OSC_RENDER_STATE.set(state);
}

/// Adds links to what the frame being drawn contains already.
pub fn add_links(links: impl IntoIterator<Item = OscSpan>) {
    OSC_RENDER_STATE.with_borrow_mut(|state| state.spans.extend(links));
}

pub fn take_render_state() -> OscRenderState {
    OSC_RENDER_STATE.with_borrow(Clone::clone)
}

pub fn compute_render_state(
    area: Rect,
    lines: &[Line<'static>],
    metadata: &[Vec<SpanKind>],
    vertical_offset: usize,
    horizontal_offset: u16,
) -> OscRenderState {
    if area.width == 0 || area.height == 0 {
        return OscRenderState::default();
    }

    let mut spans: Vec<OscSpan> = Vec::new();
    let mut image_anchors: BTreeMap<u32, (usize, ImageMeta)> = BTreeMap::new();
    let start_col = horizontal_offset as usize;
    let area_width = area.width as usize;
    let end_col = start_col + area_width;

    for row in 0..area.height as usize {
        let line_index = vertical_offset + row;
        if line_index >= lines.len() {
            break;
        }
        let line = &lines[line_index];
        let kinds = metadata.get(line_index);
        let y = area.y + row as u16;

        struct Run {
            meta: Arc<LinkMeta>,
            start_x: Option<u16>,
            end_x: Option<u16>,
        }

        let mut active_run: Option<Run> = None;
        let mut absolute_col = 0usize;

        for (span_idx, span) in line.spans.iter().enumerate() {
            let span_kind = kinds
                .and_then(|k| k.get(span_idx))
                .cloned()
                .unwrap_or(SpanKind::Text);

            if let Some(meta) = span_kind.image_meta() {
                image_anchors
                    .entry(meta.placement_id())
                    .or_insert_with(|| (line_index, meta.clone()));
            }

            for grapheme in span.content.graphemes(true) {
                let grapheme_width = UnicodeWidthStr::width(grapheme);
                if grapheme_width == 0 {
                    continue;
                }

                let char_start = absolute_col;
                let char_end = absolute_col + grapheme_width;
                let visible_start = char_start.max(start_col);
                let visible_end = char_end.min(end_col);
                let is_visible = visible_start < visible_end;

                match span_kind.link_meta() {
                    Some(meta) => {
                        let same_run = active_run
                            .as_ref()
                            .map(|run| run.meta.href() == meta.href())
                            .unwrap_or(false);
                        if !same_run {
                            if let Some(run) = active_run.take() {
                                if let (Some(start_x), Some(end_x)) = (run.start_x, run.end_x) {
                                    spans.push(OscSpan {
                                        href: run.meta,
                                        y,
                                        x_range: start_x..=end_x,
                                    });
                                }
                            }
                            active_run = Some(Run {
                                meta: Arc::new(meta.clone()),
                                start_x: None,
                                end_x: None,
                            });
                        }

                        if let Some(run) = active_run.as_mut() {
                            if is_visible {
                                let first_cell = area.x + (visible_start - start_col) as u16;
                                let last_cell = area.x + (visible_end - start_col - 1) as u16;
                                if run.start_x.is_none() {
                                    run.start_x = Some(first_cell);
                                }
                                run.end_x = Some(last_cell);
                            }
                        }
                    }
                    None => {
                        if let Some(run) = active_run.take() {
                            if let (Some(start_x), Some(end_x)) = (run.start_x, run.end_x) {
                                spans.push(OscSpan {
                                    href: run.meta,
                                    y,
                                    x_range: start_x..=end_x,
                                });
                            }
                        }
                    }
                }

                absolute_col = char_end;
            }
        }

        if let Some(run) = active_run {
            if let (Some(start_x), Some(end_x)) = (run.start_x, run.end_x) {
                spans.push(OscSpan {
                    href: run.meta,
                    y,
                    x_range: start_x..=end_x,
                });
            }
        }
    }

    let images = image_anchors
        .into_values()
        .filter_map(|(anchor_line, meta)| {
            let block = validated_image_block(anchor_line, &meta, lines, metadata)?;
            clipped_image(area, &block, vertical_offset, start_col, end_col)
        })
        .collect();

    OscRenderState { spans, images }
}

fn image_span_on_line(
    line_index: usize,
    placement_id: u32,
    expected: &ImageMeta,
    lines: &[Line<'static>],
    metadata: &[Vec<SpanKind>],
) -> Option<ImageSpanInfo> {
    let line = lines.get(line_index)?;
    let kinds = metadata.get(line_index);
    let mut col = 0usize;
    let mut found: Option<ImageSpanInfo> = None;
    for (span_idx, span) in line.spans.iter().enumerate() {
        let width = UnicodeWidthStr::width(span.content.as_ref());
        if let Some(meta) = kinds
            .and_then(|k| k.get(span_idx))
            .and_then(SpanKind::image_meta)
        {
            if meta.placement_id() == placement_id {
                if meta != expected || found.is_some() {
                    return None;
                }
                found = Some(ImageSpanInfo {
                    start_col: col,
                    width,
                });
            }
        }
        col += width;
    }
    found
}

fn validated_image_block(
    anchor_line: usize,
    meta: &ImageMeta,
    lines: &[Line<'static>],
    metadata: &[Vec<SpanKind>],
) -> Option<ImageBlock> {
    let placement_id = meta.placement_id();
    let expected_cols = meta.cols() as usize;
    let expected_rows = meta.rows() as usize;
    if expected_cols == 0 || expected_rows == 0 {
        return None;
    }
    let anchor = image_span_on_line(anchor_line, placement_id, meta, lines, metadata)?;
    if anchor.width != expected_cols {
        return None;
    }

    let mut top = anchor_line;
    while top > 0 && image_span_on_line(top - 1, placement_id, meta, lines, metadata).is_some() {
        top -= 1;
    }
    let mut bottom = anchor_line;
    while image_span_on_line(bottom + 1, placement_id, meta, lines, metadata).is_some() {
        bottom += 1;
    }
    if bottom.saturating_sub(top).saturating_add(1) != expected_rows {
        return None;
    }

    let start_col = anchor.start_col;
    for line_index in top..=bottom {
        let info = image_span_on_line(line_index, placement_id, meta, lines, metadata)?;
        if info.start_col != start_col || info.width != expected_cols {
            return None;
        }
    }

    Some(ImageBlock {
        meta: meta.clone(),
        start_line: top,
        start_col,
        rows: expected_rows,
        cols: expected_cols,
    })
}

fn clipped_image(
    area: Rect,
    block: &ImageBlock,
    vertical_offset: usize,
    view_left: usize,
    view_right: usize,
) -> Option<OscImage> {
    let view_top = vertical_offset;
    let view_bottom = vertical_offset.saturating_add(area.height as usize);
    let image_top = block.start_line;
    let image_bottom = image_top.saturating_add(block.rows);
    let image_left = block.start_col;
    let image_right = image_left.saturating_add(block.cols);

    let visible_top = image_top.max(view_top);
    let visible_bottom = image_bottom.min(view_bottom);
    let visible_left = image_left.max(view_left);
    let visible_right = image_right.min(view_right);
    if visible_top >= visible_bottom || visible_left >= visible_right {
        return None;
    }

    let cols = (visible_right - visible_left) as u16;
    let rows = (visible_bottom - visible_top) as u16;
    let crop_left = (visible_left - image_left) as u16;
    let crop_top = (visible_top - image_top) as u16;
    Some(OscImage {
        placement_id: block.meta.placement_id(),
        content_hash: block.meta.content_hash(),
        attachment: block.meta.attachment_arc(),
        x: area.x.saturating_add((visible_left - view_left) as u16),
        y: area.y.saturating_add((visible_top - view_top) as u16),
        cols,
        rows,
        full_cols: block.meta.cols(),
        full_rows: block.meta.rows(),
        crop_left,
        crop_top,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::text::{Line, Span};

    #[test]
    fn frames_on_other_threads_do_not_interfere() {
        let state = || OscRenderState {
            spans: vec![OscSpan {
                href: Arc::new(LinkMeta::new("https://a.example")),
                y: 0,
                x_range: 0..=1,
            }],
            images: Vec::new(),
        };
        set_render_state(state());
        std::thread::spawn(|| set_render_state(OscRenderState::default()))
            .join()
            .unwrap();
        assert_eq!(take_render_state().spans.len(), 1);
    }

    #[test]
    fn compute_render_state_tracks_visible_link_segment() {
        let line = Line::from(vec![Span::raw("Visit "), Span::raw("Rust")]);
        let metadata = vec![SpanKind::Text, SpanKind::link("https://www.rust-lang.org")];
        let area = Rect::new(0, 0, 20, 1);
        let state = compute_render_state(area, &[line], &[metadata], 0, 0);
        assert_eq!(state.spans.len(), 1);
        let span = &state.spans[0];
        assert_eq!(*span.x_range.start(), 6);
        assert_eq!(*span.x_range.end(), 9);
        assert_eq!(span.href.href(), "https://www.rust-lang.org");
    }

    fn image_meta(placement_id: u32, cols: u16, rows: u16) -> ImageMeta {
        let attachment = crate::utils::test_utils::test_png_attachment(64, 32);
        let info = crate::core::image::inspect_image(&attachment).expect("png");
        ImageMeta::new(placement_id, attachment, info, cols, rows)
    }

    #[test]
    fn compute_render_state_groups_image_placeholder_rows() {
        let meta = image_meta(5, 8, 2);
        let placeholder = " ".repeat(8);
        let lines = vec![
            Line::from(ratatui::text::Span::raw("caption")),
            Line::from(ratatui::text::Span::raw(placeholder.clone())),
            Line::from(ratatui::text::Span::raw(placeholder)),
        ];
        let metadata = vec![
            vec![SpanKind::Text],
            vec![SpanKind::Image(meta.clone())],
            vec![SpanKind::Image(meta)],
        ];
        let state = compute_render_state(Rect::new(3, 4, 20, 5), &lines, &metadata, 0, 0);
        assert_eq!(state.images.len(), 1);
        let image = &state.images[0];
        assert_eq!(image.placement_id, 5);
        assert_eq!((image.x, image.y), (3, 5));
        assert_eq!((image.cols, image.rows), (8, 2));
        assert_eq!((image.full_cols, image.full_rows), (8, 2));
        assert_eq!((image.crop_left, image.crop_top), (0, 0));
        assert!(!image.is_cropped());
        assert_eq!(
            image.content_hash,
            crate::core::image::inspect_image(&image.attachment)
                .unwrap()
                .content_hash
        );
    }

    #[test]
    fn compute_render_state_skips_incomplete_image_placements() {
        let meta = image_meta(1, 8, 2);
        let placeholder = " ".repeat(8);
        let lines = vec![Line::from(ratatui::text::Span::raw(placeholder))];
        let metadata = vec![vec![SpanKind::Image(meta)]];
        assert!(
            compute_render_state(Rect::new(0, 0, 20, 1), &lines, &metadata, 0, 0)
                .images
                .is_empty()
        );
    }

    #[test]
    fn compute_render_state_clips_partially_visible_images() {
        let meta = image_meta(1, 8, 2);
        let placeholder = " ".repeat(8);
        let lines = vec![
            Line::from(ratatui::text::Span::raw(placeholder.clone())),
            Line::from(ratatui::text::Span::raw(placeholder)),
        ];
        let metadata = vec![
            vec![SpanKind::Image(meta.clone())],
            vec![SpanKind::Image(meta)],
        ];

        let horizontal = compute_render_state(Rect::new(0, 0, 20, 2), &lines, &metadata, 0, 1);
        assert_eq!(horizontal.images.len(), 1);
        let image = &horizontal.images[0];
        assert_eq!((image.x, image.y), (0, 0));
        assert_eq!((image.cols, image.rows), (7, 2));
        assert_eq!((image.full_cols, image.full_rows), (8, 2));
        assert_eq!((image.crop_left, image.crop_top), (1, 0));
        assert!(image.is_cropped());

        let vertical = compute_render_state(Rect::new(0, 0, 20, 2), &lines, &metadata, 1, 0);
        assert_eq!(vertical.images.len(), 1);
        let image = &vertical.images[0];
        assert_eq!((image.x, image.y), (0, 0));
        assert_eq!((image.cols, image.rows), (8, 1));
        assert_eq!((image.full_cols, image.full_rows), (8, 2));
        assert_eq!((image.crop_left, image.crop_top), (0, 1));

        let clipped_bottom = compute_render_state(Rect::new(0, 0, 20, 1), &lines, &metadata, 0, 0);
        assert_eq!(clipped_bottom.images.len(), 1);
        let image = &clipped_bottom.images[0];
        assert_eq!((image.y, image.rows), (0, 1));
        assert_eq!((image.crop_left, image.crop_top), (0, 0));

        let offscreen = compute_render_state(Rect::new(0, 0, 20, 1), &lines, &metadata, 2, 0);
        assert!(offscreen.images.is_empty());
    }

    #[test]
    fn compute_render_state_includes_multiple_images() {
        use crate::core::message::{Message, TranscriptRole};
        use crate::ui::layout::{LayoutConfig, LayoutEngine};
        use crate::ui::theme::Theme;
        use std::collections::VecDeque;
        let mut messages = VecDeque::new();
        messages.push_back(
            Message::new(TranscriptRole::Assistant, "hi").with_images(vec![
                crate::utils::test_utils::test_png_attachment(64, 32),
                crate::utils::test_utils::test_png_attachment(32, 16),
            ]),
        );
        let layout = LayoutEngine::layout_messages(
            &messages,
            &Theme::dark_default(),
            &LayoutConfig {
                width: Some(80),
                inline_images: true,
                ..LayoutConfig::default()
            },
        );
        let state = compute_render_state(
            Rect::new(0, 0, 80, 90),
            &layout.lines,
            &layout.span_metadata,
            0,
            0,
        );
        assert_eq!(state.images.len(), 2);
        let mut ids: Vec<u32> = state
            .images
            .iter()
            .map(|image| image.placement_id)
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, vec![1, 2]);
    }

    #[test]
    fn compute_render_state_accounts_for_emoji_presentation_sequences() {
        let line = Line::from(vec![Span::raw("⚠️ "), Span::raw("Beta program")]);
        let metadata = vec![SpanKind::Text, SpanKind::link("https://beta.example.com")];
        let area = Rect::new(0, 0, 32, 1);
        let state = compute_render_state(area, &[line], &[metadata], 0, 0);
        assert_eq!(state.spans.len(), 1);
        let span = &state.spans[0];
        assert_eq!(*span.x_range.start(), 3);
        assert_eq!(*span.x_range.end(), 14);
        assert_eq!(span.href.href(), "https://beta.example.com");
    }
}
