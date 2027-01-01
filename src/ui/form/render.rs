//! Drawing of forms.

use super::field::FieldKind;
use super::{Field, Form, NoteKind, Pending};
use crate::core::message::AppMessageKind;
use crate::core::text_wrapping::TextWrapper;
use crate::ui::dialog::{dialog_block, render_dialog_block};
use crate::ui::key_bar::{HintRenderer, Key, KeyBar, Message};
use crate::ui::osc_state::{add_links, OscSpan};
use crate::ui::span::LinkMeta;
use crate::ui::text_editor::{EditorStyles, TextEditor};
use crate::ui::theme::Theme;
use crate::utils::text::truncate_to_width;
use ratatui::{
    layout::{Alignment, Constraint, Layout, Margin, Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};
use std::ops::Range;
use std::sync::Arc;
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
    accent: Style,
    hint: HintRenderer,
    link: Style,
    warning: Style,
    error: Style,
    value: Style,
    focused_label: Style,
    selected: Style,
}

impl Styles {
    fn new(theme: &Theme, hint: HintRenderer) -> Self {
        let background = Style::default().bg(theme.dialog.background);
        let text = background.patch(theme.assistant_text_style);
        let message = |kind| background.patch(theme.app_messages.style(kind).text_style);
        Self {
            text,
            dim: background.patch(theme.dialog.muted),
            accent: theme.dialog.accent_style(),
            hint,
            strong: text.add_modifier(Modifier::BOLD),
            link: background.patch(theme.md_link_style()),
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
    /// Lines that can be clicked, and where they lead.
    links: Vec<(usize, String)>,
}

/// Draws the form in the middle of `space`, as large as it needs to be.
/// A `message` takes the place of the keys.
pub fn render_form(
    frame: &mut Frame,
    space: Rect,
    form: &mut Form,
    message: Option<Message>,
    theme: &Theme,
    hint: HintRenderer,
) {
    let styles = Styles::new(theme, hint);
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
        .zip(form.needed())
        .filter_map(|(field, is_needed)| is_needed.then_some(field))
        .map(|field| help_lines(field, inner_width, help_limit).len());
    let question = question(form).map(|question| wrap(question, inner_width));
    let question_height = question.as_ref().map_or(0, Vec::len);
    let help_height = help_heights.max().unwrap_or(0).max(question_height);
    // The borders, and a blank line above the help.
    let fixed_height = help_height + 2 + usize::from(help_height > 0);
    let body_height = max_height.saturating_sub(fixed_height);
    let body_height = body_height.min(body.lines.len()).max(1);

    let height = (body_height + fixed_height).min(max_height) as u16;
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
        block = block.title_top(Line::styled(" ↑ more ", styles.dim).alignment(Alignment::Right));
    }
    let more = (scroll < max_scroll).then(|| Message {
        render: hint,
        text: "↓ more".to_owned(),
        style: styles.dim,
    });
    let bar = KeyBar {
        keys: keys(form, max_scroll > 0),
        keys_first: message.is_none() || question.is_some(),
        message: message.or(more),
    };
    block = bar.add_to(block, width, theme);
    render_dialog_block(frame, area, block, theme);

    let [body_area, _, help_area] = Layout::vertical([
        Constraint::Length(body_height as u16),
        Constraint::Length(u16::from(help_height > 0)),
        Constraint::Length(help_height as u16),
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
    let links = body.links.into_iter().filter_map(|(line, target)| {
        let row = line.checked_sub(scroll).filter(|row| *row < body_height)?;
        let width = body.lines[line].width().min(usize::from(body_area.width));
        let last = body_area.x + width.checked_sub(1)? as u16;
        Some(OscSpan {
            href: Arc::new(LinkMeta::new(target)),
            y: body_area.y + row as u16,
            x_range: body_area.x..=last,
        })
    });
    add_links(links);
    let lines = body.lines.into_iter().skip(scroll).take(body_height);
    frame.render_widget(Paragraph::new(lines.collect::<Vec<_>>()), body_area);
    let (help, style) = match question {
        Some(question) => (question, styles.warning),
        None => (help, styles.dim),
    };
    let lines = help
        .into_iter()
        .map(|text| (styles.hint)(text, style, styles.accent))
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), help_area);
}

/// What a key that was pressed is about to do, if that takes the same key again.
fn question(form: &Form) -> Option<&str> {
    form.pending.map(|pending| match pending {
        Pending::Cancel => "Discard your changes?",
        Pending::Decline => form.decline_question.as_deref().unwrap_or_default(),
    })
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    TextWrapper::wrap_lines(text, width, usize::MAX)
}

fn help_lines(field: &Field, width: usize, limit: usize) -> Vec<String> {
    let hint = TextWrapper::wrap_lines(&field.hint(), width, MAX_HINT_HEIGHT);
    let mut lines = TextWrapper::wrap_lines(&field.description, width, limit - hint.len());
    lines.extend(hint);
    lines
}

fn keys(form: &Form, scrolls: bool) -> Vec<Key> {
    let has_fields = !form.fields.is_empty();
    let decline_key = if has_fields { "Ctrl+D" } else { "D" };
    let decline = form.decline.clone();
    if let Some(pending) = form.pending {
        let yes = match pending {
            Pending::Cancel => Key::main("Esc", "discard"),
            Pending::Decline => Key::main(decline_key, decline.unwrap_or_default()),
        };
        return vec![yes, Key::main("Any other key", "go back")];
    }

    let mut keys = Vec::new();
    for (key, label) in &form.shortcuts {
        keys.push(Key::main(
            key.to_ascii_uppercase().to_string(),
            label.clone(),
        ));
    }
    if let Some(submit) = form.submit.clone() {
        if form.next_field().is_none() {
            keys.push(Key::main("Enter", submit));
        } else {
            keys.push(Key::new("Enter", "next"));
            keys.push(Key::main("Ctrl+S", submit));
        }
    }
    if let Some(decline) = decline {
        keys.push(Key::main(decline_key, decline));
    }
    if let Some(field) = form.fields.get(form.focus) {
        keys.extend(field.keys());
    }
    if scrolls {
        keys.push(Key::new("PgUp/PgDn", "scroll"));
    }
    keys.push(Key::main("Esc", form.cancel.clone()));
    keys
}

fn build_body(form: &mut Form, width: usize, text_height: usize, styles: &Styles) -> Body {
    let mut body = Body::default();
    for note in &form.notes {
        let style = match note.kind {
            NoteKind::Text => styles.text,
            NoteKind::Hint => styles.dim,
            NoteKind::Strong => styles.strong,
            NoteKind::Link => styles.link,
            NoteKind::Warning => styles.warning,
        };
        let lines = wrap(&note.text, width);
        if let Some(target) = &note.target {
            let start = body.lines.len();
            let rows = start..start + lines.len();
            body.links.extend(rows.map(|row| (row, target.clone())));
        }
        body.lines.extend(
            lines
                .into_iter()
                .map(|line| (styles.hint)(line, style, styles.accent)),
        );
        body.lines.push(Line::default());
    }
    if form.fields.is_empty() {
        body.lines.pop();
    }

    let labels: Vec<String> = form.fields.iter().map(label).collect();
    let (needed, shown) = (form.needed(), form.shown());
    // Those that are hidden count as well, so that opening a section moves nothing.
    let widths = labels.iter().zip(&needed);
    let widths = widths.filter_map(|(label, is_needed)| is_needed.then_some(label.width()));
    let label_width = widths.max().unwrap_or(0);
    let hidden_labels = hidden_labels(form, &needed);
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
        if !shown[index] {
            continue;
        }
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
        if let FieldKind::Section { is_open: false } = field.kind {
            let text = truncate_to_width(&hidden_labels[index], value_width);
            value_lines.push(Line::styled(text, styles.dim));
        }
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

/// The names of the fields that belong to each section.
fn hidden_labels(form: &Form, needed: &[bool]) -> Vec<String> {
    let mut labels = vec![String::new(); form.fields.len()];
    let mut section = None;
    for (index, field) in form.fields.iter().enumerate() {
        if matches!(field.kind, FieldKind::Section { .. }) {
            section = Some(index);
        } else if let Some(section) = section.filter(|_| needed[index]) {
            let text: &mut String = &mut labels[section];
            text.push_str(if text.is_empty() { "" } else { ", " });
            text.push_str(&field.label);
        }
    }
    labels
}

fn label(field: &Field) -> String {
    if let FieldKind::Section { is_open } = field.kind {
        let mark = if is_open { '▾' } else { '▸' };
        return format!("{mark} {}", field.label);
    }
    let mark = if field.needs_value() { " *" } else { "" };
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
        FieldKind::Secret { input, is_stored } => {
            if input.text().is_empty() && *is_stored {
                let text = if has_focus {
                    "stored, type to replace"
                } else {
                    "stored"
                };
                let lines = vec![Line::styled(text, styles.dim)];
                return (lines, has_focus.then_some((0, 0)), 0);
            }
            let dots = dots_for(input);
            field.scroll = dots.scroll_to_cursor(0, text_width, text_height);
            let rows = field.scroll..field.scroll + text_height;
            let (lines, cursor) = text_lines(&dots, has_focus, text_width, rows, styles);
            (lines, cursor, cursor.map_or(0, |(line, _)| line))
        }
        FieldKind::Section { .. } => (Vec::new(), None, 0),
        FieldKind::Toggle(true) => (line("[x] yes".into(), active), None, 0),
        FieldKind::Toggle(false) => (line("[ ] no".into(), active), None, 0),
        FieldKind::Choice { choices, selected } => {
            let text = match selected {
                Some(selected) => format!("‹ {} ›", choices[*selected].label),
                None => format!("‹ {} ›", field.empty_label),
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

/// A stand-in for a hidden text, with the same cursor and selection.
fn dots_for(input: &TextEditor) -> TextEditor {
    const DOT: &str = "•";
    let text = input.text();
    let position = |index: usize| text[..index].chars().count() * DOT.len();
    let mut dots = TextEditor::new(DOT.repeat(text.chars().count()));
    if let Some(range) = input.selection() {
        let is_at_start = input.cursor() == range.start;
        dots.set_cursor(position(if is_at_start { range.end } else { range.start }));
        dots.start_selection();
    }
    dots.set_cursor(position(input.cursor()));
    dots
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
