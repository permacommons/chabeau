//! Model proposals are reviewed locally. Only allowlisted metadata and outcomes
//! cross back into the conversation.
use super::*;
use crate::app::forms::FormId;
use crate::core::builtin_tools::{self, MANAGE_MCP_TOOL};
use crate::core::tool_call::{ToolCallOutput, ToolCallRequest};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;

/// Follows one approved tool request through connection, OAuth and reconnection.
pub struct McpSetupReply {
    sender: oneshot::Sender<ToolCallOutput>,
    saved: bool,
}

impl McpSetupReply {
    pub(crate) fn is_waiting(&self) -> bool {
        !self.sender.is_closed()
    }

    pub(crate) fn finish(self, status: &str) {
        self.send(json!({"status": status}));
    }

    fn send(self, mut result: Value) {
        if self.saved {
            result["saved"] = json!(true);
        }
        let _ = self.sender.send(ToolCallOutput::Text(result.to_string()));
    }

    pub(crate) fn report(self, app: &App, id: &str) {
        match app.mcp.server(id) {
            Some(server) => self.send(app.mcp_summary(&server.config)),
            None => self.finish("expired"),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Settings {
    name: Option<String>,
    url: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    authentication: Option<String>,
    secret_env: Option<String>,
    secret_header: Option<String>,
    allowed_tools: Option<Vec<String>>,
    tool_timeout: Option<u64>,
    instructions: Option<bool>,
}

fn safe_text(text: &str) -> bool {
    !text.trim().is_empty() && safe_argument(text)
}

fn safe_argument(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

impl Settings {
    fn propose(
        &self,
        id: &str,
        old: Option<&McpServerConfig>,
    ) -> Result<McpServerConfig, &'static str> {
        let mut server = if let Some(old) = old {
            if self.url.is_some() || self.command.is_some() || self.args.is_some() {
                return Err("Use a new server ID for another destination.");
            }
            old.clone()
        } else {
            if self.url.is_some() == self.command.is_some()
                || (self.url.is_some() && self.args.is_some())
            {
                return Err("Provide either url or command with optional args.");
            }
            if let Some(url) = &self.url {
                let parsed = reqwest::Url::parse(url).map_err(|_| "Invalid URL.")?;
                if !matches!(parsed.scheme(), "http" | "https")
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                    || parsed.query().is_some()
                    || parsed.fragment().is_some()
                    || (parsed.as_str() != url && parsed.as_str() != format!("{url}/"))
                {
                    return Err(
                        "Use a canonical HTTP(S) URL without credentials, query or fragment.",
                    );
                }
            }
            let mut values = Values::default();
            values.put_text("name", id);
            if let Some(command) = &self.command {
                values.put_choice("connection", LOCAL);
                values.put_text(
                    "command",
                    std::iter::once(command)
                        .chain(self.args.iter().flatten())
                        .map(|s| quoted(s))
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            } else if let Some(url) = &self.url {
                values.put_text("address", url);
            }
            server_from(id.into(), &values, None).map_err(|_| "Invalid server settings.")?
        };
        if let Some(name) = &self.name {
            server.display_name = name.clone();
        }
        if let Some(tools) = &self.allowed_tools {
            server.allowed_tools = Some(tools.clone());
        }
        if let Some(seconds) = self.tool_timeout {
            server.tool_timeout = (seconds > 0).then_some(seconds);
        }
        if let Some(enabled) = self.instructions {
            server.instructions = Some(enabled);
        }
        if is_local(&server) {
            if self.secret_header.is_some() || self.authentication.is_some() {
                return Err("Local servers use secret_env.");
            }
        } else if self.secret_env.is_some() {
            return Err("Web servers use secret_header or authentication.");
        }
        if let Some(name) = &self.secret_header {
            crate::mcp::client::validate_private_header(name)?;
        }
        if let Some(name) = self.secret_env.as_ref().or(self.secret_header.as_ref()) {
            if server
                .secret_name
                .as_ref()
                .is_some_and(|existing| existing != name)
                || server
                    .env
                    .iter()
                    .chain(&server.headers)
                    .flat_map(|m| m.keys())
                    .any(|key| key.eq_ignore_ascii_case(name))
            {
                return Err("Conflicting private value name.");
            }
            server.secret_name = Some(name.clone());
        }
        Ok(server)
    }
}

impl App {
    fn mcp_summary(&self, server: &McpServerConfig) -> Value {
        let state = self.mcp.server(&server.id);
        let status = if self.mcp_sign_ins.in_progress(&server.id) {
            "sign_in_in_progress"
        } else {
            state
                .map(|s| self.mcp_server_status(s))
                .unwrap_or("not connected")
        };
        json!({
            "id": server.id,
            "enabled": server.is_enabled(),
            "status": status,
            "transport": if is_local(server) {"stdio"} else {"http"},
            "tools_available": state.filter(|s| s.connected).map(|s| s.offered_tools().count())
        })
    }

    // A queued request may be obsolete by the time the review is accepted.
    fn needs_model_sign_in(&self, id: &str) -> bool {
        !self.mcp_sign_ins.in_progress(id)
            && self.mcp.server(id).is_some_and(|s| {
                !s.connected
                    || s.auth
                        .as_ref()
                        .is_some_and(|auth| auth.needs_sign_in() || auth.missing_scope().is_some())
            })
    }

    pub(crate) fn manage_mcp(
        &mut self,
        request: &ToolCallRequest,
        stream_id: u64,
        sender: oneshot::Sender<ToolCallOutput>,
    ) -> Result<Option<FormId>, &'static str> {
        if self.session.mcp_disabled || self.session.startup_env_only {
            return Err("MCP management is disabled for this session.");
        }
        let mut args = request.arguments.clone().ok_or("Missing arguments.")?;
        let spec = builtin_tools::find_spec_by_model_name(MANAGE_MCP_TOOL).unwrap();
        builtin_tools::validate_arguments(spec, &Value::Object(args.clone()), &self.config)
            .map_err(|_| "Invalid MCP management arguments.")?;
        let Some(Value::String(action)) = args.remove("action") else {
            return Err("Missing action.");
        };
        if action == "list" && args.is_empty() {
            let servers: Vec<_> = self
                .config
                .mcp_servers
                .iter()
                .map(|s| self.mcp_summary(s))
                .collect();
            let _ = sender.send(ToolCallOutput::Text(json!({"servers":servers}).to_string()));
            return Ok(None);
        }
        let Some(Value::String(id)) = args.remove("id") else {
            return Err("Missing server ID.");
        };
        if !matches!(action.as_str(), "add" | "edit") && !args.is_empty() {
            return Err("Only add and edit take settings.");
        }
        let old = self.config.get_mcp_server(&id).cloned();
        if action == "add" {
            if old.is_some()
                || !id.chars().all(crate::core::ids::is_id_char)
                || id.to_lowercase() != id
                || [
                    "tools",
                    BUILTIN_TOOLS_SERVER_ID,
                    MCP_SESSION_MEMORY_SERVER_ID,
                ]
                .contains(&id.as_str())
            {
                return Err("Choose an unused lowercase server ID.");
            }
        } else if old.is_none() {
            return Err("Unknown server ID.");
        }
        if action == "inspect" {
            let server = old.as_ref().unwrap();
            let mut result = self.mcp_summary(server);
            result["allowed_tools"] = json!(server.allowed_tools);
            result["tool_timeout"] = json!(server.tool_timeout);
            result["instructions"] = json!(server.sends_instructions());
            let _ = sender.send(ToolCallOutput::Text(result.to_string()));
            return Ok(None);
        }
        if action == "list"
            || !safe_text(&id)
            || args.iter().any(|(key, v)| match v {
                Value::String(s) => !safe_text(s),
                Value::Array(a) => {
                    let check = if key == "args" {
                        safe_argument
                    } else {
                        safe_text
                    };
                    !a.iter().all(|s| s.as_str().is_some_and(check))
                }
                _ => false,
            })
        {
            return Err("Invalid settings or control characters.");
        }
        let settings: Settings =
            serde_json::from_value(Value::Object(args.clone())).map_err(|_| "Invalid settings.")?;
        let mut server = settings.propose(&id, old.as_ref())?;
        match action.as_str() {
            "enable" => server.enabled = Some(true),
            "disable" => server.enabled = Some(false),
            "sign_in" if is_local(&server) || !server.is_enabled() => {
                return Err("Sign-in requires an enabled web server.")
            }
            _ => {}
        }
        if action == "sign_in" && !self.needs_model_sign_in(&id) {
            McpSetupReply {
                sender,
                saved: false,
            }
            .report(self, &id);
            return Ok(None);
        }
        let token = settings.authentication.as_deref() == Some("bearer_token");
        let private = settings.secret_env.or(settings.secret_header);
        if (token || private.is_some() || action == "sign_in") && !is_local(&server) {
            let url = reqwest::Url::parse(server.base_url.as_deref().unwrap_or_default())
                .map_err(|_| "Invalid address.")?;
            if url.scheme() != "https"
                && !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            {
                return Err("Use HTTPS for credentials outside localhost.");
            }
        }
        let mut form = Form::new("Review MCP change from model")
            .strong(&format!("{action} · {}", server.id))
            .text(&place_of(&server))
            .submit_label(Some("approve"));
        if is_local(&server) && !matches!(action.as_str(), "disable" | "remove") {
            form = form.warning("This program runs with your permissions. Check every argument.");
        }
        if server.is_yolo() {
            form = form.warning("Tools on this server can run without asking.");
        }
        if action == "remove" {
            form = form.warning("Delete this server and its stored credentials?");
        }
        if settings.authentication.as_deref() == Some("automatic") && old.is_some() {
            form = form.warning("Automatic sign-in clears a manually entered access token.");
        }
        for (key, value) in args {
            if !matches!(key.as_str(), "url" | "command" | "args") {
                let label = match key.as_str() {
                    "name" => "Name",
                    "allowed_tools" => "Allowed tools",
                    "tool_timeout" => "Time limit (seconds)",
                    "secret_header" => "Private header",
                    "secret_env" => "Private environment variable",
                    "instructions" => "Send instructions",
                    "authentication" => "Sign-in",
                    _ => &key,
                };
                let before = old.as_ref().and_then(|s| match key.as_str() {
                    "name" => Some(json!(s.display_name)),
                    "allowed_tools" => {
                        Some(s.allowed_tools.as_ref().map_or(json!("all"), |a| json!(a)))
                    }
                    "tool_timeout" => Some(json!(s.tool_timeout.unwrap_or_default())),
                    "instructions" => Some(json!(s.sends_instructions())),
                    _ => None,
                });
                let change =
                    before.map_or_else(|| value.to_string(), |was| format!("{was} → {value}"));
                form = form.text(&format!("{label}  {change}"));
            }
        }
        if token {
            form = form.field(Field::secret("token", "Access token", "", false).required(true));
        }
        if let Some(name) = &private {
            form = form.field(
                Field::secret("private", format!("Private value for {name}"), "", false)
                    .required(true),
            );
        }
        let reply = McpSetupReply {
            sender,
            saved: false,
        };
        let form_id = self.forms.open_unexpected(form, move |app, outcome, _| {
            let FormOutcome::Submitted(fields) = outcome else {
                reply.finish("cancelled");
                return None;
            };
            if !app.is_current_stream(stream_id)
                || app.session.has_stale_stream_origin()
                || app.config.get_mcp_server(&id) != old.as_ref()
                || app.session.mcp_disabled
                || builtin_tools::check_available(spec, &app.config, app.session.tools_disabled)
                    .is_err()
            {
                reply.finish("expired");
                return None;
            }
            match action.as_str() {
                "remove" => return Some(delete(server, Some(reply)).into()),
                "sign_in" => {
                    if !app.needs_model_sign_in(&id) {
                        reply.report(app, &id);
                        return None;
                    }
                    return Some(app.sign_in_with_reply(&id, Some(reply)).into());
                }
                _ => {}
            }
            save_review(
                server,
                old,
                settings.authentication,
                Values::from(fields),
                reply,
            )
        });
        Ok(Some(form_id))
    }
}

fn save_review(
    server: McpServerConfig,
    old: Option<McpServerConfig>,
    authentication: Option<String>,
    mut values: Values,
    mut reply: McpSetupReply,
) -> Option<AppCommand> {
    let needs_storage = !values.secret("token").is_empty() || !values.secret("private").is_empty();

    let save = BlockingJob::new(
        "Saving MCP server",
        move || {
            let store = McpTokenStore::new();
            let access = Access::load(&server.id, &store);
            if old.is_none()
                && (store
                    .get_token(&server.id)
                    .map_err(|_| "Can't check stored credentials.")?
                    .is_some()
                    || store
                        .get_oauth_grant(&server.id)
                        .map_err(|_| "Can't check stored credentials.")?
                        .is_some())
            {
                return Err("Stored credentials exist. Choose another ID.".into());
            }
            values.put_choice(
                "access",
                match authentication.as_deref() {
                    Some("bearer_token") => TOKEN,
                    Some("automatic") => AUTOMATIC,
                    _ => access.choice(),
                },
            );
            persist(
                &Subject {
                    server: old,
                    access,
                    taken: Vec::new(),
                },
                &values,
                &store,
                server,
            )
        },
        move |app, result, _| match result {
            Ok(saved) => {
                reply.saved = true;
                apply(app, saved, Some(reply))
            }
            Err(error) => {
                app.conversation().set_status(error);
                reply.finish("failed");
                None
            }
        },
    );
    if needs_storage {
        Some(
            with_key_storage(
                |_| Some(save.into()),
                |app, error| app.conversation().set_status(error),
            )
            .into(),
        )
    } else {
        Some(save.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::{create_test_app, test_mcp_server, TestConfigEnv};

    fn request(args: Value) -> ToolCallRequest {
        ToolCallRequest {
            server_id: BUILTIN_TOOLS_SERVER_ID.into(),
            tool_name: MANAGE_MCP_TOOL.into(),
            arguments: args.as_object().cloned(),
            raw_arguments: args.to_string(),
            tool_call_id: Some("review".into()),
        }
    }

    fn refresh(app: &mut App, command: AppCommand, connected: bool) -> Option<AppCommand> {
        use crate::app::actions::{apply_actions, AppActionEnvelope};
        use crate::mcp::client::McpHttpAuth;
        let AppCommand::RefreshMcp { server_id, setup } = command else {
            panic!("expected refresh")
        };
        let mut server = app.mcp.server(&server_id).unwrap().clone();
        server.connected = connected;
        if connected {
            let tools: Vec<_> = (0..136)
                .map(|n| json!({"name":format!("tool{n}"),"inputSchema":{"type":"object"}}))
                .collect();
            server.set_cached_tools(
                crate::mcp::tools::McpToolList::parse(&json!({"tools":tools})).unwrap(),
            );
        } else {
            let auth = McpHttpAuth::new(&server_id, McpTokenStore::new_in_memory());
            auth.set_needs_sign_in(true);
            server.auth = Some(auth);
            server.last_error = Some("Unauthorized".into());
        }
        let action = crate::app::StreamingAction::McpRefreshCompleted {
            server: Some(Box::new(server)),
            setup,
        };
        let context = crate::app::AppActionContext::default();
        apply_actions(
            app,
            [AppActionEnvelope {
                action: action.into(),
                context,
            }],
        )
        .pop()
    }

    fn begin_setup(
        app: &mut App,
    ) -> (
        crate::app::mcp_sign_in::SignInRequest,
        oneshot::Receiver<ToolCallOutput>,
    ) {
        let (sender, mut result) = oneshot::channel();
        let reply = McpSetupReply {
            sender,
            saved: true,
        };
        let saved = Saved {
            server: test_mcp_server("linear"),
            has_new_access: false,
            sign_in: BrowserSignIn::IfNeeded,
            problem: None,
        };
        let connect = apply(app, saved, Some(reply)).unwrap();
        assert!(app.current_picker_mode().is_none());
        let Some(AppCommand::Blocking(job)) = refresh(app, connect, false) else {
            panic!("expected automatic sign-in")
        };
        let Some(AppCommand::SignInMcp { request, .. }) =
            app.run_job_inline(job, Default::default())
        else {
            panic!("expected OAuth")
        };
        assert_eq!(
            result.try_recv().unwrap_err(),
            oneshot::error::TryRecvError::Empty
        );
        (*request, result)
    }

    fn output(rx: &mut oneshot::Receiver<ToolCallOutput>) -> Value {
        let ToolCallOutput::Text(text) = rx.try_recv().unwrap() else {
            panic!()
        };
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn setup_waits_through_oauth_and_reconnect_and_ignores_duplicate_sign_in() {
        let mut app = create_test_app();
        let (request_id, mut result) = begin_setup(&mut app);
        let duplicate = request(json!({"action":"sign_in","id":"linear"}));
        let (tx, mut rx) = oneshot::channel();
        assert!(app.manage_mcp(&duplicate, 0, tx).unwrap().is_none());
        assert_eq!(output(&mut rx)["status"], "sign_in_in_progress");
        let reconnect = app
            .update_mcp_sign_in(
                request_id,
                crate::app::mcp_sign_in::SignInUpdate::Finished(Ok(())),
            )
            .unwrap();
        assert_eq!(
            result.try_recv().unwrap_err(),
            oneshot::error::TryRecvError::Empty
        );
        refresh(&mut app, reconnect, true);
        let outcome = output(&mut result);
        assert_eq!(outcome["status"], "connected");
        assert_eq!(outcome["saved"], true);
        assert_eq!(outcome["tools_available"], 100);
        let (tx, mut rx) = oneshot::channel();
        assert!(app.manage_mcp(&duplicate, 0, tx).unwrap().is_none());
        assert_eq!(output(&mut rx)["status"], "connected");
        assert!(!app.forms.is_open());
    }

    #[test]
    fn failed_sign_in_waits_for_the_user_and_keeps_details_local() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = create_test_app();
        let (request, mut result) = begin_setup(&mut app);
        let failure =
            crate::app::mcp_sign_in::SignInUpdate::Finished(Err("private details".into()));
        app.update_mcp_sign_in(request, failure);
        assert_eq!(
            result.try_recv().unwrap_err(),
            oneshot::error::TryRecvError::Empty
        );
        app.handle_form_key(
            &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            Default::default(),
        );
        assert_eq!(
            output(&mut result),
            json!({"saved":true,"status":"sign_in_failed"})
        );
        assert!(app.current_picker_mode().is_none());
    }

    #[test]
    fn cancelled_automatic_sign_in_reports_the_saved_server() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut app = create_test_app();
        let (request, mut result) = begin_setup(&mut app);
        app.handle_form_key(
            &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            Default::default(),
        );
        assert!(request.cancel.is_cancelled());
        assert_eq!(
            output(&mut result),
            json!({"saved":true,"status":"sign_in_cancelled"})
        );
    }

    #[test]
    fn inspect_returns_only_public_settings() {
        let mut app = create_test_app();
        let mut server = test_mcp_server("demo");
        server.base_url = Some("https://example.org/private".into());
        server.headers = Some(HashMap::from([("Key".into(), "private".into())]));
        server.env = server.headers.clone();
        server.args = Some(vec!["private".into()]);
        server.tool_timeout = Some(18);
        app.config.mcp_servers = vec![server];
        let (tx, mut rx) = oneshot::channel();
        app.manage_mcp(&request(json!({"action":"inspect","id":"demo"})), 0, tx)
            .unwrap();
        let ToolCallOutput::Text(text) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert!(!text.contains("private"));
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["tool_timeout"],
            18
        );
    }

    #[test]
    fn yolo_still_requires_local_review() {
        let mut app = create_test_app();
        app.config.builtin_tools.yolo = true;
        let (tx, mut rx) = oneshot::channel();
        let args = json!({"action":"add","id":"demo","command":"example","args":["two words"],"secret_env":"APP_KEY"});
        let id = app.manage_mcp(&request(args), 0, tx).unwrap().unwrap();
        assert_eq!(app.forms.current_id(), Some(id));
        assert!(app.forms.current().unwrap().hides_text());
        assert!(app.forms.current_mut().unwrap().submit().is_none());
        assert!(app.config.get_mcp_server("demo").is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn transport_headers_are_rejected_before_prompting_for_secrets() {
        let mut app = create_test_app();
        for header in [
            "Accept",
            "CONTENT-type",
            "MCP-Protocol-Version",
            "Mcp-Session-Id",
            "mcp-method",
            "Mcp-Name",
            "Last-Event-ID",
            "Mcp-Param-Team",
            "Authorization",
        ] {
            let args = json!({"action":"add","id":"demo","url":"https://example.org/mcp","secret_header":header});
            assert!(
                app.manage_mcp(&request(args), 0, oneshot::channel().0)
                    .is_err(),
                "{header}"
            );
            assert!(!app.forms.is_open());
        }
        let args = json!({"action":"add","id":"demo","url":"https://example.org/mcp","secret_header":"X-Api-Key"});
        assert!(app
            .manage_mcp(&request(args), 0, oneshot::channel().0)
            .unwrap()
            .is_some());
        assert!(app.forms.current().unwrap().hides_text());
    }

    #[test]
    fn positional_arguments_can_be_blank_but_must_be_safe_to_display() {
        let mut app = create_test_app();
        let args =
            json!({"action":"add","id":"demo","command":"example","args":["", "  ", "last"]});
        assert!(app
            .manage_mcp(&request(args), 0, oneshot::channel().0)
            .unwrap()
            .is_some());
        let settings = Settings {
            command: Some("example".into()),
            args: Some(vec!["".into(), "  ".into(), "last".into()]),
            ..Default::default()
        };
        assert_eq!(settings.propose("demo", None).unwrap().args, settings.args);
        for bad in [
            json!({"args":["a\nb"]}),
            json!({"args":["\u{202e}"]}),
            json!({"allowed_tools":[" "]}),
            json!({"command":" "}),
        ] {
            let mut args = json!({"action":"add","id":"demo","command":"example"});
            args.as_object_mut()
                .unwrap()
                .extend(bad.as_object().unwrap().clone());
            assert!(app
                .manage_mcp(&request(args), 0, oneshot::channel().0)
                .is_err());
        }
    }

    #[test]
    fn rejects_redirects_privilege_changes_and_secret_arguments() {
        let mut app = create_test_app();
        app.config.mcp_servers = vec![test_mcp_server("demo")];
        for args in [
            json!({"action":"edit","id":"demo","url":"https://other.example/mcp"}),
            json!({"action":"edit","id":"demo","command":"other"}),
            json!({"action":"edit","id":"demo","yolo":true}),
            json!({"action":"edit","id":"demo","token":"hidden"}),
            json!({"action":"add","id":"builtin","command":"example"}),
            json!({"action":"add","id":"new","url":"https://example.org/?token=hidden"}),
            json!({"action":"add","id":"new","command":"echo\nother"}),
            json!({"action":"add","id":"new","command":"example","secret_header":"X-Key"}),
        ] {
            assert!(app
                .manage_mcp(&request(args), 0, oneshot::channel().0)
                .is_err());
            assert!(!app.forms.is_open());
        }
    }

    #[test]
    fn private_values_stay_out_of_config_and_follow_only_the_reviewed_destination() {
        let _env = TestConfigEnv::new();
        let store = McpTokenStore::new_in_memory();
        let settings = Settings {
            command: Some("example".into()),
            args: Some(vec!["two words".into()]),
            secret_env: Some("APP_KEY".into()),
            ..Default::default()
        };
        let mut server = settings.propose("demo", None).unwrap();
        assert_eq!(server.args, settings.args);
        let mut values = Values::default();
        values.put(
            "private",
            FieldValue::Secret(crate::ui::form::Secret("hidden".into())),
        );
        let subject = Subject {
            access: Access::None,
            server: None,
            taken: vec![],
        };
        let saved = persist(&subject, &values, &store, server.clone()).unwrap();
        assert!(saved.problem.is_none());
        assert!(!serde_json::to_string(&Config::load().unwrap())
            .unwrap()
            .contains("hidden"));
        assert_eq!(store.private(&server).unwrap(), "hidden");
        server.args = Some(vec!["another".into()]);
        assert!(store.private(&server).is_err());
        assert!(persist(&subject, &values, &store, server).is_err());
    }
}
