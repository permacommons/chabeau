//! Signing in to MCP servers with the browser, from inside the app.
//!
//! A dialog stays open until the sign-in is over. The work happens in the background, and
//! reports back with [`SignInUpdate`]s.

use super::elicitation::page_warnings;
use super::forms::FormId;
use super::key_storage::with_key_storage;
use super::picker::PickerMode;
use super::{ActivityKind, App, AppCommand, BlockingJob, McpSetupReply};
use crate::core::config::data::McpServerConfig;
use crate::core::oauth::SignIn;
use crate::ui::form::{Field, Form, FormOutcome};
use crate::utils::browser::open_in_browser;
use crate::utils::text::truncate_chars;
use reqwest::Url;
use tokio_util::sync::CancellationToken;

/// The sign-in that is under way.
#[derive(Default)]
pub struct McpSignIns {
    active: Option<Active>,
    last_id: u64,
    /// The server that was just saved, to sign in to if it asks for that.
    expected: Option<String>,
}

struct Active {
    setup: Option<McpSetupReply>,
    id: u64,
    server_id: String,
    name: String,
    cancel: CancellationToken,
    form: Option<FormId>,
}

/// What the background work needs to know.
#[derive(Clone)]
pub struct SignInRequest {
    pub id: u64,
    pub server: McpServerConfig,
    /// Permissions to ask for in addition to the usual ones.
    pub scope: String,
    pub cancel: CancellationToken,
}

/// A client that the user registered with the authorization server.
pub struct SignInClient {
    pub sign_in: Box<SignIn>,
    pub id: String,
    pub secret: String,
    pub port: u16,
}

pub enum SignInUpdate {
    /// The user has to register Chabeau, and enter the ID they got.
    NeedsClient {
        sign_in: Box<SignIn>,
        problem: String,
        /// What was entered before.
        client_id: String,
    },
    /// The page has been opened, or is about to be.
    Waiting(Url),
    BrowserFailed(Url, String),
    Finished(Result<(), String>),
}

impl McpSignIns {
    pub(super) fn in_progress(&self, id: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.server_id.eq_ignore_ascii_case(id))
    }

    /// Makes the next connection to this server lead to a sign-in if it needs one.
    pub(super) fn expect(&mut self, server_id: &str) {
        self.expected = Some(server_id.to_owned());
    }
}

impl App {
    /// Starts a sign-in if the user expects it and the server asked for it. Once they do
    /// something else, a dialog would only be in the way.
    pub(crate) fn sign_in_if_needed(
        &mut self,
        server_id: &str,
        setup: &mut Option<McpSetupReply>,
    ) -> Option<AppCommand> {
        let expected = &mut self.mcp_sign_ins.expected;
        expected.take_if(|id| id.eq_ignore_ascii_case(server_id))?;
        let is_waiting = match setup {
            Some(reply) => reply.is_waiting(),
            None => self.current_picker_mode() == Some(PickerMode::Mcp),
        } && !self.forms.is_open();
        let server = self.mcp.server(server_id)?;
        let auth = server.auth.as_ref()?;
        if !is_waiting || server.connected || !auth.needs_sign_in() {
            return None;
        }
        if self.session.startup_env_only {
            return None;
        }
        Some(self.sign_in_with_reply(server_id, setup.take()).into())
    }

    /// Signs in to a server, again if necessary. Its tokens stay in use until then.
    pub(crate) fn start_mcp_sign_in(&self, server_id: &str) -> BlockingJob {
        self.sign_in_with_reply(server_id, None)
    }

    pub(super) fn sign_in_with_reply(
        &self,
        server_id: &str,
        setup: Option<McpSetupReply>,
    ) -> BlockingJob {
        let server_id = server_id.to_owned();
        with_key_storage(
            move |app| app.begin_mcp_sign_in(&server_id, setup),
            |app, problem| app.conversation().set_status(problem),
        )
    }

    fn begin_mcp_sign_in(
        &mut self,
        server_id: &str,
        setup: Option<McpSetupReply>,
    ) -> Option<AppCommand> {
        let problem = match self.mcp.server(server_id) {
            None => format!("Unknown MCP server: {server_id}"),
            Some(server) if server.config.base_url.is_none() => {
                format!("{} doesn't need a sign-in", server.config.display_name)
            }
            _ if self.session.startup_env_only => {
                "Stored sign-ins aren't used with --env".to_owned()
            }
            Some(server) => {
                let auth = server.auth.as_ref();
                let request = SignInRequest {
                    id: self.mcp_sign_ins.last_id + 1,
                    server: server.config.clone(),
                    scope: auth
                        .and_then(|auth| auth.missing_scope())
                        .unwrap_or_default(),
                    cancel: CancellationToken::new(),
                };
                self.cancel_mcp_sign_in();
                self.mcp_sign_ins.last_id = request.id;
                self.mcp_sign_ins.active = Some(Active {
                    setup,
                    id: request.id,
                    server_id: request.server.id.clone(),
                    name: request.server.display_name.clone(),
                    cancel: request.cancel.clone(),
                    form: None,
                });
                self.conversation().clear_status();
                self.show_sign_in_progress("Asking the server how to sign in…");
                return Some(AppCommand::SignInMcp {
                    request: Box::new(request),
                    client: None,
                });
            }
        };
        self.conversation().set_status(problem);
        None
    }

    fn cancel_mcp_sign_in(&mut self) -> Option<Active> {
        let active = self.mcp_sign_ins.active.take()?;
        active.cancel.cancel();
        if let Some(form) = active.form {
            self.forms.withdraw(form);
        }
        Some(active)
    }

    pub(crate) fn update_mcp_sign_in(
        &mut self,
        request: SignInRequest,
        update: SignInUpdate,
    ) -> Option<AppCommand> {
        let active = self.mcp_sign_ins.active.as_ref();
        if active.is_none_or(|active| active.id != request.id) {
            return None;
        }
        match update {
            SignInUpdate::NeedsClient {
                sign_in,
                problem,
                client_id,
            } => self.ask_for_client(request, sign_in, &client_id, &problem),
            SignInUpdate::Waiting(url) => self.show_sign_in_page(url, None),
            SignInUpdate::BrowserFailed(url, err) => {
                let problem =
                    format!("⚠ The browser didn't open: {err}. Copy the link to open it yourself.");
                self.show_sign_in_page(url, Some(&problem));
            }
            SignInUpdate::Finished(result) => return self.finish_mcp_sign_in(result),
        }
        None
    }

    fn finish_mcp_sign_in(&mut self, result: Result<(), String>) -> Option<AppCommand> {
        let Active {
            server_id,
            name,
            setup,
            ..
        } = self.cancel_mcp_sign_in()?;
        if let Err(err) = result {
            if let Some(server) = self.mcp.server_mut(&server_id) {
                if !server.connected {
                    server.last_error = Some(format!("Sign-in failed: {err}"));
                }
            }
            self.show_failed_sign_in(server_id, &name, &err, setup);
            return None;
        }
        let config = self.mcp.server(&server_id)?.config.clone();
        self.mcp.put_server(config, true);
        let command = self.connect_with_reply(&server_id, setup);
        let status = match &command {
            Some(_) => format!("Signed in. Connecting to {name}…"),
            None => format!("Signed in to {name}"),
        };
        self.conversation().set_status(status);
        command
    }

    /// Shows the whole error, which can be long.
    fn show_failed_sign_in(
        &mut self,
        server_id: String,
        name: &str,
        err: &str,
        setup: Option<McpSetupReply>,
    ) {
        self.conversation().clear_status();
        let form = Form::new(format!("Sign-in to {name} failed"))
            .warning(err)
            .shortcut('r', "try again")
            .shortcut('e', "edit server")
            .submit_label(None)
            .cancel_label("close");
        self.forms.open(form, move |app, outcome, _| match outcome {
            FormOutcome::Shortcut('r') => Some(app.sign_in_with_reply(&server_id, setup).into()),
            other => {
                if let Some(reply) = setup {
                    reply.finish("sign_in_failed");
                }
                matches!(other, FormOutcome::Shortcut(_))
                    .then(|| super::mcp_forms::open_job(Some(server_id)).into())
            }
        });
    }

    /// Connects in the background, unless the server is off.
    pub(crate) fn connect_mcp_server(&mut self, server_id: &str) -> Option<AppCommand> {
        self.connect_with_reply(server_id, None)
    }

    pub(super) fn connect_with_reply(
        &mut self,
        server_id: &str,
        setup: Option<McpSetupReply>,
    ) -> Option<AppCommand> {
        let server = self.mcp.server(server_id)?;
        if self.session.mcp_disabled || !server.config.is_enabled() {
            if let Some(reply) = setup {
                reply.report(self, server_id);
            }
            return None;
        }
        let server_id = server.config.id.clone();
        self.ui.begin_activity(ActivityKind::McpRefresh);
        Some(AppCommand::RefreshMcp { server_id, setup })
    }

    /// Replaces the dialog of the sign-in.
    fn show_sign_in(
        &mut self,
        form: Form,
        on_close: impl FnOnce(&mut App, FormOutcome) -> Option<AppCommand> + Send + 'static,
    ) {
        let old = self.mcp_sign_ins.active.as_mut();
        if let Some(form) = old.and_then(|active| active.form.take()) {
            self.forms.withdraw(form);
        }
        let id = self.forms.open(form, move |app, outcome, _| match outcome {
            FormOutcome::Cancelled | FormOutcome::Declined => app.give_up_mcp_sign_in(),
            outcome => on_close(app, outcome),
        });
        if let Some(active) = &mut self.mcp_sign_ins.active {
            active.form = Some(id);
        }
    }

    fn give_up_mcp_sign_in(&mut self) -> Option<AppCommand> {
        let active = self.cancel_mcp_sign_in()?;
        if let Some(reply) = active.setup {
            reply.finish("sign_in_cancelled");
        }
        let status = format!("Sign-in to {} cancelled", active.name);
        self.conversation().set_status(status);
        let server = self.mcp.server(&active.server_id)?;
        // Its settings may have just been saved.
        let is_new = !server.connected && server.last_error.is_none();
        let is_new = is_new && !self.session.mcp_init.in_progress;
        is_new
            .then(|| self.connect_mcp_server(&active.server_id))
            .flatten()
    }

    fn sign_in_form(&self) -> Form {
        let name = self.mcp_sign_ins.active.as_ref();
        let name = name.map_or("", |active| active.name.as_str());
        Form::new(format!("Sign in to {name}"))
    }

    fn show_sign_in_progress(&mut self, text: &str) {
        let form = self.sign_in_form().text(text).submit_label(None);
        self.show_sign_in(form, |_, _| None);
    }

    fn show_sign_in_page(&mut self, url: Url, problem: Option<&str>) {
        self.show_sign_in_link(url, problem, false);
    }

    /// The link is only shown in full if the user wants that, as it can be very long.
    fn show_sign_in_link(&mut self, url: Url, problem: Option<&str>, is_full: bool) {
        let mut form = self.sign_in_form().submit_label(None);
        if let Some(problem) = problem {
            form = form.warning(problem);
        }
        for warning in page_warnings(&url) {
            form = form.warning(warning);
        }
        let label = if is_full {
            url.to_string()
        } else {
            short_link(&url)
        };
        let form = form
            .text("Sign in with your browser. This closes by itself when you're done.")
            .link(&label, url.as_str())
            .shortcut('o', "open again")
            .shortcut('c', "copy link")
            .shortcut('s', if is_full { "shorten link" } else { "show link" });
        self.show_sign_in(form, move |app, outcome| match outcome {
            FormOutcome::Shortcut('c') => {
                let link = url.to_string();
                app.show_sign_in_link(url, None, is_full);
                Some(super::actions::copy_text(
                    link,
                    "Copied link".into(),
                    "Can't copy the link".into(),
                ))
            }
            FormOutcome::Shortcut('s') => {
                app.show_sign_in_link(url, None, !is_full);
                None
            }
            _ => {
                app.show_sign_in_link(url.clone(), None, is_full);
                Some(app.open_sign_in_page(url).into())
            }
        });
    }

    fn open_sign_in_page(&self, url: Url) -> BlockingJob {
        let id = self.mcp_sign_ins.last_id;
        let page = url.clone();
        BlockingJob::new(
            "Opening browser",
            move || open_in_browser(&page).map_err(|err| err.to_string()),
            move |app, result, _| {
                let active = app.mcp_sign_ins.active.as_ref();
                let is_active = active.is_some_and(|active| active.id == id);
                if let (Err(err), true) = (result, is_active) {
                    let problem = format!("⚠ The browser didn't open: {err}.");
                    app.show_sign_in_page(url, Some(&problem));
                }
                None
            },
        )
    }

    fn ask_for_client(
        &mut self,
        request: SignInRequest,
        sign_in: Box<SignIn>,
        client_id: &str,
        problem: &str,
    ) {
        let form = self
            .sign_in_form()
            .submit_label(Some("continue"))
            .warning(problem)
            .text("Register Chabeau as an OAuth client on the website of the service. Then enter what you got.")
            .strong(&format!("Redirect URI: {}", sign_in.redirect_uri()))
            .field(Field::text("id", "Client ID", client_id).required(true).one_line())
            .field(
                Field::secret("secret", "Client secret", "", false)
                    .description("Only if you got one. It's kept with your keys."),
            )
            .field(
                Field::number("port", "Port", Some(sign_in.port().into()))
                    .range(true, Some(1.0), Some(f64::from(u16::MAX)))
                    .required(true)
                    .description("Change it if the redirect URI that you registered has another port."),
            );
        self.show_sign_in(form, move |app, outcome| {
            let FormOutcome::Submitted(values) = outcome else {
                return None;
            };
            let values = super::form_values::Values::from(values);
            let entered = values.number("port").and_then(|port| port.as_u64());
            let entered = entered.and_then(|port| port.try_into().ok());
            app.show_sign_in_progress("Opening your browser…");
            Some(AppCommand::SignInMcp {
                request: Box::new(request),
                client: Some(SignInClient {
                    port: entered.unwrap_or(sign_in.port()),
                    sign_in,
                    id: values.text("id").to_owned(),
                    secret: values.secret("secret").to_owned(),
                }),
            })
        });
    }
}

/// The site and the page, without parameters.
fn short_link(url: &Url) -> String {
    const MAX_PATH: usize = 40;
    let mut origin = url.clone();
    let _ = origin.set_username("");
    let _ = origin.set_password(None);
    origin.set_path("");
    origin.set_query(None);
    origin.set_fragment(None);
    let origin = origin.as_str().trim_end_matches('/');
    let path = match url.path() {
        "/" => "",
        path => path,
    };
    let short = truncate_chars(path, MAX_PATH);
    let has_more = short == path && (url.query().is_some() || url.fragment().is_some());
    format!("{origin}{short}{}", if has_more { "…" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppActionContext;
    use crate::utils::test_utils::create_test_app;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn app() -> App {
        let mut app = create_test_app();
        let toml = "id = \"a\"\ndisplay_name = \"Alpha\"\nbase_url = \"https://a.example/mcp\"";
        app.mcp.put_server(toml::from_str(toml).unwrap(), false);
        app
    }

    fn start(app: &mut App) -> SignInRequest {
        match app.begin_mcp_sign_in("a", None) {
            Some(AppCommand::SignInMcp { request, .. }) => *request,
            _ => panic!("expected a sign-in"),
        }
    }

    fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        app.handle_form_key(&key, AppActionContext::default())
    }

    /// Runs the job that a command consists of, and returns what it leads to.
    fn run(app: &mut App, command: Option<AppCommand>) -> Option<AppCommand> {
        match command {
            Some(AppCommand::Blocking(job)) => app.run_job_inline(job, AppActionContext::default()),
            command => command,
        }
    }

    fn waiting() -> SignInUpdate {
        SignInUpdate::Waiting(Url::parse("https://login.example/authorize?state=1").unwrap())
    }

    #[test]
    fn the_dialog_stays_until_the_sign_in_is_over() {
        let mut app = app();
        let request = start(&mut app);
        assert!(press(&mut app, KeyCode::Enter).is_none());
        app.update_mcp_sign_in(request.clone(), waiting());
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(matches!(
            press(&mut app, KeyCode::Char('c')),
            Some(AppCommand::Blocking(_))
        ));
        assert_eq!(app.forms.current().unwrap().title(), "Sign in to Alpha");

        let done = app.update_mcp_sign_in(request, SignInUpdate::Finished(Ok(())));
        assert!(matches!(done, Some(AppCommand::RefreshMcp { .. })));
        assert!(!app.forms.is_open());
    }

    #[test]
    fn cancelled_sign_ins_are_over_for_good() {
        let mut app = app();
        let request = start(&mut app);
        app.update_mcp_sign_in(request.clone(), waiting());
        press(&mut app, KeyCode::Esc);
        assert!(request.cancel.is_cancelled() && !app.forms.is_open());
        let late = app.update_mcp_sign_in(request, SignInUpdate::Finished(Ok(())));
        assert!(late.is_none());

        let request = start(&mut app);
        let failed = SignInUpdate::Finished(Err("access denied".into()));
        assert!(app.update_mcp_sign_in(request, failed).is_none());
        let server = app.mcp.server("a").unwrap();
        assert!(server
            .last_error
            .as_ref()
            .unwrap()
            .contains("access denied"));
        let title = app.forms.current().unwrap().title();
        assert_eq!(title, "Sign-in to Alpha failed");
        let again = press(&mut app, KeyCode::Char('r'));
        let again = run(&mut app, again);
        assert!(matches!(again, Some(AppCommand::SignInMcp { .. })));
        assert_eq!(app.forms.current().unwrap().title(), "Sign in to Alpha");
    }

    #[test]
    fn servers_that_were_just_saved_may_ask_for_a_sign_in() {
        use crate::app::actions::{apply_actions, AppActionEnvelope};
        use crate::core::mcp_auth::McpTokenStore;
        use crate::mcp::client::McpHttpAuth;
        let connect = |app: &mut App, needs_sign_in: bool| {
            let auth = McpHttpAuth::new("a", McpTokenStore::new_in_memory());
            auth.set_needs_sign_in(needs_sign_in);
            let mut server = app.mcp.server("a").unwrap().clone();
            server.last_error = Some("refused".into());
            server.auth = Some(auth);
            let action = crate::app::StreamingAction::McpRefreshCompleted {
                setup: None,
                server: Some(Box::new(server)),
            };
            let context = AppActionContext::default();
            let action = action.into();
            let command = apply_actions(app, [AppActionEnvelope { action, context }]).pop();
            run(app, command);
            app.forms.is_open()
        };

        let mut app = app();
        app.open_mcp_picker();
        assert!(!connect(&mut app, true), "nobody expects it");
        app.mcp_sign_ins.expect("a");
        assert!(!connect(&mut app, false), "another problem");
        assert!(!connect(&mut app, true), "only the first connection counts");
        app.mcp_sign_ins.expect("a");
        assert!(connect(&mut app, true));
        press(&mut app, KeyCode::Esc);

        app.mcp_sign_ins.expect("a");
        app.close_picker();
        assert!(!connect(&mut app, true), "the user went on");
    }

    #[test]
    fn some_servers_have_no_sign_in() {
        let mut app = app();
        app.session.startup_env_only = true;
        assert!(app.begin_mcp_sign_in("a", None).is_none());
        assert!(app.begin_mcp_sign_in("b", None).is_none());
        assert!(!app.forms.is_open());
    }
    #[test]
    fn links_are_shortened_but_always_show_the_site() {
        for (url, short) in [
            (
                "https://a.example/authorize?x=1",
                "https://a.example/authorize…",
            ),
            ("https://a.example:81/", "https://a.example:81"),
            ("https://bank.example@a.example/#x", "https://a.example…"),
        ] {
            assert_eq!(short_link(&Url::parse(url).unwrap()), short);
        }
        let long = format!("https://{}.example/{}", "a".repeat(60), "b".repeat(90));
        let short = short_link(&Url::parse(&long).unwrap());
        assert!(short.starts_with(&long[..80]) && short.chars().count() < 120);
    }
}
