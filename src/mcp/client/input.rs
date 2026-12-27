//! Input that servers need to finish a request.
//!
//! Since version 2026-07-28 of the protocol, servers don't send requests of their own.
//! They answer with what they need instead, and get the request again together with that
//! input. The app sees these questions as if the server had sent requests.

use super::request::Request;
use super::REQUEST_TIMEOUT;
use crate::mcp::events::McpEventSink;
use crate::mcp::message::{ServerMessage, ServerRequest, ELICITATION_METHOD};
use crate::mcp::progress::TrackedCall;
use crate::mcp::{MCP_DECLINED_BY_USER, MCP_SAMPLING_TOOL};
use rust_mcp_schema::{RequestId, RpcError};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// How often a server may ask for input until it has to answer a request.
pub(super) const MAX_ROUNDS: usize = 10;

/// How long the app may take to answer, unless the user has to fill in something.
const PATIENCE: Duration = Duration::from_secs(300);

/// How often to check whether a time limit has to pause.
const LIMIT_STEP: Duration = Duration::from_secs(1);

type Answer = Result<Value, RpcError>;

/// Questions of a server that the app hasn't answered yet.
#[derive(Debug, Default)]
pub(crate) struct OpenQuestions {
    next_id: AtomicU64,
    questions: Mutex<HashMap<RequestId, OpenQuestion>>,
}

#[derive(Debug)]
struct OpenQuestion {
    /// Gets the answer if the server doesn't expect it over the connection.
    sender: Option<oneshot::Sender<Answer>>,
    /// Until when the server can blame the app for being slow. `None` stands for as long
    /// as the user takes.
    excused_until: Option<Instant>,
}

impl OpenQuestions {
    fn lock(&self) -> MutexGuard<'_, HashMap<RequestId, OpenQuestion>> {
        self.questions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes a question that the server gets an answer to over the connection.
    pub(crate) fn add(&self, request: &ServerRequest) {
        self.insert(request, None);
    }

    fn insert(&self, request: &ServerRequest, sender: Option<oneshot::Sender<Answer>>) {
        let question = OpenQuestion {
            sender,
            excused_until: patience(request).map(|patience| Instant::now() + patience),
        };
        self.lock().insert(request.id().clone(), question);
    }

    pub(crate) fn remove(&self, id: &RequestId) {
        self.lock().remove(id);
    }

    /// Passes on the app's answer, or returns it if it has to go over the connection.
    pub(super) fn answer(&self, id: &RequestId, answer: Answer) -> Option<Answer> {
        match self.lock().remove(id).and_then(|question| question.sender) {
            Some(sender) => {
                let _ = sender.send(answer);
                None
            }
            None => Some(answer),
        }
    }

    fn excuses_server(&self) -> bool {
        let now = Instant::now();
        let questions = self.lock();
        let mut limits = questions.values().map(|question| question.excused_until);
        limits.any(|until| until.is_none_or(|until| now < until))
    }
}

/// How long to wait for the answer to a request.
pub(super) struct TimeLimit<'a> {
    limit: Option<Duration>,
    questions: &'a OpenQuestions,
    call: Option<TrackedCall>,
}

impl<'a> TimeLimit<'a> {
    /// Tool calls can take as long as they need, unless there is a limit for the server.
    pub(super) fn new(
        request: &Request,
        id: &RequestId,
        events: &'a McpEventSink,
        tool_timeout: Option<Duration>,
    ) -> Self {
        let is_call = request.is_tool_call();
        Self {
            limit: if is_call {
                tool_timeout
            } else {
                Some(REQUEST_TIMEOUT)
            },
            questions: &events.open_questions,
            call: is_call.then(|| events.progress.track(id)).flatten(),
        }
    }

    /// Returns nothing if the work takes too long. The time during which the server waits
    /// for the app doesn't count, and progress starts the time again.
    pub(super) async fn apply<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let Some(limit) = self.limit else {
            return Some(work.await);
        };
        tokio::pin!(work);
        let mut remaining = limit;
        let mut reports = 0;
        while !remaining.is_zero() {
            let step = remaining.min(LIMIT_STEP);
            if let Ok(output) = tokio::time::timeout(step, &mut work).await {
                return Some(output);
            }
            let new_reports = self.call.as_ref().map_or(0, TrackedCall::report_count);
            if new_reports > reports {
                reports = new_reports;
                remaining = limit;
            } else if !self.questions.excuses_server() {
                remaining -= step;
            }
        }
        None
    }
}

fn patience(request: &ServerRequest) -> Option<Duration> {
    match request {
        ServerRequest::Elicitation { .. } => None,
        ServerRequest::Other(_) => Some(PATIENCE),
    }
}

/// Forgets a question that is no longer waited for.
struct Question<'a> {
    questions: &'a OpenQuestions,
    id: RequestId,
}

impl Drop for Question<'_> {
    fn drop(&mut self) {
        self.questions.remove(&self.id);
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

/// The error of servers before version 2026-07-28 that need the user to open web pages
/// before they can answer a request.
const PAGES_REQUIRED: i64 = -32042;

/// What a server needs before it can answer a request.
pub(super) struct InputRequired {
    requests: Map<String, Value>,
    /// Means something only to the server, which wants it back.
    state: Option<Value>,
    /// The server finds out by itself what the user did, and gets the same request again.
    is_page_only: bool,
}

impl InputRequired {
    pub(super) fn from_message(message: &ServerMessage) -> Option<Self> {
        let response = match message {
            ServerMessage::Response(response) => response,
            ServerMessage::Error(error) if error.error.code == PAGES_REQUIRED => {
                let pages = error.error.data.as_ref()?.get("elicitations")?.as_array()?;
                let request = |page| json!({"method": ELICITATION_METHOD, "params": page});
                let requests = pages.iter().enumerate();
                return Some(Self {
                    requests: requests
                        .map(|(index, page)| (index.to_string(), request(page)))
                        .collect(),
                    state: None,
                    is_page_only: true,
                });
            }
            _ => return None,
        };
        let result = &response.result;
        (result["resultType"] == "input_required").then(|| Self {
            requests: result["inputRequests"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
            state: result.get("requestState").cloned(),
            is_page_only: false,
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
            let response = ask(request, questions, events).await?;
            if !self.is_page_only {
                responses.insert(key.clone(), response);
            } else if response["action"] != "accept" {
                let reason = "The user didn't open the web page that the server needs.";
                return Err(Stopped::Declined(reason.to_owned()));
            }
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
    if ![MCP_SAMPLING_TOOL, ELICITATION_METHOD].contains(&method) {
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
    let request = json!({
        "jsonrpc": "2.0", "id": id, "method": method, "params": request["params"],
    });
    let request: ServerRequest = serde_json::from_value(request)
        .map_err(|err| format!("The server asked for input in an invalid way: {err}"))?;

    let (sender, answer) = oneshot::channel();
    questions.insert(&request, Some(sender));
    let _question = Question { questions, id };
    let patience = patience(&request);
    events.pass_on(request);
    let answer = match patience {
        Some(patience) => tokio::time::timeout(patience, answer).await,
        None => Ok(answer.await),
    };
    match answer {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn question(method: &str) -> ServerRequest {
        let params = json!({"messages": [], "maxTokens": 1});
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        serde_json::from_value(request).unwrap()
    }

    /// How many seconds a server gets that answers after `pause` seconds.
    async fn time_limit(questions: &OpenQuestions, pause: u64) -> Option<()> {
        let work = tokio::time::sleep(Duration::from_secs(pause));
        let limit = TimeLimit {
            limit: Some(Duration::from_secs(60)),
            questions,
            call: None,
        };
        limit.apply(work).await
    }

    #[tokio::test(start_paused = true)]
    async fn tool_calls_have_their_own_limit() {
        let events = McpEventSink {
            server_id: "alpha".into(),
            stale_lists: Default::default(),
            open_questions: Default::default(),
            progress: Default::default(),
            event_tx: None,
        };
        let id = RequestId::Integer(7);
        let is_in_time = |method: &str, tool_timeout: Option<u64>, seconds: u64| {
            let request = Request::new(method, Map::new());
            let tool_timeout = tool_timeout.map(Duration::from_secs);
            let limit = TimeLimit::new(&request, &id, &events, tool_timeout);
            let work = tokio::time::sleep(Duration::from_secs(seconds));
            async move { limit.apply(work).await.is_some() }
        };
        assert!(!is_in_time("tools/list", None, 61).await);
        assert!(is_in_time("tools/call", None, 100_000).await);
        assert!(!is_in_time("tools/call", Some(30), 31).await);

        let reports = async {
            for progress in 1..=3 {
                tokio::time::sleep(Duration::from_secs(20)).await;
                let report = json!({"progressToken": 7, "progress": progress});
                events
                    .progress
                    .report(&serde_json::from_value(report).unwrap());
            }
        };
        let (in_time, ()) = tokio::join!(is_in_time("tools/call", Some(30), 89), reports);
        assert!(in_time);
    }

    #[tokio::test(start_paused = true)]
    async fn time_limits_pause_while_the_app_has_to_answer() {
        let questions = OpenQuestions::default();
        assert!(time_limit(&questions, 59).await.is_some());
        assert!(time_limit(&questions, 61).await.is_none());

        questions.add(&question(ELICITATION_METHOD));
        assert!(time_limit(&questions, 100_000).await.is_some());
        assert!(questions
            .answer(&RequestId::Integer(1), Ok(json!({})))
            .is_some());
        assert!(time_limit(&questions, 61).await.is_none());

        questions.add(&question(MCP_SAMPLING_TOOL));
        assert!(time_limit(&questions, 359).await.is_some());
        questions.add(&question(MCP_SAMPLING_TOOL));
        assert!(time_limit(&questions, 362).await.is_none());

        questions.add(&question(ELICITATION_METHOD));
        let answer = async {
            tokio::time::sleep(Duration::from_secs(1000)).await;
            questions.remove(&RequestId::Integer(1));
        };
        let (late, ()) = tokio::join!(time_limit(&questions, 1062), answer);
        assert!(late.is_none());
    }
}
