use std::time::Duration;

use crate::core::app::{BlockingAction, BlockingJob};

use super::ExecutorContext;

/// How long a job may take before the status line mentions it.
pub const SLOW_JOB_NOTICE_DELAY: Duration = Duration::from_millis(300);

/// Runs a job on a blocking thread. It always reports back, even if it panics,
/// because the action queue waits for it.
pub fn spawn_blocking_job(context: ExecutorContext, job: BlockingJob) {
    tokio::spawn(async move {
        let description = job.description();
        let mut work = tokio::task::spawn_blocking(move || job.run());
        let result = tokio::select! {
            result = &mut work => result,
            () = tokio::time::sleep(SLOW_JOB_NOTICE_DELAY) => {
                context.dispatcher.dispatch_many(
                    [BlockingAction::Slow { description }],
                    context.action_context(),
                );
                work.await
            }
        };
        let completion = result.unwrap_or_else(|_| {
            Box::new(move |app, _| {
                app.conversation()
                    .set_status(format!("{description} failed unexpectedly"));
                None
            })
        });
        context.dispatcher.dispatch_many(
            [BlockingAction::Finished {
                description,
                completion,
            }],
            context.action_context(),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::app::{ActionQueue, AppActionDispatcher, AppActionEnvelope};
    use crate::ui::chat_loop::AppHandle;
    use crate::utils::test_utils::create_test_app;
    use std::sync::Arc;
    use tokio::sync::{mpsc, Mutex};

    fn start(job: BlockingJob) -> (AppHandle, mpsc::UnboundedReceiver<AppActionEnvelope>) {
        let app = AppHandle::new(Arc::new(Mutex::new(create_test_app())));
        let (tx, rx) = mpsc::unbounded_channel();
        let context = ExecutorContext {
            app: app.clone(),
            dispatcher: AppActionDispatcher::new(tx),
            cancel_token: None,
            term_size: ratatui::prelude::Size::new(80, 24),
        };
        spawn_blocking_job(context, job);
        (app, rx)
    }

    #[tokio::test]
    async fn the_app_stays_available_while_a_job_runs() {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let job = BlockingJob::new(
            "Waiting",
            move || wait.recv().is_ok(),
            |app, released, _| {
                app.session.model = format!("released-{released}");
                None
            },
        );
        let (app, mut rx) = start(job);
        let mut queue = ActionQueue::default();

        // The job is stuck, but the lock is free and the notice arrives.
        queue.push(rx.recv().await.expect("notice"));
        app.update(|app| queue.apply_ready(app)).await;
        assert_eq!(
            app.read(|app| app.ui.status.clone()).await.as_deref(),
            Some("Waiting…")
        );

        release.send(()).unwrap();
        queue.push(rx.recv().await.expect("completion"));
        app.update(|app| queue.apply_ready(app)).await;
        assert_eq!(
            app.read(|app| app.session.model.clone()).await,
            "released-true"
        );
    }

    #[tokio::test]
    async fn a_panicking_job_still_reports_back() {
        let job = BlockingJob::new("Exploding", || panic!("test panic"), |_, (), _| None);
        let (app, mut rx) = start(job);
        let mut queue = ActionQueue::default();

        queue.push(rx.recv().await.expect("completion"));
        app.update(|app| queue.apply_ready(app)).await;

        assert_eq!(
            app.read(|app| app.ui.status.clone()).await.as_deref(),
            Some("Exploding failed unexpectedly")
        );
    }
}
