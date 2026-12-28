//! Drawing of forms.

use super::field::FieldKind;
use super::{Field, Form, NoteKind, Pending};
use crate::core::message::AppMessageKind;
use crate::core::text_wrapping::{TextWrapper, WrapConfig};
use crate::ui::dialog::{dialog_block, key_hints, render_dialog_block};
use crate::ui::text_editor::{EditorStyles, TextEditor};
use crate::ui::theme::Theme;
use ratatui::{
    layout::{Alignment, Constraint, Layout, Margin, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use std::ops::Range;
use unicode_width::UnicodeWidthStr;

const MAX_WIDTH: u16 = 100;
/// Labels go above the values if less than this is left for values.
const MIN_VALUE_WIDTH: usize = 24;
/// The marker of the field with the focus.
const MARKER_WIDTH: usize = 2;
const MIN_HELP_LIMIT: usize = 4;
/// Lines of a long text that are shown at once. It's a third of the space in between.
const MIN_TEXT_HEIGHT: usize = 3;
const MAX_TEXT_HEIGHT: usize = 12;
/// Lines for the keys and limits of a field, which can include a long list of choices.
const MAX_HINT_HEIGHT: usize = 2;

struct Styles {
    text: Style,
    dim: Style,
    strong: Style,
    warning: Style,
    error: Style,
    value: Style,
    focused_label: Style,
    selected: Style,
}

impl Styles {
    fn new(theme: &Theme) -> Self {
        let background = Style::default().bg(theme.dialog.background);
        let text = background.patch(theme.assistant_text_style);
        let message = |kind| background.patch(theme.app_messages.style(kind).text_style);
        Self {
            text,
            dim: background.patch(theme.dialog.muted),
            strong: text.add_modifier(Modifier::BOLD),
            warning: message(AppMessageKind::Warning),
            error: message(AppMessageKind::Error),
            value: background.patch(theme.input_text_style),
            focused_label: background
                .patch(theme.dialog.accent_style())
                .add_modifier(Modifier::BOLD),
            selected: background
                .patch(theme.input_text_style)
                .patch(theme.dialog.selection),
        }
    }
}

/// The part of a form that scrolls.
#[derive(Default)]
struct Body {
    lines: Vec<Line<'static>>,
    focused: Range<usize>,
    /// The line that keys act on, in the focused field.
    active: usize,
    /// Line and column of the text cursor.
    cursor: Option<(usize, usize)>,
    /// The columns for text in fields.
    text_width: usize,
}

/// Draws the form in the middle of `space`, as large as it needs to be.
pub fn render_form(frame: &mut Frame, space: Rect, form: &mut Form, theme: &Theme) {
    let styles = Styles::new(theme);
    let width = space.width.saturating_sub(2).min(MAX_WIDTH);
    // Borders and a column of space on both sides.
    let inner_width = usize::from(width.saturating_sub(4)).max(1);
    let text_height = usize::from(space.height / 3).clamp(MIN_TEXT_HEIGHT, MAX_TEXT_HEIGHT);
    let body = build_body(form, inner_width, text_height, &styles);
    form.text_width = body.text_width;

    let max_height = usize::from(space.height.saturating_sub(2));
    let help_limit = (max_height / 3).max(MIN_HELP_LIMIT);
    let help = form.fields.get(form.focus);
    let help = help.map_or_else(Vec::new, |field| help_lines(field, inner_width, help_limit));
    // Stays the same for all fields, so that the window doesn't change its size.
    let help_heights = form
        .fields
        .iter()
        .map(|field| help_lines(field, inner_width, help_limit).len());
    let help_height = help_heights.max().unwrap_or(0);

    let mut footer = footer_lines(form, false, inner_width);
    let fixed_height = |footer: &[String]| footer.len() + help_height + 3;
    let mut body_height = max_height.saturating_sub(fixed_height(&footer));
    if body.lines.len() > body_height {
        footer = footer_lines(form, true, inner_width);
        body_height = max_height.saturating_sub(fixed_height(&footer));
    }
    body_height = body_height.min(body.lines.len()).max(1);

    let height = (body_height + fixed_height(&footer)).min(max_height) as u16;
    let area = Rect {
        x: space.x + (space.width - width) / 2,
        y: space.y + (space.height - height) / 2,
        width,
        height,
    };

    let max_scroll = body.lines.len().saturating_sub(body_height);
    if form.follows_focus {
        // A field that doesn't fit shows the part that keys act on.
        let shown = if body.focused.len() > body_height {
            body.active..body.active + 1
        } else {
            body.focused.clone()
        };
        // The first field comes with the text above it if possible.
        let earliest = shown.end.saturating_sub(body_height);
        let latest = if form.focus == 0 && earliest == 0 {
            0
        } else {
            shown.start
        };
        form.scroll = form.scroll.min(latest).max(earliest);
    }
    form.scroll = form.scroll.min(max_scroll);
    let scroll = form.scroll;

    let mut block = dialog_block(&form.title, theme);
    if scroll > 0 {
        block = block.title_top(Line::styled("↑ more", styles.dim).alignment(Alignment::Right));
    }
    if scroll < max_scroll {
        block = block.title_bottom(Line::styled("↓ more", styles.dim).alignment(Alignment::Right));
    }
    render_dialog_block(frame, area, block, theme);

    let [body_area, _, help_area, footer_area] = Layout::vertical([
        Constraint::Length(body_height as u16),
        Constraint::Length(1),
        Constraint::Length(help_height as u16),
        Constraint::Length(footer.len() as u16),
    ])
    .areas(area.inner(Margin::new(2, 1)));
    if let Some((line, column)) = body.cursor {
        if let Some(row) = line.checked_sub(scroll).filter(|row| *row < body_height) {
            frame.set_cursor_position(Position {
                x: body_area.x + column as u16,
                y: body_area.y + row as u16,
            });
        }
    }
    let lines = body.lines.into_iter().skip(scroll).take(body_height);
    frame.render_widget(Paragraph::new(lines.collect::<Vec<_>>()), body_area);
    let dimmed = |lines: Vec<String>| Paragraph::new(lines.join("\n")).style(styles.dim);
    frame.render_widget(dimmed(help), help_area);
    let footer = footer.into_iter().enumerate().map(|(line, text)| {
        let is_question = form.pending.is_some() && line == 0;
        if is_question {
            Line::styled(text, styles.warning)
        } else {
            key_hints(&text, theme)
        }
    });
    let footer: Vec<_> = footer.collect();
    frame.render_widget(Paragraph::new(footer), footer_area);
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let wrapped = TextWrapper::wrap_text(text, &WrapConfig::new(width));
    wrapped.split('\n').map(str::to_owned).collect()
}

fn help_lines(field: &Field, width: usize, limit: usize) -> Vec<String> {
    let hint = shortened(wrap(&field.hint(), width), MAX_HINT_HEIGHT);
    let mut lines = shortened(wrap(&field.description, width), limit - hint.len());
    lines.extend(hint);
    lines
}

/// Marks where lines are missing.
fn shortened(mut lines: Vec<String>, limit: usize) -> Vec<String> {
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

fn footer_lines(form: &Form, scrolls: bool, width: usize) -> Vec<String> {
    let has_fields = !form.fields.is_empty();
    let decline_key = if has_fields { "Ctrl+D" } else { "D" };
    if let Some(pending) = form.pending {
        let (question, key, label) = match pending {
            Pending::Cancel => ("Discard your changes?", "Esc", "discard"),
            Pending::Decline => (
                form.decline_question.as_deref().unwrap_or_default(),
                decline_key,
                form.decline.as_deref().unwrap_or_default(),
            ),
        };
        let question = shortened(wrap(question, width), 1);
        let keys = format!("{key}={label} • Any other key=go back");
        return question.into_iter().chain([keys]).collect();
    }
    let is_last = form.focus + 1 >= form.fields.len();
    let mut items = Vec::new();
    for (key, label) in &form.shortcuts {
        items.push(format!("{}={label}", key.to_ascii_uppercase()));
    }
    if let Some(submit) = &form.submit {
        if is_last {
            items.push(format!("Enter={submit}"));
        } else {
            items.push("Enter=next".to_owned());
            items.push(format!("Ctrl+S={submit}"));
        }
    }
    if let Some(decline) = &form.decline {
        items.push(format!("{decline_key}={decline}"));
    }
    items.push("Esc=cancel".to_owned());
    if scrolls {
        items.push("PgUp/PgDn=scroll".to_owned());
    }

    let mut lines: Vec<String> = Vec::new();
    for item in items {
        match lines.last_mut() {
            Some(line) if line.width() + item.width() + 3 <= width => {
                line.push_str(" • ");
                line.push_str(&item);
            }
            _ => lines.push(item),
        }
    }
    lines
}

fn build_body(form: &mut Form, width: usize, text_height: usize, styles: &Styles) -> Body {
    let mut body = Body::default();
    for note in &form.notes {
        let style = match note.kind {
            NoteKind::Text => styles.text,
            NoteKind::Hint => styles.dim,
            NoteKind::Strong => styles.strong,
            NoteKind::Warning => styles.warning,
        };
        let lines = wrap(&note.text, width);
        body.lines
            .extend(lines.into_iter().map(|line| Line::styled(line, style)));
        body.lines.push(Line::default());
    }
    if form.fields.is_empty() {
        body.lines.pop();
    }

    let labels: Vec<String> = form.fields.iter().map(label).collect();
    let label_width = labels.iter().map(|label| label.width()).max().unwrap_or(0);
    let label_width = label_width.min(width * 2 / 5);
    let value_width = width.saturating_sub(MARKER_WIDTH + label_width + 2);
    let is_stacked = value_width < MIN_VALUE_WIDTH;
    let (label_width, value_width, indent) = if is_stacked {
        let width = width.saturating_sub(MARKER_WIDTH).max(1);
        (width, width, MARKER_WIDTH)
    } else {
        (label_width, value_width, MARKER_WIDTH + label_width + 2)
    };

    // The cursor can be behind the last character.
    body.text_width = value_width.saturating_sub(1).max(1);

    for (index, (field, label)) in form.fields.iter_mut().zip(&labels).enumerate() {
        let has_focus = index == form.focus;
        let start = body.lines.len();
        let label_style = if has_focus {
            styles.focused_label
        } else {
            styles.text
        };
        let mut label_lines = wrap(label, label_width);
        if is_stacked {
            let marker = |line| if has_focus && line == 0 { "› " } else { "  " };
            for (line, text) in label_lines.drain(..).enumerate() {
                let text = format!("{}{text}", marker(line));
                body.lines.push(Line::styled(text, label_style));
            }
        }

        let (mut value_lines, cursor, active) = value_lines(
            field,
            has_focus,
            value_width,
            body.text_width,
            text_height,
            styles,
        );
        if has_focus {
            body.active = body.lines.len() + active;
            body.cursor = cursor.map(|(line, column)| (body.lines.len() + line, indent + column));
        }
        if let Some(problem) = &field.problem {
            let lines = wrap(problem, value_width).into_iter();
            value_lines.extend(lines.map(|line| Line::styled(line, styles.error)));
        }
        let height = value_lines.len().max(label_lines.len());
        let mut value_lines = value_lines.into_iter();
        for line in 0..height {
            let label = label_lines.get(line).map_or("", String::as_str);
            let marker = if has_focus && line == 0 && !is_stacked {
                "› "
            } else {
                "  "
            };
            let padding = indent.saturating_sub(MARKER_WIDTH + label.width());
            let text = format!("{marker}{label}{}", " ".repeat(padding));
            let mut spans = vec![Span::styled(text, label_style)];
            spans.extend(value_lines.next().unwrap_or_default().spans);
            body.lines.push(Line::from(spans));
        }
        if has_focus {
            body.focused = start..body.lines.len();
        }
    }
    body
}

fn label(field: &Field) -> String {
    let mark = if field.required { " *" } else { "" };
    format!("{}{mark}", field.label)
}

type Cursor = Option<(usize, usize)>;

/// The value of a field, with the place of the text cursor in it and the line that keys act on.
fn value_lines(
    field: &mut Field,
    has_focus: bool,
    width: usize,
    text_width: usize,
    text_height: usize,
    styles: &Styles,
) -> (Vec<Line<'static>>, Cursor, usize) {
    // What the keys act on next.
    let active = if has_focus {
        styles.selected
    } else {
        styles.value
    };
    let line = |text: String, style| {
        let lines = wrap(&text, width).into_iter();
        lines
            .map(|line| Line::from(Span::styled(line, style)))
            .collect()
    };
    match &field.kind {
        FieldKind::Text { input, .. } | FieldKind::Number { input, .. } => {
            // Without the focus, a text shows how it starts.
            field.scroll = if has_focus {
                input.scroll_to_cursor(field.scroll, text_width, text_height)
            } else {
                0
            };
            let rows = field.scroll..field.scroll + text_height;
            let (lines, cursor) = text_lines(input, has_focus, text_width, rows, styles);
            (lines, cursor, cursor.map_or(0, |(line, _)| line))
        }
        FieldKind::Toggle(true) => (line("[x] yes".into(), active), None, 0),
        FieldKind::Toggle(false) => (line("[ ] no".into(), active), None, 0),
        FieldKind::Choice { choices, selected } => {
            let text = match selected {
                Some(selected) => format!("‹ {} ›", choices[*selected].label),
                None => "‹ nothing selected ›".to_owned(),
            };
            (line(text, active), None, 0)
        }
        FieldKind::Choices {
            choices, cursor, ..
        } => {
            let mut lines: Vec<Line<'static>> = Vec::new();
            let mut active_line = 0;
            for (index, (choice, is_checked)) in choices.iter().enumerate() {
                let mark = if *is_checked { 'x' } else { ' ' };
                let text = format!("[{mark}] {}", choice.label);
                let style = if index == *cursor {
                    active
                } else {
                    styles.value
                };
                match lines.last_mut() {
                    Some(line) if line.width() + text.width() + 2 <= width => {
                        line.push_span(Span::styled("  ", styles.value));
                        line.push_span(Span::styled(text, style));
                    }
                    _ => {
                        if index == *cursor {
                            active_line = lines.len();
                        }
                        lines.extend::<Vec<Line<'static>>>(line(text, style));
                        continue;
                    }
                }
                if index == *cursor {
                    active_line = lines.len() - 1;
                }
            }
            (lines, None, active_line)
        }
    }
}

/// Some of the lines of a text, and the cursor as seen from the first one.
fn text_lines(
    input: &TextEditor,
    has_focus: bool,
    width: usize,
    rows: Range<usize>,
    styles: &Styles,
) -> (Vec<Line<'static>>, Cursor) {
    if input.text().is_empty() && !has_focus {
        return (vec![Line::styled("–", styles.dim)], None);
    }
    let selection = if has_focus {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    };
    let editor_styles = EditorStyles {
        text: styles.value,
        selection,
        placeholder: Style::default(),
    };
    let mut lines = input.lines(width, rows.clone(), &editor_styles);
    let count = input.layout(width).line_count();
    if count > rows.len() {
        let shown = format!("lines {}–{} of {count}", rows.start + 1, rows.end);
        lines.push(Line::styled(shown, styles.dim));
    }
    let cursor = has_focus.then(|| input.cursor_place(width));
    let cursor = cursor.map(|(line, column)| (line - rows.start, column));
    (lines, cursor)
}
