use super::{required_arg, usage_status};
use crate::api::neutral::Effort;
use crate::api::ModelKind;
use crate::app::{App, AppActionContext, BlockingJob};
use crate::commands::registry::CommandInvocation;
use crate::commands::CommandResult;
use crate::core::config::data::Config;

const USAGE_MARKDOWN: &str = "Usage: /markdown [on|off|toggle]";
const USAGE_TOOLS: &str = "Usage: /tools";
const USAGE_SYNTAX: &str = "Usage: /syntax [on|off|toggle]";
const USAGE_THINKING: &str = "Usage: /thinking [on|off|toggle]";

pub(crate) fn handle_tools(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_len() != 0 {
        return usage_status(app, USAGE_TOOLS);
    }
    CommandResult::OpenToolsPicker
}

pub(crate) fn handle_theme(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_len() == 0 {
        return CommandResult::OpenThemePicker;
    }

    let Some(id) = required_arg(app, &invocation, 0, "Usage: /theme <id>") else {
        return CommandResult::Continue;
    };

    let id = id.to_string();
    let job = app.theme_job(id.clone(), true);
    CommandResult::Blocking(job.then(move |app, applied, _| match applied {
        Ok(()) => {
            app.conversation().set_status(format!("Theme set: {}", id));
            CommandResult::Continue
        }
        Err(_) => usage_status(app, "Theme error"),
    }))
}

pub(crate) fn handle_model(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_len() == 0 {
        return CommandResult::OpenModelPicker;
    }

    let Some(model_id) = required_arg(app, &invocation, 0, "Usage: /model <id>") else {
        return CommandResult::Continue;
    };

    let term_size = app.ui.last_term_size;
    app.cancel_image_generation_if_active(AppActionContext {
        term_width: term_size.width,
        term_height: term_size.height,
    });
    let known_model_kind = app
        .picker
        .known_model_kind(&app.session.provider_name, model_id)
        .or_else(|| {
            let provider = &app.session.provider_name;
            app.config
                .get_default_model(provider)
                .filter(|default_model| default_model.eq_ignore_ascii_case(model_id))
                .map(|_| app.config.get_default_model_kind(provider))
        });
    let model_kind = match known_model_kind {
        Some(kind) => kind,
        None if app.session.provider_protocol.image_protocol.is_some() => {
            return CommandResult::ResolveModelSelection {
                model_id: model_id.to_string(),
            };
        }
        None => ModelKind::Chat,
    };
    {
        let mut controller = app.provider_controller();
        controller.apply_model_selection(model_id, model_kind);
    }
    let mode_suffix = if model_kind.is_image() {
        " (image mode)"
    } else {
        ""
    };
    app.conversation()
        .set_status(format!("Model set: {}{}", model_id, mode_suffix));
    CommandResult::Continue
}

pub(crate) fn handle_provider(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_len() == 0 {
        return CommandResult::OpenProviderPicker;
    }

    let Some(provider_id) = required_arg(app, &invocation, 0, "Usage: /provider <id>") else {
        return CommandResult::Continue;
    };

    let term_size = app.ui.last_term_size;
    app.cancel_image_generation_if_active(AppActionContext {
        term_width: term_size.width,
        term_height: term_size.height,
    });
    let id = provider_id.to_string();
    let job = app.provider_job(id.clone(), false);
    CommandResult::Blocking(job.then(move |app, applied, _| match applied {
        Ok(needs_model) => {
            app.conversation()
                .set_status(format!("Provider set: {}", id));
            if needs_model {
                CommandResult::OpenModelPicker
            } else {
                CommandResult::Continue
            }
        }
        Err(e) => {
            app.conversation()
                .set_status(format!("Provider error: {}", e));
            CommandResult::Continue
        }
    }))
}

pub(crate) fn handle_markdown(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    handle_toggle_command(
        app,
        invocation,
        app.ui.markdown_enabled,
        ToggleText {
            usage: USAGE_MARKDOWN,
            feature: "Markdown",
            on_word: "enabled",
            off_word: "disabled",
        },
        |app, new_state| app.ui.markdown_enabled = new_state,
        |cfg, new_state| cfg.markdown = Some(new_state),
    )
}

pub(crate) fn handle_syntax(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    handle_toggle_command(
        app,
        invocation,
        app.ui.syntax_enabled,
        ToggleText {
            usage: USAGE_SYNTAX,
            feature: "Syntax",
            on_word: "on",
            off_word: "off",
        },
        |app, new_state| app.ui.syntax_enabled = new_state,
        |cfg, new_state| cfg.syntax = Some(new_state),
    )
}

pub(crate) fn handle_thinking(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    handle_toggle_command(
        app,
        invocation,
        app.ui.thinking.enabled,
        ToggleText {
            usage: USAGE_THINKING,
            feature: "Thinking panel",
            on_word: "on",
            off_word: "off",
        },
        |app, new_state| app.ui.thinking.enabled = new_state,
        |cfg, new_state| cfg.thinking_panel = Some(new_state),
    )
}

pub(crate) fn handle_character(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_text().is_empty() {
        CommandResult::OpenCharacterPicker
    } else if invocation.args_text().eq_ignore_ascii_case("off") {
        app.turn_off_character();
        CommandResult::Continue
    } else {
        let character_name = invocation.args_text().to_string();
        let mut service = app.character_service.clone();
        CommandResult::Blocking(BlockingJob::new(
            "Loading character",
            move || {
                let card = service.resolve(&character_name).map_err(|e| e.to_string());
                (service, card)
            },
            |app, (service, card), _| {
                app.character_service = service;
                let status = match card {
                    Ok(card) => {
                        let name = card.data.name.clone();
                        app.session.set_character(card);
                        format!("Character set: {}", name)
                    }
                    Err(e) => format!("Character error: {}", e),
                };
                app.conversation().set_status(status);
                CommandResult::Continue
            },
        ))
    }
}

pub(crate) fn handle_persona(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_len() == 0 {
        return CommandResult::OpenPersonaPicker;
    }

    let Some(persona_id) = required_arg(app, &invocation, 0, "Usage: /persona <id>") else {
        return CommandResult::Continue;
    };

    if persona_id.eq_ignore_ascii_case("off") {
        app.turn_off_persona();
        return CommandResult::Continue;
    }

    match app.persona_manager.set_active_persona(persona_id) {
        Ok(()) => {
            let active_persona_name = app
                .persona_manager
                .get_active_persona()
                .map(|p| p.display_name.clone());
            let persona_name = active_persona_name
                .clone()
                .unwrap_or_else(|| "Unknown".to_string());

            if active_persona_name.is_some() {
                let display_name = app.persona_manager.get_display_name();
                app.ui.update_user_display_name(display_name);
            } else {
                app.ui.update_user_display_name("You".to_string());
            }
            app.conversation()
                .set_status(format!("Persona activated: {}", persona_name));
            CommandResult::Continue
        }
        Err(e) => {
            app.conversation()
                .set_status(format!("Persona error: {}", e));
            CommandResult::Continue
        }
    }
}

pub(crate) fn handle_preset(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_len() == 0 {
        return CommandResult::OpenPresetPicker;
    }

    let Some(preset_id) = required_arg(app, &invocation, 0, "Usage: /preset <id>") else {
        return CommandResult::Continue;
    };

    if preset_id.eq_ignore_ascii_case("off") || preset_id == "[turn_off_preset]" {
        app.preset_manager.clear_active_preset();
        app.conversation()
            .set_status("Preset deactivated".to_string());
        CommandResult::Continue
    } else {
        match app.preset_manager.set_active_preset(preset_id) {
            Ok(()) => {
                app.conversation()
                    .set_status(format!("Preset activated: {}", preset_id));
                CommandResult::Continue
            }
            Err(e) => {
                app.conversation()
                    .set_status(format!("Preset error: {}", e));
                CommandResult::Continue
            }
        }
    }
}

pub(crate) fn handle_effort(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    let problem = if app.session.is_image_mode() {
        Some("Image models have no effort setting")
    } else if app.session.model.is_empty() {
        Some("Select a model before setting its effort")
    } else {
        None
    };
    if let Some(problem) = problem {
        app.conversation().set_status(problem);
        return CommandResult::Continue;
    }

    let requested = match (invocation.arg(0), invocation.args_len()) {
        (None, _) => None,
        (Some(arg), 1) if arg.eq_ignore_ascii_case("default") => {
            app.set_effort(None);
            app.conversation()
                .set_status("Effort set: provider default");
            return CommandResult::Continue;
        }
        (Some(arg), 1) if Effort::parse(arg).is_some() => Effort::parse(arg),
        _ => {
            app.conversation()
                .set_status("Usage: /effort [none|minimal|low|medium|high|xhigh|max|default]");
            return CommandResult::Continue;
        }
    };
    CommandResult::LoadEffortLevels { requested }
}

struct ToggleText {
    usage: &'static str,
    feature: &'static str,
    on_word: &'static str,
    off_word: &'static str,
}

fn handle_toggle_command(
    app: &mut App,
    invocation: CommandInvocation<'_>,
    current_state: bool,
    text: ToggleText,
    apply_ui: fn(&mut App, bool),
    persist_config: fn(&mut Config, bool),
) -> CommandResult {
    let action = match invocation.toggle_action() {
        Ok(action) => action,
        Err(_) => return usage_status(app, text.usage),
    };

    let new_state = action.apply(current_state);
    apply_ui(app, new_state);
    let state_word = if new_state {
        text.on_word
    } else {
        text.off_word
    };

    CommandResult::Blocking(BlockingJob::save_config(
        move |cfg| {
            persist_config(cfg, new_state);
            Ok(())
        },
        move |app, saved, _| {
            let unsaved = if saved.is_ok() { "" } else { " (unsaved)" };
            app.conversation()
                .set_status(format!("{} {}{}", text.feature, state_word, unsaved));
            CommandResult::Continue
        },
    ))
}
