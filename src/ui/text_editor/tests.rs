use super::*;
use ratatui::style::{Color, Modifier, Style};
use CursorMotion::*;
use InputEdit::*;

const WIDE: Viewport = Viewport { width: 80, page: 3 };

/// An editor for a text in which `|` marks the cursor.
fn editor(marked: &str) -> TextEditor {
    let cursor = marked.find('|').expect("a cursor");
    let mut editor = TextEditor::new(marked.replacen('|', "", 1));
    editor.set_cursor(cursor);
    editor
}

fn with_image(marked: &str) -> TextEditor {
    let mut editor = editor(marked);
    editor.set_placeholders(vec!["[Image #1]".into()]);
    editor
}

fn marked(editor: &TextEditor) -> String {
    let mut text = editor.text().to_string();
    text.insert(editor.cursor(), '|');
    text
}

fn to(motion: CursorMotion) -> InputEdit {
    let select = false;
    InputEdit::Move { motion, select }
}

fn selecting(motion: CursorMotion) -> InputEdit {
    let select = true;
    InputEdit::Move { motion, select }
}

fn width(width: usize) -> Viewport {
    Viewport { width, page: 3 }
}

fn type_text(editor: &mut TextEditor, text: &str) {
    for c in text.chars() {
        editor.apply(Insert(c), WIDE);
    }
}

#[track_caller]
fn check(before: &str, edits: &[InputEdit], viewport: Viewport, after: &str) {
    let mut editor = with_image(before);
    for edit in edits {
        editor.apply(*edit, viewport);
    }
    assert_eq!(marked(&editor), after, "{edits:?} in {before:?}");
}

#[test]
fn moves_by_word_and_paragraph() {
    for (before, motion, after) in [
        ("one  two|", WordLeft, "one  |two"),
        ("one  |two", WordLeft, "|one  two"),
        ("one\n  |two", WordLeft, "one|\n  two"),
        ("a.b_c|", WordLeft, "a.|b_c"),
        ("|one  two", WordRight, "one  |two"),
        ("one |two\nthree", WordRight, "one two\n|three"),
        ("|one", WordRight, "one|"),
        ("one\n\ntwo\nth|ree", ParagraphUp, "one\n\ntw|o\nthree"),
        ("one\n\nt|wo", ParagraphUp, "o|ne\n\ntwo"),
        (
            "on|e\n\ntwo\n\nthree",
            ParagraphDown,
            "one\n\ntw|o\n\nthree",
        ),
        ("one\nt|wo\nx", ParagraphDown, "one\ntwo\nx|"),
        ("on|e\ntwo", TextEnd, "one\ntwo|"),
        ("one\ntw|o", TextStart, "|one\ntwo"),
    ] {
        check(before, &[to(motion)], WIDE, after);
    }
}

#[test]
fn deletes_words_and_lines() {
    for (before, edit, after) in [
        ("|abc", DeleteBack, "|abc"),
        ("abc|", DeleteForward, "abc|"),
        ("one\n|two", DeleteBack, "one|two"),
        ("one|\ntwo", DeleteForward, "one|two"),
        ("one two |", DeleteWordBack, "one |"),
        ("one\n  |two", DeleteWordBack, "one\n|two"),
        ("one\n|two", DeleteWordBack, "one|two"),
        ("one| two three", DeleteWordForward, "one| three"),
        ("one|\ntwo", DeleteWordForward, "one|two"),
        ("one\ntwo |three", DeleteToLineStart, "one\n|three"),
        ("one\n|two", DeleteToLineStart, "one|two"),
        ("o|ne\ntwo", DeleteToLineEnd, "o|\ntwo"),
        ("one|\ntwo", DeleteToLineEnd, "one|two"),
        ("one|", DeleteToLineEnd, "one|"),
    ] {
        check(before, &[edit], WIDE, after);
    }
}

#[test]
fn visible_characters_stay_whole() {
    let family = "👨\u{200d}👩\u{200d}👧";
    let text = format!("a{family}|e\u{301}");
    check(&text, &[to(Left)], WIDE, &format!("a|{family}e\u{301}"));
    check(&text, &[to(Right)], WIDE, &format!("a{family}e\u{301}|"));
    check(&text, &[DeleteBack], WIDE, "a|e\u{301}");
    check(&text, &[DeleteForward], WIDE, &format!("a{family}|"));

    let mut editor = TextEditor::new(family);
    editor.set_cursor(5);
    assert_eq!(editor.cursor(), 0);
    editor.set_cursor(usize::MAX);
    assert_eq!(editor.cursor(), family.len());
}

#[test]
fn placeholders_count_as_one_character() {
    let (before, after) = ("a |[Image #1] b", "a [Image #1]| b");
    check(before, &[to(Right)], WIDE, after);
    check(after, &[to(Left)], WIDE, before);
    check(before, &[DeleteForward], WIDE, "a | b");
    check(after, &[DeleteBack], WIDE, "a | b");
    check(after, &[DeleteWordBack], WIDE, "a | b");
    check(before, &[DeleteWordForward], WIDE, "a | b");
    check(after, &[to(WordLeft)], WIDE, before);
    check(before, &[to(WordRight)], WIDE, after);
    check(after, &[DeleteBack, Undo], WIDE, after);
}

#[test]
fn moves_by_lines_as_wrapped() {
    for (before, motions, after) in [
        ("abcdef|gh", &[Up][..], "a|bcdefgh"),
        ("abcdef|gh", &[Up, Down], "abcdef|gh"),
        ("|abcdefgh", &[Down], "abcde|fgh"),
        ("abcdefgh|", &[Up], "abc|defgh"),
        ("ab|cdefgh", &[LineEnd], "abcde|fgh"),
        ("ab|cdefgh", &[LineEnd, LineStart], "|abcdefgh"),
        ("ab|cdefgh", &[LineEnd, Down], "abcdefgh|"),
        ("abcd\n\nabcd|", &[Up], "abcd\n|\nabcd"),
        ("abcd\n\nabcd|", &[Up, Up], "abcd|\n\nabcd"),
        ("abcd\n|\nabcd", &[LineStart, LineEnd], "abcd\n|\nabcd"),
        ("a\nb\nc\nd\ne|", &[PageUp], "a\nb|\nc\nd\ne"),
        ("a\nb|\nc\nd\ne", &[PageUp], "a|\nb\nc\nd\ne"),
        ("|a\nb\nc\nd\ne", &[PageDown], "a\nb\nc\n|d\ne"),
    ] {
        let edits: Vec<_> = motions.iter().copied().map(to).collect();
        check(before, &edits, width(5), after);
    }
}

#[test]
fn the_cursor_can_rest_at_the_end_of_a_split_line() {
    let mut editor = editor("ab|cdefgh");
    editor.apply(to(LineEnd), width(5));
    assert_eq!((editor.cursor(), editor.cursor_place(5)), (5, (0, 5)));
    editor.apply(to(LineStart), width(5));
    editor.set_cursor(5);
    assert_eq!(editor.cursor_place(5), (1, 0));
}

#[test]
fn reports_whether_a_command_made_a_difference() {
    let mut editor = editor("on|e\ntwo");
    for (edit, expected) in [
        (to(Up), false),
        (to(Down), true),
        (to(Down), false),
        (Undo, false),
        (Insert('x'), true),
        (Undo, true),
        (Redo, true),
        (to(TextStart), true),
        (DeleteBack, false),
        (selecting(Right), true),
    ] {
        assert_eq!(editor.apply(edit, WIDE), expected, "{edit:?}");
    }
}

#[test]
fn selections_grow_and_are_left_at_their_edges() {
    let mut editor = editor("abc|def");
    editor.apply(selecting(Left), WIDE);
    editor.apply(selecting(Left), WIDE);
    assert_eq!(editor.selected_text(), Some("bc"));
    editor.apply(to(Right), WIDE);
    assert_eq!((editor.selection(), editor.cursor()), (None, 3));

    editor.apply(selecting(Right), WIDE);
    editor.apply(selecting(Left), WIDE);
    assert_eq!(editor.selection(), None, "nothing is selected any more");

    editor.select_all();
    assert_eq!(editor.selection(), Some(0..6));
    editor.apply(to(Left), WIDE);
    assert_eq!(editor.cursor(), 0);
}

#[test]
fn replacing_a_selection_is_one_step() {
    let mut editor = editor("one two|");
    editor.apply(selecting(WordLeft), WIDE);
    type_text(&mut editor, "3");
    assert_eq!(marked(&editor), "one 3|");
    editor.apply(Undo, WIDE);
    assert_eq!(marked(&editor), "one two|");
    editor.apply(Redo, WIDE);
    assert_eq!(marked(&editor), "one 3|");
}

#[test]
fn undo_goes_back_by_word() {
    let mut editor = TextEditor::default();
    type_text(&mut editor, "one two  three");
    for expected in ["one two", "one", "", ""] {
        editor.apply(Undo, WIDE);
        assert_eq!(editor.text(), expected);
    }
    for expected in ["one", "one two", "one two  three"] {
        editor.apply(Redo, WIDE);
        assert_eq!(editor.text(), expected);
    }

    editor.apply(Undo, WIDE);
    type_text(&mut editor, "!");
    assert!(!editor.apply(Redo, WIDE), "typing ends redo");
    assert_eq!(editor.text(), "one two!");
}

#[test]
fn moving_or_pasting_starts_a_new_step() {
    let mut editor = TextEditor::default();
    type_text(&mut editor, "ab");
    editor.apply(to(Left), WIDE);
    type_text(&mut editor, "c");
    editor.insert("de");
    for expected in ["acb", "ab", ""] {
        editor.apply(Undo, WIDE);
        assert_eq!(editor.text(), expected);
    }
}

#[test]
fn setting_the_text_forgets_the_old_one() {
    let mut editor = with_image("|x");
    editor.insert("y");
    editor.select_all();
    editor.set_text("new [Image #1]");
    assert_eq!((editor.cursor(), editor.selection()), (14, None));
    assert!(!editor.apply(Undo, WIDE));
    assert_eq!(editor.placeholder_ranges(), vec![4..14]);
}

#[test]
fn layouts_are_reused_until_the_text_changes() {
    let mut editor = editor("one| two");
    let layout = editor.layout(5);
    editor.apply(selecting(Right), width(5));
    assert!(Arc::ptr_eq(&layout, &editor.layout(5)));
    assert!(!Arc::ptr_eq(&layout, &editor.layout(6)));

    let layout = editor.layout(5);
    editor.insert("x");
    assert!(!Arc::ptr_eq(&layout, &editor.layout(5)));
}

#[test]
fn scrolls_no_further_than_needed() {
    let mut editor = editor("0\n1\n2\n3\n4\n5|");
    assert_eq!(editor.scroll_to_cursor(0, 10, 3), 3);
    editor.set_cursor(6);
    assert_eq!(editor.scroll_to_cursor(3, 10, 3), 3);
    editor.set_cursor(2);
    assert_eq!(editor.scroll_to_cursor(3, 10, 3), 1);
    assert_eq!(editor.scroll_to_cursor(1, 10, 20), 0);
}

#[test]
fn lines_show_the_selection_and_placeholders() {
    let mut editor = with_image("a|b [Image #1]\n\nc");
    let styles = EditorStyles {
        text: Style::new().fg(Color::White),
        selection: Style::new().add_modifier(Modifier::REVERSED),
        placeholder: Style::new().fg(Color::Blue),
    };
    for motion in [LineEnd, Down, Down] {
        editor.apply(selecting(motion), WIDE);
    }
    let parts = |line: &ratatui::text::Line| -> Vec<(String, bool, bool)> {
        let part = |span: &ratatui::text::Span| {
            (
                span.content.to_string(),
                span.style.add_modifier.contains(Modifier::REVERSED),
                span.style.fg == Some(Color::Blue),
            )
        };
        line.spans.iter().map(part).collect()
    };
    let lines = editor.lines(80, 0..3, &styles);
    assert_eq!(
        parts(&lines[0]),
        [
            ("a".into(), false, false),
            ("b ".into(), true, false),
            ("[Image #1]".into(), true, true),
            (" ".into(), true, false),
        ]
    );
    assert_eq!(parts(&lines[1]), [(" ".into(), true, false)]);
    assert_eq!(parts(&lines[2]), [("c".into(), true, false)]);
    assert_eq!(editor.lines(80, 1..2, &styles).len(), 1);
}

#[test]
fn any_edits_can_be_undone_and_keep_the_cursor_in_place() {
    use unicode_segmentation::UnicodeSegmentation;

    let motions = [
        Left,
        Right,
        WordLeft,
        WordRight,
        Up,
        Down,
        PageUp,
        PageDown,
        LineStart,
        LineEnd,
        ParagraphUp,
        ParagraphDown,
        TextStart,
        TextEnd,
    ];
    let deletions = [
        DeleteBack,
        DeleteForward,
        DeleteWordBack,
        DeleteWordForward,
        DeleteToLineStart,
        DeleteToLineEnd,
    ];
    let inserted = [
        "a",
        " ",
        "\n",
        ".",
        "日。",
        "👨\u{200d}👩\u{200d}👧",
        "e\u{301}",
        "[Image #1]",
    ];
    for seed in 1..=50u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut pick = |count: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as usize % count
        };
        let start = "one  two\n\n👍🏽 [Image #1] three";
        let mut editor = with_image(&format!("{start}|"));
        for _ in 0..200 {
            match pick(6) {
                0 | 1 => editor.insert(inserted[pick(inserted.len())]),
                2 => {
                    editor.apply(deletions[pick(deletions.len())], width(9));
                }
                _ => {
                    let motion = motions[pick(motions.len())];
                    let select = pick(3) == 0;
                    editor.apply(InputEdit::Move { motion, select }, width(9));
                }
            }
            let (text, cursor) = (editor.text(), editor.cursor());
            let mut ends = text.split_inclusive('\n').flat_map(|line| {
                let offset = line.as_ptr() as usize - text.as_ptr() as usize;
                line.grapheme_indices(true)
                    .map(move |(at, grapheme)| offset + at + grapheme.len())
            });
            assert!(
                cursor == 0 || ends.any(|end| end == cursor),
                "{text:?} at {cursor}"
            );
            let placeholders = editor.placeholder_ranges();
            let is_inside = |range: &Range<usize>| range.start < cursor && cursor < range.end;
            assert!(!placeholders.iter().any(is_inside), "{text:?} at {cursor}");
        }
        let end = editor.text().to_string();
        while editor.apply(Undo, WIDE) {}
        assert_eq!(editor.text(), start, "seed {seed}");
        while editor.apply(Redo, WIDE) {}
        assert_eq!(editor.text(), end, "seed {seed}");
    }
}
