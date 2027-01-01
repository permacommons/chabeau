//! Wait for work without changing which messages the chat loop processes first.

use std::time::Duration;
use tokio::sync::mpsc::{error::TryRecvError, UnboundedReceiver};

/// The message that woke the loop stays at the front until its normal turn.
/// In particular, a pending action must still stop the next key from running.
pub(super) struct Inbox<T> {
    first: Option<T>,
    rx: UnboundedReceiver<T>,
}

impl<T> Inbox<T> {
    pub(super) fn new(rx: UnboundedReceiver<T>) -> Self {
        Self { first: None, rx }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.first.is_none() && self.rx.is_empty()
    }

    pub(super) fn try_recv(&mut self) -> Result<T, TryRecvError> {
        self.first.take().map_or_else(|| self.rx.try_recv(), Ok)
    }

    pub(super) async fn recv(&mut self) -> Option<T> {
        match self.first.take() {
            Some(item) => Some(item),
            None => self.rx.recv().await,
        }
    }
}

pub(super) async fn wait_for_work<E, S, A>(
    events: &mut Inbox<E>,
    stream: &mut Inbox<S>,
    actions: &mut Inbox<A>,
    timeout: Duration,
) {
    if timeout.is_zero() || !events.is_empty() || !stream.is_empty() || !actions.is_empty() {
        return;
    }
    tokio::select! {
        Some(event) = events.rx.recv() => events.first = Some(event),
        Some(update) = stream.rx.recv() => stream.first = Some(update),
        Some(action) = actions.rx.recv() => actions.first = Some(action),
        _ = tokio::time::sleep(timeout) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;
    use tokio::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn wakes_for_each_source_and_preserves_delivery_order() {
        for source in 0..3 {
            let (event_tx, events) = unbounded_channel();
            let (stream_tx, stream) = unbounded_channel();
            let (action_tx, actions) = unbounded_channel();
            let (mut events, mut stream, mut actions) =
                (Inbox::new(events), Inbox::new(stream), Inbox::new(actions));
            let senders = [event_tx, stream_tx, action_tx];
            let tx = senders[source].clone();
            tokio::spawn(async move {
                tx.send(1).unwrap();
            });
            let start = Instant::now();
            for _ in 0..2 {
                wait_for_work(
                    &mut events,
                    &mut stream,
                    &mut actions,
                    Duration::from_secs(1),
                )
                .await;
            }
            assert_eq!(Instant::now(), start);
            let inbox = &mut [&mut events, &mut stream, &mut actions][source];
            assert!(!inbox.is_empty());
            senders[source].send(2).unwrap();
            assert_eq!(inbox.try_recv().unwrap(), 1);
            assert_eq!(inbox.try_recv().unwrap(), 2);
            assert!(inbox.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_or_closed_channels_wait_for_the_deadline() {
        let (_tx, events) = unbounded_channel::<()>();
        let mut events = Inbox::new(events);
        let mut stream = Inbox::new(unbounded_channel::<()>().1);
        let mut actions = Inbox::new(unbounded_channel::<()>().1);
        let start = Instant::now();
        let frame = Duration::from_millis(16);
        wait_for_work(&mut events, &mut stream, &mut actions, frame).await;
        assert_eq!(start.elapsed(), frame);
    }
}
