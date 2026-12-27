//! The panel that lists what the key after Ctrl+X does.

use super::*;
use crate::chat_loop::compose::COMPOSE_GROUPS;

/// Room for the names of the groups, including the space before the first command.
const NAME_WIDTH: usize = 9;
const GAP: usize = 3;

/// The part of the space above the input that the panel covers, if it fits.
pub(super) fn compose_panel_area(app: &App, above_input: Rect) -> Option<Rect> {
    let height = compose_lines(app, above_input.width).len() as u16 + 1;
    (height < above_input.height).then(|| Rect {
        y: above_input.bottom() - height,
        height,
        ..above_input
    })
}

pub(super) fn render_compose_panel(f: &mut Frame, app: &App, area: Rect) {
    let theme = &app.ui.theme;
    let background = Style::default().bg(theme.dialog.background);
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(theme.dialog.accent_style())
        .style(background)
        .title(Span::styled(
            " Commands ",
            theme.dialog.accent_style().add_modifier(Modifier::BOLD),
        ));
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(compose_lines(app, area.width)).block(block),
        area,
    );
}

/// One line per group, with the commands in columns. In a narrow terminal, commands
/// follow each other closely and continue on the next line.
fn compose_lines(app: &App, width: u16) -> Vec<Line<'static>> {
    let theme = &app.ui.theme;
    let width = usize::from(width);
    let text_style = theme.dialog.muted;
    let most = COMPOSE_GROUPS
        .iter()
        .map(|group| group.commands.len())
        .max();
    let mut columns = vec![0; most.unwrap_or(0)];
    for group in &COMPOSE_GROUPS {
        for (column, (_, label, _)) in columns.iter_mut().zip(group.commands) {
            *column = (*column).max(label.len() + 2);
        }
    }
    let table_width = NAME_WIDTH + columns.iter().map(|column| column + GAP).sum::<usize>() - GAP;
    if table_width > width {
        columns.fill(0);
    }

    let mut lines = Vec::new();
    for group in &COMPOSE_GROUPS {
        let name = format!(" {:<1$}", group.name, NAME_WIDTH - 1);
        let mut line = Line::from(Span::styled(
            name,
            text_style.add_modifier(Modifier::DIM | Modifier::ITALIC),
        ));
        for ((letter, label, command), column) in group.commands.iter().zip(&columns) {
            let item_width = label.len() + 2;
            if line.width() > NAME_WIDTH && line.width() + item_width > width {
                let indent = Line::from(" ".repeat(NAME_WIDTH));
                lines.push(std::mem::replace(&mut line, indent));
            }
            let (key_style, label_style) = if command.unavailable(app).is_some() {
                let dim = text_style.add_modifier(Modifier::DIM);
                (dim, dim)
            } else {
                let key_style = theme.dialog.accent_style().add_modifier(Modifier::BOLD);
                (key_style, text_style)
            };
            let padding = column.saturating_sub(item_width) + GAP;
            line.push_span(Span::styled(letter.to_string(), key_style));
            line.push_span(Span::styled(format!(" {label}"), label_style));
            line.push_span(" ".repeat(padding));
        }
        lines.push(line);
    }
    lines
}
