//! How dialogs look: the styles that a theme sets or that are derived from its other
//! colors, and the frame, backdrop and key hints that all dialogs share.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    symbols::border,
    text::{Line, Span},
    widgets::{Block, Borders, Clear},
    Frame,
};

use crate::ui::theme::Theme;
use crate::utils::color::{contrast, mix_colors, quantize_color, quantize_style, ColorDepth};

/// Marks the selected row, also for those who can't tell its color.
pub(crate) const SELECTION_MARKER: &str = "▌ ";

const DEFAULT_BACKDROP: u8 = 55;
/// What text in dialogs should reach.
const MIN_CONTRAST: f32 = 4.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialogBorder {
    #[default]
    Rounded,
    Plain,
    Thick,
    Double,
    None,
}

impl DialogBorder {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "rounded" => Some(Self::Rounded),
            "plain" => Some(Self::Plain),
            "thick" => Some(Self::Thick),
            "double" => Some(Self::Double),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    fn symbols(self) -> border::Set<'static> {
        match self {
            Self::Rounded => border::ROUNDED,
            Self::Plain => border::PLAIN,
            Self::Thick => border::THICK,
            Self::Double => border::DOUBLE,
            Self::None => border::EMPTY,
        }
    }
}

/// What a theme says about dialogs. The rest is derived.
#[derive(Debug, Clone, Default)]
pub struct DialogKeys {
    pub accent: Option<Color>,
    pub background: Option<Color>,
    pub border: Option<Color>,
    pub border_end: Option<Color>,
    pub border_style: Option<DialogBorder>,
    pub selection: Option<Style>,
    pub backdrop: Option<u8>,
}

#[derive(Debug, Clone)]
pub struct DialogStyles {
    /// For titles, section names and keys.
    pub accent: Color,
    pub background: Color,
    border: Color,
    /// The color that the border turns into toward the bottom right.
    border_end: Option<Color>,
    border_style: DialogBorder,
    pub selection: Style,
    /// For secondary text, except on the selected row.
    pub muted: Style,
    /// How much the chat behind a dialog fades, in percent.
    backdrop: u8,
    depth: ColorDepth,
}

impl DialogStyles {
    pub fn new(
        keys: DialogKeys,
        background: Color,
        text: Style,
        secondary: Style,
        accent_fallback: Style,
    ) -> Self {
        let mix = |from, toward, amount| {
            mix_colors(from, toward, amount, ColorDepth::Truecolor).unwrap_or(from)
        };
        let accent = keys
            .accent
            .or(accent_fallback.fg)
            .or(text.fg)
            .unwrap_or(Color::Reset);
        let surface = keys
            .background
            .unwrap_or_else(|| mix(background, text.fg.unwrap_or(background), 0.08));
        // As strong as the text on it allows.
        let rows = [0.28, 0.24, 0.2, 0.16, 0.12].map(|amount| mix(surface, accent, amount));
        let is_readable =
            |row: &Color| text.fg.and_then(|text| contrast(text, *row)) >= Some(MIN_CONTRAST);
        let row = rows.into_iter().find(is_readable).unwrap_or(rows[4]);
        let row = if row == surface {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default().bg(row).add_modifier(Modifier::BOLD)
        };
        let selection = keys.selection.map_or(row, |selection| {
            if selection.add_modifier.contains(Modifier::REVERSED) {
                selection
            } else {
                row.patch(selection)
            }
        });
        Self {
            muted: readable(secondary, text, surface),
            accent,
            background: surface,
            border: keys.border.unwrap_or(accent),
            border_end: keys.border_end,
            border_style: keys.border_style.unwrap_or_default(),
            selection,
            backdrop: keys.backdrop.unwrap_or(DEFAULT_BACKDROP).min(100),
            depth: ColorDepth::Truecolor,
        }
    }

    pub fn quantized(mut self, depth: ColorDepth) -> Self {
        self.accent = quantize_color(self.accent, depth);
        self.background = quantize_color(self.background, depth);
        self.selection = quantize_style(self.selection, depth);
        self.muted = quantize_style(self.muted, depth);
        // Few colors can't show the difference between similar backgrounds.
        if depth == ColorDepth::X16 || self.selection.bg == Some(self.background) {
            self.selection = Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD);
        }
        self.depth = depth;
        self
    }

    pub fn accent_style(&self) -> Style {
        Style::default().fg(self.accent)
    }

    fn border_color(&self, position: f32) -> Color {
        let start = quantize_color(self.border, self.depth);
        self.border_end
            .and_then(|end| mix_colors(self.border, end, position, self.depth))
            .unwrap_or(start)
    }
}

/// Moves the color of secondary text toward that of normal text until it can be read.
fn readable(secondary: Style, text: Style, background: Color) -> Style {
    let (Some(from), Some(toward)) = (secondary.fg, text.fg) else {
        return secondary;
    };
    let color = (0..=10)
        .filter_map(|step| mix_colors(from, toward, step as f32 / 10.0, ColorDepth::Truecolor))
        .find(|color| contrast(*color, background) >= Some(MIN_CONTRAST));
    secondary.fg(color.unwrap_or(toward))
}

/// The frame of a dialog, for [`render_dialog_block`].
pub(crate) fn dialog_block(title: &str, theme: &Theme) -> Block<'static> {
    let title_style = theme.dialog.accent_style().add_modifier(Modifier::BOLD);
    let block = Block::default()
        .style(Style::default().bg(theme.dialog.background))
        .borders(Borders::ALL)
        .border_set(theme.dialog.border_style.symbols())
        .border_style(theme.dialog.border_color(0.0));
    if title.is_empty() {
        block
    } else {
        block.title(Span::styled(format!(" {title} "), title_style))
    }
}

/// Clears the area, draws the frame, and returns the space inside.
pub(crate) fn render_dialog_block(
    frame: &mut Frame,
    area: Rect,
    block: Block<'_>,
    theme: &Theme,
) -> Rect {
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    color_border(frame.buffer_mut(), area, &theme.dialog);
    inner
}

/// Lets the border go from one color to the other, leaving out the titles in it.
fn color_border(buffer: &mut Buffer, area: Rect, styles: &DialogStyles) {
    if styles.border_end.is_none() {
        return;
    }
    let area = area.intersection(buffer.area);
    let set = styles.border_style.symbols();
    let symbols = [
        set.top_left,
        set.top_right,
        set.bottom_left,
        set.bottom_right,
        set.vertical_left,
        set.vertical_right,
        set.horizontal_top,
        set.horizontal_bottom,
    ];
    let steps = f32::from((area.width + area.height).saturating_sub(2).max(1));
    for position in area.positions() {
        let (x, y) = (position.x - area.x, position.y - area.y);
        let is_edge = x == 0 || y == 0 || x + 1 == area.width || y + 1 == area.height;
        let cell = &mut buffer[position];
        if is_edge && symbols.contains(&cell.symbol()) {
            cell.set_fg(styles.border_color(f32::from(x + y) / steps));
        }
    }
}

/// Fades what was drawn in the area toward the background, so that a dialog on top of
/// it stands out.
pub(crate) fn fade_backdrop(buffer: &mut Buffer, area: Rect, theme: &Theme) {
    let styles = &theme.dialog;
    if styles.backdrop == 0 {
        return;
    }
    let amount = f32::from(styles.backdrop) / 100.0;
    let fade = |color| mix_colors(color, theme.background_color, amount, styles.depth);
    for position in area.intersection(buffer.area).positions() {
        let cell = &mut buffer[position];
        if let Some(background) = fade(cell.bg) {
            cell.set_bg(background);
        }
        match fade(cell.fg) {
            Some(text) => {
                cell.set_fg(text);
            }
            None => cell.modifier.insert(Modifier::DIM),
        }
    }
}

/// Shows hints such as `Enter=Run • Esc=Cancel` with the keys in the accent color. The
/// line takes as much space as the text.
pub(crate) fn key_hints(text: &str, theme: &Theme) -> Line<'static> {
    let key_style = theme.dialog.accent_style().add_modifier(Modifier::BOLD);
    let mut line = Line::default();
    for item in text.split(" • ") {
        if !line.spans.is_empty() {
            line.push_span("   ");
        }
        match item.split_once('=') {
            Some((key, label)) => {
                line.push_span(Span::styled(key.to_string(), key_style));
                line.push_span(Span::styled(format!(" {label}"), theme.dialog.muted));
            }
            None => line.push_span(Span::styled(item.to_string(), theme.dialog.muted)),
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::builtin_themes::load_builtin_themes;
    use crate::ui::theme::quantize_theme_if_needed;
    use ratatui::{backend::TestBackend, Terminal};

    fn styles(keys: DialogKeys) -> DialogStyles {
        let text = Style::default().fg(Color::Rgb(255, 255, 255));
        let accent = Style::default().fg(Color::Rgb(0, 200, 0));
        DialogStyles::new(keys, Color::Rgb(0, 0, 0), text, text, accent)
    }

    #[test]
    fn missing_keys_are_derived_from_the_theme() {
        let derived = styles(DialogKeys::default());
        assert_eq!(derived.accent, Color::Rgb(0, 200, 0));
        assert_eq!(derived.background, Color::Rgb(20, 20, 20));
        assert!(derived
            .selection
            .bg
            .is_some_and(|bg| bg != derived.background));

        let custom = styles(DialogKeys {
            accent: Some(Color::Rgb(1, 2, 3)),
            selection: Some(Style::default().bg(Color::Rgb(4, 5, 6))),
            ..Default::default()
        });
        assert_eq!(custom.accent, Color::Rgb(1, 2, 3));
        assert_eq!(custom.selection.bg, Some(Color::Rgb(4, 5, 6)));
    }

    #[test]
    fn dialogs_can_be_told_apart_with_any_number_of_colors() {
        let themes = load_builtin_themes();
        for theme in themes.iter().map(Theme::from_spec) {
            assert_ne!(theme.dialog.background, theme.background_color);
            // Some themes have little contrast on purpose, so normal text is the limit.
            let text = theme.assistant_text_style.fg;
            let muted = theme.dialog.muted.fg;
            let contrast_on = |color: Option<Color>, background: Option<Color>| {
                contrast(color.expect("color"), background.expect("background"))
            };
            let surface = Some(theme.dialog.background);
            let selection = theme.dialog.selection;
            assert!(contrast_on(selection.fg.or(text), selection.bg) >= Some(3.5));
            assert!(contrast_on(Some(theme.dialog.accent), surface) >= Some(3.0));
            assert!(muted == text || contrast_on(muted, surface) >= Some(MIN_CONTRAST));
            for depth in [ColorDepth::Truecolor, ColorDepth::X256, ColorDepth::X16] {
                let styles = quantize_theme_if_needed(theme.clone(), depth).dialog;
                let is_reversed = styles.selection.add_modifier.contains(Modifier::REVERSED);
                assert!(is_reversed || styles.selection.bg != Some(styles.background));
                assert_ne!(styles.accent, styles.background);
            }
        }
    }

    #[test]
    fn border_changes_its_color_but_not_the_title() {
        let mut theme = Theme::dark_default();
        theme.dialog = styles(DialogKeys {
            border: Some(Color::Rgb(0, 0, 0)),
            border_end: Some(Color::Rgb(200, 0, 0)),
            ..Default::default()
        });
        let mut terminal = Terminal::new(TestBackend::new(12, 4)).expect("terminal");
        let frame = terminal
            .draw(|frame| {
                let block = dialog_block("Hi", &theme);
                render_dialog_block(frame, frame.area(), block, &theme);
            })
            .expect("draw");
        let buffer = frame.buffer;
        assert_eq!(buffer[(0, 0)].symbol(), "╭");
        assert_eq!(buffer[(0, 0)].fg, Color::Rgb(0, 0, 0));
        assert_eq!(buffer[(11, 3)].fg, Color::Rgb(200, 0, 0));
        assert_eq!(buffer[(2, 0)].symbol(), "H");
        assert_eq!(buffer[(2, 0)].fg, theme.dialog.accent);
    }

    #[test]
    fn backdrop_fades_colors_or_dims_without_them() {
        let area = Rect::new(0, 0, 1, 1);
        let mut theme = Theme::dark_default();
        theme.background_color = Color::Rgb(0, 0, 0);
        theme.dialog = styles(DialogKeys {
            backdrop: Some(50),
            ..Default::default()
        });
        let mut buffer = Buffer::empty(area);
        buffer[(0, 0)].set_fg(Color::Rgb(200, 100, 0));
        fade_backdrop(&mut buffer, area, &theme);
        assert_eq!(buffer[(0, 0)].fg, Color::Rgb(100, 50, 0));

        theme.dialog = theme.dialog.quantized(ColorDepth::X16);
        let mut buffer = Buffer::empty(area);
        buffer[(0, 0)].set_fg(Color::Red);
        fade_backdrop(&mut buffer, area, &theme);
        assert_eq!(buffer[(0, 0)].fg, Color::Red);
        assert!(buffer[(0, 0)].modifier.contains(Modifier::DIM));
    }

    #[test]
    fn key_hints_keep_their_width() {
        let text = "↑/↓=Navigate • Enter=Run";
        let line = key_hints(text, &Theme::dark_default());
        assert_eq!(line.to_string(), "↑/↓ Navigate   Enter Run");
        assert_eq!(line.width(), Line::from(text).width());
    }
}
