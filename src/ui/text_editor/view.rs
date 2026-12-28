//! How the text looks: its wrapped lines, the place of the cursor, and scrolling.

use super::TextEditor;
use crate::core::text_wrapping::{
    display_text, TextWrapper, VisualLine, WrapConfig, WrappedCursorLayout,
};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::ops::Range;
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub struct EditorStyles {
    pub text: Style,
    /// Added to the style of selected text.
    pub selection: Style,
    /// Added to the style of placeholders.
    pub placeholder: Style,
}

impl TextEditor {
    /// The text as wrapped at a width, computed once per text and width. A width of zero
    /// turns wrapping off.
    pub fn layout(&self, width: usize) -> Arc<WrappedCursorLayout> {
        let mut cache = self.layout.borrow_mut();
        if let Some((_, layout)) = cache.as_ref().filter(|(cached, _)| *cached == width) {
            return Arc::clone(layout);
        }
        let layout = TextWrapper::cursor_layout(&self.text, &WrapConfig::new(width));
        let layout = Arc::new(layout);
        *cache = Some((width, Arc::clone(&layout)));
        layout
    }

    /// Line and column of the cursor on screen.
    pub fn cursor_place(&self, width: usize) -> (usize, usize) {
        self.layout(width)
            .cursor_coordinates(self.cursor, self.at_line_end)
    }

    /// The first line to show, so that the cursor is among the `height` lines from there.
    /// Changes the current one as little as possible.
    pub fn scroll_to_cursor(&self, first_line: usize, width: usize, height: usize) -> usize {
        let height = height.max(1);
        let (cursor_line, _) = self.cursor_place(width);
        first_line
            .clamp((cursor_line + 1).saturating_sub(height), cursor_line)
            .min(self.layout(width).line_count().saturating_sub(height))
    }

    /// Some of the wrapped lines, ready to draw.
    pub fn lines(
        &self,
        width: usize,
        rows: Range<usize>,
        styles: &EditorStyles,
    ) -> Vec<Line<'static>> {
        let selection = self.selection();
        let placeholders = self.placeholder_ranges();
        self.layout(width)
            .lines()
            .iter()
            .skip(rows.start)
            .take(rows.len())
            .map(|line| self.line(line, selection.as_ref(), &placeholders, styles))
            .collect()
    }

    fn line(
        &self,
        line: &VisualLine,
        selection: Option<&Range<usize>>,
        placeholders: &[Range<usize>],
        styles: &EditorStyles,
    ) -> Line<'static> {
        let Range { start, end } = line.range;
        let mut edges: Vec<usize> = placeholders
            .iter()
            .chain(selection)
            .flat_map(|range| [range.start, range.end])
            .filter(|edge| (start..end).contains(edge))
            .chain([end])
            .collect();
        edges.sort_unstable();

        let mut spans = Vec::new();
        let mut position = start;
        for edge in edges {
            if edge == position {
                continue;
            }
            let mut style = styles.text;
            if placeholders.iter().any(|range| range.contains(&position)) {
                style = style.patch(styles.placeholder);
            }
            if selection.is_some_and(|range| range.contains(&position)) {
                style = style.patch(styles.selection);
            }
            spans.push(Span::styled(
                display_text(&self.text[position..edge]),
                style,
            ));
            position = edge;
        }
        // Show that a selection includes the line break, so blank lines are visible too.
        if !line.continues && selection.is_some_and(|range| range.start <= end && range.end > end) {
            spans.push(Span::styled(" ", styles.text.patch(styles.selection)));
        }
        Line::from(spans)
    }
}
