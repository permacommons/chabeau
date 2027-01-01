use super::*;
use crate::ui::theme::Theme;
use ratatui::{backend::TestBackend, layout::Position, Terminal};

fn press(form: &mut Form, code: KeyCode) -> Option<FormOutcome> {
    form.handle_key(&KeyEvent::new(code, KeyModifiers::NONE))
}

fn press_ctrl(form: &mut Form, letter: char) -> Option<FormOutcome> {
    form.handle_key(&KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL))
}

fn type_text(form: &mut Form, text: &str) {
    for c in text.chars() {
        assert_eq!(press(form, KeyCode::Char(c)), None);
    }
}

fn screen(form: &mut Form, width: u16, height: u16) -> (String, Position) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let theme = Theme::dark_default();
    terminal
        .draw(|frame| {
            render_form(
                frame,
                frame.area(),
                form,
                None,
                &theme,
                crate::commands::hint_line,
            )
        })
        .unwrap();
    let position = terminal.get_cursor_position().unwrap();
    let buffer = terminal.backend().buffer();
    let rows = buffer.content.chunks(usize::from(width));
    let rows = rows.map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>());
    (rows.collect::<Vec<_>>().join("\n"), position)
}

fn colors() -> Vec<Choice> {
    ["Red", "Green", "Blue"]
        .map(|label| Choice::new(label.to_lowercase(), label))
        .into()
}

fn submitted(form: &mut Form) -> Vec<(String, FieldValue)> {
    match form.submit() {
        Some(FormOutcome::Submitted(values)) => values,
        other => panic!("expected values, got {other:?}"),
    }
}

/// What is wrong with a value, if anything.
fn value(form: &mut Form) -> String {
    match submitted(form).remove(0).1 {
        FieldValue::Text(text) => text,
        value => panic!("{value:?}"),
    }
}

fn problem(field: Field, text: &str) -> Option<String> {
    let mut field = field;
    field.paste(text);
    field.check();
    field.problem
}

#[test]
fn values_are_edited_checked_and_returned_in_order() {
    let mut form = Form::new("Test")
        .field(Field::text("name", "Name", "").required(true))
        .field(Field::toggle("agree", "Agree", false))
        .field(Field::choice("one", "One", colors(), Some("green")))
        .field(Field::choices("many", "Many", colors(), &["blue".into()]))
        .field(Field::text("empty", "Empty", ""))
        .field(Field::number("n", "Number", None).range(false, None, None));

    press(&mut form, KeyCode::Enter);
    assert_eq!(form.focus, 1);
    assert_eq!(form.fields[0].problem.as_deref(), Some("This is required"));
    assert_eq!(press_ctrl(&mut form, 's'), None);
    assert_eq!(form.focus, 0, "the first problem gets the focus");
    type_text(&mut form, "Ada");
    assert_eq!(form.fields[0].problem, None);

    press(&mut form, KeyCode::Down);
    press(&mut form, KeyCode::Char(' '));
    press(&mut form, KeyCode::Tab);
    press(&mut form, KeyCode::Right);
    press(&mut form, KeyCode::Enter);
    press(&mut form, KeyCode::Char(' '));
    press(&mut form, KeyCode::BackTab);
    assert_eq!(form.focus, 2);
    press(&mut form, KeyCode::BackTab);
    press(&mut form, KeyCode::BackTab);
    press(&mut form, KeyCode::BackTab);
    assert_eq!(form.focus, 5, "goes round");
    type_text(&mut form, "2.5");

    let expected = [
        ("name", FieldValue::Text("Ada".into())),
        ("agree", FieldValue::Bool(true)),
        ("one", FieldValue::Choice("blue".into())),
        (
            "many",
            FieldValue::Choices(vec!["red".into(), "blue".into()]),
        ),
        (
            "n",
            FieldValue::Number(serde_json::Number::from_f64(2.5).unwrap()),
        ),
    ];
    let expected = expected.map(|(id, value)| (id.to_owned(), value)).to_vec();
    let outcome = press(&mut form, KeyCode::Enter);
    assert_eq!(outcome, Some(FormOutcome::Submitted(expected)));
}

#[test]
fn optional_choices_can_be_removed_again() {
    let field = |required| Field::choice("c", "Color", colors(), None).required(required);
    let mut form = Form::new("Test").field(field(false));
    assert_eq!(submitted(&mut form), []);
    press(&mut form, KeyCode::Char('b'));
    let blue = vec![("c".to_owned(), FieldValue::Choice("blue".into()))];
    assert_eq!(submitted(&mut form), blue);
    press(&mut form, KeyCode::Right);
    assert_eq!(submitted(&mut form), []);

    let mut form = Form::new("Test").field(field(true));
    assert_eq!(form.submit(), None);
    for _ in 0..4 {
        press(&mut form, KeyCode::Right);
        assert_eq!(submitted(&mut form).len(), 1);
    }
}

#[test]
fn formats_and_limits_are_checked() {
    let formats = [
        (TextFormat::Email, "ada@example.com", "ada@"),
        (TextFormat::Uri, "https://example.com/a?b", "example.com"),
        (TextFormat::Date, "2024-02-29", "2023-02-29"),
        (
            TextFormat::DateTime,
            "2024-02-29T10:00:00+01:00",
            "2024-02-29",
        ),
        (TextFormat::PlainId, "my-server_2", "My server"),
        (TextFormat::PlainId, "zoë-日本", "Zoë"),
        (
            TextFormat::WebAddress,
            "http://localhost:1234/v1",
            "localhost:1234/v1",
        ),
        (
            TextFormat::WebAddress,
            "https://example.com",
            "ftp://example.com",
        ),
    ];
    for (format, good, bad) in formats {
        let field = || Field::text("t", "Text", "").format(Some(format));
        assert_eq!(problem(field(), good), None);
        assert!(
            problem(field(), bad).unwrap().starts_with("Enter a"),
            "{bad}"
        );
        assert_eq!(problem(field(), ""), None);
    }

    let text = || Field::text("t", "Text", "").length(Some(2), Some(3));
    assert_eq!(problem(text(), "äö"), None);
    let too_long = problem(text(), "abcd");
    assert_eq!(too_long.as_deref(), Some("Enter 2 to 3 characters, not 4"));

    let number = |integer| Field::number("n", "Number", None).range(integer, Some(1.0), None);
    assert_eq!(problem(number(true), "7"), None);
    assert_eq!(problem(number(false), "1.5"), None);
    assert_eq!(
        problem(number(true), "1.5").as_deref(),
        Some("Enter a whole number")
    );
    assert_eq!(
        problem(number(false), "0").as_deref(),
        Some("Enter a number, at least 1")
    );
    assert_eq!(
        problem(number(false), "nan").as_deref(),
        Some("Enter a number")
    );

    let choices = |values: &[String]| {
        let field = Field::choices("c", "Colors", colors(), values);
        let mut field = field.length(Some(2), Some(2)).required(true);
        field.check();
        field.problem
    };
    assert_eq!(
        choices(&["red".into()]).as_deref(),
        Some("Select exactly 2")
    );
    assert_eq!(choices(&["red".into(), "blue".into()]), None);
}

#[test]
fn numbers_keep_their_form() {
    let number = |text: &str| {
        let value = Some(text.parse().unwrap());
        let mut form = Form::new("Test").field(Field::number("n", "Number", value));
        let FieldValue::Number(number) = submitted(&mut form).remove(0).1 else {
            panic!("expected a number");
        };
        number.to_string()
    };
    for text in ["42", "-3", "3.14", "9007199254740993"] {
        assert_eq!(number(text), text);
    }
}

#[test]
fn forms_can_be_closed_in_different_ways() {
    let mut form = Form::new("Test").field(Field::text("t", "Text", ""));
    assert_eq!(
        press_ctrl(&mut form, 'd'),
        None,
        "there is nothing to decline"
    );
    let mut form = form.decline_label("decline");
    assert_eq!(press_ctrl(&mut form, 'd'), Some(FormOutcome::Declined));
    assert_eq!(press(&mut form, KeyCode::Esc), Some(FormOutcome::Cancelled));
    assert_eq!(press(&mut form, KeyCode::Char('d')), None);
    assert_eq!(value(&mut form), "d");

    let form = Form::new("Test").shortcut('o', "open");
    let mut form = form.submit_label(None).decline_label("decline");
    assert_eq!(press(&mut form, KeyCode::Enter), None);
    assert_eq!(
        press(&mut form, KeyCode::Char('O')),
        Some(FormOutcome::Shortcut('o'))
    );
    assert_eq!(press(&mut form, KeyCode::Char('x')), None);
    assert_eq!(
        press(&mut form, KeyCode::Char('d')),
        Some(FormOutcome::Declined)
    );
    for code in [KeyCode::Tab, KeyCode::BackTab, KeyCode::Up, KeyCode::Down] {
        assert_eq!(press(&mut form, code), None);
    }

    let mut form = Form::new("Test");
    assert_eq!(
        press(&mut form, KeyCode::Enter),
        Some(FormOutcome::Submitted(vec![]))
    );
}

#[test]
fn form_shows_values_help_and_problems() {
    let mut form = Form::new("Server asks")
        .text("Please fill this in.")
        .field(Field::text("name", "Name", "Ada").required(true))
        .field(
            Field::text("mail", "Email", "ada@")
                .format(Some(TextFormat::Email))
                .description("Never shared"),
        )
        .field(Field::choices("many", "Many", colors(), &["red".into()]))
        .decline_label("decline");
    let (text, cursor) = screen(&mut form, 80, 24);
    for part in [
        "Server asks",
        "Please fill this in.",
        "› Name *  Ada",
        "  Email   ada@",
        "[x] Red  [ ] Green  [ ] Blue",
        "Enter next  Ctrl+S send  Ctrl+D decline  Alt+Enter new line  Esc cancel",
    ] {
        assert!(text.contains(part), "{part} is missing:\n{text}");
    }
    let row = text
        .lines()
        .position(|line| line.contains("› Name"))
        .unwrap();
    let line = text.lines().nth(row).unwrap();
    let column = line.chars().position(|c| c == 'A').unwrap() + 3;
    assert_eq!(cursor, Position::new(column as u16, row as u16));

    press(&mut form, KeyCode::Tab);
    let (text, _) = screen(&mut form, 80, 24);
    assert!(text.contains("Never shared"), "{text}");
    press(&mut form, KeyCode::Tab);
    let (text, _) = screen(&mut form, 80, 24);
    assert!(text.contains("Enter an email address"), "{text}");
    assert!(text.contains("Enter send"), "{text}");
}

#[test]
fn long_forms_start_at_the_top_and_follow_the_focus() {
    let paragraph = (0..20).map(|n| format!("Line {n}\n")).collect::<String>();
    let mut form = Form::new("Test").text(&paragraph);
    for n in 0..20 {
        form = form.field(Field::text(n.to_string(), format!("Field {n}"), ""));
    }
    let (text, _) = screen(&mut form, 60, 16);
    assert!(
        text.contains("Line 0 ") && text.contains("↓ more"),
        "{text}"
    );
    assert!(!text.contains("↑ more"));
    press(&mut form, KeyCode::PageDown);
    let (text, _) = screen(&mut form, 60, 16);
    assert!(
        text.contains("Line 6 ") && text.contains("↑ more"),
        "{text}"
    );
    for n in 0..20 {
        type_text(&mut form, "x");
        let (text, _) = screen(&mut form, 60, 16);
        assert!(text.contains(&format!("› Field {n} ")), "{n}:\n{text}");
        press(&mut form, KeyCode::Tab);
    }
    let (text, _) = screen(&mut form, 60, 16);
    assert!(text.contains("› Field 0 "), "{text}");
}

#[test]
fn small_terminals_do_not_break_forms() {
    let mut form = Form::new("Test")
        .text("Some text that is longer than a line")
        .field(Field::text(
            "a",
            "A label that takes a lot of space",
            "A long value of a field",
        ))
        .field(Field::choices("b", "Colors", colors(), &[]));
    let (text, _) = screen(&mut form, 34, 20);
    assert!(text.contains("› A label that takes a lot "), "{text}");
    for width in 0..40 {
        for height in 0..12 {
            screen(&mut form, width.max(1), height.max(1));
        }
    }
}

#[test]
fn text_from_elsewhere_cannot_hide_anything() {
    let form = Form::new("a\u{202e}b\nc").text("x\u{1b}[31my\u{200b}z");
    assert_eq!(form.title(), "ab c");
    assert_eq!(form.notes[0].text, "x[31myz");
}

#[test]
fn fields_taller_than_the_window_show_what_keys_act_on() {
    let choices = (1..=60).map(|i| Choice::new(i.to_string(), format!("Option {i:02}")));
    let mut form = Form::new("Test")
        .field(Field::choices("many", "Many", choices.collect(), &[]))
        .field(Field::text("long", "Long", &"word ".repeat(200)));
    assert!(screen(&mut form, 50, 16).0.contains("Option 01"));
    for number in 2..=60 {
        press(&mut form, KeyCode::Right);
        let (text, _) = screen(&mut form, 50, 16);
        assert!(text.contains(&format!("Option {number:02}")), "{text}");
    }
    press(&mut form, KeyCode::Tab);
    press_ctrl(&mut form, 'a');
    for motion in [KeyCode::Home, KeyCode::End] {
        form.handle_key(&KeyEvent::new(motion, KeyModifiers::CONTROL));
        let (text, cursor) = screen(&mut form, 50, 16);
        let row = text.lines().nth(usize::from(cursor.y)).unwrap();
        assert!(cursor.y > 0 && row.contains("word"), "{cursor:?}\n{text}");
    }
}

#[test]
fn typing_finds_choices() {
    let labels = ["Option 4", "Option 43", "Option 437", "Oslo", "Paris"];
    let choices = || labels.map(|label| Choice::new(label, label)).to_vec();
    let mut form = Form::new("Test")
        .field(Field::choice("one", "One", choices(), None))
        .field(Field::choices("many", "Many", choices(), &[]));
    type_text(&mut form, "option 437");
    press(&mut form, KeyCode::Tab);
    type_text(&mut form, "os p ");
    let expected = [
        ("one".into(), FieldValue::Choice("Option 437".into())),
        (
            "many".into(),
            FieldValue::Choices(vec!["Oslo".into(), "Paris".into()]),
        ),
    ];
    assert_eq!(submitted(&mut form), expected);
}

#[test]
fn long_help_keeps_the_keys_and_shows_what_is_missing() {
    let choices = (1..=60).map(|i| Choice::new(i.to_string(), format!("Option {i:02}")));
    let field = Field::choice("one", "One", choices.collect(), None);
    let mut form = Form::new("Test").field(field.description(&"Long description. ".repeat(50)));
    let (text, _) = screen(&mut form, 60, 20);
    assert!(text.contains("One of: Option 01"), "{text}");
    assert_eq!(text.matches(" …").count(), 2, "{text}");
}

#[test]
fn text_fields_edit_like_the_main_input() {
    let press_shift = |form: &mut Form, code| {
        form.handle_key(&KeyEvent::new(code, KeyModifiers::SHIFT));
    };
    let mut form = Form::new("Test").field(Field::text("name", "Name", ""));
    type_text(&mut form, "one two three");
    press_ctrl(&mut form, 'z');
    assert_eq!(value(&mut form), "one two");
    press_ctrl(&mut form, 'z');
    press_ctrl(&mut form, 'y');
    assert_eq!(value(&mut form), "one two");

    // Leaving a selection lands on its edge.
    for _ in 0..3 {
        press_shift(&mut form, KeyCode::Left);
    }
    press(&mut form, KeyCode::Right);
    type_text(&mut form, "!");
    assert_eq!(value(&mut form), "one two!");

    form.paste("\r\n\u{1b}x\ty");
    assert_eq!(value(&mut form), "one two!\nx    y");
}

#[test]
fn home_and_end_stay_in_the_line_on_screen() {
    let mut form = Form::new("Test").field(Field::text("long", "Long", &"word ".repeat(30)));
    press(&mut form, KeyCode::Left);
    let (_, before) = screen(&mut form, 50, 16);
    press(&mut form, KeyCode::Home);
    let (_, home) = screen(&mut form, 50, 16);
    press(&mut form, KeyCode::End);
    let (_, end) = screen(&mut form, 50, 16);
    assert!(before.y > 0 && home.x < before.x && end.x > before.x);
    assert_eq!((home.y, end.y), (before.y, before.y));
}

fn press_alt_enter(form: &mut Form) {
    form.handle_key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
}

#[test]
fn texts_can_have_several_lines() {
    let mut form = Form::new("Test")
        .field(Field::text("story", "Story", ""))
        .field(Field::text("mail", "Email", "").format(Some(TextFormat::Email)));
    screen(&mut form, 60, 24);
    type_text(&mut form, "one");
    press_alt_enter(&mut form);
    type_text(&mut form, "two");
    press_ctrl(&mut form, 'j');
    let (text, _) = screen(&mut form, 80, 24);
    let keys = "Alt+Enter new line  Ctrl+T editor";
    assert!(text.contains(keys), "{text}");
    screen(&mut form, 60, 24);

    // Down only leaves the field at the last line, and Up only at the first one.
    press(&mut form, KeyCode::Up);
    press(&mut form, KeyCode::Up);
    type_text(&mut form, "1");
    press(&mut form, KeyCode::Up);
    assert_eq!(form.focus, 0);
    for expected in [0, 0, 1] {
        press(&mut form, KeyCode::Down);
        assert_eq!(form.focus, expected);
    }

    // A format leaves no room for line breaks.
    form.paste("a@b\n");
    press_alt_enter(&mut form);
    let (text, _) = screen(&mut form, 60, 24);
    assert!(!text.contains("Alt+Enter=new line"), "{text}");
    assert_eq!(form.focus, 1);
    let values = submitted(&mut form);
    assert_eq!(values[0].1, FieldValue::Text("1one\ntwo\n".into()));
    assert_eq!(values[1].1, FieldValue::Text("a@b".into()));
}

#[test]
fn moving_with_modifiers_stays_in_a_text() {
    let mut form = Form::new("Test")
        .field(Field::text("a", "A", "one"))
        .field(Field::text("b", "B", "two\nthree"));
    screen(&mut form, 60, 24);
    press(&mut form, KeyCode::Down);
    for (code, modifiers) in [
        (KeyCode::Up, KeyModifiers::SHIFT),
        (KeyCode::Up, KeyModifiers::SHIFT),
        (KeyCode::Down, KeyModifiers::CONTROL),
        (KeyCode::Down, KeyModifiers::CONTROL),
    ] {
        form.handle_key(&KeyEvent::new(code, modifiers));
        assert_eq!(form.focus, 1);
    }

    // A selection doesn't hold back the focus.
    press_ctrl(&mut form, 'a');
    form.select_all();
    press(&mut form, KeyCode::Down);
    press(&mut form, KeyCode::Up);
    press(&mut form, KeyCode::Up);
    assert_eq!(form.focus, 0);
}

#[test]
fn long_texts_scroll_in_their_field() {
    let story: Vec<_> = (1..=30).map(|i| format!("line {i:02}")).collect();
    let mut form = Form::new("Test")
        .field(Field::text("story", "Story", &story.join("\n")))
        .field(Field::toggle("sure", "Sure", true));
    let (text, cursor) = screen(&mut form, 60, 24);
    assert!(text.contains("lines 23–30 of 30"), "{text}");
    assert!(
        !text.contains("line 22") && text.contains("[x] yes"),
        "{text}"
    );
    let row =
        |text: &str, cursor: Position| text.lines().nth(usize::from(cursor.y)).unwrap().to_owned();
    assert!(row(&text, cursor).contains("line 30"), "{text}");

    for _ in 0..10 {
        press(&mut form, KeyCode::Up);
    }
    let (text, cursor) = screen(&mut form, 60, 24);
    assert!(row(&text, cursor).contains("line 20"), "{text}");
    assert!(text.contains("lines 20–27 of 30"), "{text}");

    // Without the focus, it shows how the text starts.
    press(&mut form, KeyCode::Tab);
    let (text, _) = screen(&mut form, 60, 24);
    assert!(text.contains("lines 1–8 of 30"), "{text}");
}

#[test]
fn closing_a_form_with_changes_takes_a_second_esc() {
    let mut form = Form::new("Test")
        .field(Field::text("name", "Name", "Ada"))
        .field(Field::choices("many", "Many", colors(), &[]))
        .decline_label("delete")
        .decline_question("Delete it?");
    type_text(&mut form, "m");
    assert_eq!(press(&mut form, KeyCode::Esc), None);
    let (text, _) = screen(&mut form, 60, 20);
    assert!(text.contains("Discard your changes?"), "{text}");
    assert!(
        text.contains("Esc discard  Any other key go back"),
        "{text}"
    );

    // Another key only goes back.
    assert_eq!(press(&mut form, KeyCode::Char('x')), None);
    let (text, _) = screen(&mut form, 60, 20);
    assert!(
        text.contains("Adam ") && !text.contains("Discard"),
        "{text}"
    );
    press(&mut form, KeyCode::Esc);
    form.paste("!");
    assert_eq!(press(&mut form, KeyCode::Esc), None);
    assert_eq!(press(&mut form, KeyCode::Esc), Some(FormOutcome::Cancelled));

    // Without changes, there is nothing to ask.
    press(&mut form, KeyCode::Backspace);
    press(&mut form, KeyCode::Backspace);
    let mut unchanged = form.clone();
    let outcome = press(&mut unchanged, KeyCode::Esc);
    assert_eq!(outcome, Some(FormOutcome::Cancelled));
    press(&mut form, KeyCode::Tab);
    press(&mut form, KeyCode::Char(' '));
    assert_eq!(press(&mut form, KeyCode::Esc), None);
}

#[test]
fn declining_can_take_a_second_key() {
    let mut form = Form::new("Test")
        .field(Field::text("name", "Name", "Ada"))
        .decline_label("delete")
        .decline_question("Delete it?");
    assert_eq!(press_ctrl(&mut form, 'd'), None);
    let (text, _) = screen(&mut form, 60, 20);
    assert!(text.contains("Delete it?"), "{text}");
    assert!(text.contains("Ctrl+D delete"), "{text}");
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('d')] {
        assert_eq!(press(&mut form, code), None);
        assert_eq!(press_ctrl(&mut form, 'd'), None, "{code:?}");
    }
    assert_eq!(press_ctrl(&mut form, 'd'), Some(FormOutcome::Declined));
}

#[test]
fn texts_can_be_replaced() {
    let mut form = Form::new("Test").field(Field::text("bio", "Bio", "one"));
    form.replace_text("one\n");
    assert!(!form.is_changed(), "editors end the last line");
    form.replace_text("one\r\ntwo\n");
    assert_eq!(value(&mut form), "one\ntwo");
    form.replace_text("\n");
    assert_eq!(submitted(&mut form), []);
    press_ctrl(&mut form, 'z');
    assert_eq!(value(&mut form), "one\ntwo");

    let date = Field::text("date", "Date", "").format(Some(TextFormat::Date));
    let mut form = Form::new("Test").field(date);
    form.replace_text("2026-12-31\n");
    assert_eq!(value(&mut form), "2026-12-31");
}

#[test]
fn fields_are_only_asked_for_with_their_choice_and_can_be_hidden() {
    let text = |id: &str, label: &str| Field::text(id, label, "").one_line();
    let mut form = Form::new("Test")
        .field(Field::choice("c", "Color", colors(), None).required(true))
        .field(text("a", "Shade").required(true).only_with("c", &["red"]))
        .section("More", false)
        .field(
            text("b", "Secret one")
                .format(Some(TextFormat::PlainId))
                .only_with("c", &["red"]),
        );
    let (before, _) = screen(&mut form, 60, 20);
    assert!(!before.contains("Shade") && !before.contains("More"));
    // Enter doesn't stop at fields that aren't there.
    press(&mut form, KeyCode::Char('g'));
    let green = ("c".to_owned(), FieldValue::Choice("green".into()));
    assert_eq!(
        press(&mut form, KeyCode::Enter),
        Some(FormOutcome::Submitted(vec![green.clone()]))
    );

    press(&mut form, KeyCode::Left);
    let (closed, _) = screen(&mut form, 60, 20);
    assert!(closed.contains("▸ More") && closed.contains("Secret one"));
    press(&mut form, KeyCode::Down);
    type_text(&mut form, "dark");
    press(&mut form, KeyCode::Down);
    press(&mut form, KeyCode::Char(' '));
    assert!(screen(&mut form, 60, 20).0.contains("▾ More"));
    press(&mut form, KeyCode::Down);
    type_text(&mut form, "A b");
    press(&mut form, KeyCode::Tab);
    assert_eq!(form.focus, 0, "goes round");
    press(&mut form, KeyCode::BackTab);
    assert_eq!(form.focus, 3);
    press(&mut form, KeyCode::Up);
    press(&mut form, KeyCode::Left);
    press(&mut form, KeyCode::BackTab);
    assert_eq!(form.focus, 1);

    // Hidden values count, and a problem with one brings it back.
    assert_eq!(press_ctrl(&mut form, 's'), None);
    assert_eq!(form.focus, 3);
    assert!(screen(&mut form, 60, 20).0.contains("▾ More"));
    // Without their choice, they don't matter.
    form.set_focus(0);
    press(&mut form, KeyCode::Right);
    assert_eq!(submitted(&mut form), [green]);
}

#[test]
fn secrets_are_never_shown_or_copied() {
    let mut form = Form::new("Test").field(Field::secret("k", "Key", "", true).required(true));
    assert!(screen(&mut form, 60, 10)
        .0
        .contains("stored, type to replace"));
    assert_eq!(submitted(&mut form), [], "the stored one stays");

    form.paste("  hunter2\n");
    form.select_all();
    let (text, _) = screen(&mut form, 60, 10);
    assert!(text.contains("•••••••") && !text.contains("hunter2"));
    assert!(form.hides_text());
    assert_eq!(form.take_selection(true), None);
    let values = submitted(&mut form);
    assert!(!format!("{values:?}").contains("hunter2"));
    assert_eq!(values[0].1, FieldValue::Secret(Secret("hunter2".into())));

    let mut form = Form::new("Test").field(Field::secret("k", "Key", "", false).required(true));
    assert_eq!(form.submit(), None);
}

#[test]
fn the_cursor_in_a_secret_is_where_it_is_in_the_text() {
    let mut form = Form::new("Test").field(Field::secret("k", "Key", "äbc", false));
    let (_, end) = screen(&mut form, 60, 10);
    press(&mut form, KeyCode::Left);
    press(&mut form, KeyCode::Left);
    let (_, position) = screen(&mut form, 60, 10);
    assert_eq!(position.x + 2, end.x);
}

#[test]
fn links_are_clickable_and_scroll_along() {
    use crate::ui::osc_state::{set_render_state, take_render_state};
    let text = vec!["word"; 60].join("\n");
    let target = "https://a.example/x?long=1";
    let mut form = Form::new("Test").link("a.example/x…", target).text(&text);
    set_render_state(Default::default());
    let (drawn, _) = screen(&mut form, 60, 20);
    let links = take_render_state().spans;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].href.href(), target);
    let line = drawn.lines().nth(usize::from(links[0].y)).unwrap();
    let (start, end) = links[0].x_range.clone().into_inner();
    let shown = line
        .chars()
        .skip(start.into())
        .take((end - start + 1).into());
    assert_eq!(shown.collect::<String>(), "a.example/x…");

    form.handle_key(&KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    set_render_state(Default::default());
    screen(&mut form, 60, 20);
    assert!(take_render_state().spans.is_empty());
}
