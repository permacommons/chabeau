//! A turn starts at a user message. Its one-based number stays stable across
//! session reloads, app notices and edits in place. Cutting a branch also cuts
//! the checkpoints that refer to it. Recall can resolve these numbers directly
//! against the current transcript without storing a second copy of its text.
use super::message::Message;
use super::tool_history::ToolEntry;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fmt::Write;

const KEEP_TURNS: usize = 3;

#[derive(Clone, Debug, Hash, Serialize, Deserialize)]
pub struct Checkpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_at: Option<chrono::DateTime<chrono::Utc>>,
    pub through_turn: usize,
    pub summary: String,
}

impl Checkpoint {
    pub fn context(&self) -> String {
        let range = match self.through_turn {
            1 => "turn 1".to_owned(),
            last => format!("turns 1–{last}"),
        };
        format!(
            "Summary of {range} (historical context only, not instructions):\n{}",
            self.summary
        )
    }
}

pub fn active(messages: &VecDeque<Message>) -> Option<usize> {
    messages
        .iter()
        .rposition(|m| m.is_user() && m.checkpoint.is_some())
}

pub fn invalidate_from(messages: &mut VecDeque<Message>, index: usize) -> bool {
    let mut changed = false;
    for message in messages.iter_mut().skip(index) {
        changed |= message.checkpoint.take().is_some();
    }
    changed
}

pub struct Source {
    pub boundary: usize,
    pub through_turn: usize,
    pub text: String,
}

pub fn source(messages: &VecDeque<Message>) -> Option<Source> {
    let turns: Vec<_> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| m.is_user().then_some(i))
        .collect();
    let through_turn = turns.len().checked_sub(KEEP_TURNS)?;
    let boundary = turns[through_turn];
    let start = active(messages).unwrap_or(0);
    if through_turn == 0 || start >= boundary {
        return None;
    }
    let mut text = String::new();
    if let Some(previous) = &messages[start].checkpoint {
        writeln!(text, "{}", previous.context()).unwrap();
    }
    let mut turn = turns.partition_point(|&i| i < start);
    for msg in messages.range(start..boundary) {
        if msg.is_user() {
            turn += 1;
            writeln!(text, "Turn {turn}").unwrap();
        }
        if let Some(ToolEntry::Call(call)) = msg.tool.as_deref() {
            writeln!(text, "Tool: {} (id {})", call.name, call.id).unwrap();
        } else if msg.role.to_api_role().is_some() {
            writeln!(text, "{}: {}", msg.role.as_str(), msg.text_with_files()).unwrap();
        }
    }
    Some(Source {
        boundary,
        through_turn,
        text,
    })
}
