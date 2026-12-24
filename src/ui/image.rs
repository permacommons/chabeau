//! Inline image layout helpers and terminal graphics capability detection.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::core::image::{inspect_image, ImageAttachment, ImageError, ImageInfo};
use crate::ui::span::{ImageMeta, SpanKind};
use crate::utils::scroll::ScrollCalculator;
use std::sync::atomic::{AtomicU32, Ordering};

/// Maximum terminal rows reserved for a single inline image.
pub const MAX_INLINE_IMAGE_ROWS: usize = 20;
pub(crate) const APPROX_CELL_WIDTH_PX: u32 = 8;
pub(crate) const APPROX_CELL_HEIGHT_PX: u32 = 16;

static CELL_WIDTH_PX: AtomicU32 = AtomicU32::new(APPROX_CELL_WIDTH_PX);
static CELL_HEIGHT_PX: AtomicU32 = AtomicU32::new(APPROX_CELL_HEIGHT_PX);

/// Detect actual terminal cell pixel dimensions for the running TUI. Falls back
/// to the approximate cell size when the terminal does not report pixels.
pub fn init_terminal_cell_pixel_size() {
    let Ok(window) = ratatui::crossterm::terminal::window_size() else {
        return;
    };
    if window.columns == 0 || window.rows == 0 || window.width == 0 || window.height == 0 {
        return;
    }
    let cell_width = (u32::from(window.width) / u32::from(window.columns)).max(1);
    let cell_height = (u32::from(window.height) / u32::from(window.rows)).max(1);
    CELL_WIDTH_PX.store(cell_width, Ordering::Relaxed);
    CELL_HEIGHT_PX.store(cell_height, Ordering::Relaxed);
}

pub(crate) fn cell_pixel_size() -> (u32, u32) {
    (
        CELL_WIDTH_PX.load(Ordering::Relaxed),
        CELL_HEIGHT_PX.load(Ordering::Relaxed),
    )
}

/// Inline image protocol supported by the active terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageProtocol {
    Kitty,
    Sixel,
}

/// Detect the best inline image protocol for the current terminal, honoring
/// `CHABEAU_IMAGE_PROTOCOL` overrides.
pub fn detect_image_protocol() -> Option<ImageProtocol> {
    detect_image_protocol_with(|key| std::env::var(key).ok())
}

/// Whether inline image placeholders should be reserved in the transcript.
pub fn supports_inline_images() -> bool {
    detect_image_protocol().is_some()
}

pub(crate) fn detect_image_protocol_with<F>(mut get_env: F) -> Option<ImageProtocol>
where
    F: FnMut(&str) -> Option<String>,
{
    if let Some(value) = get_env("CHABEAU_IMAGE_PROTOCOL") {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => {}
            "kitty" => return Some(ImageProtocol::Kitty),
            "sixel" => return Some(ImageProtocol::Sixel),
            "off" | "none" | "disabled" => return None,
            _ => {}
        }
    }
    if detect_kitty_graphics(&mut get_env) {
        Some(ImageProtocol::Kitty)
    } else if detect_sixel_graphics(&mut get_env) {
        Some(ImageProtocol::Sixel)
    } else {
        None
    }
}

pub(crate) fn detect_kitty_graphics<F>(mut get_env: F) -> bool
where
    F: FnMut(&str) -> Option<String>,
{
    let mut non_empty = |key: &str| {
        get_env(key)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    };
    if non_empty("TMUX") || non_empty("STY") {
        return false;
    }
    if non_empty("KITTY_WINDOW_ID") || non_empty("WEZTERM_PANE") || non_empty("KONSOLE_VERSION") {
        return true;
    }
    let term = get_env("TERM").unwrap_or_default().to_ascii_lowercase();
    if term.contains("kitty") || term.contains("ghostty") {
        return true;
    }
    let program = get_env("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(program.as_str(), "kitty" | "ghostty" | "wezterm")
}

pub(crate) fn detect_sixel_graphics<F>(mut get_env: F) -> bool
where
    F: FnMut(&str) -> Option<String>,
{
    let mut non_empty = |key: &str| {
        get_env(key)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    };
    if non_empty("TMUX") || non_empty("STY") {
        return false;
    }
    if non_empty("MLTERM") {
        return true;
    }
    let term = get_env("TERM").unwrap_or_default().to_ascii_lowercase();
    if ["sixel", "foot", "mlterm", "contour", "yaft"]
        .iter()
        .any(|hint| term.contains(hint))
    {
        return true;
    }
    let program = get_env("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        program.as_str(),
        "foot" | "mlterm" | "contour" | "iterm.app"
    )
}

/// Build rendered lines and metadata for one image attachment.
///
/// When inline graphics are available and the image is a supported raster
/// format, a caption line is followed by blank placeholder rows carrying
/// [`ImageMeta`] for the graphics backend. Unsupported formats and terminals
/// receive a descriptive text fallback instead of blank space.
pub fn render_image_block(
    attachment: &ImageAttachment,
    alt: Option<&str>,
    available_width: usize,
    inline_images: bool,
    collect_metadata: bool,
    text_style: Style,
    placement_id: u32,
) -> (Vec<Line<'static>>, Vec<Vec<SpanKind>>) {
    let inspection = inspect_image(attachment);
    let caption = describe_inspected_image(attachment, alt, &inspection);
    let (caption_lines, caption_meta) =
        caption_lines(&caption, text_style, available_width, collect_metadata);

    let Ok(info) = inspection else {
        return (caption_lines, caption_meta);
    };
    if !inline_images {
        return (caption_lines, caption_meta);
    }

    let (cols, rows) = display_cell_size(info, available_width);
    let meta = ImageMeta::new(placement_id, attachment.clone(), info, cols, rows);
    let mut lines = caption_lines;
    let mut metadata = caption_meta;
    for _ in 0..rows {
        lines.push(Line::from(Span::styled(
            " ".repeat(cols as usize),
            text_style,
        )));
        if collect_metadata {
            metadata.push(vec![SpanKind::Image(meta.clone())]);
        }
    }
    (lines, metadata)
}

/// Build the descriptive text shown as an image caption or as fallback when
/// inline graphics cannot display the image.
pub fn describe_image_attachment(attachment: &ImageAttachment, alt: Option<&str>) -> String {
    let inspection = inspect_image(attachment);
    describe_inspected_image(attachment, alt, &inspection)
}

fn describe_inspected_image(
    attachment: &ImageAttachment,
    alt: Option<&str>,
    inspection: &Result<ImageInfo, ImageError>,
) -> String {
    let alt = alt
        .map(str::trim)
        .filter(|alt| !alt.is_empty())
        .or_else(|| {
            attachment
                .alt
                .as_deref()
                .map(str::trim)
                .filter(|alt| !alt.is_empty())
        });
    let subject = alt.map(|alt| format!(": {alt}")).unwrap_or_default();
    match inspection {
        Ok(info) => format!(
            "[Image{subject} ({}, {}x{})]",
            info.format.label(),
            info.width,
            info.height
        ),
        Err(ImageError::UnsupportedFormat(mime)) => {
            format!("[Image{subject} ({mime}; inline preview unavailable)]")
        }
        Err(ImageError::TooLarge) => format!("[Image{subject} (image too large)]"),
        Err(ImageError::InvalidBase64 | ImageError::InvalidImage) => {
            format!("[Image{subject} (invalid image data)]")
        }
    }
}

fn caption_lines(
    caption: &str,
    text_style: Style,
    available_width: usize,
    collect_metadata: bool,
) -> (Vec<Line<'static>>, Vec<Vec<SpanKind>>) {
    let style = text_style.add_modifier(Modifier::DIM);
    let line = Line::from(Span::styled(caption.to_string(), style));
    let metadata = vec![vec![SpanKind::Text]];
    let width = available_width.min(u16::MAX as usize) as u16;
    let (lines, meta) = ScrollCalculator::prewrap_lines_with_metadata(
        &[line],
        collect_metadata.then_some(metadata.as_slice()),
        width,
    );
    if collect_metadata {
        (lines, meta)
    } else {
        (lines, Vec::new())
    }
}

fn display_cell_size(info: ImageInfo, available_width: usize) -> (u16, u16) {
    let available_width = available_width.max(1);
    let (cell_width, cell_height) = cell_pixel_size();
    let natural_cols = info.width.div_ceil(cell_width.max(1)).max(1) as usize;
    let mut cols = natural_cols.min(available_width);
    let pixels_per_row = u64::from(info.width)
        .saturating_mul(u64::from(cell_height))
        .max(1);
    let rows_u64 = (cols as u64)
        .saturating_mul(u64::from(cell_width))
        .saturating_mul(u64::from(info.height))
        .div_ceil(pixels_per_row)
        .max(1);
    let mut rows = rows_u64.min(MAX_INLINE_IMAGE_ROWS as u64) as usize;
    if rows_u64 > MAX_INLINE_IMAGE_ROWS as u64 {
        cols = (cols * MAX_INLINE_IMAGE_ROWS / rows_u64 as usize)
            .max(1)
            .min(available_width);
        rows = MAX_INLINE_IMAGE_ROWS;
    }
    let cols = cols.min(u16::MAX as usize).max(1) as u16;
    let rows = rows.min(u16::MAX as usize).max(1) as u16;
    (cols, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::image::ImageAttachment;
    use base64::Engine as _;

    fn png_attachment(width: u32, height: u32) -> ImageAttachment {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&bytes[12..29]);
        bytes.extend_from_slice(&hasher.finalize().to_be_bytes());
        ImageAttachment::new("image/png", base64::prelude::BASE64_STANDARD.encode(bytes))
    }

    fn env_lookup<'a>(vars: &'a [(&'a str, &'a str)]) -> impl FnMut(&str) -> Option<String> + 'a {
        move |key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_string())
        }
    }

    #[test]
    fn kitty_capability_detection_uses_environment() {
        for vars in [
            vec![("KITTY_WINDOW_ID", "1")],
            vec![("TERM", "xterm-kitty")],
            vec![("TERM_PROGRAM", "ghostty")],
            vec![("TERM_PROGRAM", "WezTerm")],
            vec![("WEZTERM_PANE", "0")],
            vec![("KONSOLE_VERSION", "240000")],
        ] {
            let supported = detect_kitty_graphics(env_lookup(&vars));
            assert!(supported, "expected support for {vars:?}");
        }
        assert!(!detect_kitty_graphics(|_| None));
        let tmux = detect_kitty_graphics(env_lookup(&[("TMUX", "1"), ("TERM_PROGRAM", "ghostty")]));
        assert!(!tmux);
    }

    #[test]
    fn sixel_capability_detection_and_protocol_priority() {
        for vars in [
            vec![("TERM", "foot")],
            vec![("TERM", "xterm-sixel")],
            vec![("TERM_PROGRAM", "mlterm")],
            vec![("TERM_PROGRAM", "foot")],
            vec![("MLTERM", "1")],
        ] {
            assert_eq!(
                detect_image_protocol_with(env_lookup(&vars)),
                Some(ImageProtocol::Sixel),
                "expected sixel for {vars:?}"
            );
        }
        assert_eq!(
            detect_image_protocol_with(env_lookup(&[
                ("TERM", "xterm-sixel"),
                ("KITTY_WINDOW_ID", "1"),
            ])),
            Some(ImageProtocol::Kitty)
        );
        assert_eq!(
            detect_image_protocol_with(env_lookup(&[("CHABEAU_IMAGE_PROTOCOL", "sixel")])),
            Some(ImageProtocol::Sixel)
        );
        assert_eq!(
            detect_image_protocol_with(env_lookup(&[
                ("CHABEAU_IMAGE_PROTOCOL", "off"),
                ("KITTY_WINDOW_ID", "1"),
            ])),
            None
        );
        assert_eq!(
            detect_image_protocol_with(env_lookup(&[("TMUX", "1"), ("TERM", "foot"),])),
            None
        );
    }

    #[test]
    fn inline_png_renders_caption_and_placeholder_rows() {
        let attachment = png_attachment(64, 32);
        let (lines, metadata) = render_image_block(
            &attachment,
            Some("chart"),
            80,
            true,
            true,
            Style::default(),
            7,
        );
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].to_string(), "[Image: chart (PNG, 64x32)]");
        let meta = metadata[1][0].image_meta().expect("image metadata");
        assert_eq!(meta.placement_id(), 7);
        assert_eq!(meta.cols(), 8);
        assert_eq!(meta.rows(), 2);
    }

    #[test]
    fn inline_jpeg_and_webp_render_placeholder_rows() {
        use crate::utils::test_utils::{test_jpeg_attachment, test_webp_attachment};
        for (attachment, label) in [
            (test_jpeg_attachment(), "JPEG"),
            (test_webp_attachment(), "WebP"),
        ] {
            let (lines, metadata) = render_image_block(
                &attachment,
                Some("chart"),
                80,
                true,
                true,
                Style::default(),
                9,
            );
            assert_eq!(lines.len(), 2);
            assert_eq!(
                lines[0].to_string(),
                format!("[Image: chart ({label}, 4x2)]")
            );
            let meta = metadata[1][0].image_meta().expect("image metadata");
            assert_eq!(meta.placement_id(), 9);
            assert_eq!(meta.pixel_dimensions(), (4, 2));
        }
    }

    #[test]
    fn unsupported_terminal_uses_text_fallback_only() {
        let attachment = png_attachment(64, 32);
        let (lines, metadata) = render_image_block(
            &attachment,
            Some("chart"),
            80,
            false,
            true,
            Style::default(),
            1,
        );
        assert_eq!(lines.len(), 1);
        assert!(lines[0].to_string().contains("chart"));
        assert!(metadata.iter().flatten().all(|kind| !kind.is_image()));
    }

    #[test]
    fn unsupported_image_has_descriptive_fallback() {
        let attachment = ImageAttachment::new("image/gif", "AAAA");
        let (lines, _) = render_image_block(&attachment, None, 80, true, true, Style::default(), 1);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].to_string().contains("image/gif"));
    }

    #[test]
    fn inline_image_width_is_capped_by_available_columns() {
        let attachment = crate::utils::test_utils::test_png_attachment(1600, 800);
        let (lines, metadata) = render_image_block(
            &attachment,
            Some("wide"),
            20,
            true,
            true,
            Style::default(),
            2,
        );
        let image_line = metadata
            .iter()
            .position(|kinds| kinds[0].is_image())
            .expect("image placeholder row");
        let meta = metadata[image_line][0]
            .image_meta()
            .expect("image metadata");
        assert_eq!(meta.cols(), 20);
        assert_eq!(lines[image_line].to_string().len(), 20);
        assert_eq!(meta.rows(), 5);
    }

    #[test]
    fn describe_falls_back_for_malformed_and_unsupported_images() {
        let malformed = ImageAttachment::new("image/png", "not base64!");
        assert!(
            describe_image_attachment(&malformed, Some("broken")).contains("invalid image data")
        );
        let gif = ImageAttachment::new("image/gif", "AAAA");
        assert!(describe_image_attachment(&gif, None).contains("image/gif"));
    }

    #[test]
    fn tall_images_cap_reserved_rows() {
        let attachment = png_attachment(8, 8000);
        let (lines, metadata) =
            render_image_block(&attachment, None, 80, true, true, Style::default(), 1);
        assert_eq!(
            metadata.iter().filter(|m| m[0].is_image()).count(),
            MAX_INLINE_IMAGE_ROWS
        );
        assert_eq!(lines.len(), MAX_INLINE_IMAGE_ROWS + 1);
    }
}
