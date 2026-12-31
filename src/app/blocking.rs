//! Work that may block: files, the system keyring, helper programs.
//!
//! Reducers and direct `App` updates run while the app lock is held, so
//! anything slow in them freezes drawing and input. A [`BlockingJob`] splits
//! such an operation in two: `work` runs on a blocking thread without access to
//! the `App`, then `complete` applies its result under the lock.
//!
//! Reducers return jobs as [`AppCommand::Blocking`]. While one is running,
//! [`ActionQueue`](super::actions::ActionQueue) holds back the user actions
//! that follow it, so a completion sees the state its reducer left behind.

use super::{App, AppActionContext, AppCommand};
use crate::core::config::data::Config;

/// Applies a finished job's result to the app.
pub type Completion<R = Option<AppCommand>> =
    Box<dyn FnOnce(&mut App, AppActionContext) -> R + Send>;

/// A blocking operation and what to do with its result.
pub struct BlockingJob<R = Option<AppCommand>> {
    description: &'static str,
    work: Box<dyn FnOnce() -> Completion<R> + Send>,
}

impl<R: 'static> BlockingJob<R> {
    /// `description` is shown while a slow job runs, as in "Saving session".
    pub fn new<T: Send + 'static>(
        description: &'static str,
        work: impl FnOnce() -> T + Send + 'static,
        complete: impl FnOnce(&mut App, T, AppActionContext) -> R + Send + 'static,
    ) -> Self {
        Self {
            description,
            work: Box::new(move || {
                let output = work();
                Box::new(move |app, ctx| complete(app, output, ctx))
            }),
        }
    }

    /// Changes the config file. `complete` gets the error text on failure.
    pub fn save_config(
        change: impl FnOnce(&mut Config) -> Result<(), String> + Send + 'static,
        complete: impl FnOnce(&mut App, Result<(), String>, AppActionContext) -> R + Send + 'static,
    ) -> Self {
        Self::new("Saving config", move || save_config(change), complete)
    }

    /// Adds a step that runs under the lock, right after the completion.
    pub fn then<S: 'static>(
        self,
        next: impl FnOnce(&mut App, R, AppActionContext) -> S + Send + 'static,
    ) -> BlockingJob<S> {
        let work = self.work;
        BlockingJob {
            description: self.description,
            work: Box::new(move || {
                let complete = work();
                Box::new(move |app, ctx| {
                    let output = complete(app, ctx);
                    next(app, output, ctx)
                })
            }),
        }
    }

    pub fn description(&self) -> &'static str {
        self.description
    }

    /// Does the blocking part on the current thread.
    pub fn run(self) -> Completion<R> {
        (self.work)()
    }
}

impl From<BlockingJob> for AppCommand {
    fn from(job: BlockingJob) -> Self {
        AppCommand::Blocking(job)
    }
}

/// Changes the config file from inside a job's `work`.
pub(crate) fn save_config(
    change: impl FnOnce(&mut Config) -> Result<(), String>,
) -> Result<(), String> {
    Config::mutate(|config| change(config).map_err(Into::into)).map_err(|err| err.to_string())
}

impl App {
    /// Runs a job, and any job it leads to, on the current thread. Only for
    /// startup, before the event loop is running, and for tests.
    pub fn run_job_inline(
        &mut self,
        job: BlockingJob,
        ctx: AppActionContext,
    ) -> Option<AppCommand> {
        let mut command = job.run()(self, ctx);
        while let Some(AppCommand::Blocking(job)) = command {
            command = job.run()(self, ctx);
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::create_test_app;

    #[test]
    fn inline_run_follows_chained_jobs_and_returns_the_last_command() {
        let mut app = create_test_app();
        let job = BlockingJob::new(
            "First",
            || 20,
            |app, value, _| {
                app.session.model = format!("model-{value}");
                Some(
                    BlockingJob::new(
                        "Second",
                        || (),
                        |_, _, _| {
                            Some(AppCommand::RefreshMcp {
                                setup: None,
                                server_id: "alpha".into(),
                            })
                        },
                    )
                    .into(),
                )
            },
        );

        let command = app.run_job_inline(job, AppActionContext::default());

        assert_eq!(app.session.model, "model-20");
        assert!(matches!(
            command,
            Some(AppCommand::RefreshMcp { setup: None, .. })
        ));
    }

    #[test]
    fn then_sees_the_completion_output_and_the_updated_app() {
        let mut app = create_test_app();
        let job = BlockingJob::new(
            "Counting",
            || 2,
            |app, value, _| {
                app.session.model = "changed".into();
                value * 2
            },
        )
        .then(|app, value, _| (app.session.model.clone(), value));

        assert_eq!(job.description(), "Counting");
        assert_eq!(
            job.run()(&mut app, AppActionContext::default()),
            ("changed".to_string(), 4)
        );
    }
}
