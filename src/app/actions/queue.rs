//! Ordering of actions around blocking jobs.

use std::collections::VecDeque;

use super::{
    apply_action, App, AppAction, AppActionEnvelope, AppCommand, BlockingAction, CommandAction,
    InputAction, StreamingAction,
};

/// Actions waiting to be applied, oldest first.
///
/// While a blocking job runs, user actions that depend on the state it will
/// change stay queued. Without that, a message sent right after a provider
/// switch could go to the old provider. Everything else keeps flowing: stream
/// updates, cancelling, and edits to the input.
#[derive(Default)]
pub struct ActionQueue {
    pending: VecDeque<AppActionEnvelope>,
    /// Description of the job that has yet to report back.
    running_job: Option<&'static str>,
}

impl ActionQueue {
    pub fn push(&mut self, envelope: AppActionEnvelope) {
        self.pending.push_back(envelope);
    }

    /// The description of the job from [`apply_ready`](Self::apply_ready) that
    /// has yet to report back, if any.
    pub fn running_job(&self) -> Option<&'static str> {
        self.running_job
    }

    /// Whether [`apply_ready`](Self::apply_ready) would apply anything.
    pub fn has_ready(&self) -> bool {
        self.next_ready().is_some()
    }

    /// Applies every action that doesn't have to wait and returns the commands
    /// to start. The caller must run a returned [`AppCommand::Blocking`] and
    /// push its [`BlockingAction::Finished`].
    pub fn apply_ready(&mut self, app: &mut App) -> Vec<AppCommand> {
        let mut commands = Vec::new();
        while let Some(envelope) = self.next_ready().and_then(|i| self.pending.remove(i)) {
            if matches!(
                envelope.action,
                AppAction::Blocking(BlockingAction::Finished { .. })
            ) {
                self.running_job = None;
            }
            let command = apply_action(app, envelope.action, envelope.context);
            if let Some(AppCommand::Blocking(job)) = &command {
                debug_assert!(self.running_job.is_none(), "only one job may run at a time");
                self.running_job = Some(job.description());
            }
            commands.extend(command);
        }
        commands
    }

    fn next_ready(&self) -> Option<usize> {
        if self.running_job.is_none() {
            return (!self.pending.is_empty()).then_some(0);
        }
        self.pending
            .iter()
            .position(|envelope| !waits_for_job(&envelope.action))
    }
}

/// Whether an action has to wait while a blocking job runs. Any action that can
/// itself start a job must wait.
fn waits_for_job(action: &AppAction) -> bool {
    match action {
        AppAction::Blocking(_) => false,
        AppAction::Picker(_) | AppAction::FilePrompt(_) | AppAction::Form(_) => true,
        AppAction::Input(action) => match action {
            InputAction::Inspect(_) => true,
            InputAction::Command(action) => matches!(
                action,
                CommandAction::ProcessCommand { .. }
                    | CommandAction::CopyText { .. }
                    | CommandAction::SaveAndQuit
            ),
            InputAction::Compose(action) => matches!(
                action,
                super::ComposeAction::CompletePath | super::ComposeAction::PasteClipboard { .. }
            ),
            InputAction::Status(_) => false,
        },
        AppAction::Streaming(action) => matches!(
            action,
            StreamingAction::SubmitMessage { .. }
                | StreamingAction::RefineLastMessage { .. }
                | StreamingAction::RetryLastMessage
                | StreamingAction::McpSendPendingWithoutTools
                // Sends the message that was waiting for MCP.
                | StreamingAction::McpInitCompleted { .. }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{AppActionContext, BlockingJob, ComposeAction, StatusAction};
    use crate::utils::test_utils::create_test_app;

    fn push(queue: &mut ActionQueue, action: impl Into<AppAction>) {
        queue.push(AppActionEnvelope {
            action: action.into(),
            context: AppActionContext::default(),
        });
    }

    fn finish(queue: &mut ActionQueue, job: BlockingJob) {
        push(
            queue,
            BlockingAction::Finished {
                description: job.description(),
                completion: job.run(),
            },
        );
    }

    fn command(input: &str) -> InputAction {
        CommandAction::ProcessCommand {
            input: input.into(),
        }
        .into()
    }

    fn take_job(mut commands: Vec<AppCommand>) -> BlockingJob {
        assert_eq!(commands.len(), 1);
        match commands.remove(0) {
            AppCommand::Blocking(job) => job,
            _ => panic!("expected a blocking job"),
        }
    }

    #[test]
    fn a_message_sent_during_a_job_waits_for_its_result() {
        let mut app = create_test_app();
        let mut queue = ActionQueue::default();
        push(&mut queue, command("/theme light"));
        push(&mut queue, command("hello"));

        let job = take_job(queue.apply_ready(&mut app));
        assert_eq!(queue.running_job(), Some("Loading theme"));
        assert!(!queue.has_ready());
        assert!(app.ui.messages.is_empty(), "the message is still queued");

        finish(&mut queue, job);
        let commands = queue.apply_ready(&mut app);
        assert_eq!(app.ui.current_theme_id.as_deref(), Some("light"));
        assert!(matches!(commands[..], [AppCommand::SpawnStream(_)]));
        assert_eq!(queue.running_job(), None);
    }

    #[test]
    fn typing_status_and_stream_actions_keep_flowing_during_a_job() {
        let mut app = create_test_app();
        let mut queue = ActionQueue::default();
        push(&mut queue, command("/theme light"));
        let _job = take_job(queue.apply_ready(&mut app));
        let (token, _) = app.conversation().start_new_stream();

        push(&mut queue, command("queued"));
        push(
            &mut queue,
            InputAction::from(ComposeAction::Paste {
                text: "draft".into(),
            }),
        );
        push(
            &mut queue,
            InputAction::from(StatusAction::SetStatus {
                message: "busy".into(),
            }),
        );
        push(&mut queue, StreamingAction::CancelStreaming);

        assert!(queue.has_ready());
        assert!(queue.apply_ready(&mut app).is_empty());
        assert_eq!(app.ui.get_input_text(), "draft");
        assert!(token.is_cancelled());
        assert!(app.ui.messages.is_empty());
        assert!(!queue.has_ready());
    }

    #[test]
    fn jobs_requested_together_run_one_after_the_other() {
        let mut app = create_test_app();
        let mut queue = ActionQueue::default();
        push(&mut queue, command("/theme light"));
        push(&mut queue, command("/theme dark"));

        let first = take_job(queue.apply_ready(&mut app));
        finish(&mut queue, first);
        let second = take_job(queue.apply_ready(&mut app));
        assert_eq!(app.ui.current_theme_id.as_deref(), Some("light"));
        assert_eq!(queue.running_job(), Some("Loading theme"));

        finish(&mut queue, second);
        assert!(queue.apply_ready(&mut app).is_empty());
        assert_eq!(app.ui.current_theme_id.as_deref(), Some("dark"));
    }

    #[test]
    fn a_slow_job_notice_does_not_outlive_the_job() {
        let mut app = create_test_app();
        let mut queue = ActionQueue::default();
        push(&mut queue, command("/theme"));
        let job = take_job(queue.apply_ready(&mut app));

        push(
            &mut queue,
            BlockingAction::Slow {
                description: job.description(),
            },
        );
        queue.apply_ready(&mut app);
        assert_eq!(app.ui.status.as_deref(), Some("Loading themes…"));

        finish(&mut queue, job);
        queue.apply_ready(&mut app);
        assert_eq!(app.ui.status, None);
        assert!(app.theme_picker_state().is_some());
    }
}
