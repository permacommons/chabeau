//! The highlight of selected messages and code blocks.

use crate::ui::theme::Theme;
use crate::utils::color::{detect_color_depth, ColorDepth};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Uses the color of the theme, or swaps the colors of the text on terminals with
/// 16 colors.
pub struct SelectionHighlight {
    style: Style,
    /// The color of text without one of its own, if colors are swapped.
    swapped: Option<Color>,
}

impl SelectionHighlight {
    pub fn new(theme: &Theme) -> Self {
        Self::for_depth(theme, detect_color_depth())
    }

    fn for_depth(theme: &Theme, depth: ColorDepth) -> Self {
        if depth != ColorDepth::X16 {
            return Self {
                style: theme.selection_highlight_style,
                swapped: None,
            };
        }
        let color = theme.assistant_text_style.fg.or(theme.user_text_style.fg);
        Self {
            style: Style::default().add_modifier(Modifier::REVERSED),
            swapped: Some(color.unwrap_or(Color::White)),
        }
    }

    /// Highlights spans of the same line.
    pub fn mark<'a, 's: 'a>(&self, spans: impl IntoIterator<Item = &'a mut Span<'s>>) {
        let mut color = self.swapped;
        for span in spans {
            if let Some(last) = color {
                let own = span.style.fg.unwrap_or(last);
                span.style = Style::default().fg(own);
                color = Some(own);
            }
            span.style = span.style.patch(self.style);
        }
    }

    /// Extends the highlight to the full width.
    pub fn fill(&self, line: &mut Line<'_>, width: usize) {
        let missing = width.saturating_sub(line.width());
        if missing > 0 {
            line.spans
                .push(Span::styled(" ".repeat(missing), self.style));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Stylize;

    #[test]
    fn colors_are_swapped_on_terminals_with_16_colors() {
        let theme = Theme::dark_default();
        let line = || Line::from(vec![Span::raw("a").red().on_blue(), Span::raw("b")]);
        let mut themed = line();
        let highlight = SelectionHighlight::for_depth(&theme, ColorDepth::Truecolor);
        highlight.mark(&mut themed.spans);
        assert_eq!(themed.spans[1].style, theme.selection_highlight_style);

        let mut swapped = line();
        let highlight = SelectionHighlight::for_depth(&theme, ColorDepth::X16);
        highlight.mark(&mut swapped.spans);
        highlight.fill(&mut swapped, 5);
        let red = Style::default().red().reversed();
        assert_eq!(swapped.spans[0].style, red);
        assert_eq!(swapped.spans[1].style, red);
        assert_eq!(swapped.spans[2], Span::raw("   ").reversed());

        highlight.fill(&mut swapped, 3);
        assert_eq!(swapped.width(), 5);
    }
}
