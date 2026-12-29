//! Small forms for setting up what isn't part of a list in the config file: the key for web
//! searches, and character cards.

use super::key_storage::with_key_storage;
use super::picker::{web_search_behavior_summary, PickerMode};
use super::{App, AppCommand, BlockingJob};
use crate::app::form_values::Values;
use crate::character::import::{import_card, ImportError};
use crate::core::services::{configured_env_var, find_builtin_service, ServiceTokenStore};
use crate::ui::form::{Field, Form, FormOutcome};

const BRAVE: &str = "brave";

/// What is known about the key for Brave Search.
#[derive(Clone, Copy)]
struct SearchKey {
    is_stored: bool,
    /// The environment variable that is used instead, if there is one.
    variable: Option<&'static str>,
}

impl App {
    /// Opens the settings of the tool that is selected in the list, if it has any.
    pub(crate) fn edit_selected_tool(&mut self) -> Option<AppCommand> {
        if self.current_picker_mode() != Some(PickerMode::Tools) {
            return None;
        }
        if self.picker_state()?.selected_id()? != "web_search" {
            return None;
        }
        let job = BlockingJob::new(
            "Loading settings",
            || {
                let stored = search_keys().get_token(BRAVE);
                SearchKey {
                    is_stored: matches!(stored, Ok(Some(_))),
                    variable: find_builtin_service(BRAVE).and_then(configured_env_var),
                }
            },
            |app, key, _| {
                open_search_form(app, key, "", None);
                None
            },
        );
        Some(job.into())
    }

    /// Opens the form for importing a character card.
    pub(crate) fn import_character(&mut self) {
        open_import_form(self, &Values::default(), None);
    }
}

fn search_keys() -> ServiceTokenStore {
    ServiceTokenStore::new_with_keyring(!cfg!(test))
}

/// `problem` says why the `entered` key couldn't be saved.
fn open_search_form(app: &mut App, key: SearchKey, entered: &str, problem: Option<String>) {
    let mut form = Form::new("Web search")
        .submit_label(Some("save"))
        .starts_changed(problem.is_some())
        .text("Web searches use Exa Search, which is free and needs no key. With a key for Brave Search, they use that instead.");
    if let Some(problem) = problem {
        form = form.warning(&problem);
    }
    if let Some(variable) = key.variable {
        form = form.hint(&format!(
            "The key in {variable} is used at the moment. It takes precedence over the one here."
        ));
    }
    if key.is_stored {
        form = form
            .decline_label("remove key")
            .decline_question("Remove the stored API key?");
    }
    let form = form.field(
        Field::secret("key", "Brave Search API key", entered, key.is_stored)
            .required(true)
            .description(
                "Kept in your keychain, or in a key file if there is none. Not in the config file.",
            ),
    );
    app.forms.open(form, move |_, outcome, _| {
        let new_key = match outcome {
            FormOutcome::Submitted(values) => {
                let entered = Values::from(values).secret("key").to_owned();
                if entered.is_empty() {
                    // The stored one stays.
                    return None;
                }
                Some(entered)
            }
            FormOutcome::Declined => None,
            FormOutcome::Cancelled | FormOutcome::Shortcut(_) => return None,
        };
        Some(save_search_key(key, new_key).into())
    });
}

/// Removes the stored key if there is no new one.
fn save_search_key(old: SearchKey, new_key: Option<String>) -> BlockingJob {
    let entered = new_key.clone().unwrap_or_default();
    let has_key = new_key.is_some();
    let form = entered.clone();
    let save = BlockingJob::new(
        "Saving key",
        move || {
            let store = search_keys();
            let saved = match &new_key {
                Some(key) => store.set_token(BRAVE, key.trim()),
                None => store.remove_token(BRAVE).map(|_| ()),
            };
            let status = match new_key {
                Some(_) => "Saved key for Brave Search",
                None => "Removed key for Brave Search",
            };
            let saved = saved.map_err(|error| error.to_string());
            saved.map(|()| (status, web_search_behavior_summary()))
        },
        move |app, saved, _| {
            match saved {
                Ok((status, behavior)) => {
                    if let Some(state) = app.tools_picker_state_mut() {
                        state.web_search_behavior = behavior;
                    }
                    app.conversation().set_status(status);
                }
                Err(error) => {
                    let problem = format!("Couldn't save: {error}");
                    open_search_form(app, old, &entered, Some(problem));
                }
            }
            None
        },
    );
    if !has_key {
        return save;
    }
    with_key_storage(
        |_| Some(save.into()),
        move |app, problem| open_search_form(app, old, &form, Some(problem)),
    )
}

fn open_import_form(app: &mut App, values: &Values, problem: Option<&ImportError>) {
    let mut form = Form::new("Import character card")
        .submit_label(Some("import"))
        .starts_changed(problem.is_some());
    if let Some(problem) = problem {
        form = form.warning(&match problem {
            ImportError::AlreadyExists(name) => format!("You already have a card named {name}."),
            problem => problem.to_string(),
        });
    }
    form = form.field(
        Field::text("file", "File", values.text("file"))
            .required(true)
            .one_line()
            .description("A JSON or PNG file. Enter its path, or drop the file into the terminal. Chabeau makes a copy."),
    );
    if matches!(problem, Some(ImportError::AlreadyExists(_))) {
        form = form.field(Field::toggle("replace", "Replace the existing card", false));
    }
    app.forms.open(form, |_, outcome, _| match outcome {
        FormOutcome::Submitted(values) => Some(import(values.into()).into()),
        _ => None,
    });
}

fn import(values: Values) -> BlockingJob {
    let file = values.text("file").trim().to_owned();
    let replaces = values.toggle("replace").unwrap_or(false);
    BlockingJob::new(
        "Importing character card",
        move || {
            let path = crate::commands::single_path(&file).map_err(ImportError::IoError)?;
            import_card(path, replaces)
        },
        move |app, imported, _| match imported {
            Ok(card) => {
                let list = app.character_picker_job().then(move |app, command, _| {
                    app.picker.select(&card.name);
                    let status = format!("Imported character: {}", card.name);
                    app.conversation().set_status(status);
                    command
                });
                Some(list.into())
            }
            Err(problem) => {
                open_import_form(app, &values, Some(&problem));
                None
            }
        },
    )
}

/// Tests never store keys, so that a stored one has to be made up.
#[cfg(test)]
impl App {
    pub(crate) fn open_search_form_with_stored_key(&mut self) {
        let key = SearchKey {
            is_stored: true,
            variable: None,
        };
        open_search_form(self, key, "", None);
    }
}
