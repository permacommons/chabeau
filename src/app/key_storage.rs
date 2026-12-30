//! Makes sure that there is a place for keys before one is saved.

use super::{App, AppCommand, BlockingJob};
use crate::core::keyring::{allow_plain_key_file, start_new_key_file, storage, Storage};
use crate::core::message::AppMessageKind;
use crate::ui::form::{Form, FormOutcome};
use std::path::Path;

/// Goes on with `save` once a key can be saved. The user is asked first if
/// keys can only be kept in plain text, or if the file with their keys can't be read. `give_up` gets the reason if there is no place for keys.
pub(super) fn with_key_storage(
    save: impl FnOnce(&mut App) -> Option<AppCommand> + Send + 'static,
    give_up: impl FnOnce(&mut App, String) + Send + 'static,
) -> BlockingJob {
    BlockingJob::new("Checking key storage", storage, move |app, storage, _| {
        prepare(app, storage, save, give_up)
    })
}

fn prepare(
    app: &mut App,
    storage: Storage,
    save: impl FnOnce(&mut App) -> Option<AppCommand> + Send + 'static,
    give_up: impl FnOnce(&mut App, String) + Send + 'static,
) -> Option<AppCommand> {
    match storage {
        Storage::Keychain | Storage::KeyFile => {}
        Storage::NewEncryptedFile(path) => {
            let text = format!(
                "No keychain is running, so Chabeau keeps your keys in an encrypted file: {}",
                path.display()
            );
            app.conversation()
                .add_app_message(AppMessageKind::Info, text);
        }
        Storage::NeedsConsent(path) => {
            let question = Question {
                form: consent_form(&path),
                refused: "Not saved, as there is no place for the key.",
                create: allow_plain_key_file,
            };
            question.ask(app, save, give_up);
            return None;
        }
        Storage::Unreadable(path, error) => {
            let question = Question {
                form: new_file_form(&path, &error),
                refused: "Not saved, as the file with your keys can't be read.",
                create: start_new_key_file,
            };
            question.ask(app, save, give_up);
            return None;
        }
    }
    save(app)
}

/// Asks before a file for keys is created.
struct Question {
    form: Form,
    refused: &'static str,
    create: fn() -> Result<(), String>,
}

impl Question {
    fn ask(
        self,
        app: &mut App,
        save: impl FnOnce(&mut App) -> Option<AppCommand> + Send + 'static,
        give_up: impl FnOnce(&mut App, String) + Send + 'static,
    ) {
        app.forms.open(self.form, move |app, outcome, _| {
            if !matches!(outcome, FormOutcome::Submitted(_)) {
                give_up(app, self.refused.into());
                return None;
            }
            let job = BlockingJob::new("Creating key file", self.create, move |app, created, _| {
                match created {
                    Ok(()) => save(app),
                    Err(problem) => {
                        give_up(app, format!("Couldn't save: {problem}"));
                        None
                    }
                }
            });
            Some(job.into())
        });
    }
}

fn new_file_form(path: &Path, error: &str) -> Form {
    Form::new("Start a new file for keys?")
        .text("Chabeau can't read the file with your keys:")
        .text(&path.display().to_string())
        .text(error)
        .text("This can be temporary. To keep your keys, press Esc and try again later, or after a restart of the computer. If it lasts, start a new file and enter your keys again.")
        .warning("Chabeau won't use the keys in the old file any more. It stays there as a backup.")
        .submit_label(Some("start new file"))
}

fn consent_form(path: &Path) -> Form {
    Form::new("Store keys in a file?")
        .text("No keychain is running on this computer. Chabeau can keep your keys in a file that only you can read:")
        .text(&path.display().to_string())
        .warning("The file isn't encrypted.")
        .submit_label(Some("store keys"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppActionContext;
    use crate::utils::test_utils::create_test_app;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn saving(app: &mut App, storage: Storage) -> Option<AppCommand> {
        let save = |app: &mut App| {
            app.ui.status = Some("saved".into());
            None
        };
        prepare(app, storage, save, |app, _| {
            app.ui.status = Some("gave up".into());
        })
    }

    fn finish(app: &mut App, command: Option<AppCommand>) {
        if let Some(AppCommand::Blocking(job)) = command {
            app.run_job_inline(job, AppActionContext::default());
        }
    }

    fn press(app: &mut App, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        let command = app.handle_form_key(&key, AppActionContext::default());
        finish(app, command);
    }

    #[test]
    fn some_files_are_only_created_if_the_user_agrees() {
        let mut app = create_test_app();
        for storage in [
            Storage::NeedsConsent("/data/keys.json".into()),
            Storage::Unreadable("/data/keys.cred".into(), "timed out".into()),
        ] {
            for (key, status) in [(KeyCode::Esc, "gave up"), (KeyCode::Enter, "saved")] {
                let command = saving(&mut app, storage.clone());
                assert!(command.is_none());
                assert_eq!(app.ui.status.take(), None);
                press(&mut app, key);
                assert_eq!(app.ui.status.take().as_deref(), Some(status));
            }
        }
    }

    #[test]
    fn other_places_need_no_question() {
        let mut app = create_test_app();
        let messages = app.ui.messages.len();
        for (storage, notes) in [
            (Storage::Keychain, 0),
            (Storage::KeyFile, 0),
            (Storage::NewEncryptedFile("/data/keys.cred".into()), 1),
        ] {
            let command = saving(&mut app, storage);
            finish(&mut app, command);
            assert_eq!(app.ui.status.take().as_deref(), Some("saved"));
            assert_eq!(app.ui.messages.len(), messages + notes);
        }
    }
}
