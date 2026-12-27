use super::super::{picker, PickerAction};
use super::{App, AppActionContext, AppCommand, ComposeAction};
use crate::app::BlockingJob;
use crate::commands::{attach_files, read_file};
use crate::core::user_attachments::LoadedFile;
use crate::utils::clipboard::{read_clipboard, read_clipboard_image, ClipboardContent};
use crate::utils::text::sanitize_pasted_text;

enum Pasted {
    Text(String),
    Files(Vec<Result<LoadedFile, String>>),
    Nothing(Option<String>),
}

pub(super) fn handle_compose_action(
    app: &mut App,
    action: ComposeAction,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    match action {
        ComposeAction::ToggleComposeMode => {
            app.toggle_compose_mode();
            None
        }
        ComposeAction::CancelFilePrompt => {
            app.cancel_file_prompt();
            None
        }
        ComposeAction::CancelInPlaceEdit => {
            if app.has_in_place_edit() {
                app.cancel_in_place_edit();
                app.ui.finish_input();
            }
            None
        }
        ComposeAction::FinishInput => {
            app.ui.finish_input();
            None
        }
        ComposeAction::PasteClipboard { image_only } => {
            paste_clipboard_job(app, image_only).map(Into::into)
        }
        ComposeAction::CompletePath => crate::commands::complete_path_job(app).map(Into::into),
        ComposeAction::Paste { text } => {
            if app.forms.is_open() {
                app.forms.paste(&text);
                return None;
            }
            if app.active_picker().is_some() {
                return picker::handle_picker_action(app, PickerAction::PickerPaste { text }, ctx);
            }
            if app.inspect_state().is_none() {
                if app.ui.accepts_text() {
                    app.insert_into_input(&text);
                } else {
                    app.conversation().set_status(CANT_PASTE);
                }
            }
            None
        }
    }
}

/// Pastes what was last copied or cut in the input, as the system clipboard can't be read.
fn paste_own_copy(app: &mut App, error: String) {
    let has_other_target = app.forms.is_open() || app.active_picker().is_some();
    if has_other_target || !app.ui.paste_input_clipboard() {
        app.conversation().set_status(error);
    }
}

const CANT_PASTE: &str = "Can't paste here";

/// Reads the clipboard into the input, or into an open form or picker. With `image_only`, nothing happens unless
/// it holds an image.
fn paste_clipboard_job(app: &App, image_only: bool) -> Option<BlockingJob> {
    let accepts = |app: &App| {
        app.forms.is_open()
            || (app.inspect_state().is_none()
                && (app.active_picker().is_some() || app.ui.accepts_text()))
    };
    let attachable =
        app.ui.accepts_attachments() && !app.forms.is_open() && app.active_picker().is_none();
    if !accepts(app) || (image_only && !attachable) {
        return None;
    }
    Some(BlockingJob::new(
        "Reading clipboard",
        move || {
            let content = if image_only {
                read_clipboard_image().map(ClipboardContent::Image)
            } else {
                read_clipboard(attachable)
            };
            match content {
                Ok(ClipboardContent::Text(text)) => Pasted::Text(sanitize_pasted_text(&text)),
                Ok(ClipboardContent::Image(bytes)) => {
                    Pasted::Files(vec![LoadedFile::image(&bytes, None)
                        .map_err(|err| format!("Can't attach the image: {err}"))])
                }
                Ok(ClipboardContent::Files(paths)) => {
                    Pasted::Files(paths.iter().map(|path| read_file(path)).collect())
                }
                Err(error) => Pasted::Nothing((!image_only).then_some(error)),
            }
        },
        move |app, pasted, ctx| {
            if !accepts(app) {
                return None;
            }
            match pasted {
                Pasted::Text(text) if app.forms.is_open() => app.forms.paste(&text),
                Pasted::Text(text) if app.active_picker().is_some() => {
                    return picker::handle_picker_action(
                        app,
                        PickerAction::PickerPaste { text },
                        ctx,
                    );
                }
                Pasted::Files(_) if app.forms.is_open() || app.active_picker().is_some() => {}
                Pasted::Text(text) => app.insert_into_input(&text),
                Pasted::Files(files) => attach_files(app, files),
                Pasted::Nothing(Some(error)) => paste_own_copy(app, error),
                Pasted::Nothing(None) => {}
            }
            None
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::create_test_app;

    #[test]
    fn own_copy_is_pasted_if_the_clipboard_cannot_be_read() {
        let mut app = create_test_app();
        paste_own_copy(&mut app, "no clipboard".to_string());
        assert_eq!(app.ui.status.as_deref(), Some("no clipboard"));

        app.ui.set_input_text("text".to_string());
        app.ui.select_all_input();
        app.ui.take_input_selection(false);
        paste_own_copy(&mut app, "no clipboard".to_string());
        assert_eq!(app.ui.get_input_text(), "texttext");
    }
}
