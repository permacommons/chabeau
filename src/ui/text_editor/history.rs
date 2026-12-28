//! Undo and redo in steps that people think of as one edit.

use std::collections::VecDeque;

/// Steps kept for undo.
const LIMIT: usize = 10_000;

/// Edits of single characters that can share a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Run {
    Typing,
    DeletingBack,
    DeletingForward,
}

/// The replacement of one part of a text by another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Edit {
    pub(super) start: usize,
    pub(super) removed: String,
    pub(super) inserted: String,
    /// Where the cursor was.
    pub(super) cursor: usize,
}

impl Edit {
    pub(super) fn apply(&self, text: &mut String) {
        let end = self.start + self.removed.len();
        text.replace_range(self.start..end, &self.inserted);
    }

    fn revert(&self, text: &mut String) {
        text.replace_range(self.start..self.cursor_after(), &self.removed);
    }

    pub(super) fn cursor_after(&self) -> usize {
        self.start + self.inserted.len()
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct History {
    done: VecDeque<Edit>,
    undone: Vec<Edit>,
    /// The run in progress, the cursor position it left, and its last character.
    run: Option<(Run, usize, char)>,
}

impl History {
    /// Records an edit that was made. One that continues a run joins its step.
    pub(super) fn record(&mut self, edit: Edit, run: Option<Run>) {
        self.undone.clear();
        let edited = match run {
            Some(Run::Typing) => &edit.inserted,
            _ => &edit.removed,
        };
        let next_run = run.zip(edited.chars().next());
        let next_run = next_run.map(|(run, c)| (run, edit.cursor_after(), c));
        let continues = next_run.is_some_and(|(run, _, c)| self.continues(run, &edit, c));
        self.run = next_run;

        match (self.done.back_mut().filter(|_| continues), run) {
            (Some(step), Some(Run::Typing)) => step.inserted.push_str(&edit.inserted),
            (Some(step), Some(Run::DeletingBack)) => {
                step.start = edit.start;
                step.removed.insert_str(0, &edit.removed);
            }
            (Some(step), Some(Run::DeletingForward)) => step.removed.push_str(&edit.removed),
            _ => {
                if self.done.len() == LIMIT {
                    self.done.pop_front();
                }
                self.done.push_back(edit);
            }
        }
    }

    /// Whether an edit belongs to the run in progress. Typed words form steps together with
    /// the separators before them.
    fn continues(&self, run: Run, edit: &Edit, c: char) -> bool {
        let Some((last_run, last_cursor, last)) = self.run else {
            return false;
        };
        let is_new_word = if run == Run::Typing {
            is_separator(c) && !is_separator(last)
        } else {
            !is_separator(c) && is_separator(last)
        };
        let replaces = !edit.removed.is_empty() && !edit.inserted.is_empty();
        last_run == run && last_cursor == edit.cursor && c != '\n' && !is_new_word && !replaces
    }

    /// Undoes the last step in the text, and returns the end of what that brought back.
    pub(super) fn undo(&mut self, text: &mut String) -> Option<usize> {
        self.run = None;
        let edit = self.done.pop_back()?;
        edit.revert(text);
        let cursor = edit.start + edit.removed.len();
        self.undone.push(edit);
        Some(cursor)
    }

    pub(super) fn redo(&mut self, text: &mut String) -> Option<usize> {
        self.run = None;
        let edit = self.undone.pop()?;
        edit.apply(text);
        let cursor = edit.cursor_after();
        self.done.push_back(edit);
        Some(cursor)
    }
}

/// Whether a character ends a word for undo. Chinese and Japanese text has no spaces, so
/// its punctuation counts too.
fn is_separator(c: char) -> bool {
    c.is_whitespace() || "。、，！？；：".contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_steps_are_dropped_at_the_limit() {
        let mut history = History::default();
        let mut text = String::new();
        for start in 0..LIMIT + 2 {
            let edit = Edit {
                start,
                removed: String::new(),
                inserted: "x".into(),
                cursor: start,
            };
            edit.apply(&mut text);
            history.record(edit, None);
        }
        while history.undo(&mut text).is_some() {}
        assert_eq!(text, "xx");
        while history.redo(&mut text).is_some() {}
        assert_eq!(text.len(), LIMIT + 2);
    }
}
