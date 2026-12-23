use ratatui::{layout::Rect, text::Line};
use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::{Arc, LazyLock, Mutex};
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
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, Default)]
pub struct OscRenderState {
    pub spans: Vec<OscSpan>,
    pub images: Vec<OscImage>,
}

struct ImageAccumulator {
    meta: ImageMeta,
    x: Option<u16>,
    min_y: u16,
    max_y: u16,
    rows_seen: u16,
    invalid: bool,
}

static OSC_RENDER_STATE: LazyLock<Mutex<OscRenderState>> =
    LazyLock::new(|| Mutex::new(OscRenderState::default()));

pub fn set_render_state(state: OscRenderState) {
    if let Ok(mut guard) = OSC_RENDER_STATE.lock() {
        *guard = state;
    }
}

pub fn take_render_state() -> OscRenderState {
    OSC_RENDER_STATE
        .lock()
        .map(|state| state.clone())
        .unwrap_or_default()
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
    let mut image_groups: BTreeMap<u32, ImageAccumulator> = BTreeMap::new();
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

            let span_start = absolute_col;
            let span_width = UnicodeWidthStr::width(span.content.as_ref());
            let span_end = span_start + span_width;
            if let Some(meta) = span_kind.image_meta() {
                if span_width > 0 {
                    let expected_cols = meta.cols() as usize;
                    let fully_visible = span_start >= start_col && span_end <= end_col;
                    let entry = image_groups.entry(meta.placement_id()).or_insert_with(|| {
                        ImageAccumulator {
                            meta: meta.clone(),
                            x: None,
                            min_y: y,
                            max_y: y,
                            rows_seen: 0,
                            invalid: false,
                        }
                    });
                    if !fully_visible || span_width != expected_cols {
                        entry.invalid = true;
                    } else {
                        let x = area.x + (span_start - start_col) as u16;
                        if entry.x.is_some_and(|existing| existing != x) {
                            entry.invalid = true;
                        } else {
                            entry.x = Some(x);
                        }
                        entry.min_y = entry.min_y.min(y);
                        entry.max_y = entry.max_y.max(y);
                        entry.rows_seen = entry.rows_seen.saturating_add(1);
                    }
                }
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

    let images = image_groups
        .into_values()
        .filter_map(|group| {
            if group.invalid {
                return None;
            }
            if group.rows_seen != group.meta.rows() {
                return None;
            }
            if group.max_y.saturating_sub(group.min_y).saturating_add(1) != group.rows_seen {
                return None;
            }
            let x = group.x?;
            Some(OscImage {
                placement_id: group.meta.placement_id(),
                content_hash: group.meta.content_hash(),
                attachment: group.meta.attachment_arc(),
                x,
                y: group.min_y,
                cols: group.meta.cols(),
                rows: group.meta.rows(),
            })
        })
        .collect();

    OscRenderState { spans, images }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::text::{Line, Span};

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
        assert_eq!(
            image.content_hash,
            crate::core::image::inspect_image(&image.attachment)
                .unwrap()
                .content_hash
        );
    }

    #[test]
    fn compute_render_state_skips_clipped_or_incomplete_image_placements() {
        let meta = image_meta(1, 8, 2);
        let placeholder = " ".repeat(8);
        let lines = vec![Line::from(ratatui::text::Span::raw(placeholder.clone()))];
        let metadata = vec![vec![SpanKind::Image(meta.clone())]];
        assert!(
            compute_render_state(Rect::new(0, 0, 20, 1), &lines, &metadata, 0, 0)
                .images
                .is_empty()
        );
        let complete_lines = vec![
            Line::from(ratatui::text::Span::raw(placeholder.clone())),
            Line::from(ratatui::text::Span::raw(placeholder)),
        ];
        let complete_metadata = vec![
            vec![SpanKind::Image(meta.clone())],
            vec![SpanKind::Image(meta.clone())],
        ];
        assert!(compute_render_state(
            Rect::new(0, 0, 20, 2),
            &complete_lines,
            &complete_metadata,
            0,
            1
        )
        .images
        .is_empty());
        // Vertical offset skipping the first row clips the image.
        assert!(compute_render_state(
            Rect::new(0, 0, 20, 2),
            &complete_lines,
            &complete_metadata,
            1,
            0
        )
        .images
        .is_empty());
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
