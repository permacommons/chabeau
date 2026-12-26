//! Input that servers need to finish a request.
//!
//! Since version 2026-07-28 of the protocol, servers don't send requests of their own.
//! They answer with what they need instead, and get the request again together with that
//! input. The app sees these questions as if the server had sent requests.

use crate::mcp::events::McpEventSink;
use crate::mcp::message::ServerMessage;
use crate::mcp::{MCP_DECLINED_BY_USER, MCP_SAMPLING_TOOL};
use rust_mcp_schema::{RequestId, RpcError};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;

/// How often a server may ask for input until it has to answer a request.
pub(super) const MAX_ROUNDS: usize = 10;

/// How long the app may take, including the time until the user has decided.
const TIMEOUT: Duration = Duration::from_secs(300);

type Answer = Result<Value, RpcError>;

/// Questions that the app hasn't answered yet.
#[derive(Debug, Default)]
pub(crate) struct OpenQuestions {
    next_id: AtomicU64,
    answers: Mutex<HashMap<RequestId, oneshot::Sender<Answer>>>,
}

impl OpenQuestions {
    fn lock(&self) -> MutexGuard<'_, HashMap<RequestId, oneshot::Sender<Answer>>> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Passes on the app's answer. It is dropped if nothing waits for it any more.
    pub(super) fn answer(&self, id: &RequestId, answer: Answer) {
        if let Some(sender) = self.lock().remove(id) {
            let _ = sender.send(answer);
        }
    }
}

/// Forgets a question that is no longer waited for.
struct Question<'a> {
    questions: &'a OpenQuestions,
    id: RequestId,
}

impl Drop for Question<'_> {
    fn drop(&mut self) {
        self.questions.lock().remove(&self.id);
    }
}

/// Why a request ends without an answer.
pub(super) enum Stopped {
    /// The user doesn't want to give the server what it needs.
    Declined(String),
    Failed(String),
}

impl From<String> for Stopped {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<Stopped> for String {
    fn from(stopped: Stopped) -> Self {
        match stopped {
            Stopped::Declined(message) | Stopped::Failed(message) => message,
        }
    }
}

/// What a server needs before it can answer a request.
pub(super) struct InputRequired {
    requests: Map<String, Value>,
    /// Means something only to the server, which wants it back.
    state: Option<Value>,
}

impl InputRequired {
    pub(super) fn from_message(message: &ServerMessage) -> Option<Self> {
        let ServerMessage::Response(response) = message else {
            return None;
        };
        let result = &response.result;
        (result["resultType"] == "input_required").then(|| Self {
            requests: result["inputRequests"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
            state: result.get("requestState").cloned(),
        })
    }

    /// Asks the app for the input. Returns what the repeated request needs in addition.
    pub(super) async fn resolve(
        self,
        questions: &OpenQuestions,
        events: &McpEventSink,
    ) -> Result<Map<String, Value>, Stopped> {
        let mut additions = Map::new();
        if let Some(state) = self.state {
            additions.insert("requestState".to_owned(), state);
        }
        let mut responses = Map::new();
        // One after the other, as nothing else needs an answer if the user declines one.
        for (key, request) in &self.requests {
            responses.insert(key.clone(), ask(request, questions, events).await?);
        }
        if !responses.is_empty() {
            additions.insert("inputResponses".to_owned(), responses.into());
        }
        Ok(additions)
    }
}

async fn ask(
    request: &Value,
    questions: &OpenQuestions,
    events: &McpEventSink,
) -> Result<Value, Stopped> {
    let method = request["method"].as_str().unwrap_or_default();
    if method != MCP_SAMPLING_TOOL {
        let problem = format!("The server needs input that Chabeau can't give: {method}");
        return Err(problem.into());
    }
    if !events.is_connected() {
        return Err("The server needs input, but nothing can answer."
            .to_owned()
            .into());
    }
    let number = questions.next_id.fetch_add(1, Ordering::Relaxed);
    let id = RequestId::String(format!("input-{number}"));
    let message = json!({
        "jsonrpc": "2.0", "id": id, "method": method, "params": request["params"],
    });
    let message = serde_json::from_value(message)
        .map_err(|err| format!("The server asked for input in an invalid way: {err}"))?;

    let (sender, answer) = oneshot::channel();
    questions.lock().insert(id.clone(), sender);
    let _question = Question { questions, id };
    events.handle(&message);
    match tokio::time::timeout(TIMEOUT, answer).await {
        Ok(Ok(Ok(input))) => Ok(input),
        Ok(Ok(Err(error))) if error.code == MCP_DECLINED_BY_USER => {
            Err(Stopped::Declined(error.message))
        }
        Ok(Ok(Err(error))) => Err(error.message.into()),
        Ok(Err(_)) => Err("The server's question wasn't answered.".to_owned().into()),
        Err(_) => {
            let problem = "Timed out waiting for input that the server needs.";
            Err(problem.to_owned().into())
        }
    }
}
