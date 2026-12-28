//! The command palette: names on the left, shortcuts or reasons on the right.

use super::*;
use crate::app::picker::CommandPickerState;
use crate::ui::detail_modal::{render_detail_list, LIST_MARKER_WIDTH};
use crate::ui::dialog::{dialog_block, render_dialog_block};
use crate::ui::key_bar::{Key, KeyBar};
use ratatui::widgets::ListItem;
use unicode_width::UnicodeWidthStr;

const MAX_WIDTH: u16 = 72;
const MAX_HEIGHT: u16 = 24;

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
    let block = dialog_block(&picker.title, theme).padding(Padding::horizontal(1));
    let mut keys = vec![Key::main("Enter", "run")];
    if commands.search_filter.is_empty() {
        keys.push(Key::new("Type", "to search"));
    }
    keys.push(Key::main("Esc", "close"));
    let bar = KeyBar::new(keys).message(recent_message(app));
    let block = bar.add_to(block, area.width, theme);
    let list = render_dialog_block(f, area, block, theme);

    if picker.items.is_empty() {
        let text = Paragraph::new("No matching commands").style(theme.dialog.muted);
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
    let dim = theme.dialog.muted.add_modifier(Modifier::DIM);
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
            let style = theme.dialog.accent_style().add_modifier(Modifier::BOLD);
            rows.push(ListItem::new(Span::styled(section, style)));
        }
        if index == picker.selected {
            selected = rows.len();
        }
        let (label_style, right_style, right) = match details.unavailable {
            Some(reason) => (dim, theme.dialog.muted, reason),
            None => (
                theme.assistant_text_style,
                if index == picker.selected {
                    theme.assistant_text_style
                } else {
                    theme.dialog.accent_style()
                },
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
            Span::styled(right.to_string(), right_style),
        ])));
    }
    (rows, selected)
}
