use super::{registry::CommandInvocation, CommandResult};
use crate::ui::form::{Field, FieldValue, Form, FormOutcome};
use crate::{app::App, core::compaction::active};

pub(super) fn handle(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    let args = invocation.args_text().trim();
    if matches!(args, "show" | "edit" | "undo") {
        let Some(index) = active(&app.ui.messages) else {
            app.conversation().set_status("No active summary.");
            return CommandResult::Continue;
        };
        let checkpoint = app.ui.messages[index].checkpoint.as_mut().unwrap();
        match args {
            "show" => {
                let content = checkpoint.context();
                app.open_inspect("Context summary".into(), content);
            }
            "edit" => {
                let form = Form::new("Edit context summary")
                    .submit_label(Some("save"))
                    .field(
                        Field::text("summary", "Summary", &checkpoint.summary)
                            .required(true)
                            .verify(|text| {
                                if text.trim().is_empty() {
                                    Err("Enter a summary.".into())
                                } else {
                                    Ok(())
                                }
                            }),
                    );
                app.forms.open(form, move |app, outcome, _| {
                    if let FormOutcome::Submitted(values) = outcome {
                        if let Some((_, FieldValue::Text(text))) = values.into_iter().next() {
                            let checkpoint = app.ui.messages.get_mut(index)?.checkpoint.as_mut()?;
                            checkpoint.summary = text;
                            app.context_changed("Updated context summary.");
                        }
                    }
                    None
                });
            }
            _ => {
                app.ui.messages[index].checkpoint = None;
                app.context_changed("Undid the last compaction.");
            }
        }
    } else {
        match app.prepare_compaction(args) {
            Ok(job) => return CommandResult::Compact(job),
            Err(error) => app.conversation().set_status(error),
        }
    }
    CommandResult::Continue
}
