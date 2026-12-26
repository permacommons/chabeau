//! What connected servers tell Chabeau on their own initiative.

use super::message::ServerMessage;
use rust_mcp_schema::schema_utils::{ServerJsonrpcNotification, ServerJsonrpcRequest};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;

/// Gives a server that changes several things at once time to report all of them.
const RELOAD_DELAY: Duration = Duration::from_millis(100);
/// Slows down servers that report a change whenever their lists are read.
const REPEATED_RELOAD_DELAY: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct McpServerRequest {
    pub server_id: String,
    pub request: ServerJsonrpcRequest,
}

#[derive(Debug, Clone)]
pub enum McpServerEvent {
    Request(Box<McpServerRequest>),
    /// Some of the lists in the server's [`StaleLists`] are out of date.
    ListsChanged {
        server_id: String,
    },
}

/// A list that Chabeau keeps a copy of. Resources include resource templates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum McpList {
    Tools,
    Resources,
    Prompts,
}

impl McpList {
    pub(crate) const ALL: [Self; 3] = [Self::Tools, Self::Resources, Self::Prompts];
}

/// Tracks which lists of a connected server have to be loaded again. The connection
/// and all copies of the server's state share it.
#[derive(Debug, Default)]
pub struct StaleLists {
    state: Mutex<StaleState>,
    reloaded: Notify,
}

#[derive(Debug, Default)]
struct StaleState {
    lists: BTreeSet<McpList>,
    /// Those that the current reload loads.
    loading: BTreeSet<McpList>,
    is_reloading: bool,
    last_reload: Option<Instant>,
}

impl StaleLists {
    fn lock(&self) -> MutexGuard<'_, StaleState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn mark(&self, lists: &[McpList]) {
        self.lock().lists.extend(lists);
    }

    /// Returns how long to wait before a reload, or `None` if there is nothing to
    /// reload or a reload is already under way.
    pub(crate) fn begin_reload(&self) -> Option<Duration> {
        let mut state = self.lock();
        if state.is_reloading || state.lists.is_empty() {
            return None;
        }
        state.is_reloading = true;
        let is_repeated = state
            .last_reload
            .is_some_and(|last| last.elapsed() < REPEATED_RELOAD_DELAY);
        Some(if is_repeated {
            REPEATED_RELOAD_DELAY
        } else {
            RELOAD_DELAY
        })
    }

    /// The lists to load now. Those reported from here on need another reload.
    pub(crate) fn take(&self) -> BTreeSet<McpList> {
        let mut state = self.lock();
        state.loading = std::mem::take(&mut state.lists);
        state.loading.clone()
    }

    pub(crate) fn finish_reload(&self) {
        let mut state = self.lock();
        state.is_reloading = false;
        state.loading.clear();
        state.last_reload = Some(Instant::now());
        drop(state);
        self.reloaded.notify_waiters();
    }

    fn has_current_tools(&self) -> bool {
        let state = self.lock();
        !state.lists.contains(&McpList::Tools) && !state.loading.contains(&McpList::Tools)
    }

    /// Waits until the list of tools is up to date.
    pub(crate) async fn wait_for_tools(&self) {
        loop {
            let reloaded = self.reloaded.notified();
            if self.has_current_tools() {
                return;
            }
            reloaded.await;
        }
    }
}

/// Where a connection reports what the server sent on its own initiative.
#[derive(Debug, Clone)]
pub(crate) struct McpEventSink {
    pub server_id: String,
    pub stale_lists: Arc<StaleLists>,
    pub event_tx: Option<mpsc::UnboundedSender<McpServerEvent>>,
}

impl McpEventSink {
    /// Passes on requests and changed lists. Other messages end here, so that progress
    /// reports and logs cause no work in the app. The connection answers pings itself.
    pub(crate) fn handle(&self, message: &ServerMessage) {
        use ServerJsonrpcNotification as Notification;
        let list = match message {
            _ if message.ping_id().is_some() => return,
            ServerMessage::Request(request) => {
                self.send(McpServerEvent::Request(Box::new(McpServerRequest {
                    server_id: self.server_id.clone(),
                    request: request.clone(),
                })));
                return;
            }
            ServerMessage::Notification(Notification::ToolListChangedNotification(_)) => {
                McpList::Tools
            }
            ServerMessage::Notification(Notification::ResourceListChangedNotification(_)) => {
                McpList::Resources
            }
            ServerMessage::Notification(Notification::PromptListChangedNotification(_)) => {
                McpList::Prompts
            }
            _ => return,
        };
        self.report_changes(&[list]);
    }

    /// Notifications may have been missed, so nothing is known to be up to date.
    pub(crate) fn report_missed_messages(&self) {
        self.report_changes(&McpList::ALL);
    }

    pub(crate) fn report_changes(&self, lists: &[McpList]) {
        self.stale_lists.mark(lists);
        self.send(McpServerEvent::ListsChanged {
            server_id: self.server_id.clone(),
        });
    }

    fn send(&self, event: McpServerEvent) {
        if let Some(tx) = &self.event_tx {
            let _ = tx.send(event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_changed_lists_and_requests_are_passed_on() {
        let (event_tx, mut events) = mpsc::unbounded_channel();
        let sink = McpEventSink {
            server_id: "alpha".into(),
            stale_lists: Arc::default(),
            event_tx: Some(event_tx),
        };
        let notify = |method: &str, params: serde_json::Value| {
            let message = json!({"jsonrpc": "2.0", "method": method, "params": params});
            sink.handle(&serde_json::from_value(message).unwrap());
        };
        notify(
            "notifications/progress",
            json!({"progressToken": 1, "progress": 1}),
        );
        notify(
            "notifications/message",
            json!({"level": "info", "data": "x"}),
        );
        assert!(events.try_recv().is_err());

        for list in ["tools", "prompts", "resources"] {
            notify(&format!("notifications/{list}/list_changed"), json!({}));
            let event = events.try_recv().unwrap();
            assert!(matches!(event, McpServerEvent::ListsChanged { .. }));
        }
        assert_eq!(sink.stale_lists.take(), BTreeSet::from(McpList::ALL));
    }

    #[tokio::test(start_paused = true)]
    async fn reloads_run_one_at_a_time() {
        let stale = StaleLists::default();
        assert_eq!(stale.begin_reload(), None);
        stale.mark(&[McpList::Tools]);
        stale.mark(&[McpList::Tools]);
        assert_eq!(stale.begin_reload(), Some(RELOAD_DELAY));
        assert_eq!(stale.begin_reload(), None);
        assert_eq!(stale.take(), BTreeSet::from([McpList::Tools]));

        stale.mark(&[McpList::Prompts]);
        assert_eq!(stale.begin_reload(), None);
        stale.finish_reload();
        assert_eq!(stale.begin_reload(), Some(REPEATED_RELOAD_DELAY));
    }

    #[tokio::test(start_paused = true)]
    async fn only_changed_tools_are_waited_for() {
        let stale = StaleLists::default();
        let is_waiting = || async {
            let wait = tokio::time::timeout(Duration::from_secs(1), stale.wait_for_tools());
            wait.await.is_err()
        };
        stale.mark(&[McpList::Prompts, McpList::Resources]);
        stale.begin_reload();
        assert!(!is_waiting().await);
        stale.take();
        assert!(!is_waiting().await);

        stale.mark(&[McpList::Tools]);
        assert!(is_waiting().await);
        stale.finish_reload();
        stale.begin_reload();
        stale.take();
        assert!(is_waiting().await);
        tokio::join!(stale.wait_for_tools(), async { stale.finish_reload() });
    }
}
