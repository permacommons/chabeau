//! Saving conversations, code blocks and attachments to files.

use super::{input, App, AppActionContext, AppCommand, BlockingJob, FilePromptAction};
use crate::core::attachments::{self, Attachment};
use crate::core::export::{conversation_text, write_file, ExportError};

pub(super) fn handle_file_prompt_action(
    app: &mut App,
    action: FilePromptAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    let job = match action {
        FilePromptAction::SaveBlock { filename, content } => {
            save_block(filename, content, false, |app, filename, content| {
                app.ui.start_file_prompt_save_block(filename, content);
                "File already exists."
            })
        }
        FilePromptAction::SaveAttachments {
            filename,
            attachments,
        } => save_new_attachments(filename, attachments),
        FilePromptAction::CompleteDump { filename, .. }
        | FilePromptAction::CompleteSaveBlock { filename, .. }
        | FilePromptAction::CompleteSaveAttachments { filename, .. }
            if filename.is_empty() =>
        {
            return None;
        }
        FilePromptAction::CompleteDump {
            filename,
            overwrite,
        } => match dump_job(app, filename.clone(), overwrite) {
            Ok(job) => job.then(move |app, dumped, ctx| {
                let status = match dumped {
                    Ok(()) => {
                        close_file_prompt(app);
                        format!("Dumped: {}", filename)
                    }
                    Err(ExportError::AlreadyExists) => {
                        "File exists (Alt+Enter to overwrite)".to_string()
                    }
                    Err(e) => format!("Dump error: {}", e),
                };
                input::set_status_message(app, status, ctx);
                None
            }),
            Err(e) => {
                input::set_status_message(app, format!("Dump error: {}", e), ctx);
                return None;
            }
        },
        FilePromptAction::CompleteSaveBlock {
            filename,
            content,
            overwrite,
        } => save_block(filename, content, overwrite, |_, _, _| {
            "File already exists."
        }),
        FilePromptAction::CompleteSaveAttachments {
            filename,
            attachments,
            overwrite,
        } => save_attachments(filename, attachments, overwrite, |_, _, _| {
            "File already exists (Alt+Enter to overwrite)"
        }),
    };
    Some(job.into())
}

/// Writes the conversation to a file. Fails right away if there is nothing to
/// write.
pub(crate) fn dump_job(
    app: &App,
    filename: String,
    overwrite: bool,
) -> Result<BlockingJob<Result<(), ExportError>>, &'static str> {
    let text = conversation_text(&app.ui.messages, &app.persona_manager.get_display_name())
        .ok_or("No conversation to dump - the chat history is empty.")?;
    Ok(BlockingJob::new(
        "Saving file",
        move || write_file(&filename, &text, overwrite),
        |_, dumped, _| dumped,
    ))
}

/// Closes the file prompt, unless the user has already done so.
fn close_file_prompt(app: &mut App) {
    if app.ui.file_prompt().is_some() {
        app.cancel_file_prompt();
    }
}

/// `on_conflict` decides what to do about an existing file, and what to say.
fn save_block(
    filename: String,
    content: String,
    overwrite: bool,
    on_conflict: impl FnOnce(&mut App, String, String) -> &'static str + Send + 'static,
) -> BlockingJob {
    BlockingJob::new(
        "Saving file",
        move || {
            let saved = write_file(&filename, &content, overwrite);
            (saved, filename, content)
        },
        move |app, (saved, filename, content), ctx| {
            let status = match saved {
                Ok(()) => {
                    close_file_prompt(app);
                    format!("Saved to {}", filename)
                }
                Err(ExportError::AlreadyExists) => on_conflict(app, filename, content).to_string(),
                Err(_) => "Error saving code block".to_string(),
            };
            input::set_status_message(app, status, ctx);
            None
        },
    )
}

/// Saves under a generated name, and asks for another if it is taken.
pub(crate) fn save_new_attachments(filename: String, attachments: Vec<Attachment>) -> BlockingJob {
    save_attachments(
        filename,
        attachments,
        false,
        |app, filename, attachments| {
            app.close_inspect();
            app.ui
                .start_file_prompt_save_attachments(filename, attachments);
            "File already exists."
        },
    )
}

/// Whether a message about these should speak of attachments or of files.
fn noun(attachments: &[Attachment]) -> &'static str {
    let only_images = attachments
        .iter()
        .all(|attachment| matches!(attachment, Attachment::Image(_)));
    match (only_images, attachments.len()) {
        (true, 1) => "image",
        (true, _) => "images",
        (false, 1) => "file",
        (false, _) => "files",
    }
}

fn save_attachments(
    filename: String,
    attachments: Vec<Attachment>,
    overwrite: bool,
    on_conflict: impl FnOnce(&mut App, String, Vec<Attachment>) -> &'static str + Send + 'static,
) -> BlockingJob {
    BlockingJob::new(
        "Saving file",
        move || {
            let saved = attachments::save_attachments(&filename, &attachments, overwrite);
            (saved, filename, attachments)
        },
        move |app, (saved, filename, attachments), ctx| {
            let noun = noun(&attachments);
            let status = match saved {
                Ok(paths) => {
                    close_file_prompt(app);
                    match paths.as_slice() {
                        [path] => format!("Saved to {path}"),
                        paths => format!("Saved {} {noun}: {}", paths.len(), paths.join(", ")),
                    }
                }
                Err(ExportError::AlreadyExists) => {
                    on_conflict(app, filename, attachments).to_string()
                }
                Err(ExportError::Io(error)) => format!("Error saving {noun}: {error}"),
            };
            input::set_status_message(app, status, ctx);
            None
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::{create_test_app, create_test_message};
    use tempfile::tempdir;

    /// Applies an action along with the export it starts.
    fn handle_file_prompt_action(app: &mut App, action: FilePromptAction, ctx: AppActionContext) {
        if let Some(AppCommand::Blocking(job)) = super::handle_file_prompt_action(app, action, ctx)
        {
            app.run_job_inline(job, ctx);
        }
    }

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn file_prompt_dump_success_sets_status_and_closes_prompt() {
        let mut app = create_test_app();
        app.ui.messages.push_back(create_test_message("user", "hi"));
        let dir = tempdir().unwrap();
        let path = dir.path().join("dump.txt");
        let filename = path.to_str().unwrap().to_string();

        app.ui.start_file_prompt_dump(filename.clone());

        handle_file_prompt_action(
            &mut app,
            FilePromptAction::CompleteDump {
                filename: filename.clone(),
                overwrite: false,
            },
            default_ctx(),
        );

        assert!(path.exists());
        assert_eq!(
            app.ui.status.as_deref(),
            Some(&format!("Dumped: {}", filename)[..])
        );
        assert!(app.ui.file_prompt().is_none());
    }

    #[test]
    fn file_prompt_dump_existing_without_overwrite_sets_status() {
        let mut app = create_test_app();
        app.ui.messages.push_back(create_test_message("user", "hi"));
        let dir = tempdir().unwrap();
        let path = dir.path().join("dump.txt");
        std::fs::write(&path, "existing").unwrap();
        let filename = path.to_str().unwrap().to_string();

        app.ui.start_file_prompt_dump(filename.clone());

        handle_file_prompt_action(
            &mut app,
            FilePromptAction::CompleteDump {
                filename,
                overwrite: false,
            },
            default_ctx(),
        );

        assert_eq!(
            app.ui.status.as_deref(),
            Some("File exists (Alt+Enter to overwrite)")
        );
        assert!(app.ui.file_prompt().is_some());
    }

    #[test]
    fn file_prompt_save_block_success_writes_file() {
        let mut app = create_test_app();
        let dir = tempdir().unwrap();
        let path = dir.path().join("snippet.rs");
        let filename = path.to_str().unwrap().to_string();

        app.ui
            .start_file_prompt_save_block(filename.clone(), "fn main() {}".into());

        handle_file_prompt_action(
            &mut app,
            FilePromptAction::CompleteSaveBlock {
                filename: filename.clone(),
                content: "fn main() {}".into(),
                overwrite: true,
            },
            default_ctx(),
        );

        assert!(path.exists());
        assert_eq!(
            app.ui.status.as_deref(),
            Some(&format!("Saved to {}", filename)[..])
        );
        assert!(app.ui.file_prompt().is_none());
    }
    #[test]
    fn file_prompt_save_image_writes_file_and_closes_prompt() {
        let mut app = create_test_app();
        let dir = tempdir().unwrap();
        let path = dir.path().join("chart.png");
        let filename = path.to_str().unwrap().to_string();
        let image = crate::utils::test_utils::test_png_attachment(32, 16);

        app.ui
            .start_file_prompt_save_attachments(filename.clone(), vec![image.clone().into()]);
        handle_file_prompt_action(
            &mut app,
            FilePromptAction::CompleteSaveAttachments {
                filename: filename.clone(),
                attachments: vec![image.into()],
                overwrite: false,
            },
            default_ctx(),
        );

        assert!(path.exists());
        assert_eq!(
            app.ui.status.as_deref(),
            Some(&format!("Saved to {}", filename)[..])
        );
        assert!(app.ui.file_prompt().is_none());
    }

    #[test]
    fn file_prompt_save_image_handles_exists_and_multiple() {
        let mut app = create_test_app();
        let dir = tempdir().unwrap();
        let path = dir.path().join("chart.png");
        let filename = path.to_str().unwrap().to_string();
        let first = crate::utils::test_utils::test_png_attachment(16, 16);
        let second = crate::utils::test_utils::test_png_attachment(32, 16);
        std::fs::write(&path, b"existing").unwrap();

        app.ui
            .start_file_prompt_save_attachments(filename.clone(), vec![first.clone().into()]);
        handle_file_prompt_action(
            &mut app,
            FilePromptAction::CompleteSaveAttachments {
                filename: filename.clone(),
                attachments: vec![first.into()],
                overwrite: false,
            },
            default_ctx(),
        );
        assert_eq!(
            app.ui.status.as_deref(),
            Some("File already exists (Alt+Enter to overwrite)")
        );
        assert!(app.ui.file_prompt().is_some());

        let multi_base = dir.path().join("variants.png");
        let attachments: Vec<Attachment> = vec![second.clone().into(), second.into()];
        handle_file_prompt_action(
            &mut app,
            FilePromptAction::CompleteSaveAttachments {
                filename: multi_base.to_str().unwrap().to_string(),
                attachments,
                overwrite: false,
            },
            default_ctx(),
        );
        assert!(dir.path().join("variants-1.png").exists());
        assert!(dir.path().join("variants-2.png").exists());
        assert!(app
            .ui
            .status
            .as_deref()
            .is_some_and(|status| status.starts_with("Saved 2 images:")));
    }

    #[test]
    fn a_generated_name_that_is_taken_opens_a_prompt() {
        let mut app = create_test_app();
        let dir = tempdir().unwrap();
        let path = dir.path().join("block.rs");
        std::fs::write(&path, "existing").unwrap();

        handle_file_prompt_action(
            &mut app,
            FilePromptAction::SaveBlock {
                filename: path.to_str().unwrap().to_string(),
                content: "new".into(),
            },
            default_ctx(),
        );

        assert!(app.ui.file_prompt().is_some());
        assert_eq!(app.ui.status.as_deref(), Some("File already exists."));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "existing");
    }

    #[test]
    fn cancelling_the_prompt_during_a_save_keeps_the_next_draft() {
        let mut app = create_test_app();
        app.ui.messages.push_back(create_test_message("user", "hi"));
        let dir = tempdir().unwrap();
        let filename = dir.path().join("dump.txt").to_str().unwrap().to_string();
        app.ui.start_file_prompt_dump(filename.clone());
        let action = FilePromptAction::CompleteDump {
            filename,
            overwrite: false,
        };
        let Some(AppCommand::Blocking(job)) =
            super::handle_file_prompt_action(&mut app, action, default_ctx())
        else {
            panic!("expected a job");
        };

        app.cancel_file_prompt();
        app.ui.set_input_text("next message".into());
        app.run_job_inline(job, default_ctx());

        assert_eq!(app.ui.get_input_text(), "next message");
    }
}
