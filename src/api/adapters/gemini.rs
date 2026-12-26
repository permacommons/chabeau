//! What Gemini's compatible API adds to Chat Completions for thinking.

use serde_json::{json, Value};

use crate::api::neutral::{Effort, StreamEvent};

/// Gemini's settings for thinking with its text. They can't be combined with
/// `reasoning_effort`, so they include the effort, as documented by Google.
/// Returns `None` if there is no equivalent.
pub(super) fn gemini_thinking_config(model: &str, effort: Option<Effort>) -> Option<Value> {
    let mut config = json!({"include_thoughts":true});
    match effort {
        None => {}
        Some(Effort::Off) => return None,
        Some(effort) if model.contains("gemini-2.5") => {
            config["thinking_budget"] = match effort {
                Effort::Minimal | Effort::Low => json!(1024),
                Effort::Medium => json!(8192),
                Effort::High => json!(24576),
                _ => return None,
            };
        }
        Some(effort) => config["thinking_level"] = json!(effort.as_str()),
    }
    Some(config)
}

/// Separates `<thought>…</thought>` at the start of a stream from the answer.
/// Tags later on belong to the answer.
#[derive(Default)]
pub(super) struct ThoughtTags {
    position: ThoughtPosition,
    /// Text that may be the beginning of a tag.
    pending: String,
}

#[derive(Default, PartialEq)]
enum ThoughtPosition {
    #[default]
    Start,
    Thought,
    AfterThought,
    Answer,
}

impl ThoughtTags {
    pub(super) fn split(&mut self, text: &str) -> Vec<StreamEvent> {
        const OPEN: &str = "<thought>";
        const CLOSE: &str = "</thought>";
        let mut out = Vec::new();
        self.pending.push_str(text);
        loop {
            match self.position {
                ThoughtPosition::Start | ThoughtPosition::AfterThought => {
                    let trimmed = self.pending.trim_start();
                    if let Some(rest) = trimmed.strip_prefix(OPEN) {
                        if self.position == ThoughtPosition::AfterThought {
                            out.push(StreamEvent::ReasoningDelta("\n\n".to_owned()));
                        }
                        self.pending = rest.to_owned();
                        self.position = ThoughtPosition::Thought;
                    } else if OPEN.starts_with(trimmed) {
                        return out;
                    } else {
                        if self.position == ThoughtPosition::AfterThought {
                            self.pending = trimmed.to_owned();
                        }
                        self.position = ThoughtPosition::Answer;
                    }
                }
                ThoughtPosition::Thought => {
                    if let Some((thought, rest)) = self.pending.split_once(CLOSE) {
                        out.push(StreamEvent::ReasoningDelta(thought.to_owned()));
                        self.pending = rest.to_owned();
                        self.position = ThoughtPosition::AfterThought;
                        continue;
                    }
                    let kept = (1..CLOSE.len())
                        .rev()
                        .find(|length| self.pending.ends_with(&CLOSE[..*length]))
                        .unwrap_or(0);
                    let rest = self.pending.split_off(self.pending.len() - kept);
                    let thought = std::mem::replace(&mut self.pending, rest);
                    if !thought.is_empty() {
                        out.push(StreamEvent::ReasoningDelta(thought));
                    }
                    return out;
                }
                ThoughtPosition::Answer => {
                    out.push(StreamEvent::TextDelta(std::mem::take(&mut self.pending)));
                    return out;
                }
            }
        }
    }

    /// What is left when the stream ends.
    pub(super) fn finish(self) -> Option<StreamEvent> {
        match self.position {
            _ if self.pending.is_empty() => None,
            ThoughtPosition::Thought => Some(StreamEvent::ReasoningDelta(self.pending)),
            _ => Some(StreamEvent::TextDelta(self.pending)),
        }
    }
}
