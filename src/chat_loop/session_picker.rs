//! Saved-session picker rendering: sessions with their age, and an excerpt of the
//! selected one.

use super::renderer::{pending_session_delete, recent_message};
use crate::app::App;
use crate::core::message::AppMessageKind;
use crate::core::session_store::{ExcerptMessage, SessionSummary};
use crate::core::text_wrapping::{TextWrapper, WrapConfig};
use crate::ui::detail_modal::{render_detail_list, render_detail_modal_frame, LIST_MARKER_WIDTH};
use crate::ui::key_bar::{Key, KeyBar};
use crate::ui::picker::{PickerItem, PickerState};
use crate::ui::theme::Theme;
use crate::utils::text::truncate_to_width;
use chrono::{DateTime, Local, Utc};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{ListItem, Paragraph},
    Frame,
};
use unicode_width::UnicodeWidthStr;

/// Below this height, the detail pane has one line per message.
const MIN_FULL_DETAIL_HEIGHT: usize = 10;
const MAX_OPENING_LINES: usize = 3;
/// Narrower lists leave out the age of sessions.
const MIN_WIDTH_WITH_AGE: usize = 32;

/// How long ago a session was saved, or its date after a week.
fn age_label(modified_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let age = now.signed_duration_since(modified_at);
    if age.num_minutes() < 1 {
        "just now".to_string()
    } else if age.num_hours() < 1 {
        format!("{}m ago", age.num_minutes())
    } else if age.num_days() < 1 {
        format!("{}h ago", age.num_hours())
    } else if age.num_days() < 7 {
        format!("{}d ago", age.num_days())
    } else {
        let modified_at = modified_at.with_timezone(&Local);
        modified_at.format("%Y-%m-%d").to_string()
    }
}

fn session_row(
    label: &str,
    session: Option<&SessionSummary>,
    is_selected: bool,
    width: usize,
    now: DateTime<Utc>,
    theme: &Theme,
) -> Line<'static> {
    let age = session
        .filter(|_| width >= MIN_WIDTH_WITH_AGE)
        .map(|session| age_label(session.modified_at, now))
        .unwrap_or_default();
    let age_width = age.width();
    let gap_width = if age.is_empty() { 0 } else { 2 };
    let label = truncate_to_width(label, width.saturating_sub(age_width + gap_width));
    let padding = width.saturating_sub(label.width() + age_width);
    let age_style = if is_selected {
        theme.assistant_text_style
    } else {
        theme.dialog.muted
    };
    Line::from(vec![
        Span::styled(label, theme.assistant_text_style),
        Span::raw(" ".repeat(padding)),
        Span::styled(age, age_style),
    ])
}

/// A message of the excerpt, wrapped to the pane.
struct WrappedMessage {
    lines: Vec<String>,
    speaker_len: usize,
    is_user: bool,
}

impl WrappedMessage {
    fn new(session: &SessionSummary, message: &ExcerptMessage, width: usize) -> Self {
        let speaker = format!("{}:", session.speaker(message));
        let text = format!("{speaker} {}", message.text);
        let wrapped = TextWrapper::wrap_text(&text, &WrapConfig::new(width));
        Self {
            lines: wrapped.lines().map(str::to_string).collect(),
            speaker_len: speaker.len(),
            is_user: message.role.is_user(),
        }
    }

    /// The first `max_lines` lines, marked if there are more.
    fn render(&self, max_lines: usize, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let (speaker_style, text_style) = if self.is_user {
            (theme.user_prefix_style, theme.user_text_style)
        } else {
            let style = theme.assistant_text_style;
            (style.add_modifier(Modifier::BOLD), style)
        };
        let mut lines: Vec<String> = self.lines.iter().take(max_lines).cloned().collect();
        if self.lines.len() > max_lines {
            if let Some(last) = lines.last_mut() {
                let kept = truncate_to_width(last.trim_end(), width.saturating_sub(1));
                *last = format!("{}…", kept.trim_end_matches('…'));
            }
        }
        lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                // A long name may itself be wrapped; it is then styled as text.
                match line.split_at_checked(self.speaker_len) {
                    Some((speaker, text)) if index == 0 && speaker.ends_with(':') => {
                        Line::from(vec![
                            Span::styled(speaker.to_string(), speaker_style),
                            Span::styled(text.to_string(), text_style),
                        ])
                    }
                    _ => Line::from(Span::styled(line, text_style)),
                }
            })
            .collect()
    }
}

/// Renders the newest messages that fit, oldest first, with blank lines between
/// them. Space is shared so that one long message doesn't hide the others.
fn latest_message_lines(
    session: &SessionSummary,
    width: usize,
    height: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let share = (height / 3).max(3);
    let mut shown: Vec<(WrappedMessage, usize)> = Vec::new();
    let mut free = height;
    for message in session.excerpt.latest.iter().rev() {
        let message = WrappedMessage::new(session, message, width);
        let gap = usize::from(!shown.is_empty());
        let line_count = message.lines.len().min(share);
        if gap + line_count > free {
            break;
        }
        free -= gap + line_count;
        shown.push((message, line_count));
    }
    for (message, line_count) in &mut shown {
        let extra = (message.lines.len() - *line_count).min(free);
        *line_count += extra;
        free -= extra;
    }

    let mut lines = Vec::new();
    for (message, line_count) in shown.iter().rev() {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        lines.extend(message.render(*line_count, width, theme));
    }
    lines
}

fn compact_detail_lines(
    session: &SessionSummary,
    width: usize,
    height: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let summary = [
        session.modified_label(),
        session.message_count_label(),
        session.model_label(),
    ]
    .join(" · ");
    let mut lines = vec![Line::from(Span::styled(
        truncate_to_width(&summary, width),
        theme.dialog.muted,
    ))];
    let latest = &session.excerpt.latest;
    let first = latest.len().saturating_sub(height.saturating_sub(1));
    for message in &latest[first..] {
        lines.extend(WrappedMessage::new(session, message, width).render(1, width, theme));
    }
    lines
}

fn session_detail_lines(
    session: &SessionSummary,
    width: usize,
    height: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if height < MIN_FULL_DETAIL_HEIGHT {
        return compact_detail_lines(session, width, height, theme);
    }
    let meta = |text: String| {
        Line::from(Span::styled(
            truncate_to_width(&text, width),
            theme.dialog.muted,
        ))
    };
    let heading = |text: &'static str| {
        let style = theme.dialog.muted.add_modifier(Modifier::BOLD);
        Line::from(Span::styled(text, style))
    };

    let mut lines = vec![
        Line::from(Span::styled(
            truncate_to_width(&session.name, width),
            theme.dialog.accent_style().add_modifier(Modifier::BOLD),
        )),
        meta(format!(
            "{} · {}",
            session.modified_label(),
            session.message_count_label()
        )),
        meta(session.model_label()),
    ];
    let roleplay = session.roleplay_label();
    if !roleplay.is_empty() {
        lines.push(meta(roleplay));
    }

    // The name is usually the opening message, which then needs no repeating.
    let opening = session
        .excerpt
        .opening
        .as_ref()
        .filter(|opening| opening.text != session.name);
    if let Some(opening) = opening {
        let opening = WrappedMessage::new(session, opening, width);
        // Leave at least as much room for the latest messages.
        if lines.len() + 2 * (MAX_OPENING_LINES + 2) <= height {
            lines.push(Line::default());
            lines.push(heading("Started with"));
            lines.extend(opening.render(MAX_OPENING_LINES, width, theme));
        }
    }

    lines.push(Line::default());
    if session.excerpt.latest.is_empty() {
        lines.push(meta("No messages to preview.".to_string()));
        return lines;
    }
    lines.push(heading("Latest messages"));
    let free = height.saturating_sub(lines.len());
    lines.extend(latest_message_lines(session, width, free, theme));
    lines
}

/// Asks whether to delete a session.
fn question_line(item: &PickerItem, width: usize, theme: &Theme) -> Line<'static> {
    let style = theme
        .app_messages
        .style(AppMessageKind::Warning)
        .text_style
        .add_modifier(Modifier::BOLD);
    const QUESTION: &str = "Delete session \"\"? This cannot be undone";
    let name = truncate_to_width(&item.label, width.saturating_sub(QUESTION.len()));
    let question = format!("Delete session \"{name}\"? This cannot be undone");
    Line::styled(question, style)
}

fn key_bar(app: &App) -> KeyBar {
    if pending_session_delete(app).is_some() {
        let keys = [
            Key::main("Y", "delete"),
            Key::main("Any other key", "go back"),
        ];
        return KeyBar::new(keys);
    }
    let is_filtered = app
        .saved_session_picker_state()
        .is_some_and(|state| !state.search_filter.is_empty());
    let mut keys = vec![Key::main("Enter", "load"), Key::new("Del", "delete")];
    if !is_filtered {
        keys.push(Key::new("Type", "to search"));
    }
    keys.push(Key::new("Ctrl+O", "longer excerpt"));
    keys.push(Key::main("Esc", "close"));
    KeyBar::new(keys).message(recent_message(app))
}

pub(super) fn render_session_picker_modal(
    f: &mut Frame,
    app: &App,
    picker: &PickerState,
    space: Rect,
) {
    let theme = &app.ui.theme;
    let question = pending_session_delete(app);
    let footer_height = u16::from(question.is_some());
    let layout = render_detail_modal_frame(f, space, picker, &key_bar(app), footer_height, theme);
    let session_for = |id: &str| app.saved_session_picker_state()?.sessions.get(id);

    let now = Utc::now();
    let row_width = layout.list.width.saturating_sub(LIST_MARKER_WIDTH) as usize;
    let rows = picker
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let session = session_for(&item.id);
            let is_selected = index == picker.selected;
            let row = session_row(&item.label, session, is_selected, row_width, now, theme);
            ListItem::new(row)
        })
        .collect();
    render_detail_list(f, layout.list, rows, picker.selected, theme);

    let Rect { width, height, .. } = layout.detail;
    let detail = match picker.selected_id() {
        Some(id) => session_for(id)
            .map(|session| session_detail_lines(session, width as usize, height as usize, theme))
            .unwrap_or_default(),
        None => vec![Line::from(Span::styled("No matches.", theme.dialog.muted))],
    };
    let background = Style::default().bg(theme.dialog.background);
    f.render_widget(
        Paragraph::new(Text::from(detail)).style(background),
        layout.detail,
    );
    if let Some(item) = question {
        let width = usize::from(layout.footer.width);
        f.render_widget(question_line(item, width, theme), layout.footer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::message::TranscriptRole;
    use crate::core::session_store::SessionExcerpt;
    use chrono::Duration;

    fn message(role: TranscriptRole, text: impl Into<String>) -> ExcerptMessage {
        ExcerptMessage {
            role,
            text: text.into(),
        }
    }

    fn session(latest: Vec<ExcerptMessage>) -> SessionSummary {
        SessionSummary {
            id: "sess".to_string(),
            name: "Trip plan".to_string(),
            provider: "openai".to_string(),
            model: "gpt".to_string(),
            message_count: 12,
            excerpt: SessionExcerpt {
                opening: Some(message(TranscriptRole::User, "Plan a trip to Oslo")),
                latest,
            },
            ..Default::default()
        }
    }

    fn detail_text(session: &SessionSummary, width: usize, height: usize) -> Vec<String> {
        let lines = session_detail_lines(session, width, height, &Theme::dark_default());
        lines.iter().map(Line::to_string).collect()
    }

    #[test]
    fn age_is_relative_for_a_week() {
        let now = Utc::now();
        for (age, expected) in [
            (Duration::seconds(-5), "just now"),
            (Duration::seconds(30), "just now"),
            (Duration::minutes(59), "59m ago"),
            (Duration::hours(23), "23h ago"),
            (Duration::days(6), "6d ago"),
        ] {
            assert_eq!(age_label(now - age, now), expected);
        }
        assert_eq!(age_label(now - Duration::days(30), now).len(), 10);
    }

    #[test]
    fn rows_fit_the_list_and_keep_the_age() {
        let now = Utc::now();
        let mut session = session(Vec::new());
        session.modified_at = now - Duration::hours(2);
        let theme = Theme::dark_default();
        for label in ["Short", &"長い名前".repeat(20)] {
            let row = session_row(label, Some(&session), false, 40, now, &theme).to_string();
            assert_eq!(row.width(), 40);
            assert!(row.ends_with("  2h ago"), "{row}");
        }
    }

    #[test]
    fn detail_shows_opening_and_newest_messages_within_the_pane() {
        let mut latest: Vec<_> = (0..5)
            .map(|n| message(TranscriptRole::User, format!("Question {n}")))
            .collect();
        latest.push(message(TranscriptRole::Assistant, "word ".repeat(300)));
        let session = session(latest);
        for height in 10..40 {
            let lines = detail_text(&session, 40, height);
            assert!(lines.len() <= height, "{height}: {lines:#?}");
            assert!(lines.iter().all(|line| line.trim_end().width() <= 40));
            assert!(lines.last().is_some_and(|line| line.ends_with('…')));
        }
        let lines = detail_text(&session, 40, 24);
        assert!(lines.contains(&"You: Plan a trip to Oslo".to_string()));
        assert!(lines.contains(&"You: Question 4".to_string()), "{lines:#?}");
        assert!(lines.iter().any(|line| line.starts_with("Assistant: word")));
    }

    #[test]
    fn short_pane_has_one_line_per_message() {
        let session = session(vec![
            message(TranscriptRole::User, "Older"),
            message(TranscriptRole::User, "Which museum?"),
            message(TranscriptRole::Assistant, "The Munch museum.\nIt is near."),
        ]);
        let lines = detail_text(&session, 60, 3);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].ends_with("12 messages · openai · gpt"));
        assert_eq!(lines[1], "You: Which museum?");
        assert_eq!(lines[2], "Assistant: The Munch museum.…");
    }
}
