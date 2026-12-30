//! Semantic span metadata for rendered content.
//!
//! This module defines [`SpanKind`] which classifies rendered text spans
//! for downstream consumers like scroll calculation, selection logic, and
//! accessibility features.
//!
//! Interactive elements (links, code blocks) carry rich metadata enabling
//! cached identification and efficient navigation without re-rendering.
//!
//! # Examples
//!
//! Creating and querying code block metadata:
//!
//! ```
//! use chabeau::ui::span::{SpanKind, CodeBlockMeta};
//!
//! // Create code block metadata
//! let kind = SpanKind::code_block(Some("rust"), 0, "");
//!
//! // Query metadata
//! if let Some(meta) = kind.code_block_meta() {
//!     assert_eq!(meta.language(), Some("rust"));
//!     assert_eq!(meta.block_index(), 0);
//! }
//! ```
//!
//! Extracting code blocks from rendered output:
//!
//! ```
//! use chabeau::ui::span::{extract_code_blocks, SpanKind};
//!
//! let metadata = vec![
//!     vec![SpanKind::Text],
//!     vec![SpanKind::code_block(Some("python"), 0, "")],
//!     vec![SpanKind::code_block(Some("python"), 0, "")],
//!     vec![SpanKind::Text],
//! ];
//!
//! let blocks = extract_code_blocks(&metadata);
//! assert_eq!(blocks.len(), 1);
//! assert_eq!(blocks[0].start_line, 1);
//! assert_eq!(blocks[0].end_line, 2);
//! ```

use std::sync::Arc;

use crate::core::image::{ImageAttachment, ImageInfo};

/// Semantic classification for rendered spans. Enables downstream
/// consumers (scroll, selection, accessibility) to make decisions
/// without relying on styling heuristics such as underline detection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpanKind {
    /// Default text content with no special interaction.
    Text,
    /// A user message prefix (e.g., "You: ") rendered ahead of content.
    UserPrefix,
    /// An app message prefix rendered ahead of app-authored content.
    AppPrefix,
    /// A hyperlink span emitted by the markdown renderer.
    Link(LinkMeta),
    /// A code block span rendered from a fenced code block.
    CodeBlock(CodeBlockMeta),
    /// A reserved inline image block rendered through terminal graphics.
    Image(ImageMeta),
}

impl SpanKind {
    #[inline]
    pub fn is_link(&self) -> bool {
        matches!(self, SpanKind::Link(_))
    }

    #[inline]
    pub fn link_meta(&self) -> Option<&LinkMeta> {
        match self {
            SpanKind::Link(meta) => Some(meta),
            _ => None,
        }
    }

    #[inline]
    pub fn is_user_prefix(&self) -> bool {
        matches!(self, SpanKind::UserPrefix)
    }

    #[inline]
    pub fn is_app_prefix(&self) -> bool {
        matches!(self, SpanKind::AppPrefix)
    }

    #[inline]
    pub fn is_prefix(&self) -> bool {
        self.is_user_prefix() || self.is_app_prefix()
    }

    #[inline]
    pub fn link(href: impl Into<String>) -> Self {
        SpanKind::Link(LinkMeta::new(href))
    }

    /// Returns true if this span is part of a code block.
    #[inline]
    #[cfg(test)]
    pub fn is_code_block(&self) -> bool {
        matches!(self, SpanKind::CodeBlock(_))
    }

    /// Returns code block metadata if this span is a code block.
    #[inline]
    pub fn code_block_meta(&self) -> Option<&CodeBlockMeta> {
        match self {
            SpanKind::CodeBlock(meta) => Some(meta),
            _ => None,
        }
    }

    /// Creates a code block span kind with the given metadata.
    #[inline]
    pub fn code_block(
        language: Option<impl Into<String>>,
        block_index: usize,
        source: impl Into<Arc<str>>,
    ) -> Self {
        SpanKind::CodeBlock(CodeBlockMeta::new(language, block_index, source))
    }

    #[inline]
    #[cfg(test)]
    pub fn is_image(&self) -> bool {
        matches!(self, SpanKind::Image(_))
    }

    #[inline]
    pub fn image_meta(&self) -> Option<&ImageMeta> {
        match self {
            SpanKind::Image(meta) => Some(meta),
            _ => None,
        }
    }
}

/// Metadata for one reserved inline image block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageMeta {
    placement_id: u32,
    attachment: Arc<ImageAttachment>,
    info: ImageInfo,
    cols: u16,
    rows: u16,
}

impl ImageMeta {
    pub fn new(
        placement_id: u32,
        attachment: ImageAttachment,
        info: ImageInfo,
        cols: u16,
        rows: u16,
    ) -> Self {
        Self {
            placement_id,
            attachment: Arc::new(attachment),
            info,
            cols: cols.max(1),
            rows: rows.max(1),
        }
    }

    pub fn placement_id(&self) -> u32 {
        self.placement_id
    }

    pub fn with_placement_id(&self, placement_id: u32) -> Self {
        Self {
            placement_id,
            attachment: Arc::clone(&self.attachment),
            info: self.info,
            cols: self.cols,
            rows: self.rows,
        }
    }

    pub fn attachment_arc(&self) -> Arc<ImageAttachment> {
        Arc::clone(&self.attachment)
    }

    pub fn content_hash(&self) -> u64 {
        self.info.content_hash
    }

    #[cfg(test)]
    pub fn pixel_dimensions(&self) -> (u32, u32) {
        (self.info.width, self.info.height)
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }
}

#[cfg(test)]
impl SpanKind {
    #[inline]
    pub fn is_text(&self) -> bool {
        matches!(self, SpanKind::Text)
    }

    #[inline]
    pub fn link_href(&self) -> Option<&str> {
        match self {
            SpanKind::Link(meta) => Some(meta.href()),
            _ => None,
        }
    }
}

/// Metadata for a code block span.
///
/// Identifies a span as part of a fenced code block, tracking its
/// language tag and position within the rendered output.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CodeBlockMeta {
    language: Option<Arc<str>>,
    block_index: usize,
    /// The code as the author wrote it, for copying. The rendered lines differ, for
    /// example in tabs.
    source: Arc<str>,
}

impl CodeBlockMeta {
    /// Creates metadata for a code block span.
    ///
    /// # Arguments
    ///
    /// * `language` - Optional language tag from fence (e.g., "rust")
    /// * `block_index` - Zero-based position of block in message
    /// * `source` - The code, without the fence
    pub fn new(
        language: Option<impl Into<String>>,
        block_index: usize,
        source: impl Into<Arc<str>>,
    ) -> Self {
        Self {
            language: language.map(|s| Arc::<str>::from(s.into())),
            block_index,
            source: source.into(),
        }
    }

    /// Moves the block to another position.
    pub fn set_block_index(&mut self, block_index: usize) {
        self.block_index = block_index;
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns the language tag if specified in the code fence.
    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// Returns the zero-based index of this block within the message.
    pub fn block_index(&self) -> usize {
        self.block_index
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LinkMeta {
    href: Arc<str>,
}

impl LinkMeta {
    /// Leaves out control characters. They don't belong in addresses, and the terminal would
    /// act on them.
    pub fn new(href: impl Into<String>) -> Self {
        let mut href = href.into();
        href.retain(|c| !c.is_control());
        Self { href: href.into() }
    }

    pub fn href(&self) -> &str {
        &self.href
    }
}

/// Position of a code block in rendered output.
///
/// Tracks the line range and metadata for a code block, enabling
/// navigation, selection, and content extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeBlockPosition {
    /// Zero-based block index within the message.
    pub block_index: usize,
    /// First line of the block (inclusive).
    pub start_line: usize,
    /// Last line of the block (inclusive).
    pub end_line: usize,
    /// Language tag if specified in the code fence.
    pub language: Option<String>,
}

/// Extracts code block positions from span metadata.
///
/// Scans metadata to identify code blocks and their line ranges,
/// enabling navigation and selection without re-parsing markdown.
///
/// # Arguments
///
/// * `metadata` - Span metadata parallel to rendered lines
///
/// # Returns
///
/// Vector of code block positions sorted by block index.
///
/// # Example
///
/// ```
/// use chabeau::ui::span::{extract_code_blocks, SpanKind};
/// use ratatui::text::{Line, Span};
///
/// let lines = vec![
///     Line::from(vec![Span::raw("fn main() {")]),
///     Line::from(vec![Span::raw("}")]),
/// ];
/// let metadata = vec![
///     vec![SpanKind::code_block(Some("rust"), 0, "")],
///     vec![SpanKind::code_block(Some("rust"), 0, "")],
/// ];
///
/// let blocks = extract_code_blocks(&metadata);
/// assert_eq!(blocks.len(), 1);
/// assert_eq!(blocks[0].block_index, 0);
/// assert_eq!(blocks[0].start_line, 0);
/// assert_eq!(blocks[0].end_line, 1);
/// ```
pub fn extract_code_blocks(metadata: &[Vec<SpanKind>]) -> Vec<CodeBlockPosition> {
    use std::collections::HashMap;

    let mut blocks: HashMap<usize, CodeBlockPosition> = HashMap::new();

    for (line_idx, line_meta) in metadata.iter().enumerate() {
        for span_kind in line_meta {
            if let Some(meta) = span_kind.code_block_meta() {
                blocks
                    .entry(meta.block_index())
                    .or_insert_with(|| CodeBlockPosition {
                        block_index: meta.block_index(),
                        start_line: line_idx,
                        end_line: line_idx,
                        language: meta.language().map(String::from),
                    })
                    .end_line = line_idx;
            }
        }
    }

    let mut result: Vec<_> = blocks.into_values().collect();
    result.sort_by_key(|b| b.block_index);
    result
}

/// Finds the code of a block as its author wrote it.
pub fn code_block_source(metadata: &[Vec<SpanKind>], block_index: usize) -> Option<&str> {
    let mut blocks = metadata
        .iter()
        .flatten()
        .filter_map(SpanKind::code_block_meta);
    let block = blocks.find(|meta| meta.block_index() == block_index)?;
    Some(block.source())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_block_meta_stores_language() {
        let meta = CodeBlockMeta::new(Some("rust"), 0, "");
        assert_eq!(meta.language(), Some("rust"));
        assert_eq!(meta.block_index(), 0);
    }

    #[test]
    fn code_block_meta_handles_no_language() {
        let meta = CodeBlockMeta::new(None::<String>, 1, "");
        assert_eq!(meta.language(), None);
        assert_eq!(meta.block_index(), 1);
    }

    #[test]
    fn span_kind_recognizes_code_blocks() {
        let span = SpanKind::code_block(Some("python"), 0, "");
        assert!(span.is_code_block());
        assert!(!span.is_link());

        let meta = span.code_block_meta().unwrap();
        assert_eq!(meta.language(), Some("python"));
        assert_eq!(meta.block_index(), 0);
    }

    #[test]
    fn text_spans_are_not_code_blocks() {
        let span = SpanKind::Text;
        assert!(!span.is_code_block());
        assert!(span.code_block_meta().is_none());
    }

    #[test]
    fn extract_code_blocks_finds_all_blocks() {
        let metadata = vec![
            vec![SpanKind::Text],                              // Line 0: not a code block
            vec![SpanKind::code_block(Some("rust"), 0, "")],   // Line 1: block 0
            vec![SpanKind::code_block(Some("rust"), 0, "")],   // Line 2: block 0
            vec![SpanKind::Text],                              // Line 3: not a code block
            vec![SpanKind::code_block(Some("python"), 1, "")], // Line 4: block 1
            vec![SpanKind::code_block(None::<String>, 2, "")], // Line 5: block 2
        ];

        let blocks = extract_code_blocks(&metadata);

        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].block_index, 0);
        assert_eq!(blocks[1].block_index, 1);
        assert_eq!(blocks[2].block_index, 2);
    }

    #[test]
    fn extract_code_blocks_computes_line_ranges() {
        let metadata = vec![
            vec![SpanKind::code_block(Some("rust"), 0, "")], // Line 0
            vec![SpanKind::code_block(Some("rust"), 0, "")], // Line 1
            vec![SpanKind::code_block(Some("rust"), 0, "")], // Line 2
        ];

        let blocks = extract_code_blocks(&metadata);

        assert_eq!(blocks.len(), 1);
        let block = &blocks[0];
        assert_eq!(block.start_line, 0);
        assert_eq!(block.end_line, 2);
        assert_eq!(block.language, Some("rust".to_string()));
    }

    #[test]
    fn extract_code_blocks_preserves_language() {
        let metadata = vec![
            vec![SpanKind::code_block(Some("javascript"), 0, "")],
            vec![SpanKind::code_block(None::<String>, 1, "")],
        ];

        let blocks = extract_code_blocks(&metadata);

        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].language, Some("javascript".to_string()));
        assert_eq!(blocks[1].language, None);
    }

    #[test]
    fn extract_code_blocks_handles_empty_metadata() {
        let metadata: Vec<Vec<SpanKind>> = vec![];
        let blocks = extract_code_blocks(&metadata);
        assert_eq!(blocks.len(), 0);
    }

    #[test]
    fn extract_code_blocks_handles_no_code_blocks() {
        let metadata = vec![
            vec![SpanKind::Text],
            vec![SpanKind::link("https://example.com")],
            vec![SpanKind::UserPrefix],
        ];

        let blocks = extract_code_blocks(&metadata);
        assert_eq!(blocks.len(), 0);
    }

    #[test]
    fn code_is_kept_as_written() {
        use crate::core::message::{Message, TranscriptRole};
        use crate::ui::markdown::{render_message_with_config, MessageRenderConfig};
        use crate::ui::theme::Theme;

        let text = "```make\n\nall:\n\tcc a.c  \n\n```\n\n\
                    1. Step\n\n   ```python\n   def f():\n       pass\n   ```\n\n\
                    > ```\n> quoted\n> ```\n";
        let message = Message::new(TranscriptRole::Assistant, text);
        for highlighted in [false, true] {
            let config = MessageRenderConfig::markdown(true, highlighted).with_span_metadata();
            let rendered = render_message_with_config(&message, &Theme::dark_default(), config);
            let metadata = rendered.span_metadata.expect("metadata");
            let sources = (0..4).map(|index| code_block_source(&metadata, index));
            assert_eq!(
                sources.collect::<Vec<_>>(),
                [
                    Some("\nall:\n\tcc a.c  \n"),
                    Some("def f():\n    pass"),
                    Some("quoted"),
                    None
                ]
            );
        }
    }
}
