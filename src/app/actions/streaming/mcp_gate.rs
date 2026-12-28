use super::{App, AppActionContext, AppCommand};
use crate::app::ActivityKind;
use crate::core::message::AppMessageKind;
use crate::mcp::client::McpServerState;
use crate::mcp::events::McpList;
use std::collections::BTreeSet;

pub(super) fn handle_mcp_init_completed(
    app: &mut App,
    servers: Vec<McpServerState>,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    for server in servers {
        let warning = server.too_many_tools_warning();
        if app.mcp.adopt(server) {
            if let Some(warning) = warning {
                app.conversation()
                    .add_app_message(AppMessageKind::Warning, warning);
            }
        }
    }
    let deferred_message = app.session.mcp_init.complete();
    app.end_tool_operation_if_active();
    if let Some(message) = deferred_message {
        super::lifecycle::spawn_stream_for_message(app, message, ctx)
    } else {
        None
    }
}

/// Starts to load the lists that the server reported as changed, unless that is already
/// under way. Changes reported while connecting are dealt with once that is done.
pub(super) fn handle_mcp_lists_changed(app: &mut App, server_id: String) -> Option<AppCommand> {
    let server = app.mcp.server(&server_id).filter(|s| s.connected)?;
    let delay = server.stale_lists.begin_reload()?;
    Some(AppCommand::ReloadMcpLists { server_id, delay })
}

pub(super) fn handle_mcp_lists_reloaded(
    app: &mut App,
    server: McpServerState,
    lists: &BTreeSet<McpList>,
) -> Option<AppCommand> {
    let server_id = server.config.id.clone();
    let stale_lists = server.stale_lists.clone();
    app.mcp.adopt_lists(server, lists);
    stale_lists.finish_reload();
    handle_mcp_lists_changed(app, server_id)
}

pub(super) fn handle_mcp_refresh_completed(
    app: &mut App,
    server: Option<Box<McpServerState>>,
    report: Option<String>,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    let server_id = server.as_ref().map(|server| server.config.id.clone());
    app.ui.end_activity(ActivityKind::McpRefresh);
    if server.is_some_and(|server| !app.mcp.adopt(*server)) {
        // Changed in the meantime, which set a status of its own.
        return None;
    }
    let Some(report) = report else {
        let server_id = server_id?;
        if let Some(command) = app.sign_in_if_needed(&server_id) {
            return Some(command);
        }
        app.report_mcp_connection(&server_id);
        let warning = app
            .mcp
            .server(&server_id)
            .and_then(|server| server.too_many_tools_warning());
        if let Some(warning) = warning {
            app.conversation()
                .add_app_message(AppMessageKind::Warning, warning);
        }
        return handle_mcp_lists_changed(app, server_id);
    };
    app.clear_status();
    app.conversation()
        .add_command_output(AppMessageKind::Info, report);
    app.ui.focus_transcript();
    if ctx.term_width > 0 && ctx.term_height > 0 {
        app.scroll_to_latest(ctx.term_width, ctx.term_height);
    }
    handle_mcp_lists_changed(app, server_id?)
}

pub(super) fn handle_mcp_send_without_tools(
    app: &mut App,
    ctx: AppActionContext,
) -> Option<AppCommand> {
    if let Some(message) = app.session.mcp_init.deferred_message.take() {
        app.end_tool_operation_if_active();
        Some(AppCommand::SpawnStream(
            super::lifecycle::prepare_stream_params_for_message(app, message, ctx),
        ))
    } else {
        None
    }
}

pub(super) fn should_defer_for_mcp(app: &App) -> bool {
    if app.session.mcp_tools_unsupported || !app.session.mcp_init.should_defer() {
        return false;
    }

    app.mcp.servers().any(|server| server.config.is_enabled())
}

pub(super) fn set_status_for_mcp_wait(app: &mut App, ctx: AppActionContext) {
    app.begin_mcp_operation();
    app.scroll_to_latest(ctx.term_width, ctx.term_height);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::AppCommand;
    use crate::core::config::data::McpServerConfig;
    use crate::mcp::client::McpClientManager;
    use crate::utils::test_utils::create_test_app;

    fn default_ctx() -> AppActionContext {
        AppActionContext {
            term_width: 80,
            term_height: 24,
        }
    }

    #[test]
    fn mcp_init_completed_spawns_pending_message() {
        let mut app = create_test_app();
        app.session.mcp_init.deferred_message = Some("hi".into());
        let command = handle_mcp_init_completed(&mut app, Vec::new(), default_ctx());
        assert!(matches!(command, Some(AppCommand::SpawnStream(_))));
    }

    fn server_config(id: &str) -> McpServerConfig {
        toml::from_str(&format!(
            "id = \"{id}\"\ndisplay_name = \"{id}\"\nenabled = true"
        ))
        .expect("server config")
    }

    fn connected(id: &str) -> McpServerState {
        let mut server = McpServerState::new(server_config(id));
        server.connected = true;
        server
    }

    fn app_with_servers(ids: &[&str]) -> App {
        let mut app = create_test_app();
        app.config.mcp_servers = ids.iter().map(|id| server_config(id)).collect();
        app.mcp = McpClientManager::from_config(&app.config);
        app
    }

    #[test]
    fn settings_changed_during_mcp_startup_are_kept() {
        let mut app = app_with_servers(&["alpha", "beta", "gamma"]);
        app.mcp.server_mut("alpha").unwrap().config.enabled = Some(false);
        app.mcp.server_mut("beta").unwrap().config.yolo = Some(true);

        let servers = vec![connected("alpha"), connected("beta")];
        handle_mcp_init_completed(&mut app, servers, default_ctx());

        let alpha = app.mcp.server("alpha").unwrap();
        assert!(!alpha.connected && !alpha.config.is_enabled());
        let beta = app.mcp.server("beta").unwrap();
        assert!(beta.connected && beta.config.is_yolo());
        assert!(app.mcp.server("gamma").is_some());
    }

    #[test]
    fn servers_refreshed_at_the_same_time_both_stay_connected() {
        let mut app = app_with_servers(&["alpha", "beta"]);
        for id in ["alpha", "beta"] {
            let server = Some(Box::new(connected(id)));
            handle_mcp_refresh_completed(&mut app, server, Some(format!("{id} ok")), default_ctx());
        }

        assert!(app.mcp.servers().all(|server| server.connected));
        assert_eq!(app.ui.messages.len(), 2);
    }

    #[test]
    fn a_refresh_does_not_revive_a_server_that_was_turned_off() {
        let mut app = app_with_servers(&["alpha"]);
        app.ui.begin_activity(ActivityKind::McpRefresh);
        app.mcp.server_mut("alpha").unwrap().config.enabled = Some(false);
        app.conversation().set_status("MCP disabled for alpha");

        let server = Some(Box::new(connected("alpha")));
        handle_mcp_refresh_completed(&mut app, server, Some("enabled".into()), default_ctx());

        assert!(!app.mcp.server("alpha").unwrap().connected);
        assert!(app.ui.messages.is_empty());
        assert!(app.ui.activity_kind().is_none());
        assert_eq!(app.ui.status.as_deref(), Some("MCP disabled for alpha"));
    }

    #[test]
    fn connections_with_old_settings_are_dropped() {
        let mut app = create_test_app();
        let config = |address: &str| -> McpServerConfig {
            let toml = format!("id = \"a\"\ndisplay_name = \"A\"\nbase_url = \"{address}\"");
            toml::from_str(&toml).unwrap()
        };
        app.mcp.put_server(config("https://old.example"), false);
        let mut old = app.mcp.server("a").unwrap().clone();
        old.connected = true;
        app.mcp.put_server(config("https://new.example"), false);
        assert!(!app.mcp.adopt(old));
        assert!(!app.mcp.server("a").unwrap().connected);
    }
}
