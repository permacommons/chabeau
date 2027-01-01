//! The bottom edge of a frame: the keys that can be used now, and messages.
//!
//! Every frame shows its name at the top. Only the one that takes the keys has a
//! [`KeyBar`], so keys are always described in the frame that they apply to.

use crate::ui::theme::Theme;
use crate::utils::text::truncate_to_width;
use ratatui::{
    layout::Alignment,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Block,
};
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;

/// More keys than these would be harder to take in than to look up.
const MAX_OPTIONAL_KEYS: usize = 3;
const GAP: usize = 2;
/// A message isn't worth showing in less space than this.
const MIN_MESSAGE_WIDTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    key: Cow<'static, str>,
    label: Cow<'static, str>,
    is_main: bool,
}

impl Key {
    /// A key that is left out if there isn't enough space. The last ones go first.
    pub fn new(key: impl Into<Cow<'static, str>>, label: impl Into<Cow<'static, str>>) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            is_main: false,
        }
    }

    /// A key that is shown whenever possible, such as the one that closes the frame.
    pub fn main(key: impl Into<Cow<'static, str>>, label: impl Into<Cow<'static, str>>) -> Self {
        Self {
            is_main: true,
            ..Self::new(key, label)
        }
    }

    fn width(&self) -> usize {
        self.key.width() + 1 + self.label.width()
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.key, self.label)
    }
}

/// Draws the visible part of a hint with its normal and accent styles.
pub type HintRenderer = fn(String, Style, Style) -> Line<'static>;

#[derive(Debug, Clone)]
pub struct Message {
    pub render: HintRenderer,
    pub text: String,
    pub style: Style,
}

#[derive(Debug, Clone, Default)]
pub struct KeyBar {
    pub keys: Vec<Key>,
    pub message: Option<Message>,
    /// Whether the keys are what matters now, as for a question. As many as possible are
    /// shown then, and the message only gets the space that they leave.
    pub keys_first: bool,
}

impl KeyBar {
    pub fn new(keys: impl IntoIterator<Item = Key>) -> Self {
        Self {
            keys: keys.into_iter().collect(),
            ..Self::default()
        }
    }

    pub fn message(mut self, message: Option<Message>) -> Self {
        self.message = message;
        self
    }

    /// Puts the message on the left and the keys on the right of the bottom edge.
    /// `width` is that of the whole frame.
    pub fn add_to<'a>(&self, mut block: Block<'a>, width: u16, theme: &Theme) -> Block<'a> {
        let room = usize::from(width.saturating_sub(2));
        let (message, keys) = self.lines(room, theme);
        if let Some(message) = message {
            block = block.title_bottom(message);
        }
        if let Some(keys) = keys {
            block = block.title_bottom(keys.alignment(Alignment::Right));
        }
        block
    }

    fn lines(&self, room: usize, theme: &Theme) -> (Option<Line<'static>>, Option<Line<'static>>) {
        let message = |room: usize| {
            let message = self.message.as_ref()?;
            let room = room.checked_sub(2).filter(|r| *r >= MIN_MESSAGE_WIDTH)?;
            let text = truncate_to_width(&message.text, room);
            Some((message.render)(
                format!(" {text} "),
                message.style,
                theme.dialog.accent_style(),
            ))
        };
        let rest = |line: &Option<Line>| match line {
            // A piece of the edge stays between them.
            Some(line) => room.saturating_sub(line.width() + 1),
            None => room,
        };
        if self.keys_first {
            let keys = self.key_line(room, theme);
            (message(rest(&keys)), keys)
        } else {
            // The main keys stay.
            let main = self.keys.iter().filter(|key| key.is_main);
            let main = main.map(|key| key.width() + GAP).sum::<usize>();
            let message = message(room.saturating_sub(main + 1));
            let keys = self.key_line(rest(&message), theme);
            (message, keys)
        }
    }

    fn key_line(&self, room: usize, theme: &Theme) -> Option<Line<'static>> {
        let mut keys: Vec<&Key> = self.keys.iter().collect();
        loop {
            let gaps = GAP * keys.len().checked_sub(1)?;
            let width = keys.iter().map(|key| key.width()).sum::<usize>() + gaps + 2;
            let optional_count = keys.iter().filter(|key| !key.is_main).count();
            if width <= room && (self.keys_first || optional_count <= MAX_OPTIONAL_KEYS) {
                break;
            }
            // The last one of the main keys usually closes the frame.
            let last_optional = keys.iter().rposition(|key| !key.is_main);
            keys.remove(last_optional.unwrap_or(0));
        }
        let key_style = theme.dialog.accent_style().add_modifier(Modifier::BOLD);
        let mut line = Line::from(" ");
        for (index, key) in keys.into_iter().enumerate() {
            if index > 0 {
                line.push_span(" ".repeat(GAP));
            }
            line.push_span(Span::styled(key.key.to_string(), key_style));
            line.push_span(Span::styled(format!(" {}", key.label), theme.dialog.muted));
        }
        line.push_span(" ");
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar() -> KeyBar {
        KeyBar::new([
            Key::main("Enter", "use"),
            Key::new("F2", "edit"),
            Key::new("F6", "sort"),
            Key::main("Esc", "close"),
        ])
    }

    fn text(bar: &KeyBar, room: usize) -> (String, String) {
        let (message, keys) = bar.lines(room, &Theme::dark_default());
        let text = |line: Option<Line>| line.map(|line| line.to_string()).unwrap_or_default();
        (text(message), text(keys))
    }

    #[test]
    fn whole_keys_are_left_out_in_narrow_frames() {
        for (room, keys) in [
            (40, " Enter use  F2 edit  F6 sort  Esc close "),
            (39, " Enter use  F2 edit  Esc close "),
            (30, " Enter use  Esc close "),
            (21, " Esc close "),
            (10, ""),
            (0, ""),
        ] {
            assert_eq!(text(&bar(), room).1, keys, "{room}");
        }
    }

    #[test]
    fn there_are_not_too_many_keys() {
        let mut bar = bar();
        for key in ["a", "b", "c"] {
            bar.keys.push(Key::new(key, "x"));
        }
        let keys = " Enter use  F2 edit  F6 sort  Esc close  a x ";
        assert_eq!(text(&bar, 200).1, keys);
        bar.keys_first = true;
        let keys = " Enter use  F2 edit  F6 sort  Esc close  a x  b x  c x ";
        assert_eq!(text(&bar, 200).1, keys);
    }

    #[test]
    fn hints_accent_the_command_including_literal_arguments() {
        let theme = Theme::dark_default();
        let style = theme.system_text_style.add_modifier(Modifier::DIM);
        for (text, expected) in [
            (
                "Use /compact show to review the summary.",
                vec!["/compact show"],
            ),
            (
                "Try /compact edit, then /compact undo.",
                vec!["/compact edit", "/compact undo"],
            ),
            (
                "Approval: prompts unless /yolo tools on",
                vec!["/yolo tools on"],
            ),
            ("Usage: /save [name]", vec!["/save [name]"]),
            ("Type /thinking to hide this panel.", vec!["/thinking"]),
            ("Saved /save/foo at https://example.org/help", vec![]),
        ] {
            let bar = KeyBar::default().message(Some(Message {
                text: text.into(),
                render: crate::commands::hint_line,
                style,
            }));
            let line = bar.lines(100, &theme).0.unwrap();
            assert_eq!(line.to_string(), format!(" {text} "));
            let highlighted = line
                .spans
                .iter()
                .filter(|span| span.style != style)
                .map(|span| {
                    if ratatui::crossterm::style::Colored::ansi_color_disabled_memoized() {
                        assert_eq!(span.style, style.add_modifier(Modifier::UNDERLINED));
                    } else {
                        assert_eq!(span.style.fg, Some(theme.dialog.accent));
                    }
                    assert!(span.style.add_modifier.contains(Modifier::DIM));
                    span.content.as_ref()
                })
                .collect::<Vec<_>>();
            assert_eq!(highlighted, expected);
        }
    }

    #[test]
    fn command_hints_remain_distinct_when_colors_match() {
        let style = Style::default();
        let line = crate::commands::hint_line("Use /compact show to review.".into(), style, style);
        assert!(line.spans[1]
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED));
        assert_eq!(line.spans[2].style, style);
    }

    #[test]
    fn messages_and_keys_share_the_space() {
        let message = Message {
            text: "Saved persona: Ada".into(),
            render: crate::commands::hint_line,
            style: Style::default(),
        };
        let mut bar = bar().message(Some(message));
        let (message, keys) = text(&bar, 60);
        assert_eq!(message, " Saved persona: Ada ");
        assert_eq!(keys, " Enter use  F2 edit  Esc close ");
        assert_eq!(text(&bar, 40).0, " Saved persona:… ");
        assert_eq!(text(&bar, 40).1, " Enter use  Esc close ");
        assert_eq!(text(&bar, 24).0, "");

        bar.keys_first = true;
        let (message, keys) = text(&bar, 60);
        assert_eq!(message, " Saved persona: A… ");
        assert_eq!(keys, " Enter use  F2 edit  F6 sort  Esc close ");
        assert_eq!(text(&bar, 41).0, "");
    }
}
