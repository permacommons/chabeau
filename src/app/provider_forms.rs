//! Forms for adding, changing and deleting providers.
//!
//! Settings go to the config file and API keys to the system keyring. Built-in providers
//! only have a key to change.

use super::form_values::{choices, Values};
use super::key_storage::with_key_storage;
use super::picker::{is_special_entry, PickerMode};
use super::settings::ResolvedProvider;
use super::{App, AppCommand, BlockingJob};
use crate::api::adapters::AdapterKind;
use crate::api::neutral::RoutingField;
use crate::api::ModelKind;
use crate::auth::AuthManager;
use crate::core::builtin_providers::{
    find_builtin_provider, load_builtin_providers, BuiltinProvider,
};
use crate::core::config::data::{Config, CustomProvider};
use crate::core::ids::id_for_name;
use crate::core::image_generation::ImageGenerationProtocol;
use crate::core::keyring::known_problem;
use crate::ui::form::{Choice, Field, FieldValue, Form, FormOutcome, TextFormat};
use crate::utils::url::normalize_base_url;

/// Stands for a provider that isn't built in.
const CUSTOM: &str = "custom";

const APIS: [(AdapterKind, &str, &str); 3] = [
    (
        AdapterKind::OpenaiChatCompletions,
        "chat",
        "OpenAI Chat Completions",
    ),
    (
        AdapterKind::OpenaiResponses,
        "responses",
        "OpenAI Responses",
    ),
    (
        AdapterKind::AnthropicMessages,
        "messages",
        "Anthropic Messages",
    ),
];
const IMAGE_APIS: [(ImageGenerationProtocol, &str, &str); 3] = [
    (ImageGenerationProtocol::OpenAiImages, "openai", "OpenAI"),
    (
        ImageGenerationProtocol::OpenRouterImages,
        "openrouter",
        "OpenRouter",
    ),
    (ImageGenerationProtocol::Venice, "venice", "Venice"),
];
const KEY_HEADERS: [(&str, &str); 2] = [
    ("openai", "Authorization header"),
    ("anthropic", "x-api-key header"),
];
const CACHE_IDS: [RoutingField; 2] = [RoutingField::PromptCacheKey, RoutingField::SessionId];

#[derive(Clone)]
enum Subject {
    New {
        /// The built-in providers that have no key yet.
        built_in: Vec<BuiltinProvider>,
        /// The IDs that can't be used.
        taken: Vec<String>,
    },
    BuiltIn(BuiltinProvider),
    Custom(CustomProvider),
}

impl Subject {
    /// Reads the config file and the keyring.
    fn load(id: Option<String>) -> Result<Self, String> {
        let config = Config::load().map_err(|error| error.to_string())?;
        let Some(id) = id else {
            let mut taken: Vec<_> = load_builtin_providers().into_iter().map(|p| p.id).collect();
            let custom = config.custom_providers.iter();
            taken.extend(custom.map(|provider| provider.id.to_lowercase()));
            let auth = AuthManager::from_config(config, true);
            let mut built_in = load_builtin_providers();
            built_in.retain(|provider| !matches!(auth.get_token(&provider.id), Ok(Some(_))));
            return Ok(Self::New { built_in, taken });
        };
        if let Some(provider) = find_builtin_provider(&id) {
            return Ok(Self::BuiltIn(provider));
        }
        let provider = config.get_custom_provider(&id).cloned();
        provider
            .map(Self::Custom)
            .ok_or_else(|| format!("There is no provider '{id}'"))
    }

    fn id(&self) -> Option<&str> {
        match self {
            Self::New { .. } => None,
            Self::BuiltIn(provider) => Some(&provider.id),
            Self::Custom(provider) => Some(&provider.id),
        }
    }

    fn values(&self) -> Values {
        match self {
            Self::Custom(provider) => values_of(provider),
            _ => Values::default(),
        }
    }
}

impl App {
    /// Opens the form for a new provider.
    pub(crate) fn create_provider(&mut self) -> Option<AppCommand> {
        Some(open_job(None).into())
    }

    /// When Chabeau starts without a provider that it can use, opens the form for adding one.
    pub(crate) fn continue_provider_setup(&mut self) -> Option<AppCommand> {
        if let Some(id) = self.picker.startup_edit_provider.take() {
            return Some(open_job(Some(id)).into());
        }
        self.has_no_provider()
            .then(|| self.create_provider())
            .flatten()
    }

    /// Goes back to choosing a provider while Chabeau starts.
    pub(crate) fn return_to_providers(&mut self) -> BlockingJob {
        self.picker.startup_requires_model = false;
        self.picker.startup_requires_provider = true;
        self.session.provider_name.clear();
        self.session.provider_display_name = "(no provider selected)".to_string();
        self.session.api_key.clear();
        self.session.base_url.clear();
        self.provider_picker_job()
    }

    /// Asks what to do if the models of the first provider can't be listed. Often, its key
    /// or address is wrong. Returns whether this is needed.
    pub(crate) fn ask_for_model(&mut self, error: &str) -> bool {
        if !self.picker.startup_requires_model || !self.session.model.is_empty() {
            return false;
        }
        let id = self.session.provider_name.clone();
        let name = &self.session.provider_display_name;
        // Then there are no stored providers to go back to.
        let is_from_env = self.session.startup_env_only;
        let mut form = Form::new("Choose model")
            .warning(&format!("Can't list the models of {name}: {error}"))
            .submit_label(Some("use"))
            .cancel_label(if is_from_env { "quit" } else { "back" })
            .field(
                Field::text("model", "Model ID", "")
                    .required(true)
                    .one_line()
                    .description(
                        "If the provider has no list of models, enter the ID of the one to use.",
                    ),
            );
        if !is_from_env {
            form = form.decline_label("edit provider");
        }
        self.forms
            .open(form, move |app, outcome, ctx| match outcome {
                FormOutcome::Submitted(values) => {
                    let model = Values::from(values).text("model").trim().to_owned();
                    app.picker.startup_requires_model = false;
                    let mut controller = app.provider_controller();
                    controller.apply_model_selection(&model, ModelKind::Chat);
                    super::actions::finish_model_selection(app, &model, ModelKind::Chat, false, ctx)
                }
                FormOutcome::Declined => {
                    app.picker.startup_edit_provider = Some(id);
                    Some(app.return_to_providers().into())
                }
                _ if is_from_env => {
                    app.request_exit();
                    None
                }
                _ => Some(app.return_to_providers().into()),
            });
        true
    }

    /// Whether a provider has to be chosen, but there is none yet.
    fn has_no_provider(&self) -> bool {
        self.picker.startup_requires_provider
            && self.current_picker_mode() == Some(PickerMode::Provider)
            && self.active_picker().is_some_and(|picker| {
                let mut items = picker.all_items().iter();
                items.all(|item| is_special_entry(&item.id))
            })
    }

    /// Whether the provider can't be used yet, although Chabeau needs one to start.
    fn is_provider_awaited(&self, id: &str) -> bool {
        self.picker.startup_requires_provider
            && self.active_picker().is_some_and(|picker| {
                let mut items = picker.all_items().iter();
                items.all(|item| !item.id.eq_ignore_ascii_case(id))
            })
    }

    /// Opens the form for the provider that is selected in the list.
    pub(crate) fn edit_selected_provider(&mut self) -> Option<AppCommand> {
        if self.current_picker_mode() != Some(PickerMode::Provider) {
            return None;
        }
        let id = self.picker_state()?.selected_id()?.to_owned();
        let id = (!is_special_entry(&id)).then_some(id);
        Some(open_job(id).into())
    }
}

fn open_job(id: Option<String>) -> BlockingJob {
    BlockingJob::new(
        "Loading provider",
        move || Subject::load(id),
        |app, subject, _| {
            match subject {
                Ok(subject) => {
                    let values = subject.values();
                    open_form(app, subject, values, None);
                }
                Err(error) => app.conversation().set_status(error),
            }
            None
        },
    )
}

/// `problem` says why the values couldn't be saved.
fn open_form(app: &mut App, subject: Subject, values: Values, problem: Option<String>) {
    let title = match &subject {
        Subject::New { .. } => "New provider".to_owned(),
        Subject::BuiltIn(provider) => format!("Edit {}", provider.display_name),
        Subject::Custom(provider) => format!("Edit {}", provider.display_name),
    };
    let is_welcome = matches!(subject, Subject::New { .. }) && app.has_no_provider();
    let lacks_key = subject.id().is_some_and(|id| app.is_provider_awaited(id));
    let title = match is_welcome {
        true => "Welcome to Chabeau".to_owned(),
        false => title,
    };
    let mut form = Form::new(title)
        .submit_label(Some("save"))
        .starts_changed(problem.is_some());
    if let Some(problem) = &problem {
        form = form.warning(problem);
    }

    if is_welcome {
        if let Some(problem) = known_problem().filter(|_| problem.is_none()) {
            form = form.warning(&problem);
        }
        form = form
            .text("Which provider do you want to use? You need an account there, and an API key from its website. You can add more later with /provider.")
            .cancel_label("quit");
    }
    if lacks_key && problem.is_none() {
        form = form.warning("There is no API key for this provider. Enter one to continue, or press Esc to use another provider.");
    }

    let is_in_use = |id: &str| app.session.provider_name.eq_ignore_ascii_case(id);
    let (action, question, object) = match &subject {
        Subject::BuiltIn(_) => ("remove key", "Remove the stored API key?", "remove its key"),
        _ => (
            "delete",
            "Delete this provider and its API key?",
            "delete it",
        ),
    };
    match &subject {
        Subject::New { .. } => {}
        _ if lacks_key => {}
        subject if subject.id().is_some_and(is_in_use) => {
            form = form.hint(&format!(
                "You are using this provider. To {object}, switch to another one first."
            ));
        }
        _ => form = form.decline_label(action).decline_question(question),
    }

    let key_help =
        "Kept in your keychain, or in a key file if there is none. Not in the config file.";
    let key_help = match &subject {
        Subject::BuiltIn(_) => key_help.to_owned(),
        _ => format!("{key_help} If the provider needs none, such as a server on your computer, enter anything."),
    };
    let key = Field::secret(
        "key",
        "API key",
        values.secret("key"),
        subject.id().is_some() && !lacks_key,
    )
    .required(true)
    .description(&key_help);
    form = match &subject {
        Subject::BuiltIn(_) => form.field(key),
        Subject::Custom(_) => add_custom_fields(form, &values, key, None),
        Subject::New { built_in, taken } => {
            let mut choices: Vec<_> = built_in
                .iter()
                .map(|provider| Choice::new(&provider.id, &provider.display_name))
                .collect();
            choices.push(Choice::new(CUSTOM, "Other"));
            let selected = values.choice("provider");
            form = form.field(
                Field::choice("provider", "Provider", choices, selected)
                    .required(true)
                    .description(
                        "Select \"Other\" to enter the address of any provider with a compatible API.",
                    ),
            );
            add_custom_fields(form, &values, key, Some(taken))
        }
    };

    app.forms.open(form, move |app, outcome, _| match outcome {
        FormOutcome::Submitted(values) => Some(save(subject, values.into()).into()),
        FormOutcome::Declined => delete(&subject, action),
        FormOutcome::Cancelled if is_welcome => {
            app.close_picker();
            app.request_exit();
            None
        }
        FormOutcome::Cancelled | FormOutcome::Shortcut(_) => None,
    });
}

/// Adds the fields of a custom provider. A new one comes with the IDs that are `taken`,
/// and with a choice that these fields depend on.
fn add_custom_fields(
    mut form: Form,
    values: &Values,
    key: Field,
    taken: Option<&Vec<String>>,
) -> Form {
    let is_new = taken.is_some();
    let custom = |field: Field| {
        if is_new {
            field.only_with("provider", &[CUSTOM])
        } else {
            field
        }
    };
    let apis = APIS.map(|(_, id, label)| (id, label));
    let api = values.choice("api").unwrap_or(apis[0].0);
    form = form
        .field(custom(
            Field::text("name", "Name", values.text("name"))
                .required(true)
                .one_line()
                .description("Shown in the list and in the title bar."),
        ))
        .field(custom(
            Field::text("address", "Address", values.text("address"))
                .required(true)
                .format(Some(TextFormat::WebAddress))
                .description(
                    "Where the API starts, often with /v1 at the end, such as https://api.example.com/v1.",
                ),
        ))
        .field(custom(
            Field::choice("api", "API", choices(&apis), Some(api))
                .required(true)
                .description("Most providers offer Chat Completions."),
        ))
        .field(key);

    let more = [
        "id",
        "header",
        "images",
        "max_output",
        "max_context",
        "cache_markers",
        "cache_id",
    ];
    form = form.section("More settings", more.iter().any(|id| values.contains(id)));
    if let Some(taken) = taken {
        form = form.field(custom(
            Field::text("id", "ID", values.text("id"))
                .format(Some(TextFormat::PlainId))
                .unique(taken.clone())
                .description("For --provider and in the config file. If empty, it's made from the name. It can't be changed later."),
        ));
    }
    let cache_ids = CACHE_IDS.map(|field| (field.as_str(), field.as_str()));
    let images = IMAGE_APIS.map(|(_, id, label)| (id, label));
    form.field(custom(
        Field::choice(
            "header",
            "Send key as",
            choices(&KEY_HEADERS),
            values.choice("header"),
        )
        .empty_label("automatic")
        .description("Automatic is right for almost all providers. Change this only if yours asks for the API key in a certain header."),
    ))
    .field(custom(
        Field::choice(
            "images",
            "Image API",
            choices(&images),
            values.choice("images"),
        )
        .empty_label("none")
        .description("Whose API for creating images the provider offers, if any."),
    ))
    .field(custom(
        Field::number("max_output", "Output limit", values.number("max_output"))
            .range(true, Some(1.0), Some(f64::from(u32::MAX)))
            .description("The most tokens in a reply. Usually not needed."),
    ))
    .field(custom(
        Field::number("max_context", "Context size", values.number("max_context"))
            .range(true, Some(1.0), Some(f64::from(u32::MAX)))
            .description(
                "How many tokens fit into a conversation, for /usage. Only needed if the provider doesn't say.",
            ),
    ))
    .field(custom(
        Field::choice(
            "cache_markers",
            "Cache markers",
            choices(&[("on", "Send"), ("off", "Don't send")]),
            values.choice("cache_markers"),
        )
        .empty_label("automatic")
        .description(
            "Whether to mark which part of a prompt to cache. Automatic depends on the API and the address.",
        ),
    ))
    .field(custom(
        Field::choice(
            "cache_id",
            "Cache ID field",
            choices(&cache_ids),
            values.choice("cache_id"),
        )
        .empty_label("none")
        .description(
            "Sends a random ID with each conversation, so that its requests reach the server that has the prompt cached.",
        ),
    ))
}

fn values_of(provider: &CustomProvider) -> Values {
    let mut values = Values::default();
    values.put_text("name", provider.display_name.clone());
    values.put_text("address", provider.base_url.clone());
    if let Some((_, id, _)) = APIS.iter().find(|(api, ..)| *api == provider.adapter) {
        values.put_choice("api", *id);
    }
    let header = provider.mode.as_deref().unwrap_or("openai");
    let header = header.to_ascii_lowercase();
    if header != usual_header(provider.adapter) {
        values.put_choice("header", header);
    }
    let images = IMAGE_APIS.iter();
    if let Some((_, id, _)) = images
        .clone()
        .find(|(api, ..)| Some(*api) == provider.image_protocol)
    {
        values.put_choice("images", *id);
    }
    for (id, limit) in [
        ("max_output", provider.max_output_tokens),
        ("max_context", provider.max_context_tokens),
    ] {
        if let Some(limit) = limit {
            values.put(id, FieldValue::Number(limit.into()));
        }
    }
    if let Some(markers) = provider.prompt_cache_markers {
        values.put_choice("cache_markers", if markers { "on" } else { "off" });
    }
    if let Some(field) = provider.prompt_cache_id_field {
        values.put_choice("cache_id", field.as_str());
    }
    values
}

/// The way to send the key that providers with this API usually expect.
fn usual_header(api: AdapterKind) -> &'static str {
    match api {
        AdapterKind::AnthropicMessages => "anthropic",
        _ => "openai",
    }
}

fn provider_from(id: String, values: &Values) -> CustomProvider {
    let api = values.choice("api");
    let api = APIS.iter().find(|(_, id, _)| Some(*id) == api);
    let adapter = api.map_or_else(AdapterKind::default, |(api, ..)| *api);
    let header = values.choice("header").unwrap_or(usual_header(adapter));
    let images = values.choice("images");
    let images = IMAGE_APIS.iter().find(|(_, id, _)| Some(*id) == images);
    let limit = |id| values.number(id)?.as_u64()?.try_into().ok();
    let cache_id = values.choice("cache_id");
    CustomProvider {
        id,
        display_name: values.text("name").to_owned(),
        base_url: normalize_base_url(values.text("address")),
        mode: (header != "openai").then(|| header.to_owned()),
        adapter,
        image_protocol: images.map(|(api, ..)| *api),
        max_output_tokens: limit("max_output"),
        max_context_tokens: limit("max_context"),
        prompt_cache_markers: values
            .choice("cache_markers")
            .map(|markers| markers == "on"),
        prompt_cache_id_field: CACHE_IDS
            .into_iter()
            .find(|field| Some(field.as_str()) == cache_id),
    }
}

/// What to save.
struct Changes {
    id: String,
    name: String,
    /// The settings, unless it's a built-in provider.
    custom: Option<CustomProvider>,
    key: Option<String>,
}

impl Changes {
    fn new(subject: &Subject, values: &Values) -> Self {
        let built_in =
            |provider: &BuiltinProvider| (provider.id.clone(), provider.display_name.clone(), None);
        let custom = |id| {
            let provider = provider_from(id, values);
            let (id, name) = (provider.id.clone(), provider.display_name.clone());
            (id, name, Some(provider))
        };
        let selected = values.choice("provider");
        let (id, name, custom) = match subject {
            Subject::BuiltIn(provider) => built_in(provider),
            Subject::Custom(provider) => custom(provider.id.clone()),
            Subject::New {
                built_in: offered,
                taken,
            } => match offered.iter().find(|p| Some(p.id.as_str()) == selected) {
                Some(provider) => built_in(provider),
                None => custom(match values.text("id") {
                    "" => id_for_name(values.text("name"), "provider", taken),
                    id => id.to_owned(),
                }),
            },
        };
        let key = Some(values.secret("key").to_owned()).filter(|key| !key.is_empty());
        Self {
            id,
            name,
            custom,
            key,
        }
    }

    /// Stores the key and then the settings. If the settings can't be saved, the key is
    /// the old one again.
    fn save(self, is_new: bool) -> Result<Saved, String> {
        let auth = AuthManager::from_config(Config::default(), true);
        let id = &self.id;
        let old_key = auth.get_token(id).ok().flatten();
        if let Some(key) = &self.key {
            auth.store_token(id, key)
                .map_err(|error| format!("can't store the API key: {error}"))?;
        }
        if let Some(provider) = self.custom {
            let result = super::blocking::save_config(|config| {
                let mut existing = config.custom_providers.iter_mut();
                match existing.find(|other| other.id.eq_ignore_ascii_case(id)) {
                    Some(_) if is_new => return Err(format!("'{id}' is in use already")),
                    Some(existing) => *existing = provider,
                    None => config.add_custom_provider(provider),
                }
                Ok(())
            });
            if let (Err(error), Some(_)) = (&result, &self.key) {
                let restored = match old_key {
                    Some(old) => auth.store_token(id, &old),
                    None => auth.remove_token(id),
                };
                if let Err(key_error) = restored {
                    return Err(format!("{error}. The API key was changed: {key_error}"));
                }
            }
            result?;
        }
        Saved::load(Some(id))
    }
}

/// What the app needs to know after a change.
struct Saved {
    config: Config,
    /// The provider that was changed, if it can be used.
    provider: Option<ResolvedProvider>,
}

impl Saved {
    fn load(id: Option<&str>) -> Result<Self, String> {
        let config = Config::load().map_err(|error| error.to_string())?;
        let provider = id.and_then(|id| ResolvedProvider::load(id).ok());
        Ok(Self { config, provider })
    }

    /// Requests use the new settings from now on.
    fn apply(self, app: &mut App) {
        app.config.custom_providers = self.config.custom_providers;
        app.config.default_provider = self.config.default_provider;
        if let Some(provider) = self.provider {
            app.provider_controller().refresh_provider(provider);
        }
    }
}

fn save(subject: Subject, values: Values) -> BlockingJob {
    let changes = Changes::new(&subject, &values);
    let (id, name) = (changes.id.clone(), changes.name.clone());
    let is_new = matches!(subject, Subject::New { .. });
    let has_key = changes.key.is_some();
    let form = (subject.clone(), values.clone());
    let save = BlockingJob::new(
        "Saving provider",
        move || changes.save(is_new),
        move |app, saved, _| match saved {
            Ok(saved) => {
                saved.apply(app);
                let is_awaited = app.is_provider_awaited(&id);
                let list = show_in_list(app, Some(id), format!("Saved provider: {name}"));
                if !is_awaited {
                    return Some(list.into());
                }
                // Goes on to the models. From there, Esc leads back to the providers.
                app.picker.startup_multiple_providers_available = true;
                let next = list.then(|app, _, ctx| {
                    super::actions::handle_picker_apply_selection(app, false, ctx)
                });
                Some(next.into())
            }
            Err(error) => {
                open_form(
                    app,
                    subject,
                    values,
                    Some(format!("Couldn't save: {error}")),
                );
                None
            }
        },
    );
    if !has_key {
        return save;
    }
    with_key_storage(
        |_| Some(save.into()),
        |app, problem| open_form(app, form.0, form.1, Some(problem)),
    )
}

/// Deletes a custom provider with its key, or only the key of a built-in one.
fn delete(subject: &Subject, action: &'static str) -> Option<AppCommand> {
    let (deleted, name) = match subject {
        Subject::New { .. } => return None,
        Subject::BuiltIn(provider) => (provider.id.clone(), provider.display_name.clone()),
        Subject::Custom(provider) => (provider.id.clone(), provider.display_name.clone()),
    };
    let job = BlockingJob::new(
        "Deleting provider",
        move || {
            super::blocking::save_config(|config| {
                if action == "delete" {
                    config.remove_custom_provider(&deleted);
                }
                // Chabeau couldn't start with it.
                let is_deleted = |default: &String| default.eq_ignore_ascii_case(&deleted);
                if config.default_provider.as_ref().is_some_and(is_deleted) {
                    config.default_provider = None;
                }
                Ok(())
            })?;
            let auth = AuthManager::from_config(Config::default(), true);
            let removed = auth.remove_token(&deleted);
            removed.map_err(|error| format!("the API key is still stored: {error}"))?;
            Saved::load(None)
        },
        move |app, saved, _| {
            let status = match saved {
                Ok(saved) => {
                    saved.apply(app);
                    match action {
                        "delete" => format!("Deleted provider: {name}"),
                        _ => format!("Removed API key: {name}"),
                    }
                }
                Err(error) => format!("Couldn't {action}: {error}"),
            };
            Some(show_in_list(app, None, status).into())
        },
    );
    Some(job.into())
}

fn show_in_list(app: &App, id: Option<String>, status: String) -> BlockingJob {
    app.provider_picker_job().then(move |app, command, _| {
        if let Some(id) = id {
            app.picker.select(&id);
        }
        app.conversation().set_status(status);
        command
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_survive_the_form() {
        let mut provider = CustomProvider::new(
            "gateway".into(),
            "Gateway".into(),
            "https://example.com/v1".into(),
            None,
        );
        assert_eq!(
            format!(
                "{:?}",
                provider_from("gateway".into(), &values_of(&provider))
            ),
            format!("{provider:?}")
        );
        assert!(!values_of(&provider).contains("header"));
        provider.mode = Some("anthropic".into());
        provider.adapter = AdapterKind::OpenaiResponses;
        assert!(values_of(&provider).contains("header"));
        provider.image_protocol = Some(ImageGenerationProtocol::Venice);
        provider.max_output_tokens = Some(u32::MAX);
        provider.max_context_tokens = Some(200_000);
        provider.prompt_cache_markers = Some(false);
        provider.prompt_cache_id_field = Some(RoutingField::SessionId);
        assert_eq!(
            format!(
                "{:?}",
                provider_from("gateway".into(), &values_of(&provider))
            ),
            format!("{provider:?}")
        );
    }

    #[test]
    fn the_key_header_follows_the_api_unless_selected() {
        let mut values = Values::default();
        values.put_choice("api", "messages");
        let mode = |values: &Values| provider_from("x".into(), values).mode;
        assert_eq!(mode(&values).as_deref(), Some("anthropic"));
        values.put_choice("header", "openai");
        assert_eq!(mode(&values), None);
    }
}
