//! Reusable responsive modal frame with a list/detail split.
//!
//! Wide terminals get a two-pane layout with a vertical separator; narrower
//! terminals fall back to a single list plus a short detail band below it.

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::Span,
    widgets::{Block, Borders, List, ListItem, ListState},
    Frame,
};

use crate::ui::dialog::{dialog_block, render_dialog_block, SELECTION_MARKER};
use crate::ui::key_bar::KeyBar;
use crate::ui::picker::PickerState;
use crate::ui::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DetailModalLayout {
    pub area: Rect,
    pub content: Rect,
    pub list: Rect,
    pub detail: Rect,
    pub footer: Rect,
    pub separator: Option<Rect>,
    pub vertical_separator: bool,
    pub wide: bool,
}

/// `footer_height` is for the lines below both panes.
pub(crate) fn detail_modal_layout(screen: Rect, footer_height: u16) -> DetailModalLayout {
    let wide = screen.width >= 90;
    let width = if wide {
        ((screen.width as u32 * 82) / 100)
            .clamp(72, 120)
            .min(screen.width as u32) as u16
    } else if screen.width > 4 {
        screen.width - 4
    } else {
        screen.width
    };
    let height = if screen.height > 4 {
        let desired = ((screen.height as u32 * 86) / 100) as u16;
        let max_height = screen.height.saturating_sub(2).max(8.min(screen.height));
        desired.clamp(8.min(screen.height), max_height)
    } else {
        screen.height
    };
    let area = Rect {
        x: screen.x + screen.width.saturating_sub(width) / 2,
        y: screen.y + screen.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let content = Rect {
        x: area.x.saturating_add(1),
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(2),
        height: area.height.saturating_sub(2),
    };
    let footer_height = content.height.min(footer_height);
    let body_height = content.height.saturating_sub(footer_height);
    let body = Rect {
        x: content.x,
        y: content.y,
        width: content.width,
        height: body_height,
    };
    let footer = Rect {
        x: content.x.saturating_add(1),
        y: content.y.saturating_add(body_height),
        width: content.width.saturating_sub(2),
        height: footer_height,
    };

    let list;
    let detail;
    let mut separator = None;
    let mut vertical_separator = false;

    if wide && body.width >= 40 && body.height > 0 {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Percentage(52),
                Constraint::Length(1),
                Constraint::Min(0),
            ])
            .split(body);
        separator = Some(columns[1]);
        vertical_separator = true;
        list = Rect {
            x: columns[0].x.saturating_add(1),
            y: columns[0].y,
            width: columns[0].width.saturating_sub(2),
            height: columns[0].height,
        };
        detail = Rect {
            x: columns[2].x.saturating_add(1),
            y: columns[2].y,
            width: columns[2].width.saturating_sub(2),
            height: columns[2].height,
        };
    } else {
        let body_inner = Rect {
            x: body.x.saturating_add(1),
            y: body.y,
            width: body.width.saturating_sub(2),
            height: body.height,
        };
        let detail_height = 3.min(body_inner.height.saturating_sub(2));
        let separator_height =
            u16::from(detail_height > 0 && body_inner.height > detail_height + 1);
        let list_height = body_inner
            .height
            .saturating_sub(detail_height + separator_height);
        list = Rect {
            x: body_inner.x,
            y: body_inner.y,
            width: body_inner.width,
            height: list_height,
        };
        if separator_height > 0 {
            separator = Some(Rect {
                x: body_inner.x,
                y: body_inner.y.saturating_add(list_height),
                width: body_inner.width,
                height: 1,
            });
        }
        detail = Rect {
            x: body_inner.x,
            y: body_inner.y.saturating_add(list_height + separator_height),
            width: body_inner.width,
            height: detail_height,
        };
    }

    DetailModalLayout {
        area,
        content,
        list,
        detail,
        footer,
        separator,
        vertical_separator,
        wide,
    }
}

pub(crate) fn render_detail_modal_frame(
    frame: &mut Frame,
    space: Rect,
    picker: &PickerState,
    bar: &KeyBar,
    footer_height: u16,
    theme: &Theme,
) -> DetailModalLayout {
    let layout = detail_modal_layout(space, footer_height);
    let block = dialog_block(&picker.title, theme);
    let block = bar.add_to(block, layout.area.width, theme);
    render_dialog_block(frame, layout.area, block, theme);
    if let Some(separator) = layout.separator {
        let borders = if layout.vertical_separator {
            Borders::LEFT
        } else {
            Borders::TOP
        };
        frame.render_widget(
            Block::default()
                .borders(borders)
                .border_style(theme.system_text_style.add_modifier(Modifier::DIM)),
            separator,
        );
    }
    layout
}

/// Columns that [`render_detail_list`] uses for the selection marker.
pub(crate) const LIST_MARKER_WIDTH: u16 = 2;

/// Renders the rows of the list pane with one of them highlighted.
pub(crate) fn render_detail_list(
    frame: &mut Frame,
    area: Rect,
    rows: Vec<ListItem<'_>>,
    selected_row: usize,
    theme: &Theme,
) {
    let list = List::new(rows)
        .style(Style::default().bg(theme.dialog.background))
        .highlight_style(theme.dialog.selection)
        .highlight_symbol(Span::styled(SELECTION_MARKER, theme.dialog.accent_style()));
    let mut state = ListState::default().with_selected(Some(selected_row));
    frame.render_stateful_widget(list, area, &mut state);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
        Rect::new(x, y, width, height)
    }

    #[test]
    fn wide_layout_splits_list_and_detail() {
        let layout = detail_modal_layout(rect(0, 0, 120, 40), 1);
        assert!(layout.wide);
        assert!(layout.vertical_separator);
        assert!(layout.separator.is_some());
        assert!(layout.list.width > 0);
        assert!(layout.detail.width > 0);
        assert!(layout.list.x + layout.list.width <= layout.detail.x);
        assert_eq!(layout.list.height, layout.detail.height);
        assert_eq!(layout.footer.height, 1);
    }

    #[test]
    fn narrow_layout_places_detail_below_list() {
        let layout = detail_modal_layout(rect(0, 0, 80, 24), 1);
        assert!(!layout.wide);
        assert_eq!(layout.separator.map(|s| s.height), Some(1));
        assert!(layout.detail.height <= 3);
        assert!(layout.list.y + layout.list.height <= layout.detail.y);
        assert!(layout.detail.y + layout.detail.height <= layout.footer.y);
    }

    #[test]
    fn tiny_layout_stays_within_screen() {
        let screen = rect(0, 0, 30, 8);
        let layout = detail_modal_layout(screen, 1);
        for region in [
            layout.area,
            layout.list,
            layout.detail,
            layout.footer,
            layout.separator.unwrap_or(rect(screen.x, screen.y, 0, 0)),
        ] {
            if region.width == 0 || region.height == 0 {
                continue;
            }
            assert!(region.x + region.width <= screen.x + screen.width);
            assert!(region.y + region.height <= screen.y + screen.height);
        }
    }
}
