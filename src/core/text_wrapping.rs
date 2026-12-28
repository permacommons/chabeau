//! Text wrapping utilities for input handling
//!
//! Text is wrapped at word boundaries, with spacing preserved and long words
//! split between graphemes. Ratatui's `Paragraph` can wrap text too, but it does
//! not expose where the breaks fall, and the input needs them to place the
//! cursor, move by visual line, scroll, and highlight the selection.
//!
//! [`WrappedCursorLayout`] is the single description of a wrapped text: the
//! renderer draws its lines as they are, so the cursor and the text always agree.
//! Positions are byte offsets. A grapheme made of several bytes occupies one place
//! on screen, and the positions inside it share the column where it starts.

use ratatui::buffer::CellWidth;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// Spaces drawn in place of a tab character.
const TAB_DISPLAY: &str = "    ";

/// Configuration for text wrapping behavior
#[derive(Debug, Clone)]
pub struct WrapConfig {
    /// Maximum width for text lines; zero disables wrapping
    pub width: usize,
}

impl WrapConfig {
    pub fn new(width: usize) -> Self {
        Self { width }
    }
}

/// Text wrapping engine that handles word boundaries while preserving spacing
pub struct TextWrapper;

/// One line of wrapped text as drawn on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualLine {
    /// The drawn text in the source. Its start and end are cursor positions.
    pub range: Range<usize>,
    /// Display width in terminal cells.
    pub width: usize,
    /// Whether the next line starts at the very position where this one ends, as
    /// happens when a long word is split. That position then has two places on screen.
    pub continues: bool,
}

/// Layout information for wrapped text.
#[derive(Debug, Clone)]
pub struct WrappedCursorLayout {
    position_map: Vec<(usize, usize)>,
    lines: Vec<VisualLine>,
}

impl WrappedCursorLayout {
    /// Total number of visual lines in the wrapped text.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// The visual lines from top to bottom.
    pub fn lines(&self) -> &[VisualLine] {
        &self.lines
    }

    /// Line and column of a position, or of the end of the text if it is past that.
    pub fn coordinates_for_position(&self, position: usize) -> (usize, usize) {
        let clamped = position.min(self.position_map.len().saturating_sub(1));
        self.position_map.get(clamped).copied().unwrap_or((0, 0))
    }

    /// Coordinates for a cursor that may rest at the end of a split line. With
    /// `at_line_end`, a position shared by two lines resolves to the upper one.
    pub fn cursor_coordinates(&self, position: usize, at_line_end: bool) -> (usize, usize) {
        let (line, col) = self.coordinates_for_position(position);
        if at_line_end && line > 0 {
            let previous = &self.lines[line - 1];
            if previous.continues && previous.range.end == position {
                return (line - 1, previous.width);
            }
        }
        (line, col)
    }

    /// Find the position for the desired visual line and column, or the end of
    /// the line when it is shorter. The flag is the `at_line_end` value that keeps
    /// the cursor on the requested line.
    pub fn find_position_on_line(&self, line: usize, col: usize) -> Option<(usize, bool)> {
        let line = self.lines.get(line)?;
        if col >= line.width {
            return Some((line.range.end, line.continues));
        }
        line.range
            .clone()
            .find(|&position| self.position_map[position].1 >= col)
            .map(|position| (position, false))
            .or(Some((line.range.end, line.continues)))
    }
}

impl TextWrapper {
    /// Wrap text at word boundaries while preserving all original spacing.
    pub fn wrap_text(text: &str, config: &WrapConfig) -> String {
        let layout = Self::cursor_layout(text, config);
        let mut wrapped = String::with_capacity(text.len() + layout.line_count());
        for (i, line) in layout.lines.iter().enumerate() {
            if i > 0 {
                wrapped.push('\n');
            }
            wrapped.push_str(&display_text(&text[line.range.clone()]));
        }
        wrapped
    }

    /// The lines of a wrapped text. If there are more than `limit`, the last one says so.
    pub fn wrap_lines(text: &str, width: usize, limit: usize) -> Vec<String> {
        if text.is_empty() {
            return Vec::new();
        }
        let wrapped = Self::wrap_text(text, &WrapConfig::new(width));
        let mut lines: Vec<_> = wrapped.split('\n').map(str::to_owned).collect();
        if lines.len() > limit {
            lines.truncate(limit);
            if let Some(last) = lines.last_mut() {
                // The line can be full.
                if let Some((start, _)) = last.trim_end().rsplit_once(' ') {
                    *last = start.to_owned();
                }
                last.push_str(" …");
            }
        }
        lines
    }

    /// Count the number of lines that text would wrap to
    pub fn count_wrapped_lines(text: &str, config: &WrapConfig) -> usize {
        Self::cursor_layout(text, config).line_count()
    }

    /// Compute the cursor layout for wrapped text, including the position map and total lines.
    pub fn cursor_layout(text: &str, config: &WrapConfig) -> WrappedCursorLayout {
        let mut builder = LayoutBuilder::new(config.width, text.len());
        let segments = segment_text(text);

        for (i, segment) in segments.iter().enumerate() {
            match segment {
                Segment::Word { units, width } => builder.handle_word(units, *width),
                Segment::Spaces(units) => {
                    let next_word_width = match segments.get(i + 1) {
                        Some(Segment::Word { width, .. }) => Some(*width),
                        _ => None,
                    };
                    builder.handle_spaces(units, next_word_width);
                }
                Segment::Newline(at) => builder.handle_newline(*at),
            }
        }

        builder.finish()
    }

    /// Calculate cursor position within wrapped text
    pub fn calculate_cursor_position_in_wrapped_text(
        text: &str,
        cursor_position: usize,
        config: &WrapConfig,
    ) -> (usize, usize) {
        Self::cursor_layout(text, config).coordinates_for_position(cursor_position)
    }
}

/// Text as drawn on screen, with tabs expanded to match their layout width.
pub fn display_text(text: &str) -> String {
    text.replace('\t', TAB_DISPLAY)
}

/// Columns a grapheme takes when Ratatui draws it. Control characters are not drawn.
fn grapheme_width(grapheme: &str) -> usize {
    if grapheme == "\t" {
        TAB_DISPLAY.len()
    } else if grapheme.contains(char::is_control) {
        0
    } else {
        usize::from(grapheme.cell_width())
    }
}

/// One grapheme with its place in the source text.
#[derive(Debug, Clone, Copy)]
struct Unit {
    start: usize,
    end: usize,
    width: usize,
    plain_space: bool,
}

#[derive(Debug)]
enum Segment {
    Word { units: Vec<Unit>, width: usize },
    Spaces(Vec<Unit>),
    Newline(usize),
}

fn segment_text(text: &str) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut at = 0;

    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            segments.push(Segment::Newline(at));
            at += 1;
        }

        for grapheme in line.graphemes(true) {
            let end = at + grapheme.len();
            let unit = Unit {
                start: at,
                end,
                width: grapheme_width(grapheme),
                plain_space: grapheme == " ",
            };
            at = end;

            if grapheme.chars().all(char::is_whitespace) {
                match segments.last_mut() {
                    Some(Segment::Spaces(units)) => units.push(unit),
                    _ => segments.push(Segment::Spaces(vec![unit])),
                }
            } else {
                match segments.last_mut() {
                    Some(Segment::Word { units, width }) => {
                        *width += unit.width;
                        units.push(unit);
                    }
                    _ => segments.push(Segment::Word {
                        width: unit.width,
                        units: vec![unit],
                    }),
                }
            }
        }
    }

    segments
}

#[derive(Debug)]
struct LayoutBuilder {
    width: usize,
    position_map: Vec<(usize, usize)>,
    lines: Vec<VisualLine>,
    line_start: usize,
    current_col: usize,
}

impl LayoutBuilder {
    fn new(width: usize, text_len: usize) -> Self {
        Self {
            width,
            position_map: vec![(0, 0); text_len + 1],
            lines: Vec::new(),
            line_start: 0,
            current_col: 0,
        }
    }

    /// Whether adding `width` columns would pass the wrap width.
    fn overflows(&self, width: usize) -> bool {
        self.width > 0 && width > 0 && self.current_col.saturating_add(width) > self.width
    }

    fn handle_word(&mut self, units: &[Unit], width: usize) {
        let split = self.width > 0 && width > self.width;
        if !split && self.current_col > 0 && self.overflows(width) {
            self.break_line(units[0].start, units[0].start);
        }
        for unit in units {
            if split && self.current_col > 0 && self.overflows(unit.width) {
                self.break_line(unit.start, unit.start);
            }
            self.push(unit);
        }
    }

    fn handle_spaces(&mut self, units: &[Unit], next_word_width: Option<usize>) {
        if let ([space], Some(next_width)) = (units, next_word_width) {
            // A single space before a word that moves to the next line is not drawn.
            if space.plain_space
                && next_width > 0
                && self.current_col > 0
                && self.overflows(space.width.saturating_add(next_width))
            {
                self.break_line(space.start, space.end);
                return;
            }
        }

        for unit in units {
            if self.overflows(unit.width) {
                self.break_line(unit.start, unit.start);
            }
            self.push(unit);
        }
    }

    fn handle_newline(&mut self, at: usize) {
        self.break_line(at, at + 1);
    }

    fn push(&mut self, unit: &Unit) {
        let line = self.lines.len();
        self.position_map[unit.start + 1..unit.end].fill((line, self.current_col));
        self.current_col = self.current_col.saturating_add(unit.width);
        self.position_map[unit.end] = (line, self.current_col);
    }

    /// Ends the current line at `end` and starts the next one at `next`.
    fn break_line(&mut self, end: usize, next: usize) {
        self.push_line(end, end == next);
        self.line_start = next;
        self.current_col = 0;
        self.position_map[next] = (self.lines.len(), 0);
    }

    fn push_line(&mut self, end: usize, continues: bool) {
        self.lines.push(VisualLine {
            range: self.line_start..end,
            width: self.current_col,
            continues,
        });
    }

    fn finish(mut self) -> WrappedCursorLayout {
        self.push_line(self.position_map.len() - 1, false);
        WrappedCursorLayout {
            position_map: self.position_map,
            lines: self.lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn test_basic_wrapping() {
        let config = WrapConfig::new(10);
        let text = "hello world this is a test";
        let wrapped = TextWrapper::wrap_text(text, &config);

        // Should wrap at word boundaries
        assert!(wrapped.contains('\n'));
        assert!(!wrapped.contains("hello world this")); // Should wrap before "this"
    }

    #[test]
    fn test_preserve_multiple_spaces() {
        let config = WrapConfig::new(20);
        let text = "hello    world";
        let wrapped = TextWrapper::wrap_text(text, &config);

        // Should preserve multiple spaces
        assert_eq!(wrapped, "hello    world");
    }

    #[test]
    fn single_space_elided_when_wrap_occurs() {
        let config = WrapConfig::new(5);
        let text = "hello world";
        let wrapped = TextWrapper::wrap_text(text, &config);

        assert_eq!(wrapped, "hello\nworld");
    }

    #[test]
    fn elided_space_maps_cursor_to_next_line_start() {
        let config = WrapConfig::new(5);
        let text = "hello world";
        let space_index = text.chars().position(|c| c == ' ').unwrap();
        let layout = TextWrapper::cursor_layout(text, &config);

        assert_eq!(layout.coordinates_for_position(space_index), (0, 5));
        assert_eq!(layout.coordinates_for_position(space_index + 1), (1, 0));
    }

    #[test]
    fn multiple_spaces_preserved_across_wrap() {
        let config = WrapConfig::new(4);
        let text = "foo  bar";
        let wrapped = TextWrapper::wrap_text(text, &config);

        let original_spaces = text.chars().filter(|&c| c == ' ').count();
        let wrapped_spaces = wrapped.chars().filter(|&c| c == ' ').count();

        assert_eq!(wrapped_spaces, original_spaces);
        assert!(wrapped.contains("\n "));
    }

    #[test]
    fn test_long_word_breaking() {
        let config = WrapConfig::new(5);
        let text = "superlongword";
        let wrapped = TextWrapper::wrap_text(text, &config);

        // Should break long words
        assert!(wrapped.contains('\n'));
        let lines: Vec<&str> = wrapped.split('\n').collect();
        assert!(lines.iter().all(|line| UnicodeWidthStr::width(*line) <= 5));
    }

    #[test]
    fn test_wrap_with_double_width_emoji() {
        let config = WrapConfig::new(4);
        let text = "😀😀😀";
        let wrapped = TextWrapper::wrap_text(text, &config);

        let lines: Vec<&str> = wrapped.split('\n').collect();
        assert_eq!(lines, vec!["😀😀", "😀"]);
        assert_eq!(UnicodeWidthStr::width(lines[0]), 4);
        assert_eq!(UnicodeWidthStr::width(lines[1]), 2);
    }

    #[test]
    fn test_cursor_mapping_with_double_width_emoji() {
        let config = WrapConfig::new(4);
        let text = "😀😀😀";

        let expectations = [
            (0, (0usize, 0usize)),
            (4, (0, 2)),
            (8, (1, 0)),
            (12, (1, 2)),
        ];

        for (cursor, expected) in expectations {
            let (line, col) =
                TextWrapper::calculate_cursor_position_in_wrapped_text(text, cursor, &config);
            assert_eq!((line, col), expected);
        }
    }

    #[test]
    fn test_cursor_position_calculation() {
        let config = WrapConfig::new(5);
        let text = "hello world";
        let space_index = text.chars().position(|c| c == ' ').unwrap();
        let before_space =
            TextWrapper::calculate_cursor_position_in_wrapped_text(text, space_index, &config);
        assert_eq!(before_space, (0, 5));

        let after_space =
            TextWrapper::calculate_cursor_position_in_wrapped_text(text, space_index + 1, &config);

        // After consuming the separator the cursor lands at the start of the next visual line.
        assert_eq!(after_space, (1, 0));
    }

    #[test]
    fn test_cursor_position_with_multiple_spaces_and_newlines() {
        // Ensure spaces are preserved and cursor maps correctly across wraps and newlines
        let config = WrapConfig::new(6);
        let text = "ab   cd ef\nxyz";
        // Position after 'ab   ' (5 chars). Ensure mapping is within width and non-negative.
        let (l1, c1) = TextWrapper::calculate_cursor_position_in_wrapped_text(text, 5, &config);
        assert!(c1 <= 6, "col should be within width, got {}", c1);
        assert!(l1 <= 2, "line should be within expected range, got {}", l1);

        // Position 8 (crossing the first wrap boundary possibly before 'ef')
        let (l2, c2) = TextWrapper::calculate_cursor_position_in_wrapped_text(text, 8, &config);
        // Just assert mapping is within reasonable bounds (not panicking) and col < width
        assert!(c2 <= 6, "col should be within width, got {}", c2);
        assert!(l2 <= 2, "line should be within expected range, got {}", l2);

        // After newline into 'xyz'
        let pos_xyz = text.find('x').unwrap();
        let (l3, c3) =
            TextWrapper::calculate_cursor_position_in_wrapped_text(text, pos_xyz, &config);
        assert!(
            l3 >= 1,
            "cursor should move to next visual line after newline"
        );
        assert_eq!(c3, 0);
    }

    #[test]
    fn test_cursor_position_map_soft_wrap_column_zero() {
        let config = WrapConfig::new(4);
        let text = "abcdefgh";
        let layout = TextWrapper::cursor_layout(text, &config);

        assert_eq!(layout.coordinates_for_position(0), (0, 0));
        assert_eq!(
            layout.coordinates_for_position(4),
            (1, 0),
            "start of wrapped line should be column zero"
        );
        assert_eq!(
            layout.coordinates_for_position(8),
            (1, 4),
            "cursor after final char stays on last line"
        );
    }

    #[test]
    fn cursor_layout_tracks_consecutive_blank_lines() {
        let config = WrapConfig::new(20);
        let text = "first line\n\nsecond line";
        let layout = TextWrapper::cursor_layout(text, &config);

        assert_eq!(layout.line_count(), 3);

        let first_newline = text.find('\n').unwrap();
        let blank_line_start = first_newline + 1;
        assert_eq!(layout.coordinates_for_position(blank_line_start), (1, 0));

        assert_eq!(layout.lines()[1].range, blank_line_start..blank_line_start);

        // After the second newline we move to the third line at column zero.
        assert_eq!(
            layout.coordinates_for_position(blank_line_start + 1),
            (2, 0)
        );
    }

    #[test]
    fn position_map_lines_are_monotonic() {
        let config = WrapConfig::new(8);
        let text = "alpha beta\n\n\nlonger paragraph that wraps across multiple words";
        let layout = TextWrapper::cursor_layout(text, &config);

        let mut last_line = 0usize;
        for idx in 0..=text.chars().count() {
            let (line, _) = layout.coordinates_for_position(idx);
            assert!(
                line >= last_line,
                "visual lines should not decrease ({} -> {})",
                last_line,
                line
            );
            last_line = line;
        }
        assert!(layout.line_count() >= 4);
    }

    #[test]
    fn cursor_layout_reports_line_count_and_line_search() {
        let config = WrapConfig::new(10);
        let text = "hi\nthere";
        let layout = TextWrapper::cursor_layout(text, &config);

        assert_eq!(layout.line_count(), 2);
        assert_eq!(layout.find_position_on_line(0, 2), Some((2, false)));

        let newline_index = text.chars().position(|c| c == '\n').unwrap();
        assert_eq!(
            layout.find_position_on_line(1, 0),
            Some((newline_index + 1, false))
        );

        let end_index = text.chars().count();
        assert_eq!(
            layout.find_position_on_line(1, 10),
            Some((end_index, false))
        );
        assert_eq!(layout.coordinates_for_position(end_index), (1, 5));
    }

    #[test]
    fn test_extra_padding() {
        // Test to verify that wrapping doesn't add extra whitespace
        let config = WrapConfig::new(18);
        let text = "word1 word2 word3 word4";
        let wrapped = TextWrapper::wrap_text(text, &config);

        // Count spaces in original vs wrapped
        let original_spaces = text.chars().filter(|&c| c == ' ').count();
        let wrapped_spaces = wrapped.chars().filter(|&c| c == ' ').count();

        // The wrapped text should not introduce additional spaces compared to the source
        assert!(
            wrapped_spaces <= original_spaces,
            "Wrapped text has extra spaces!"
        );
    }

    #[test]
    fn graphemes_are_measured_and_split_whole() {
        let family = "👨\u{200d}👩\u{200d}👧";
        for (text, width) in [
            (family, 2),
            ("❤\u{fe0f}", 2),
            ("👍🏽", 2),
            ("e\u{301}", 1),
            ("🇩🇪", 2),
        ] {
            let layout = TextWrapper::cursor_layout(text, &WrapConfig::new(20));
            let end = text.len();
            assert_eq!(layout.coordinates_for_position(end), (0, width), "{text}");
            for inside in 1..end {
                assert_eq!(layout.coordinates_for_position(inside), (0, 0), "{text}");
            }
        }

        let wrapped = TextWrapper::wrap_text(&family.repeat(3), &WrapConfig::new(4));
        assert_eq!(wrapped, format!("{family}{family}\n{family}"));
    }

    #[test]
    fn split_line_end_keeps_the_cursor_on_the_upper_line() {
        let layout = TextWrapper::cursor_layout("abcdefgh", &WrapConfig::new(4));

        assert_eq!(layout.find_position_on_line(0, 9), Some((4, true)));
        assert_eq!(layout.cursor_coordinates(4, true), (0, 4));
        assert_eq!(layout.cursor_coordinates(4, false), (1, 0));
        assert_eq!(layout.cursor_coordinates(3, true), (0, 3));
    }

    #[test]
    fn tabs_take_the_width_they_are_drawn_with() {
        let config = WrapConfig::new(20);
        assert_eq!(TextWrapper::wrap_text("\tx", &config), "    x");
        assert_eq!(
            TextWrapper::cursor_layout("\tx", &config).coordinates_for_position(1),
            (0, 4)
        );
    }

    #[test]
    fn carriage_returns_do_not_hide_line_breaks() {
        let layout = TextWrapper::cursor_layout("a\r\nb", &WrapConfig::new(20));
        assert_eq!(layout.line_count(), 2);
        assert_eq!(layout.coordinates_for_position(4), (1, 1));
    }
}
