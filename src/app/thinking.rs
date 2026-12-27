//! The panel that shows what the model thinks during the current turn.

use super::ui_state::{ActivityKind, UiFocus, UiState};
use crate::core::text_wrapping::{display_text, TextWrapper, WrapConfig};
use ratatui::layout::Size;

/// Terminals of this width have room for the panel next to the chat.
const MIN_WIDTH_FOR_SIDE: u16 = 110;
/// Below this height, a narrow terminal has no room for the panel.
const MIN_HEIGHT_FOR_BELOW: u16 = 20;
/// Separates thinking before and after a tool call or part of the reply.
const DIVIDER: &str = "\n\n· · ·\n\n";

/// Where the panel is, and how much it takes from the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelPlacement {
    /// To the right of the chat. The input below keeps the full width.
    Side { width: u16 },
    /// Between the chat and the input.
    Below { height: u16 },
}

impl PanelPlacement {
    /// The width left for the chat, and the height left for the chat and the input.
    pub fn chat_size(placement: Option<Self>, terminal: Size) -> Size {
        let Size { width, height } = terminal;
        match placement {
            None => terminal,
            Some(Self::Side { width: panel }) => Size::new(width - panel, height),
            Some(Self::Below { height: panel }) => Size::new(width, height - panel),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ThinkingPanel {
    pub enabled: bool,
    text: String,
    /// The next text is preceded by a divider.
    new_section: bool,
    /// The first line shown. `None` follows the end of the text.
    scroll: Option<usize>,
    /// Lines shown at once, as of the last frame.
    page: usize,
    wrap_width: usize,
    lines: Vec<String>,
    /// How much of the text is in complete paragraphs, which don't need to be
    /// wrapped again, and how many lines those take.
    wrapped_bytes: usize,
    wrapped_lines: usize,
}

impl ThinkingPanel {
    pub fn text(&self) -> &str {
        self.text.trim_end()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        *self = Self {
            enabled: self.enabled,
            page: self.page,
            ..Self::default()
        };
    }

    pub fn start_section(&mut self) {
        self.new_section = true;
    }

    pub fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if std::mem::take(&mut self.new_section) && !self.is_empty() {
            self.text.truncate(self.text.trim_end().len());
            self.text.push_str(DIVIDER);
            self.wrap_again();
        }
        self.text.push_str(text);
    }

    fn wrap_again(&mut self) {
        self.lines.clear();
        self.wrapped_bytes = 0;
        self.wrapped_lines = 0;
    }

    fn wrap(&mut self, width: usize) {
        if width != self.wrap_width {
            self.wrap_width = width;
            self.wrap_again();
        }
        self.lines.truncate(self.wrapped_lines);
        let rest = &self.text[self.wrapped_bytes..];
        let (paragraphs, unfinished) = match rest.rsplit_once('\n') {
            Some((paragraphs, unfinished)) => (Some(paragraphs), unfinished),
            None => (None, rest),
        };
        let config = WrapConfig::new(width);
        let mut add = |text: &str| {
            let layout = TextWrapper::cursor_layout(text, &config);
            let lines = layout.lines().iter();
            self.lines
                .extend(lines.map(|line| display_text(&text[line.bytes.clone()])));
        };
        if let Some(paragraphs) = paragraphs {
            add(paragraphs);
        }
        if !unfinished.is_empty() {
            add(unfinished);
        }
        if let Some(paragraphs) = paragraphs {
            self.wrapped_bytes += paragraphs.len() + 1;
            // The unfinished paragraph stays in `lines` until the next change.
            self.wrapped_lines = self.lines.len()
                - if unfinished.is_empty() {
                    0
                } else {
                    TextWrapper::count_wrapped_lines(unfinished, &config)
                };
        }
    }

    /// The lines to draw in an area of this size.
    pub fn visible_lines(&mut self, width: u16, height: u16) -> &[String] {
        self.wrap(usize::from(width.max(1)));
        self.page = usize::from(height);
        let last = self.last_start();
        let start = self.scroll.unwrap_or(last).min(last);
        let end = (start + self.page).min(self.line_count());
        &self.lines[start..end]
    }

    /// Leaves out blank lines at the end.
    fn line_count(&self) -> usize {
        let last = self.lines.iter().rposition(|line| !line.trim().is_empty());
        last.map_or(0, |last| last + 1)
    }

    fn last_start(&self) -> usize {
        self.line_count().saturating_sub(self.page)
    }

    /// Scrolls by lines. The panel follows new text again from the end.
    pub fn scroll_by(&mut self, lines: isize) {
        let last = self.last_start();
        let start = self
            .scroll
            .unwrap_or(last)
            .min(last)
            .saturating_add_signed(lines);
        self.scroll = (start < last).then_some(start);
    }

    pub fn scroll_by_page(&mut self, pages: isize) {
        self.scroll_by(pages * self.page.saturating_sub(1).max(1) as isize);
    }

    pub fn scroll_to_start(&mut self) {
        self.scroll = (self.last_start() > 0).then_some(0);
    }

    pub fn scroll_to_end(&mut self) {
        self.scroll = None;
    }

    pub fn is_scrolled_up(&self) -> bool {
        self.scroll.is_some()
    }
}

impl UiState {
    /// Where the panel is in a terminal of this size, if it is shown.
    pub fn thinking_placement(&self, terminal: Size) -> Option<PanelPlacement> {
        if !self.thinking.enabled {
            return None;
        }
        if terminal.width >= MIN_WIDTH_FOR_SIDE {
            let width = (terminal.width / 3).min(80);
            return Some(PanelPlacement::Side { width });
        }
        let wanted =
            self.activity_kind() == Some(ActivityKind::Thinking) || self.focus == UiFocus::Thinking;
        let fits = terminal.height >= MIN_HEIGHT_FOR_BELOW;
        (wanted && fits && !self.thinking.is_empty()).then(|| PanelPlacement::Below {
            height: (terminal.height / 3).min(14),
        })
    }

    /// The width of the input, given that of the chat.
    pub(super) fn input_width(&self, chat_width: u16) -> u16 {
        let panel = self
            .terminal_size
            .width
            .saturating_sub(self.last_term_size.width);
        chat_width + panel
    }

    pub(super) fn can_focus_thinking(&self) -> bool {
        let terminal = self.terminal_size;
        self.thinking.enabled
            && !self.thinking.is_empty()
            && (terminal.width >= MIN_WIDTH_FOR_SIDE || terminal.height >= MIN_HEIGHT_FOR_BELOW)
    }

    /// Adapts the space for the chat to the terminal and the panel. Returns whether
    /// it has changed.
    pub fn update_chat_size(&mut self) -> bool {
        if self.focus == UiFocus::Thinking && !self.can_focus_thinking() {
            self.focus_transcript();
        }
        let placement = self.thinking_placement(self.terminal_size);
        let size = PanelPlacement::chat_size(placement, self.terminal_size);
        std::mem::replace(&mut self.last_term_size, size) != size
    }

    pub fn set_terminal_size(&mut self, size: Size) {
        self.terminal_size = size;
        self.update_chat_size();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::create_test_app;

    fn panel(text: &str) -> ThinkingPanel {
        let mut panel = ThinkingPanel::default();
        panel.push(text);
        panel
    }

    #[test]
    fn text_in_pieces_wraps_like_the_whole_text() {
        let text = "One two three four five.\n\nA longer paragraph with some words.\nEnd\n\n\n**Next** 你好 word";
        for width in [1, 7, 12, 80] {
            let whole = panel(text).visible_lines(width, 100).to_vec();
            let mut pieces = ThinkingPanel::default();
            for char in text.chars() {
                pieces.push(&char.to_string());
                pieces.visible_lines(width, 100);
            }
            assert_eq!(pieces.visible_lines(width, 100), whole, "{width}");
        }
    }

    #[test]
    fn complete_paragraphs_are_wrapped_once() {
        let mut panel = panel(&"Some words.\n".repeat(1000));
        panel.visible_lines(40, 10);
        assert_eq!(panel.wrapped_bytes, panel.text.len());
        panel.push("More");
        panel.visible_lines(40, 10);
        assert_eq!(panel.text.len() - panel.wrapped_bytes, 4);
        assert_eq!(panel.lines.len(), 1001);
    }

    #[test]
    fn sections_are_divided_once_they_have_text() {
        let mut panel = ThinkingPanel::default();
        panel.start_section();
        panel.push("One\n");
        panel.start_section();
        panel.start_section();
        panel.push("");
        assert_eq!(panel.visible_lines(20, 10), ["One"]);
        panel.push("Two");
        assert_eq!(panel.visible_lines(20, 10), ["One", "", "· · ·", "", "Two"]);
    }

    #[test]
    fn panel_follows_the_text_unless_scrolled_up() {
        let mut panel = panel("1\n2\n3\n4\n5");
        assert_eq!(panel.visible_lines(9, 2), ["4", "5"]);
        panel.scroll_by(-1);
        panel.push("\n6");
        assert_eq!(panel.visible_lines(9, 2), ["3", "4"]);
        panel.scroll_by(5);
        assert_eq!(panel.visible_lines(9, 2), ["5", "6"]);
        panel.push("\n7");
        assert_eq!(panel.visible_lines(9, 2), ["6", "7"]);
        panel.push("\n\n");
        assert_eq!(panel.visible_lines(9, 2), ["6", "7"]);
        panel.scroll_to_start();
        assert_eq!(panel.visible_lines(9, 2), ["1", "2"]);
        // Everything fits, so there is nothing to scroll.
        panel.visible_lines(9, 20);
        panel.scroll_by(-3);
        assert!(!panel.is_scrolled_up());
    }

    #[test]
    fn wide_terminals_show_the_panel_next_to_the_chat() {
        let mut app = create_test_app();
        app.ui.set_terminal_size(Size::new(120, 40));
        assert_eq!(app.ui.last_term_size, Size::new(120, 40));
        app.ui.thinking.enabled = true;
        assert!(app.ui.update_chat_size());
        assert_eq!(app.ui.last_term_size, Size::new(80, 40));

        // The input has the full width, so this fits into one line.
        app.ui.set_input_text("x".repeat(100));
        assert_eq!(app.input_area_height(80), 1);
        let one_line = app.transcript_height(80, 40);
        app.ui.set_input_text("x".repeat(130));
        assert_eq!(app.transcript_height(80, 40), one_line - 1);
        assert!(!app.ui.update_chat_size());
    }

    #[test]
    fn narrow_terminals_show_the_panel_while_it_is_needed() {
        let mut app = create_test_app();
        app.ui.thinking.enabled = true;
        app.ui.set_terminal_size(Size::new(80, 30));
        app.ui.begin_streaming();
        app.ui.set_thinking(true);
        assert!(!app.ui.update_chat_size());
        app.ui.thinking.push("Hm");
        assert!(app.ui.update_chat_size());
        assert_eq!(app.ui.last_term_size, Size::new(80, 20));

        // The reply starts, but someone is still reading.
        app.ui.toggle_focus();
        app.ui.set_thinking(false);
        assert!(!app.ui.update_chat_size());
        app.ui.toggle_focus();
        assert!(app.ui.is_input_focused());
        assert!(app.ui.update_chat_size());

        app.ui.set_terminal_size(Size::new(80, 15));
        app.ui.set_thinking(true);
        assert!(!app.ui.update_chat_size());
    }

    #[test]
    fn tab_reaches_the_panel_only_if_it_has_text() {
        let mut app = create_test_app();
        app.ui.thinking.enabled = true;
        app.ui.set_terminal_size(Size::new(120, 40));
        app.ui.focus_transcript();
        app.ui.toggle_focus();
        assert!(app.ui.is_input_focused());

        app.ui.thinking.push("Hm");
        app.ui.toggle_focus();
        app.ui.toggle_focus();
        assert_eq!(app.ui.focus, UiFocus::Thinking);
        for expected in [UiFocus::Transcript, UiFocus::Input, UiFocus::Thinking] {
            app.ui.focus_previous();
            assert_eq!(app.ui.focus, expected);
        }
        app.ui.thinking.clear();
        app.ui.update_chat_size();
        assert!(app.ui.is_transcript_focused());
    }
}
