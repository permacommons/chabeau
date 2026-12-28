//! Tool calls as part of the conversation.
//!
//! A transcript message that shows a tool call or its result also holds the data
//! behind it, so cutting, clearing or saving the transcript covers both.
//! [`ToolRounds`] turns them into request messages. How much of a result is sent
//! is decided for each request and never changes what is stored.

use crate::api::{ChatMessage, Role, ToolCall};
use crate::core::attachments::{format_size, FileAttachment};
use crate::core::message::Message;
use crate::core::INSTANT_RECALL_TOOL;
use crate::utils::text::{collapse_whitespace, truncate_chars};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const TOOL_NOTE_MARKER: &str = "TOOL CALL (system-added note):";
const OMITTED_PREFIX: &str = "[result omitted, ";
const CANCELLED: &str = "Tool call cancelled before it finished.";
/// Why a call failed that the user stopped while it was running.
pub const CALL_INTERRUPTED: &str = "MCP operation interrupted by user.";
const FORGOTTEN: &str = "[result removed by the user]";
const MAX_ARGUMENT_SUMMARY_CHARS: usize = 60;
/// Leaving out a result this short would not make the request smaller.
const MAX_ALWAYS_SENT_BYTES: usize = 200;

/// The data behind a tool message in the transcript.
#[derive(Debug, Clone)]
pub enum ToolEntry {
    Call(ToolCallRecord),
    Result(ToolResultRecord),
    /// Only for the user. The model saw the recalled text in its turn, and the original
    /// result is still there, so this is not part of later requests.
    Recall(RecallRecord),
}

/// A model's request to read an earlier result again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallRecord {
    pub call: ToolCallRecord,
    /// Unless it was interrupted before.
    pub outcome: Option<RecallOutcome>,
}

/// How much was found, or what went wrong.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecallOutcome {
    pub text: String,
    pub has_failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRecord {
    /// Unique within the conversation.
    pub id: String,
    pub name: String,
    pub arguments: String,
    /// Provider whose model made the call. Others may reject its ids.
    pub provider: String,
}

#[derive(Debug, Clone)]
pub struct ToolResultRecord {
    pub tool_name: String,
    pub server_name: Option<String>,
    pub server_id: Option<String>,
    pub status: ToolResultStatus,
    pub failure_kind: Option<ToolFailureKind>,
    /// The full text, with placeholders for binary data.
    pub content: String,
    pub tool_call_id: Option<String>,
    /// Files other than images, which are on the transcript message.
    pub files: Vec<FileAttachment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolResultStatus {
    Success,
    Error,
    Denied,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolFailureKind {
    ToolError,
    ToolCallFailure,
}

impl ToolFailureKind {
    pub fn label(self) -> &'static str {
        match self {
            ToolFailureKind::ToolError => "tool error",
            ToolFailureKind::ToolCallFailure => "tool call failure",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            ToolFailureKind::ToolError => "Tool error",
            ToolFailureKind::ToolCallFailure => "Tool call failure",
        }
    }
}

impl ToolResultStatus {
    pub fn label(self) -> &'static str {
        match self {
            ToolResultStatus::Success => "success",
            ToolResultStatus::Error => "failed",
            ToolResultStatus::Denied => "denied",
            ToolResultStatus::Blocked => "blocked",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            ToolResultStatus::Success => "Success",
            ToolResultStatus::Error => "Failed",
            ToolResultStatus::Denied => "Denied",
            ToolResultStatus::Blocked => "Blocked",
        }
    }
}

impl ToolResultRecord {
    /// Names the tool, its server and how the call went.
    pub fn title(&self) -> String {
        let server = self
            .server_name
            .as_deref()
            .filter(|server| !server.trim().is_empty())
            .map(|server| format!(" on {server}"))
            .unwrap_or_default();
        let status = match (self.status, self.failure_kind) {
            (ToolResultStatus::Error, Some(kind)) => kind.label(),
            (status, _) => status.label(),
        };
        format!("{}{server} ({status})", self.tool_name)
    }
}

pub fn summarize_arguments(raw: &str) -> String {
    truncate_chars(&collapse_whitespace(raw), MAX_ARGUMENT_SUMMARY_CHARS)
}

/// How many of a server's older results are sent in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retention {
    CurrentTurn,
    Last(usize),
    All,
}

/// Results in the transcript, oldest first, with the arguments of their calls.
pub fn results<'a>(
    messages: impl IntoIterator<Item = &'a Message>,
) -> Vec<(&'a Message, &'a ToolResultRecord, Option<&'a str>)> {
    let mut arguments: HashMap<&str, &str> = HashMap::new();
    let mut results = Vec::new();
    for message in messages {
        match message.tool.as_deref() {
            Some(ToolEntry::Call(call)) => {
                arguments.insert(&call.id, &call.arguments);
            }
            Some(ToolEntry::Result(result)) => {
                let arguments = result
                    .tool_call_id
                    .as_deref()
                    .and_then(|id| arguments.get(id).copied());
                results.push((message, result, arguments));
            }
            Some(ToolEntry::Recall(_)) | None => {}
        }
    }
    results
}

pub fn is_recall(tool_name: &str) -> bool {
    tool_name.eq_ignore_ascii_case(INSTANT_RECALL_TOOL)
}

impl RecallRecord {
    fn argument(&self, name: &str) -> Option<String> {
        let arguments: serde_json::Value = serde_json::from_str(&self.call.arguments).ok()?;
        let text = arguments.get(name)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    /// The id of the call whose result was read.
    pub fn target(&self) -> Option<String> {
        self.argument("tool_call_id")
    }

    pub fn query(&self) -> Option<String> {
        self.argument("query")
    }
}

/// Returns `id`, changed if the conversation already has a call with that id.
/// Some providers number their calls from zero in every response.
pub fn unique_call_id<'a>(id: String, messages: impl IntoIterator<Item = &'a Message>) -> String {
    let taken: HashSet<&str> = messages
        .into_iter()
        .filter_map(|message| match message.tool.as_deref() {
            Some(ToolEntry::Call(call)) => Some(call.id.as_str()),
            Some(ToolEntry::Recall(recall)) => Some(recall.call.id.as_str()),
            _ => None,
        })
        .collect();
    if !taken.contains(id.as_str()) {
        return id;
    }
    (2..)
        .map(|number| format!("{id}-{number}"))
        .find(|candidate| !taken.contains(candidate.as_str()))
        .expect("an unused number")
}

/// Erases what a server's tools were asked and what they returned, including the
/// arguments and images that the transcript shows.
pub fn forget_server<'a>(messages: impl IntoIterator<Item = &'a mut Message>, server_id: &str) {
    let mut messages: Vec<&mut Message> = messages.into_iter().collect();
    let mut forgotten = HashSet::new();
    for message in &mut messages {
        if let Some(ToolEntry::Result(result)) = message.tool.as_deref_mut() {
            let matches = result
                .server_id
                .as_deref()
                .is_some_and(|id| id.eq_ignore_ascii_case(server_id));
            if matches {
                result.content = FORGOTTEN.to_string();
                result.files.clear();
                message.images.clear();
                forgotten.extend(result.tool_call_id.clone());
            }
        }
    }
    for message in messages {
        match message.tool.as_deref_mut() {
            Some(ToolEntry::Call(call)) if forgotten.contains(&call.id) => {
                call.arguments = "{}".to_string();
                message.content = call.name.clone();
            }
            Some(ToolEntry::Recall(recall)) => {
                // What was searched for can say something about the result.
                let target = recall.target().filter(|id| forgotten.contains(id));
                if let Some(id) = target {
                    recall.call.arguments = serde_json::json!({ "tool_call_id": id }).to_string();
                    message.content = recall.call.name.clone();
                }
            }
            _ => {}
        }
    }
}

/// Collects the calls that a model made together and their results, and writes
/// them to a request in the order that providers require.
pub struct ToolRounds<'a> {
    provider: &'a str,
    sent_in_full: HashSet<*const ToolResultRecord>,
    calls: Vec<&'a ToolCallRecord>,
    results: Vec<&'a ToolResultRecord>,
    foreign: HashSet<String>,
}

impl<'a> ToolRounds<'a> {
    pub fn new(
        history: &[&'a Message],
        provider: &'a str,
        retention: impl Fn(&str) -> Retention,
    ) -> Self {
        let turn_start = history
            .iter()
            .rposition(|message| message.is_user())
            .unwrap_or(0);
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut sent_in_full = HashSet::new();
        for (index, message) in history.iter().enumerate().rev() {
            let Some(ToolEntry::Result(result)) = message.tool.as_deref() else {
                continue;
            };
            let server = result.server_id.as_deref().unwrap_or_default();
            let newer = seen.entry(server.to_ascii_lowercase()).or_default();
            let kept = match retention(server) {
                Retention::CurrentTurn => false,
                Retention::Last(count) => *newer < count,
                Retention::All => true,
            };
            *newer += 1;
            if kept || index >= turn_start || result.content.len() <= MAX_ALWAYS_SENT_BYTES {
                sent_in_full.insert(result as *const _);
            }
        }
        Self {
            provider,
            sent_in_full,
            calls: Vec::new(),
            results: Vec::new(),
            foreign: HashSet::new(),
        }
    }

    pub fn add(&mut self, entry: &'a ToolEntry, request: &mut Vec<ChatMessage>) {
        match entry {
            ToolEntry::Call(call) => {
                if !self.results.is_empty() {
                    self.end_round(request);
                }
                self.calls.push(call);
            }
            ToolEntry::Result(result) => self.results.push(result),
            ToolEntry::Recall(_) => {}
        }
    }

    /// Writes the collected calls. Every call gets a result, and results without
    /// a call are left out, because providers reject anything else.
    pub fn end_round(&mut self, request: &mut Vec<ChatMessage>) {
        let calls = std::mem::take(&mut self.calls);
        let results = std::mem::take(&mut self.results);
        if calls.is_empty() {
            return;
        }
        let tool_calls = calls
            .iter()
            .map(|call| ToolCall {
                id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            })
            .collect();
        match request.last_mut() {
            Some(message) if message.role == Role::Assistant && message.tool_calls.is_empty() => {
                message.tool_calls = tool_calls;
            }
            _ => request.push(ChatMessage::assistant("").with_tool_calls(tool_calls)),
        }
        for call in calls {
            if !call.provider.eq_ignore_ascii_case(self.provider) {
                self.foreign.insert(call.id.clone());
            }
            let result = results
                .iter()
                .find(|result| result.tool_call_id.as_deref() == Some(&call.id));
            let (content, is_error) = match result {
                Some(result) => (
                    if self.sent_in_full.contains(&(*result as *const _)) {
                        result.content.clone()
                    } else {
                        omitted_result(result, &call.id)
                    },
                    result.status != ToolResultStatus::Success,
                ),
                None => (CANCELLED.to_string(), true),
            };
            request.push(ChatMessage::tool_result(
                Some(call.id.clone()),
                content,
                is_error,
            ));
        }
    }

    pub fn finish(mut self, request: &mut Vec<ChatMessage>) {
        self.end_round(request);
        if !self.foreign.is_empty() {
            describe_calls(request, true, |id| self.foreign.contains(id));
        }
    }
}

fn omitted_result(result: &ToolResultRecord, id: &str) -> String {
    format!(
        "{OMITTED_PREFIX}{}; call {INSTANT_RECALL_TOOL} with tool_call_id \"{id}\" to read it]",
        format_size(result.content.len() as u64)
    )
}

/// Replaces tool calls and results with notes, for a model that can't be sent
/// them as such. Notes about the current turn go before the user's message, so
/// that the request still ends with it.
pub fn describe_calls(
    request: &mut Vec<ChatMessage>,
    can_recall: bool,
    selected: impl Fn(&str) -> bool,
) {
    let last_user = request
        .iter()
        .rposition(|message| message.role == Role::User);
    let mut described: HashMap<String, String> = HashMap::new();
    let mut kept = Vec::with_capacity(request.len());
    let mut current_turn = Vec::new();
    for (index, mut message) in std::mem::take(request).into_iter().enumerate() {
        if !message.tool_calls.is_empty() {
            let calls = std::mem::take(&mut message.tool_calls);
            let (notes, rest): (Vec<_>, Vec<_>) =
                calls.into_iter().partition(|call| selected(&call.id));
            for call in notes {
                let arguments = summarize_arguments(&call.arguments);
                described.insert(call.id, format!("{} {arguments}", call.name));
                message.replay = None;
            }
            if !rest.is_empty() {
                message.tool_calls = rest;
            } else if message.content.is_empty() {
                continue;
            }
        } else if let Some(call) = message
            .tool_call_id
            .as_ref()
            .and_then(|id| described.get(id))
        {
            let content = if !can_recall && message.content.starts_with(OMITTED_PREFIX) {
                "[result omitted]"
            } else {
                &message.content
            };
            let note = ChatMessage::assistant(format!("{TOOL_NOTE_MARKER} {call}\n{content}"));
            if last_user.is_some_and(|user| index > user) {
                current_turn.push(note);
            } else {
                kept.push(note);
            }
            continue;
        }
        kept.push(message);
    }
    let position = kept
        .iter()
        .rposition(|message| message.role == Role::User)
        .unwrap_or(kept.len());
    kept.splice(position..position, current_turn);
    *request = kept;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::message::TranscriptRole;

    fn call(id: &str, provider: &str) -> Message {
        Message::tool_call("").with_tool(ToolEntry::Call(ToolCallRecord {
            id: id.to_string(),
            name: "lookup".to_string(),
            arguments: "{}".to_string(),
            provider: provider.to_string(),
        }))
    }

    fn result(id: &str, content: &str) -> Message {
        Message::tool_result("").with_tool(ToolEntry::Result(ToolResultRecord {
            tool_name: "lookup".to_string(),
            server_name: None,
            server_id: Some("alpha".to_string()),
            status: ToolResultStatus::Success,
            failure_kind: None,
            content: content.to_string(),
            tool_call_id: Some(id.to_string()),
            files: Vec::new(),
        }))
    }

    fn user(text: &str) -> Message {
        Message::new(TranscriptRole::User, text)
    }

    fn assistant(text: &str) -> Message {
        Message::new(TranscriptRole::Assistant, text)
    }

    fn request(history: &[Message], retention: Retention) -> Vec<ChatMessage> {
        let history: Vec<&Message> = history.iter().collect();
        let mut rounds = ToolRounds::new(&history, "here", |_| retention);
        let mut request = Vec::new();
        for message in history {
            match message.tool.as_deref() {
                Some(entry) => rounds.add(entry, &mut request),
                None => {
                    rounds.end_round(&mut request);
                    request.push(ChatMessage::new(
                        message.role.to_api_role().expect("api role"),
                        &*message.content,
                    ));
                }
            }
        }
        rounds.finish(&mut request);
        request
    }

    /// Role, called ids and answered id of each message.
    fn shape(request: &[ChatMessage]) -> Vec<String> {
        request
            .iter()
            .map(|message| {
                let calls = message.tool_calls.iter().map(|call| &call.id);
                let ids: Vec<_> = calls.chain(&message.tool_call_id).cloned().collect();
                format!("{} {}", message.role.as_str(), ids.join("+"))
                    .trim()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn each_round_is_a_call_message_followed_by_every_result() {
        let history = [
            user("go"),
            assistant("Looking."),
            call("a", "here"),
            call("b", "here"),
            Message::app(crate::core::message::AppMessageKind::Info, "note"),
            result("b", "B"),
            result("unknown", "?"),
            call("c", "here"),
            result("c", "C"),
            assistant("Done."),
        ];
        let history: Vec<_> = history
            .into_iter()
            .filter(|message| !message.role.is_app())
            .collect();

        let request = request(&history, Retention::CurrentTurn);

        assert_eq!(
            shape(&request),
            [
                "user",
                "assistant a+b",
                "tool a",
                "tool b",
                "assistant c",
                "tool c",
                "assistant"
            ]
        );
        assert_eq!(request[1].content, "Looking.");
        assert_eq!(request[2].content, CANCELLED);
        assert!(request[2].tool_result_is_error);
        assert_eq!(request[3].content, "B");
    }

    #[test]
    fn retention_decides_which_older_results_are_sent_in_full() {
        let long = "x".repeat(MAX_ALWAYS_SENT_BYTES + 1);
        let history = [
            user("one"),
            call("a", "here"),
            result("a", &long),
            call("b", "here"),
            result("b", &long),
            call("short", "here"),
            result("short", "ok"),
            user("two"),
            call("c", "here"),
            result("c", &long),
        ];
        let in_full = |retention| -> Vec<String> {
            request(&history, retention)
                .into_iter()
                .filter(|message| message.role == Role::Tool && !message.content.starts_with('['))
                .filter_map(|message| message.tool_call_id)
                .collect()
        };

        assert_eq!(in_full(Retention::CurrentTurn), ["short", "c"]);
        assert_eq!(in_full(Retention::Last(3)), ["b", "short", "c"]);
        assert_eq!(in_full(Retention::All), ["a", "b", "short", "c"]);
    }

    #[test]
    fn calls_made_with_another_provider_become_notes() {
        let history = [
            user("one"),
            call("a", "elsewhere"),
            result("a", "A"),
            assistant("Answer."),
            user("two"),
            call("b", "here"),
            result("b", "B"),
        ];

        let request = request(&history, Retention::All);

        assert_eq!(
            shape(&request),
            [
                "user",
                "assistant",
                "assistant",
                "user",
                "assistant b",
                "tool b"
            ]
        );
        assert_eq!(
            request[1].content,
            format!("{TOOL_NOTE_MARKER} lookup {{}}\nA")
        );
    }

    #[test]
    fn described_calls_leave_the_user_message_last() {
        let long = "x".repeat(MAX_ALWAYS_SENT_BYTES + 1);
        let history = [
            user("one"),
            call("a", "here"),
            result("a", &long),
            user("two"),
            call("b", "here"),
            result("b", "B"),
        ];
        let mut request = request(&history, Retention::CurrentTurn);

        describe_calls(&mut request, false, |_| true);

        assert_eq!(shape(&request), ["user", "assistant", "assistant", "user"]);
        assert!(request[1].content.ends_with("[result omitted]"));
        assert!(request[2].content.ends_with("\nB"));
    }

    #[test]
    fn repeated_ids_are_made_unique() {
        let messages = [call("tool-call-0", "here"), call("tool-call-0-2", "here")];
        assert_eq!(unique_call_id("other".into(), &messages), "other");
        assert_eq!(
            unique_call_id("tool-call-0".into(), &messages),
            "tool-call-0-3"
        );
    }
}
