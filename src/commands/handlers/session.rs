use super::usage_status;
use crate::auth::AuthManager;
use crate::commands::registry::CommandInvocation;
use crate::commands::CommandResult;
use crate::core::app::{App, BlockingJob};
use crate::core::config::data::Config;
use crate::core::providers::{resolve_env_session_with_config, ProviderProtocol, ProviderSession};
use crate::core::session_store::{
    list_sessions, load_session, save_session, SessionSaveData, SessionSnapshot, SessionSummary,
};
use crate::ui::picker::PickerItem;

const USAGE_SAVE: &str = "Usage: /save [name]";
const USAGE_LOAD: &str = "Usage: /load [session-id]";
const OPENAI_PROVIDER: &str = "openai";
const OPENAI_DISPLAY_NAME: &str = "OpenAI";
const OPENAI_COMPATIBLE_PROVIDER: &str = "openai-compatible";
const OPENAI_COMPATIBLE_DISPLAY_NAME: &str = "OpenAI-compatible";
const OPENAI_ENV_FALLBACK_WARNING: &str = "using OPENAI_API_KEY fallback";

struct RestoredSessionProvider {
    api_key: String,
    provider_display_name: String,
    protocol: ProviderProtocol,
    resolved_base_url: Option<String>,
    warning: Option<String>,
}

enum LoadedSessionProvider {
    Restored(RestoredSessionProvider),
    Current { warning: String },
}

fn openai_env_fallback_display_name(provider: &str) -> Option<&'static str> {
    match provider {
        OPENAI_PROVIDER => Some(OPENAI_DISPLAY_NAME),
        OPENAI_COMPATIBLE_PROVIDER => Some(OPENAI_COMPATIBLE_DISPLAY_NAME),
        _ => None,
    }
}

fn provider_ids_match(saved: &str, resolved: &str) -> bool {
    saved.eq_ignore_ascii_case(resolved)
}

fn current_provider_warning(
    snapshot_provider: &str,
    current: &ProviderSession,
    reason: &str,
) -> String {
    let current_provider = if current.provider_id.trim().is_empty() {
        "(no provider selected)"
    } else {
        &current.provider_id
    };
    format!(
        "provider '{}' unavailable; using current provider '{}': {}",
        snapshot_provider, current_provider, reason
    )
}

fn current_provider_fallback(
    snapshot_provider: &str,
    current: &ProviderSession,
    reason: &str,
) -> LoadedSessionProvider {
    LoadedSessionProvider::Current {
        warning: current_provider_warning(snapshot_provider, current, reason),
    }
}

fn resolve_session_provider_after_auth_error(
    snapshot_provider: &str,
    current: &ProviderSession,
    err: String,
    config: &Config,
) -> LoadedSessionProvider {
    if let Some(provider_display_name) = openai_env_fallback_display_name(snapshot_provider) {
        return match resolve_env_session_with_config(config) {
            Ok(session) => LoadedSessionProvider::Restored(RestoredSessionProvider {
                api_key: session.api_key,
                provider_display_name: provider_display_name.to_string(),
                protocol: session.protocol,
                resolved_base_url: None,
                warning: Some(OPENAI_ENV_FALLBACK_WARNING.to_string()),
            }),
            Err(_) => current_provider_fallback(snapshot_provider, current, &err),
        };
    }

    if provider_ids_match(&current.provider_id, snapshot_provider) && !current.api_key.is_empty() {
        return LoadedSessionProvider::Restored(RestoredSessionProvider {
            api_key: current.api_key.clone(),
            provider_display_name: current.provider_display_name.clone(),
            protocol: current.protocol.clone(),
            resolved_base_url: Some(current.base_url.clone()),
            warning: Some(format!("using current credentials: {}", err)),
        });
    }

    current_provider_fallback(snapshot_provider, current, &err)
}

pub(crate) fn handle_save(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    let name = match invocation.args_len() {
        0 => generate_session_name(&app.ui.messages),
        1 => invocation.arg(0).unwrap_or("Untitled").to_string(),
        _ => return usage_status(app, USAGE_SAVE),
    };

    let session_id = app.session.session_id.clone();
    let provider = app.session.provider_name.clone();
    let model = app.session.model.clone();
    let model_kind = app.session.model_kind;
    let base_url = app.session.base_url.clone();
    let provider_protocol = app.session.provider_protocol.clone();
    let character = app.session.get_character().cloned();
    let persona = app.persona_manager.get_active_persona().cloned();
    let preset = app.preset_manager.get_active_preset().cloned();
    let messages = app.ui.messages.iter().cloned().collect::<Vec<_>>();
    let mcp_init_complete = app.session.mcp_init.complete;
    let refine_instructions = app.session.refine_instructions.clone();
    let refine_prefix = app.session.refine_prefix.clone();
    let markdown_enabled = app.ui.markdown_enabled;
    let syntax_enabled = app.ui.syntax_enabled;

    CommandResult::Blocking(BlockingJob::new(
        "Saving session",
        move || {
            save_session(SessionSaveData {
                session_id: &session_id,
                name: &name,
                provider: &provider,
                model: &model,
                model_kind,
                base_url: &base_url,
                provider_protocol: Some(&provider_protocol),
                character,
                persona,
                preset,
                messages: &messages,
                mcp_init_complete,
                refine_instructions: &refine_instructions,
                refine_prefix: &refine_prefix,
                markdown_enabled,
                syntax_enabled,
            })
            .map(|saved| (saved, format!("Session saved: {} ({})", name, session_id)))
        },
        |app, saved, _| {
            let status = match saved {
                Ok((attachments, status)) => {
                    app.session.saved_attachments = attachments;
                    status
                }
                Err(e) => format!("Save error: {}", e),
            };
            app.conversation().set_status(status);
            CommandResult::ContinueWithTranscriptFocus
        },
    ))
}

pub(crate) fn handle_load(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    match invocation.args_len() {
        0 => session_picker_result(),
        1 => {
            let Some(id) = invocation.arg(0) else {
                return usage_status(app, USAGE_LOAD);
            };
            CommandResult::Blocking(load_session_job(app, id).then(|app, loaded, _| {
                if let Err(e) = loaded {
                    app.conversation().set_status(format!("Load error: {}", e));
                }
                CommandResult::ContinueWithTranscriptFocus
            }))
        }
        _ => usage_status(app, USAGE_LOAD),
    }
}

pub(crate) fn handle_sessions(_app: &mut App, _invocation: CommandInvocation<'_>) -> CommandResult {
    session_picker_result()
}

fn session_picker_result() -> CommandResult {
    CommandResult::Blocking(BlockingJob::new(
        "Loading sessions",
        || list_sessions().map_err(|e| e.to_string()),
        |app, sessions, _| {
            let status = match sessions {
                Ok(list) => {
                    let hidden = match list.unsupported {
                        0 => None,
                        1 => Some("1 session from another version of Chabeau is not shown.".into()),
                        count => Some(format!(
                            "{count} sessions from another version of Chabeau are not shown."
                        )),
                    };
                    if !list.sessions.is_empty() {
                        show_session_picker(app, &list.sessions);
                        if let Some(hidden) = hidden {
                            app.conversation().set_status(hidden);
                        }
                        return CommandResult::Continue;
                    }
                    hidden.unwrap_or_else(|| "No saved sessions found.".to_string())
                }
                Err(e) => format!("Session list error: {}", e),
            };
            app.conversation().set_status(status);
            CommandResult::ContinueWithTranscriptFocus
        },
    ))
}

fn generate_session_name(
    messages: &std::collections::VecDeque<crate::core::message::Message>,
) -> String {
    for msg in messages {
        if msg.is_user() && !msg.content.is_empty() {
            let first_line = msg.content.lines().next().unwrap_or("");
            let truncated = if first_line.chars().count() > 50 {
                first_line.chars().take(47).collect::<String>() + "..."
            } else {
                first_line.to_string()
            };
            return truncated;
        }
    }
    "Untitled session".to_string()
}

fn resolve_session_provider_for_load(
    snapshot_provider: &str,
    current: &ProviderSession,
) -> LoadedSessionProvider {
    let config = match Config::load() {
        Ok(config) => config,
        Err(err) => {
            return resolve_session_provider_after_auth_error(
                snapshot_provider,
                current,
                err.to_string(),
                &Config::default(),
            );
        }
    };
    let auth_manager = AuthManager::from_config(config.clone(), true);
    match auth_manager.resolve_provider_session(Some(snapshot_provider), &config) {
        Ok(provider) if provider_ids_match(snapshot_provider, &provider.provider_id) => {
            LoadedSessionProvider::Restored(RestoredSessionProvider {
                api_key: provider.api_key,
                provider_display_name: provider.provider_display_name,
                protocol: provider.protocol,
                resolved_base_url: Some(provider.base_url),
                warning: None,
            })
        }
        Ok(provider) => current_provider_fallback(
            snapshot_provider,
            current,
            &format!("resolved credentials for '{}'", provider.provider_id),
        ),
        Err(err) => resolve_session_provider_after_auth_error(
            snapshot_provider,
            current,
            err.to_string(),
            &config,
        ),
    }
}

/// Replaces the conversation with a saved session.
pub(crate) fn load_session_job(app: &App, id: &str) -> BlockingJob<Result<(), String>> {
    let id = id.to_string();
    let current_provider = app.session.active_provider();
    BlockingJob::new(
        "Loading session",
        move || {
            let snapshot = load_session(&id).map_err(|e| e.to_string())?;
            let provider = resolve_session_provider_for_load(&snapshot.provider, &current_provider);
            Ok((snapshot, provider, current_provider))
        },
        |app, loaded: Result<_, String>, _| {
            let (snapshot, provider, current_provider) = loaded?;
            restore_session(app, snapshot, provider, current_provider);
            Ok(())
        },
    )
}

fn restore_session(
    app: &mut App,
    snapshot: SessionSnapshot,
    provider: LoadedSessionProvider,
    current_provider: ProviderSession,
) {
    // Selections and edits refer to messages that are about to be replaced.
    app.ui.exit_edit_select_mode();
    app.ui.exit_block_select_mode();
    if app.has_in_place_edit() {
        app.cancel_in_place_edit();
        app.ui.finish_input();
    }
    if app.has_interruptible_activity() {
        app.cancel_current_stream();
    }
    app.end_tool_operation_if_active();
    app.ui.cancel_tool_prompt();
    app.session.current_stream_id += 1;
    app.session.tool_pipeline.reset();
    app.session.session_id = snapshot.id.clone();
    app.ui.messages = snapshot.messages.into_iter().collect();
    app.ui.invalidate_prewrap_cache();

    app.session.saved_attachments = snapshot.saved_attachments;

    app.session.mcp_init = crate::core::app::session::McpInitState {
        in_progress: false,
        complete: snapshot.mcp_init_complete,
        deferred_message: None,
    };

    app.session.refine_instructions = snapshot.refine_instructions;
    app.session.refine_prefix = snapshot.refine_prefix;

    app.ui.markdown_enabled = snapshot.markdown_enabled;
    app.ui.syntax_enabled = snapshot.syntax_enabled;

    let warning = match provider {
        LoadedSessionProvider::Restored(auth)
            if snapshot.provider_protocol.is_none()
                && auth
                    .resolved_base_url
                    .as_deref()
                    .is_some_and(|url| url != snapshot.base_url) =>
        {
            Some(current_provider_warning(
                &snapshot.provider,
                &current_provider,
                "saved endpoint differs and the session has no saved protocol",
            ))
        }
        LoadedSessionProvider::Restored(auth) => {
            app.session.set_active_provider(ProviderSession {
                api_key: auth.api_key,
                base_url: snapshot.base_url,
                provider_id: snapshot.provider,
                provider_display_name: auth.provider_display_name,
                protocol: snapshot.provider_protocol.unwrap_or(auth.protocol),
            });
            app.session.model = snapshot.model;
            app.session.model_kind = snapshot.model_kind;
            auth.warning
        }
        LoadedSessionProvider::Current { warning } => Some(warning),
    };

    // Restore character, persona, preset from stored data
    if let Some(character) = snapshot.character {
        app.session.set_character(character);
    }
    if let Some(persona) = snapshot.persona {
        app.persona_manager.set_active_persona(&persona.id).ok();
    }
    if let Some(preset) = snapshot.preset {
        app.preset_manager.set_active_preset(&preset.id).ok();
    }

    let status = if let Some(warning) = warning {
        format!("Loaded session: {} ({})", snapshot.name, warning)
    } else {
        format!("Loaded session: {}", snapshot.name)
    };
    app.conversation().set_status(status);
}

fn show_session_picker(app: &mut App, sessions: &[SessionSummary]) {
    let items: Vec<PickerItem> = sessions
        .iter()
        .map(|s| {
            let provider = &s.provider;
            let model = &s.model;
            let char_label = s.character.as_deref().unwrap_or("-");
            let meta = format!(
                "{} | {} | {} | {} msgs | {}",
                provider,
                model,
                char_label,
                s.message_count,
                s.modified_at.format("%Y-%m-%d %H:%M")
            );
            PickerItem {
                id: s.id.clone(),
                label: s.name.clone(),
                metadata: Some(meta),
                inspect_metadata: None,
                sort_key: Some(s.modified_at.to_string()),
            }
        })
        .collect();

    app.picker.open_saved_session_picker(items);
}

#[cfg(test)]
mod tests {
    use super::provider_ids_match;

    #[test]
    fn provider_ids_match_rejects_different_resolved_provider() {
        assert!(provider_ids_match("openai", "OpenAI"));
        assert!(!provider_ids_match("anthropic", "openai"));
    }
}
