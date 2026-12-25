use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use ratatui::crossterm::event::{self, Event};
use tokio::{sync::mpsc, task::JoinHandle};

#[derive(Debug)]
pub(crate) enum UiEvent {
    Crossterm(Event),
}

#[derive(Clone, Copy, Debug, Default)]
struct PauseRequest {
    paused: bool,
    request_id: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct PauseAck {
    request_id: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct EventReaderController {
    request_tx: tokio::sync::watch::Sender<PauseRequest>,
    ack_tx: tokio::sync::watch::Sender<PauseAck>,
    next_request_id: Arc<AtomicU64>,
}

impl Default for EventReaderController {
    fn default() -> Self {
        let (request_tx, _) = tokio::sync::watch::channel(PauseRequest::default());
        let (ack_tx, _) = tokio::sync::watch::channel(PauseAck::default());
        Self {
            request_tx,
            ack_tx,
            next_request_id: Arc::new(AtomicU64::new(1)),
        }
    }
}

impl EventReaderController {
    /// Pauses the reader and waits until any in-progress native read has finished.
    pub(crate) async fn pause(&self) -> EventReaderPauseGuard {
        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let mut ack_rx = self.ack_tx.subscribe();
        self.request_tx.send_replace(PauseRequest {
            paused: true,
            request_id,
        });

        loop {
            if ack_rx.borrow_and_update().request_id == request_id {
                break;
            }
            ack_rx
                .changed()
                .await
                .expect("reader pause acknowledgment channel should remain open");
        }

        EventReaderPauseGuard {
            controller: self.clone(),
        }
    }

    fn resume(&self) {
        self.request_tx.send_modify(|request| {
            request.paused = false;
        });
    }

    async fn wait_while_pause_requested(&self) {
        let mut request_rx = self.request_tx.subscribe();
        loop {
            let request = *request_rx.borrow_and_update();
            if !request.paused {
                return;
            }

            self.ack_tx.send_replace(PauseAck {
                request_id: request.request_id,
            });
            if request_rx.changed().await.is_err() {
                return;
            }
        }
    }
}

#[must_use = "dropping the guard resumes terminal input"]
pub(crate) struct EventReaderPauseGuard {
    controller: EventReaderController,
}

impl Drop for EventReaderPauseGuard {
    fn drop(&mut self) {
        self.controller.resume();
    }
}

pub(crate) fn spawn_event_reader(
    event_tx: mpsc::UnboundedSender<UiEvent>,
    poll_interval_ms: Arc<AtomicU64>,
    controller: EventReaderController,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            controller.wait_while_pause_requested().await;
            let interval = poll_interval_ms.load(Ordering::Relaxed).max(1);
            if let Ok(true) = event::poll(Duration::from_millis(interval)) {
                match event::read() {
                    Ok(ev) => {
                        if event_tx.send(UiEvent::Crossterm(ev)).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        tokio::task::yield_now().await;
                    }
                }
            } else {
                tokio::task::yield_now().await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn pause_waits_for_ack_and_guard_drop_resumes_reader() {
        let controller = EventReaderController::default();
        let read_count = Arc::new(AtomicUsize::new(0));
        let reader = {
            let controller = controller.clone();
            let read_count = read_count.clone();
            tokio::spawn(async move {
                loop {
                    controller.wait_while_pause_requested().await;
                    read_count.fetch_add(1, Ordering::Relaxed);
                    tokio::task::yield_now().await;
                }
            })
        };

        let pause = tokio::time::timeout(Duration::from_secs(1), controller.pause())
            .await
            .expect("reader should acknowledge pause");
        let paused_count = read_count.load(Ordering::Relaxed);
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert_eq!(read_count.load(Ordering::Relaxed), paused_count);

        drop(pause);
        tokio::time::timeout(Duration::from_secs(1), async {
            while read_count.load(Ordering::Relaxed) == paused_count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("reader should resume after guard drop");
        reader.abort();
    }

    #[tokio::test]
    async fn pause_waits_for_an_in_progress_read_before_acknowledging() {
        let controller = EventReaderController::default();
        let (read_started_tx, mut read_started_rx) = mpsc::unbounded_channel();
        let (read_finished_tx, mut read_finished_rx) = mpsc::unbounded_channel();
        let reader = {
            let controller = controller.clone();
            tokio::spawn(async move {
                controller.wait_while_pause_requested().await;
                let _ = read_started_tx.send(());
                let _ = read_finished_rx.recv().await;
                loop {
                    controller.wait_while_pause_requested().await;
                    tokio::task::yield_now().await;
                }
            })
        };
        read_started_rx
            .recv()
            .await
            .expect("mock read should start");

        let mut pause_task = {
            let controller = controller.clone();
            tokio::spawn(async move { controller.pause().await })
        };
        let early = tokio::time::timeout(Duration::from_millis(20), &mut pause_task).await;
        assert!(
            early.is_err(),
            "pause must wait for an in-progress read to finish"
        );

        let _ = read_finished_tx.send(());
        let guard = tokio::time::timeout(Duration::from_secs(1), pause_task)
            .await
            .expect("pause should finish after the read")
            .expect("pause task should not panic");
        drop(guard);
        reader.abort();
    }

    #[tokio::test]
    async fn consecutive_pause_cycles_require_fresh_acknowledgments() {
        let controller = EventReaderController::default();
        let read_count = Arc::new(AtomicUsize::new(0));
        let reader = {
            let controller = controller.clone();
            let read_count = read_count.clone();
            tokio::spawn(async move {
                loop {
                    controller.wait_while_pause_requested().await;
                    read_count.fetch_add(1, Ordering::Relaxed);
                    tokio::task::yield_now().await;
                }
            })
        };

        let first_pause = tokio::time::timeout(Duration::from_secs(1), controller.pause())
            .await
            .expect("first pause");
        drop(first_pause);
        let second_pause = tokio::time::timeout(Duration::from_secs(1), controller.pause())
            .await
            .expect("second pause");
        let paused_count = read_count.load(Ordering::Relaxed);
        tokio::task::yield_now().await;
        tokio::task::yield_now().await;
        assert_eq!(read_count.load(Ordering::Relaxed), paused_count);
        drop(second_pause);
        reader.abort();
    }
}
