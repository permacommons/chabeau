//! Shows the questions of MCP servers, and sends the answers.
//!
//! Permissions that the user gave for tools don't matter here, as only the user can answer.

use super::{App, AppActionContext, AppCommand};
use crate::app::elicitation::{answer, page_answer, question_form, requested_page, Page};
use crate::app::BlockingJob;
use crate::ui::form::{Form, FormOutcome};
use crate::utils::browser::open_in_browser;
use rust_mcp_schema::{RequestId, RpcError};
use serde_json::Value;

pub(super) fn handle_elicitation(
    app: &mut App,
    server_id: String,
    request_id: RequestId,
    params: &Value,
) -> Option<AppCommand> {
    match requested_page(params) {
        Ok(None) => {}
        Ok(Some(page)) => {
            let question = PageQuestion {
                server_id,
                request_id,
                page,
            };
            let can_continue = app.elicitations.is_visited(&question.page.url);
            let form = question.form(app, can_continue);
            let (server_id, request_id) = (question.server_id.clone(), question.request_id.clone());
            let form = app
                .forms
                .open_unexpected(form, |app, outcome, _| question.close(app, outcome));
            app.elicitations.add(&server_id, &request_id, form);
            return None;
        }
        Err(err) => {
            let error = RpcError::invalid_params().with_message(&err);
            return Some(send(server_id, request_id, Err(error)));
        }
    }
    let form = match question_form(&super::resolve_server_label(app, &server_id), params) {
        Ok(form) => form,
        Err(err) => {
            let error = RpcError::invalid_params().with_message(&err);
            return Some(send(server_id, request_id, Err(error)));
        }
    };
    let (server, request) = (server_id.clone(), request_id.clone());
    let form = app.forms.open_unexpected(form, move |app, outcome, _| {
        app.elicitations.remove(&server, &request)?;
        Some(send(server, request, Ok(answer(outcome))))
    });
    app.elicitations.add(&server_id, &request_id, form);
    None
}

/// A question whether to open a web page.
struct PageQuestion {
    server_id: String,
    request_id: RequestId,
    page: Page,
}

impl PageQuestion {
    fn form(&self, app: &App, can_continue: bool) -> Form {
        let server = super::resolve_server_label(app, &self.server_id);
        self.page.form(&server, can_continue)
    }

    fn close(self, app: &mut App, outcome: FormOutcome) -> Option<AppCommand> {
        match outcome {
            FormOutcome::Shortcut('o') => {
                let url = self.page.url.clone();
                let job = BlockingJob::new(
                    "Opening browser",
                    move || open_in_browser(&url).map_err(|err| err.to_string()),
                    |app, result, _| match result {
                        Ok(()) => {
                            app.elicitations.set_visited(&self.page.url);
                            self.close(app, FormOutcome::Submitted(Vec::new()))
                        }
                        Err(err) => {
                            let problem = format!(
                                "⚠ The browser didn't open: {err}. Copy the link to open it yourself."
                            );
                            self.ask_again(app, Some(&problem));
                            None
                        }
                    },
                );
                Some(job.into())
            }
            FormOutcome::Shortcut('c') => {
                app.elicitations.set_visited(&self.page.url);
                let link = self.page.url.to_string();
                self.ask_again(app, None);
                Some(crate::app::actions::copy_text(
                    link,
                    "Copied link".into(),
                    "Can't copy the link: no system clipboard".into(),
                ))
            }
            outcome => {
                app.elicitations.remove(&self.server_id, &self.request_id)?;
                let answer = page_answer(&outcome);
                Some(send(self.server_id, self.request_id, Ok(answer)))
            }
        }
    }

    /// Shows the question again, so that the user can continue after opening the page
    /// without Chabeau's help.
    fn ask_again(self, app: &mut App, problem: Option<&str>) {
        if !app.elicitations.is_open(&self.server_id, &self.request_id) {
            return;
        }
        let mut form = self.form(app, true);
        if let Some(problem) = problem {
            form = form.warning(problem);
        }
        let (server_id, request_id) = (self.server_id.clone(), self.request_id.clone());
        app.elicitations.remove(&server_id, &request_id);
        let form = app
            .forms
            .open(form, |app, outcome, _| self.close(app, outcome));
        app.elicitations.add(&server_id, &request_id, form);
    }
}

/// Closes the form of a question that the server doesn't need an answer to any more.
pub(super) fn handle_cancelled_request(
    app: &mut App,
    server_id: &str,
    request_id: &RequestId,
    ctx: AppActionContext,
) {
    if let Some(form) = app.elicitations.remove(server_id, request_id) {
        app.forms.withdraw(form);
        let server = super::resolve_server_label(app, server_id);
        let status = format!("{server} stopped waiting for your answer");
        crate::app::actions::set_status_message(app, status, ctx);
    }
}

fn send(server_id: String, request_id: RequestId, answer: Result<Value, RpcError>) -> AppCommand {
    AppCommand::AnswerMcpServer {
        server_id,
        request_id,
        answer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::{apply_action, FormAction, StreamingAction};
    use crate::mcp::events::McpServerRequest;
    use crate::mcp::message::ServerRequest;
    use crate::utils::test_utils::create_test_app;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::json;

    fn apply(app: &mut App, action: StreamingAction) -> Option<AppCommand> {
        apply_action(app, action.into(), AppActionContext::default())
    }

    fn ask(app: &mut App, id: i64, params: Value) -> Option<AppCommand> {
        let request = ServerRequest::Elicitation {
            id: RequestId::Integer(id),
            params,
        };
        let request = Box::new(McpServerRequest {
            server_id: "alpha".into(),
            request,
        });
        apply(app, StreamingAction::McpServerRequestReceived { request })
    }

    fn approval() -> Value {
        json!({"message": "OK?", "requestedSchema": {"type": "object", "properties": {}}})
    }

    fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
        app.forms.skip_pause();
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        apply_action(
            app,
            FormAction::Key(key).into(),
            AppActionContext::default(),
        )
    }

    fn assert_answer(command: Option<AppCommand>, id: i64, expected: Value) {
        let Some(AppCommand::AnswerMcpServer {
            server_id,
            request_id,
            answer,
        }) = command
        else {
            panic!("expected an answer");
        };
        assert_eq!(
            (server_id.as_str(), request_id),
            ("alpha", RequestId::Integer(id))
        );
        assert_eq!(answer.unwrap(), expected);
    }

    #[test]
    fn users_answer_one_question_after_the_other() {
        let mut app = create_test_app();
        for id in 1..=3 {
            assert!(ask(&mut app, id, approval()).is_none());
        }
        let accepted = json!({"action": "accept", "content": {}});
        assert_answer(press(&mut app, KeyCode::Enter), 1, accepted);
        let declined = json!({"action": "decline"});
        assert_answer(press(&mut app, KeyCode::Char('d')), 2, declined);
        assert_answer(
            press(&mut app, KeyCode::Esc),
            3,
            json!({"action": "cancel"}),
        );
        assert!(!app.forms.is_open());
    }

    #[test]
    fn permission_for_tools_does_not_answer_questions() {
        let mut app = create_test_app();
        app.mcp_permissions.record(
            "alpha",
            crate::mcp::message::ELICITATION_METHOD,
            crate::mcp::permissions::ToolPermissionDecision::AllowSession,
        );
        assert!(ask(&mut app, 1, approval()).is_none());
        assert!(app.forms.is_open());
    }

    #[test]
    fn pages_can_be_opened_by_hand() {
        let mut app = create_test_app();
        let page = json!({"mode": "url", "message": "Sign in", "url": "https://example.com/x"});
        ask(&mut app, 1, page.clone());
        assert!(
            press(&mut app, KeyCode::Enter).is_none(),
            "nothing was opened yet"
        );
        let copy = press(&mut app, KeyCode::Char('c'));
        assert!(matches!(copy, Some(AppCommand::Blocking(_))));
        let accepted = json!({"action": "accept"});
        assert_answer(press(&mut app, KeyCode::Enter), 1, accepted.clone());

        ask(&mut app, 2, page.clone());
        assert_answer(press(&mut app, KeyCode::Enter), 2, accepted);
        ask(&mut app, 3, page);
        assert_answer(
            press(&mut app, KeyCode::Char('d')),
            3,
            json!({"action": "decline"}),
        );
    }

    #[test]
    fn cancelled_questions_disappear() {
        let mut app = create_test_app();
        ask(&mut app, 1, approval());
        for (server_id, id) in [("beta", 1), ("alpha", 2)] {
            let (server_id, request_id) = (server_id.into(), RequestId::Integer(id));
            apply(
                &mut app,
                StreamingAction::McpServerRequestCancelled {
                    server_id,
                    request_id,
                },
            );
            assert!(app.forms.is_open());
        }
        let (server_id, request_id) = ("alpha".into(), RequestId::Integer(1));
        apply(
            &mut app,
            StreamingAction::McpServerRequestCancelled {
                server_id,
                request_id,
            },
        );
        assert!(!app.forms.is_open());
    }

    #[test]
    fn invalid_questions_are_rejected() {
        let mut app = create_test_app();
        let Some(AppCommand::AnswerMcpServer { answer, .. }) = ask(&mut app, 1, json!({})) else {
            panic!("expected an answer");
        };
        assert_eq!(answer.unwrap_err().code, -32602);
        assert!(!app.forms.is_open());
    }
}
