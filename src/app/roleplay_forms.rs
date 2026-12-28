//! Forms for creating, changing and deleting personas and presets.
//!
//! They change the config file, and the managers in [`App`] are then loaded from it.

use super::picker::{is_special_entry, PickerMode, NEW_ENTRY_ID};
use super::{App, AppCommand, BlockingJob};
use crate::core::config::data::{Config, Persona, Preset};
use crate::core::persona::PersonaManager;
use crate::core::preset::PresetManager;
use crate::core::shared_selection::{put_item, remove_item, ManagedItem};
use crate::ui::form::{Field, FieldValue, Form, FormOutcome, TextFormat};
use std::error::Error;

/// Can't be an ID, as `/persona off` and `/preset off` have another meaning.
const OFF: &str = "off";

/// Something in a list of the config file that the user can edit in a form.
trait Editable: ManagedItem + Send + 'static {
    const NAME: &'static str;

    fn find(app: &App, id: &str) -> Option<Self>;
    fn ids(app: &App) -> Vec<String>;
    fn origin(app: &App, id: &str) -> Origin;
    fn label(&self) -> &str;
    /// Adds the fields. The ID can't be one of those that are taken.
    fn add_fields(&self, form: Form, taken: Vec<String>) -> Form;
    fn from_values(values: Vec<(String, FieldValue)>, taken: &[String]) -> Self;
    fn put(self, config: &mut Config, old_id: Option<&str>) -> Result<(), String>;
    fn remove(config: &mut Config, id: &str, keeps_defaults: bool);
    fn reload(
        app: &mut App,
        config: &Config,
        edited: Option<&str>,
        id: &str,
    ) -> Result<(), Box<dyn Error>>;
    fn open_list(app: &mut App);
}

/// Where an item comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Own,
    BuiltIn,
    /// An own one that is used instead of a built-in one.
    Changed,
}

/// What a form shows at first.
struct Draft<T> {
    /// The ID that the item has so far, if it exists.
    id: Option<String>,
    /// The values, which are only different from those of the item after an error.
    item: Option<T>,
    problem: Option<String>,
}

impl App {
    /// Opens the form for a new persona or preset.
    pub(crate) fn create_entry(&mut self, mode: PickerMode) {
        match mode {
            PickerMode::Persona => open_new::<Persona>(self),
            PickerMode::Preset => open_new::<Preset>(self),
            PickerMode::Character => self.import_character(),
            _ => {}
        }
    }

    /// Opens the form for the persona or preset that is selected in the list.
    pub(crate) fn edit_selected_entry(&mut self) {
        let Some(mode) = self.current_picker_mode() else {
            return;
        };
        let selected = self.picker_state().and_then(|state| state.selected_id());
        let Some(id) = selected.map(str::to_owned) else {
            return;
        };
        match mode {
            _ if id == NEW_ENTRY_ID => self.create_entry(mode),
            _ if is_special_entry(&id) => {}
            PickerMode::Persona => open_existing::<Persona>(self, id),
            PickerMode::Preset => open_existing::<Preset>(self, id),
            _ => {}
        }
    }
}

fn open_new<T: Editable>(app: &mut App) {
    let draft = Draft::<T> {
        id: None,
        item: None,
        problem: None,
    };
    open_form(app, draft);
}

fn open_existing<T: Editable>(app: &mut App, id: String) {
    if let Some(item) = T::find(app, &id) {
        let draft = Draft {
            id: Some(id),
            item: Some(item),
            problem: None,
        };
        open_form(app, draft);
    }
}

fn open_form<T: Editable>(app: &mut App, draft: Draft<T>) {
    let Draft { id, item, problem } = draft;
    let mut taken = T::ids(app);
    taken.retain(|other| Some(other) != id.as_ref());
    taken.push(OFF.to_owned());

    let title = if id.is_some() { "Edit" } else { "New" };
    let mut form = Form::new(format!("{title} {}", T::NAME))
        .submit_label(Some("save"))
        .starts_changed(problem.is_some());
    if let Some(problem) = &problem {
        form = form.warning(problem);
    }
    let origin = id.as_deref().map(|id| T::origin(app, id));
    form = match origin {
        None => form,
        Some(Origin::Own) => form
            .decline_label("delete")
            .decline_question(&format!("Delete this {}?", T::NAME)),
        Some(Origin::BuiltIn) => form.hint(&format!(
            "This {} comes with Chabeau. If you save it, your version is used instead.",
            T::NAME
        )),
        Some(Origin::Changed) => form
            .hint(&format!(
                "This is your version of a {} that comes with Chabeau.",
                T::NAME
            ))
            .decline_label("restore original")
            .decline_question("Delete your version and restore the original?"),
    };
    form = match &item {
        Some(item) => item.add_fields(form, taken.clone()),
        None => T::from_values(Vec::new(), &[]).add_fields(form, taken.clone()),
    };

    app.forms.open(form, move |_, outcome, _| match outcome {
        FormOutcome::Submitted(values) => {
            let item = T::from_values(values, &taken);
            // The original of a built-in one stays under its own ID.
            let edited = id
                .clone()
                .filter(|id| origin != Some(Origin::BuiltIn) || id == item.id());
            Some(save(item, id, edited))
        }
        FormOutcome::Declined => {
            let id = id?;
            Some(delete::<T>(id, origin == Some(Origin::Changed)))
        }
        FormOutcome::Cancelled | FormOutcome::Shortcut(_) => None,
    });
}

/// Saves an item in place of the one with the ID `edited`. `id` is the one that the form
/// was about, which opens again if this fails.
fn save<T: Editable>(item: T, id: Option<String>, edited: Option<String>) -> AppCommand {
    let saved = item.clone();
    let old_id = edited.clone();
    let change = move |config: &mut Config| saved.put(config, old_id.as_deref());
    let job = BlockingJob::new(
        "Saving config",
        move || change_config(change),
        move |app, result, _| {
            let result = result.and_then(|config| {
                T::reload(app, &config, edited.as_deref(), item.id()).map_err(|e| e.to_string())
            });
            match result {
                Ok(()) => {
                    show_in_list::<T>(app, item.id());
                    let status = format!("Saved {}: {}", T::NAME, item.label());
                    app.conversation().set_status(status);
                }
                Err(error) => {
                    let draft = Draft {
                        id,
                        item: Some(item),
                        problem: Some(format!("Couldn't save: {error}")),
                    };
                    open_form(app, draft);
                }
            }
            None
        },
    );
    job.into()
}

fn delete<T: Editable>(id: String, has_original: bool) -> AppCommand {
    let old_id = id.clone();
    let change = move |config: &mut Config| {
        T::remove(config, &old_id, has_original);
        Ok(())
    };
    let job = BlockingJob::new(
        "Saving config",
        move || change_config(change),
        move |app, result, _| {
            let result = result.and_then(|config| {
                T::reload(app, &config, Some(&id), &id).map_err(|e| e.to_string())
            });
            let status = match result {
                Ok(()) => {
                    show_in_list::<T>(app, &id);
                    let action = if has_original { "Restored" } else { "Deleted" };
                    format!("{action} {}: {id}", T::NAME)
                }
                Err(error) => format!("Couldn't delete the {}: {error}", T::NAME),
            };
            app.conversation().set_status(status);
            None
        },
    );
    job.into()
}

/// Changes the config file and returns what is in it now.
fn change_config(change: impl FnOnce(&mut Config) -> Result<(), String>) -> Result<Config, String> {
    super::blocking::save_config(change)?;
    Config::load().map_err(|error| error.to_string())
}

fn show_in_list<T: Editable>(app: &mut App, id: &str) {
    T::open_list(app);
    app.picker.select(id);
}

impl Editable for Persona {
    const NAME: &'static str = "persona";

    fn find(app: &App, id: &str) -> Option<Self> {
        app.persona_manager.find_persona_by_id(id).cloned()
    }

    fn ids(app: &App) -> Vec<String> {
        let personas = app.persona_manager.list_personas().iter();
        personas.map(|persona| persona.id.clone()).collect()
    }

    fn origin(_: &App, _: &str) -> Origin {
        Origin::Own
    }

    fn label(&self) -> &str {
        &self.display_name
    }

    fn add_fields(&self, form: Form, taken: Vec<String>) -> Form {
        form.field(
            Field::text("name", "Name", &self.display_name)
                .required(true)
                .one_line()
                .description("Shown at your messages. The model only sees it where {{user}} is used, such as in the text below."),
        )
        .field(
            Field::text("bio", "About you", shown(self.bio.as_deref().unwrap_or_default()))
                .description(
                    "What the model should know about you. {{user}} stands for the name above, and {{char}} for the name of the character.",
                ),
        )
        .field(
            Field::text("id", "ID", &self.id)
                .format(Some(TextFormat::Id))
                .unique(taken)
                .description("For /persona and --persona. If empty, it's made from the name."),
        )
    }

    fn from_values(values: Vec<(String, FieldValue)>, taken: &[String]) -> Self {
        let [display_name, bio, id] = texts(values, ["name", "bio", "id"]);
        Self {
            id: if id.is_empty() {
                id_for_name(&display_name, taken)
            } else {
                id
            },
            display_name,
            bio: (!bio.trim().is_empty()).then_some(bio),
        }
    }

    fn put(self, config: &mut Config, old_id: Option<&str>) -> Result<(), String> {
        put_item(
            &mut config.personas,
            &mut config.default_personas,
            old_id,
            self,
        )
    }

    fn remove(config: &mut Config, id: &str, keeps_defaults: bool) {
        remove_item(
            &mut config.personas,
            &mut config.default_personas,
            id,
            keeps_defaults,
        );
    }

    fn reload(
        app: &mut App,
        config: &Config,
        edited: Option<&str>,
        id: &str,
    ) -> Result<(), Box<dyn Error>> {
        let newer = PersonaManager::load_personas(config)?;
        app.persona_manager.reload(newer, edited, id);
        let name = app.persona_manager.get_display_name();
        app.ui.update_user_display_name(name);
        Ok(())
    }

    fn open_list(app: &mut App) {
        app.open_persona_picker();
    }
}

impl Editable for Preset {
    const NAME: &'static str = "preset";

    fn find(app: &App, id: &str) -> Option<Self> {
        app.preset_manager.find_preset_by_id(id).cloned()
    }

    fn ids(app: &App) -> Vec<String> {
        let presets = app.preset_manager.list_presets().iter();
        presets.map(|preset| preset.id.clone()).collect()
    }

    fn origin(app: &App, id: &str) -> Origin {
        let presets = &app.preset_manager;
        match (presets.is_own(id), presets.is_built_in(id)) {
            (false, _) => Origin::BuiltIn,
            (true, true) => Origin::Changed,
            (true, false) => Origin::Own,
        }
    }

    fn label(&self) -> &str {
        &self.id
    }

    fn add_fields(&self, form: Form, taken: Vec<String>) -> Form {
        let names = "{{user}} stands for your name, and {{char}} for the name of the character.";
        form.field(
            Field::text("id", "ID", &self.id)
                .required(true)
                .format(Some(TextFormat::Id))
                .unique(taken)
                .description("The name in the list, and for /preset and --preset."),
        )
        .field(
            Field::text("pre", "Start instructions", shown(&self.pre)).description(&format!(
                "What the model reads before everything else. {names}"
            )),
        )
        .field(
            Field::text("post", "End instructions", shown(&self.post))
                .description(&format!("What the model reads last. {names}")),
        )
    }

    fn from_values(values: Vec<(String, FieldValue)>, _: &[String]) -> Self {
        let [id, pre, post] = texts(values, ["id", "pre", "post"]);
        Self { id, pre, post }
    }

    fn put(self, config: &mut Config, old_id: Option<&str>) -> Result<(), String> {
        put_item(
            &mut config.presets,
            &mut config.default_presets,
            old_id,
            self,
        )
    }

    fn remove(config: &mut Config, id: &str, keeps_defaults: bool) {
        remove_item(
            &mut config.presets,
            &mut config.default_presets,
            id,
            keeps_defaults,
        );
    }

    fn reload(
        app: &mut App,
        config: &Config,
        edited: Option<&str>,
        id: &str,
    ) -> Result<(), Box<dyn Error>> {
        let newer = PresetManager::load_presets(config)?;
        app.preset_manager.reload(newer, edited, id);
        Ok(())
    }

    fn open_list(app: &mut App) {
        app.open_preset_picker();
    }
}

/// A text without the line break at the end that it often has in the file.
fn shown(text: &str) -> &str {
    text.trim_end()
}

/// The values of text fields. Those without a value are empty.
fn texts<const N: usize>(values: Vec<(String, FieldValue)>, ids: [&str; N]) -> [String; N] {
    ids.map(|id| {
        let value = values.iter().find(|(field, _)| field == id);
        match value {
            Some((_, FieldValue::Text(text))) => text.clone(),
            _ => String::new(),
        }
    })
}

/// Makes an ID such as `ada-lovelace` or `ada-lovelace-2`.
fn id_for_name(name: &str, taken: &[String]) -> String {
    if name.is_empty() {
        return String::new();
    }
    let words = name.split(|c: char| !c.is_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let id = words.join("-").to_lowercase();
    let id = if id.is_empty() { "persona" } else { &id };
    let numbered = (2..).map(|number| format!("{id}-{number}"));
    std::iter::once(id.to_owned())
        .chain(numbered)
        .find(|id| !taken.contains(id))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_made_from_names() {
        let taken = ["ada".to_owned(), "ada-2".to_owned(), OFF.to_owned()];
        for (name, id) in [
            ("Ada Lovelace", "ada-lovelace"),
            (" Dr. Ada (42) ", "dr-ada-42"),
            ("Ada", "ada-3"),
            ("Off", "off-2"),
            ("Zoë", "zoë"),
            ("☃", "persona"),
        ] {
            assert_eq!(id_for_name(name, &taken), id);
        }
    }
}
