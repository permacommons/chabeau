//! Where the cursor can go in a text, regardless of how it is wrapped. All positions are
//! byte offsets.

use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

/// The line around a position, without its line break.
pub(super) fn line_at(text: &str, position: usize) -> Range<usize> {
    let start = text[..position].rfind('\n').map_or(0, |at| at + 1);
    let end = text[position..]
        .find('\n')
        .map_or(text.len(), |at| position + at);
    start..end
}

/// One step back, over a line break or a whole character as it is seen, such as an emoji
/// with several parts.
pub(super) fn left(text: &str, position: usize) -> usize {
    if position == line_at(text, position).start {
        position.saturating_sub(1)
    } else {
        let previous = text[..position].chars().next_back();
        whole_character(text, position - previous.map_or(0, char::len_utf8)).start
    }
}

/// One step forward, like [`left`].
pub(super) fn right(text: &str, position: usize) -> usize {
    if position == line_at(text, position).end {
        (position + 1).min(text.len())
    } else {
        whole_character(text, position).end
    }
}

/// The visible character that a position is at the start or in the middle of. Empty at the
/// end of a line.
pub(super) fn whole_character(text: &str, position: usize) -> Range<usize> {
    let line = line_at(text, position);
    text[line.clone()]
        .grapheme_indices(true)
        .map(|(start, grapheme)| line.start + start..line.start + start + grapheme.len())
        .find(|character| character.end > position)
        .unwrap_or(line.end..line.end)
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum CharKind {
    Space,
    Punctuation,
    Word,
}

fn kind(c: char) -> CharKind {
    if c.is_whitespace() {
        CharKind::Space
    } else if c.is_ascii_punctuation() && c != '_' {
        CharKind::Punctuation
    } else {
        CharKind::Word
    }
}

/// The start of the word before a position in the same line, if there is one.
fn word_start_before(text: &str, position: usize) -> Option<usize> {
    let line = line_at(text, position);
    let mut start = None;
    let mut word = CharKind::Space;
    for (at, c) in text[line.start..position].char_indices().rev() {
        let kind = kind(c);
        if word != CharKind::Space && kind != word {
            break;
        }
        word = kind;
        start = (kind != CharKind::Space).then_some(line.start + at);
    }
    start
}

pub(super) fn word_left(text: &str, position: usize) -> usize {
    word_start_before(text, position)
        .unwrap_or_else(|| line_at(text, position).start.saturating_sub(1))
}

/// Where the next word starts. The line break after the last one counts as a word.
pub(super) fn word_right(text: &str, position: usize) -> usize {
    let line = line_at(text, position);
    let mut previous = None;
    for (at, c) in text[position..line.end].char_indices() {
        let kind = kind(c);
        if kind != CharKind::Space && previous.is_some_and(|previous| previous != kind) {
            return position + at;
        }
        previous = Some(kind);
    }
    (line.end + 1).min(text.len())
}

/// How far back to delete a word. Spaces at the start of a line go without the line break.
pub(super) fn deleted_word_start(text: &str, position: usize) -> usize {
    let line = line_at(text, position);
    if position == line.start {
        return position.saturating_sub(1);
    }
    word_start_before(text, position).unwrap_or(line.start)
}

/// How far to delete the next word, along with the spaces before it.
pub(super) fn deleted_word_end(text: &str, position: usize) -> usize {
    let line = line_at(text, position);
    if position == line.end {
        return (position + 1).min(text.len());
    }
    let mut word = CharKind::Space;
    for (at, c) in text[position..line.end].char_indices() {
        let kind = kind(c);
        if word != CharKind::Space && kind != word {
            return position + at;
        }
        word = kind;
    }
    line.end
}

/// The first line of this paragraph or the one before, in the same column if possible.
pub(super) fn paragraph_up(text: &str, position: usize) -> usize {
    let line = line_at(text, position);
    if line.start == 0 {
        return position;
    }
    let mut target = line_at(text, line.start - 1);
    while target.start > 0 {
        let above = line_at(text, target.start - 1);
        if above.is_empty() && !target.is_empty() {
            break;
        }
        target = above;
    }
    same_column(text, position - line.start, &line, target)
}

/// The first line of the next paragraph, or the last line.
pub(super) fn paragraph_down(text: &str, position: usize) -> usize {
    let line = line_at(text, position);
    let mut target = line.clone();
    while target.end < text.len() {
        let below = line_at(text, target.end + 1);
        let is_start = target.is_empty() && !below.is_empty();
        target = below;
        if is_start {
            break;
        }
    }
    same_column(text, position - line.start, &line, target)
}

fn same_column(text: &str, offset: usize, line: &Range<usize>, target: Range<usize>) -> usize {
    let column = text[line.start..line.start + offset].chars().count();
    let position = text[target.clone()]
        .char_indices()
        .nth(column)
        .map_or(target.end, |(at, _)| target.start + at);
    whole_character(text, position).start
}
