//! The command palette: names on the left, shortcuts or reasons on the right.

use super::*;
use crate::app::picker::CommandPickerState;
use crate::ui::detail_modal::{render_detail_list, LIST_MARKER_WIDTH};
use crate::ui::picker::PickerState;
use ratatui::widgets::ListItem;
use unicode_width::UnicodeWidthStr;

const MAX_WIDTH: u16 = 72;
const MAX_HEIGHT: u16 = 24;
const HELP: &str = "↑/↓=Navigate • Enter=Run • Esc=Cancel";

fn palette_area(space: Rect) -> Rect {
    let width = space.width.saturating_sub(4).min(MAX_WIDTH);
    let height = space.height.saturating_sub(2).min(MAX_HEIGHT);
    Rect {
        x: space.x + (space.width - width) / 2,
        y: space.y + (space.height - height) / 2,
        width,
        height,
    }
}

pub(super) fn render_palette(
    f: &mut Frame,
    app: &App,
    picker: &PickerState,
    commands: &CommandPickerState,
    space: Rect,
) {
    let theme = &app.ui.theme;
    let area = palette_area(space);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme.input_border_style)
        .style(Style::default().bg(theme.background_color))
        .padding(Padding::horizontal(1))
        .title(Span::styled(
            format!(" {} ", picker.title),
            theme.title_style,
        ));
    let [list, _, help] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(block.inner(area));
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    f.render_widget(Paragraph::new(HELP).style(theme.system_text_style), help);

    if picker.items.is_empty() {
        let text = Paragraph::new("No matching commands").style(theme.system_text_style);
        f.render_widget(text, list);
        return;
    }
    let width = usize::from(list.width.saturating_sub(LIST_MARKER_WIDTH));
    let (rows, selected) = palette_rows(app, picker, commands, width);
    render_detail_list(f, list, rows, selected, theme);
}

/// One row per command, under the names of the sections unless there is a search.
/// Also returns the row of the selected command.
fn palette_rows(
    app: &App,
    picker: &PickerState,
    commands: &CommandPickerState,
    width: usize,
) -> (Vec<ListItem<'static>>, usize) {
    let theme = &app.ui.theme;
    let dim = theme.system_text_style.add_modifier(Modifier::DIM);
    let shows_sections = commands.search_filter.trim().is_empty();
    let mut section = "";
    let mut rows = Vec::new();
    let mut selected = 0;
    for (index, item) in picker.items.iter().enumerate() {
        let Some(details) = commands.details.get(&item.id) else {
            continue;
        };
        if shows_sections && details.section != section {
            section = details.section;
            let style = theme
                .title_style
                .add_modifier(Modifier::BOLD | Modifier::DIM);
            rows.push(ListItem::new(Span::styled(section, style)));
        }
        if index == picker.selected {
            selected = rows.len();
        }
        let (label_style, right) = match details.unavailable {
            Some(reason) => (dim, reason),
            None => (
                theme.assistant_text_style,
                item.metadata.as_deref().unwrap_or(""),
            ),
        };
        let label = truncate_to_width(&item.label, width);
        let room = width.saturating_sub(label.width() + 2);
        let right = if right.width() <= room { right } else { "" };
        let gap = width.saturating_sub(label.width() + right.width());
        rows.push(ListItem::new(Line::from(vec![
            Span::styled(label, label_style),
            Span::raw(" ".repeat(gap)),
            Span::styled(right.to_string(), dim),
        ])));
    }
    (rows, selected)
}
