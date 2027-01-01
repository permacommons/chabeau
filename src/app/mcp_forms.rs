//! The list of MCP servers, and the form for adding, changing and deleting them.
//!
//! Settings go to the config file and access tokens to the system keyring. Servers
//! connect again after a change that matters for the connection.

mod manage;
pub use manage::McpSetupReply;

use super::form_values::{choices, Values};
use super::key_storage::with_key_storage;
use super::picker::{is_special_entry, PickerMode};
use super::{ActivityKind, App, AppCommand, BlockingJob};
use crate::core::builtin_tools::BUILTIN_TOOLS_SERVER_ID;
use crate::core::config::data::{
    Config, McpServerConfig, McpToolPayloadRetention, DEFAULT_MCP_TOOL_PAYLOAD_WINDOW,
};
use crate::core::ids::id_for_name;
use crate::core::mcp_auth::McpTokenStore;
use crate::core::oauth::revoke_grant;
use crate::mcp::client::{McpServerState, McpTransportKind};
use crate::mcp::MCP_SESSION_MEMORY_SERVER_ID;
use crate::ui::form::{Choice, Field, FieldValue, Form, FormOutcome, TextFormat};
use crate::utils::text::count_noun;
use std::collections::HashMap;

/// How a server is reached.
const WEB: &str = "web";
const LOCAL: &str = "local";

/// What to do about the sign-in. Chabeau finds out if a server needs one, unless there is
/// already something stored for it.
const AUTOMATIC: &str = "auto";
const TOKEN: &str = "token";
const SIGNED_IN: &str = "signed-in";
const AGAIN: &str = "again";
const SIGN_OUT: &str = "sign-out";

/// What is stored for signing in to a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    None,
    Token,
    /// With tokens from a sign-in in the browser.
    Browser,
}

impl Access {
    /// What the form shows if nothing should change.
    fn choice(self) -> &'static str {
        match self {
            Self::None => AUTOMATIC,
            Self::Token => TOKEN,
            Self::Browser => SIGNED_IN,
        }
    }

    /// Reads the keyring.
    fn load(id: &str, store: &McpTokenStore) -> Self {
        if matches!(store.get_oauth_grant(id), Ok(Some(_))) {
            Self::Browser
        } else if matches!(store.get_token(id), Ok(Some(_))) {
            Self::Token
        } else {
            Self::None
        }
    }
}

/// What the form is about.
#[derive(Clone)]
struct Subject {
    /// The server so far, unless it's a new one.
    server: Option<McpServerConfig>,
    access: Access,
    /// The IDs that a new server can't have.
    taken: Vec<String>,
}

impl Subject {
    /// Reads the config file and the keyring.
    fn load(id: Option<String>) -> Result<Self, String> {
        let config = Config::load().map_err(|error| error.to_string())?;
        let Some(id) = id else {
            // `/yolo tools` is about the built-in ones.
            let reserved = [
                "tools",
                BUILTIN_TOOLS_SERVER_ID,
                MCP_SESSION_MEMORY_SERVER_ID,
            ];
            let mut taken: Vec<_> = reserved.map(str::to_owned).into();
            let servers = config.mcp_servers.iter();
            taken.extend(servers.map(|server| server.id.to_ascii_lowercase()));
            return Ok(Self {
                server: None,
                access: Access::None,
                taken,
            });
        };
        let server = config.get_mcp_server(&id).cloned();
        let server = server.ok_or_else(|| format!("'{id}' is not in the config file"))?;
        Ok(Self {
            access: Access::load(&server.id, &McpTokenStore::new()),
            server: Some(server),
            taken: Vec::new(),
        })
    }

    fn values(&self) -> Values {
        let mut values = Values::default();
        if let Some(server) = &self.server {
            values = values_of(server);
        }
        values.put_choice("access", self.access.choice());
        values
    }
}

impl App {
    /// Opens the list of servers.
    pub fn open_mcp_picker(&mut self) {
        let servers: Vec<_> = self.mcp.servers().map(|server| &server.config).collect();
        self.picker.open_mcp_picker(&servers);
    }

    /// Opens the form for a new server.
    pub(crate) fn create_mcp_server(&mut self) -> Option<AppCommand> {
        Some(open_job(None).into())
    }

    /// Opens the form for the server that is selected in the list.
    pub(crate) fn edit_selected_mcp_server(&mut self) -> Option<AppCommand> {
        if self.current_picker_mode() != Some(PickerMode::Mcp) {
            return None;
        }
        let id = self.picker_state()?.selected_id()?.to_owned();
        let id = (!is_special_entry(&id)).then_some(id);
        Some(open_job(id).into())
    }

    /// The state of a server in a word or two.
    pub(crate) fn mcp_server_status(&self, server: &McpServerState) -> &'static str {
        let is_busy = self.session.mcp_init.in_progress
            || self.ui.activity_indicator == Some(ActivityKind::McpRefresh);
        match server {
            _ if self.session.mcp_disabled || !server.config.is_enabled() => "off",
            server if server.last_error.is_some() => "error",
            server if server.connected => "connected",
            _ if is_busy => "connecting",
            _ => "not connected",
        }
    }

    /// What to know about a server in the list.
    pub(crate) fn mcp_server_details(&self, server: &McpServerState) -> String {
        if self.session.mcp_disabled {
            return "MCP is off for this session".to_owned();
        }
        if let Some(error) = &server.last_error {
            return error.clone();
        }
        let yolo = "runs tools without asking".to_owned();
        let parts = [
            tool_count(server).filter(|_| server.connected),
            server.config.is_yolo().then_some(yolo),
            Some(place_of(&server.config)),
        ];
        let parts: Vec<_> = parts.into_iter().flatten().collect();
        parts.join(" • ")
    }

    /// Says how connecting to a server went.
    pub(crate) fn report_mcp_connection(&mut self, id: &str) {
        let Some(server) = self.mcp.server(id) else {
            return;
        };
        let name = &server.config.display_name;
        // The list and the window for a server show the error itself.
        let is_visible = self.current_picker_mode() == Some(PickerMode::Mcp)
            || self.inspected_mcp_server().is_some();
        let status = match (&server.last_error, tool_count(server)) {
            (Some(_), _) if is_visible => {
                format!("Connection to {name} failed")
            }
            (Some(error), _) => format!("Connection to {name} failed: {error}"),
            (None, Some(tools)) => format!("Connected to {name}: {tools}"),
            (None, None) => format!("Connected to {name}"),
        };
        self.conversation().set_status(status);
    }
}

/// Such as `5 tools`, or `2 of 5 tools` if models can only use some.
fn tool_count(server: &McpServerState) -> Option<String> {
    let all = server.cached_tools.as_ref()?.tools.len();
    let allowed = server.allowed_tools_list().count();
    let text = count_noun(all, "tool");
    Some(match allowed == all {
        true => text,
        false => format!("{allowed} of {text}"),
    })
}

/// The address or the command of a server.
pub(super) fn place_of(server: &McpServerConfig) -> String {
    match &server.base_url {
        _ if is_local(server) => command_line(server),
        Some(address) => address.clone(),
        None => String::new(),
    }
}

fn is_local(server: &McpServerConfig) -> bool {
    matches!(
        McpTransportKind::from_config(server),
        Ok(McpTransportKind::Stdio)
    )
}

/// Opens the form for this server, or for a new one.
pub(super) fn open_job(id: Option<String>) -> BlockingJob {
    BlockingJob::new(
        "Loading MCP server",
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
    let title = match &subject.server {
        None => "New MCP server".to_owned(),
        Some(server) => format!("Edit {}", server.display_name),
    };
    let mut form = Form::new(title)
        .submit_label(Some("save"))
        .starts_changed(problem.is_some());
    if let Some(problem) = &problem {
        form = form.warning(problem);
    }
    if app.session.mcp_disabled {
        form = form.hint("MCP is off for this session, so the server won't be connected now.");
    }
    if subject.server.is_some() {
        form = form
            .decline_label("delete")
            .decline_question("Delete this server and its access token?");
    }
    let known_tools = subject.server.as_ref().map(|server| {
        let state = app.mcp.server(&server.id);
        let tools = state.and_then(|state| state.cached_tools.as_ref());
        let tools = tools.into_iter().flat_map(|list| &list.tools);
        tools.map(|tool| tool.name.clone()).collect::<Vec<_>>()
    });
    form = add_fields(form, &subject, &values, known_tools.unwrap_or_default());

    app.conversation().clear_status();
    app.forms.open(form, move |_, outcome, _| match outcome {
        FormOutcome::Submitted(values) => Some(save(subject, values.into()).into()),
        FormOutcome::Declined => Some(delete(subject.server?, None).into()),
        FormOutcome::Cancelled | FormOutcome::Shortcut(_) => None,
    });
}

fn add_fields(form: Form, subject: &Subject, values: &Values, known_tools: Vec<String>) -> Form {
    let is_new = subject.server.is_none();
    let web = |field: Field| field.only_with("connection", &[WEB]);
    let local = |field: Field| field.only_with("connection", &[LOCAL]);

    let access: &[_] = match subject.access {
        Access::Browser => &[
            (SIGNED_IN, "Signed in"),
            (AGAIN, "Sign in again"),
            (SIGN_OUT, "Sign out"),
            (TOKEN, "Access token"),
        ],
        Access::None | Access::Token => &[(AUTOMATIC, "Automatic"), (TOKEN, "Access token")],
    };
    let access_help = match subject.access {
        Access::Browser => "You signed in with your browser. Sign in again to use another account.",
        Access::None | Access::Token => {
            "Automatic opens your browser after you save this, if the server wants you to sign in."
        }
    };
    let connection = values.choice("connection").unwrap_or(WEB);
    let mut form = form
        .field(
            Field::text("name", "Name", values.text("name"))
                .required(true)
                .one_line()
                .description("Shown in the list and when Chabeau asks to run a tool."),
        )
        .field(
            Field::choice(
                "connection",
                "Connection",
                choices(&[(WEB, "Web address"), (LOCAL, "Program on this computer")]),
                Some(connection),
            )
            .required(true)
            .description("Chabeau starts and stops programs on its own."),
        )
        .field(web(Field::text(
            "address",
            "Address",
            values.text("address"),
        )
        .required(true)
        .format(Some(TextFormat::WebAddress))
        .description(
            "Often ends with “/mcp”, as in https://example.com/mcp.",
        )))
        .field(web(Field::choice(
            "access",
            "Sign-in",
            choices(access),
            Some(values.choice("access").unwrap_or(subject.access.choice())),
        )
        .required(true)
        .description(access_help)))
        .field(
            Field::secret(
                "token",
                "Access token",
                values.secret("token"),
                subject.access == Access::Token,
            )
            .required(true)
            .only_with("access", &[TOKEN])
            .description(
                "Kept in your keychain, or in a key file if there is none. Not in the config file.",
            ),
        );
    form = form
        .field(local(
            Field::text("command", "Command", values.text("command"))
                .required(true)
                .one_line()
                .verify(|text| split_command(text).map(|_| ()))
                .description(
                    "The program with its arguments, such as npx -y some-server. Put quotes around anything with spaces.",
                ),
        ))
        .field(local(
            Field::text("env", "Environment", values.text("env"))
                .verify(|text| parse_pairs(text, '=', "KEY=value").map(|_| ()))
                .description(
                    "Variables for the program, one per line, such as API_KEY=abc. They are stored in the config file.",
                ),
        ));
    if let Some(name) = subject.server.as_ref().and_then(|s| s.secret_name.as_ref()) {
        form = form.field(Field::secret("private", format!("Private value for {name}"), values.secret("private"), true)
            .description("Leave empty to keep. Re-enter after changing the address, program, arguments, headers or environment."));
    }
    if !is_new {
        form = form.field(
            Field::toggle(
                "enabled",
                "Turned on",
                values.toggle("enabled").unwrap_or(true),
            )
            .description("Whether to connect to the server. It keeps its settings when it's off."),
        );
    }

    let more = [
        "id", "yolo", "tools", "timeout", "results", "headers", "protocol",
    ];
    let is_set = values.toggle("instructions") == Some(false)
        || more
            .iter()
            .any(|id| values.contains(id) && values.toggle(id) != Some(false));
    form = form.section("More settings", is_set);
    if is_new {
        form = form.field(
            Field::text("id", "ID", values.text("id"))
                .format(Some(TextFormat::PlainId))
                .unique(subject.taken.clone())
                .description("For commands such as /mcp. If empty, it's made from the name. It can't be changed later."),
        );
    }
    form = form
        .field(
            Field::toggle(
                "yolo",
                "Never ask",
                values.toggle("yolo").unwrap_or(false),
            )
            .description("Lets models run all tools of this server without asking you. Only for servers that can't do any harm."),
        )
        .field(
            Field::choice(
                "tools",
                "Tools",
                choices(&[("some", "Only some")]),
                values.choice("tools"),
            )
            .empty_label("all")
            .description("Which tools models can use. Fewer tools leave more of the context for the chat."),
        );
    let allowed = allowed_tools(values);
    let allowed_help = "The tools that models can use.";
    let allowed = if known_tools.is_empty() {
        Field::text("allowed", "Allowed tools", &allowed.join("\n")).description(&format!(
            "{allowed_help} One per line. Once the server is connected, you can choose them from a list."
        ))
    } else {
        let mut tools = known_tools;
        let missing: Vec<_> = allowed
            .iter()
            .filter(|tool| !tools.contains(tool))
            .collect();
        let missing: Vec<_> = missing.into_iter().cloned().collect();
        tools.extend(missing);
        let tools = tools.iter().map(|tool| Choice::new(tool, tool)).collect();
        Field::choices("allowed", "Allowed tools", tools, &allowed).description(allowed_help)
    };
    form.field(allowed.only_with("tools", &["some"]))
        .field(
            Field::toggle(
                "instructions",
                "Instructions",
                values.toggle("instructions").unwrap_or(true),
            )
            .description("Whether models get the instructions that the server sends, if any."),
        )
        .field(
            Field::number("timeout", "Time limit", values.number("timeout"))
                .range(true, Some(0.0), None)
                .description("Seconds without any progress after which a tool call ends. Without it, calls can take as long as they need."),
        )
        .field(
            Field::choice(
                "results",
                "Send results",
                choices(&[("window", "The latest ones"), ("all", "Always")]),
                values.choice("results"),
            )
            .empty_label("once")
            .description("How long models get the full results of tools. Once means until your next message. After that, they can look them up again."),
        )
        .field(
            Field::number("window", "How many", values.number("window"))
                .range(true, Some(1.0), None)
                .only_with("results", &["window"])
                .description(&format!(
                    "How many of the latest results to send. If empty, it's {DEFAULT_MCP_TOOL_PAYLOAD_WINDOW}."
                )),
        )
        .field(web(Field::text("headers", "Headers", values.text("headers"))
            .verify(|text| parse_headers(text).map(|_| ()))
            .description(
                "Sent with every request, one per line, such as X-Team: docs. They are stored in the config file.",
            )))
        .field(
            Field::text("protocol", "MCP version", values.text("protocol"))
                .format(Some(TextFormat::Date))
                .description("Only needed if the server has trouble finding a version that both support."),
        )
}

fn values_of(server: &McpServerConfig) -> Values {
    let mut values = Values::default();
    let mut put_text = |id: &str, text: String| {
        if !text.is_empty() {
            values.put_text(id, text);
        }
    };
    put_text("name", server.display_name.clone());
    put_text("address", server.base_url.clone().unwrap_or_default());
    put_text("command", command_line(server));
    put_text("env", pair_lines(server.env.as_ref(), "="));
    put_text("headers", pair_lines(server.headers.as_ref(), ": "));
    put_text(
        "protocol",
        server.protocol_version.clone().unwrap_or_default(),
    );
    values.put_choice("connection", if is_local(server) { LOCAL } else { WEB });
    values.put("enabled", FieldValue::Bool(server.is_enabled()));
    values.put("yolo", FieldValue::Bool(server.is_yolo()));
    values.put(
        "instructions",
        FieldValue::Bool(server.sends_instructions()),
    );
    if let Some(tools) = &server.allowed_tools {
        values.put_choice("tools", "some");
        values.put("allowed", FieldValue::Choices(tools.clone()));
    }
    match server.tool_payloads {
        Some(McpToolPayloadRetention::Window) => values.put_choice("results", "window"),
        Some(McpToolPayloadRetention::All) => values.put_choice("results", "all"),
        Some(McpToolPayloadRetention::Turn) | None => {}
    }
    if let Some(timeout) = server.tool_timeout {
        values.put("timeout", FieldValue::Number(timeout.into()));
    }
    if let Some(window) = server.tool_payload_window {
        values.put("window", FieldValue::Number(window.into()));
    }
    values
}

/// They are entered as text if the tools of the server aren't known.
fn allowed_tools(values: &Values) -> Vec<String> {
    let typed = values.text("allowed").split([',', '\n']).map(str::trim);
    let typed = typed.filter(|tool| !tool.is_empty()).map(str::to_owned);
    let chosen = values.choices("allowed").iter().cloned();
    chosen.chain(typed).collect()
}

/// Settings that mean the same as before stay as they were written.
fn server_from(
    id: String,
    values: &Values,
    old: Option<&McpServerConfig>,
) -> Result<McpServerConfig, String> {
    let is_web = values.choice("connection") != Some(LOCAL);
    let text = |id| Some(values.text(id).to_owned()).filter(|text| !text.trim().is_empty());
    let old_values = old.map(values_of).unwrap_or_default();
    let is_same = |id: &str| values.text(id) == old_values.text(id);
    let toggle = |id, old: Option<bool>, default: bool| {
        let value = values.toggle(id).unwrap_or(default);
        if value == old.unwrap_or(default) {
            old
        } else {
            Some(value)
        }
    };
    let pairs = |id: &str,
                 old: Option<&HashMap<String, String>>,
                 parse: fn(&str) -> Result<HashMap<String, String>, String>| {
        if is_same(id) {
            return Ok(old.cloned());
        }
        parse(values.text(id)).map(|pairs| Some(pairs).filter(|pairs| !pairs.is_empty()))
    };

    let (mut command, mut args, mut env) = (None, None, None);
    let (mut base_url, mut headers) = (None, None);
    if is_web {
        base_url = text("address");
        headers = pairs(
            "headers",
            old.and_then(|old| old.headers.as_ref()),
            parse_headers,
        )?;
    } else {
        let mut words = split_command(values.text("command"))?.into_iter();
        command = words.next();
        args = Some(words.collect::<Vec<_>>()).filter(|args| !args.is_empty());
        env = pairs("env", old.and_then(|old| old.env.as_ref()), |text| {
            parse_pairs(text, '=', "KEY=value")
        })?;
    }
    let transport = match old {
        Some(old) if is_local(old) != is_web => old.transport.clone(),
        _ if is_web => Some("streamable-http".to_owned()),
        _ => Some("stdio".to_owned()),
    };
    let allowed_tools = values.choice("tools").map(|_| allowed_tools(values));
    let count = |id| values.number(id).and_then(|number| number.as_u64());
    let tool_payloads = match values.choice("results") {
        Some("window") => Some(McpToolPayloadRetention::Window),
        Some(_) => Some(McpToolPayloadRetention::All),
        None => old
            .and_then(|old| old.tool_payloads)
            .filter(|kept| *kept == McpToolPayloadRetention::Turn),
    };
    Ok(McpServerConfig {
        id,
        display_name: values.text("name").to_owned(),
        base_url,
        command,
        args,
        env,
        secret_name: old.and_then(|s| s.secret_name.clone()),
        headers,
        transport,
        allowed_tools,
        protocol_version: text("protocol"),
        enabled: toggle("enabled", old.map_or(Some(true), |old| old.enabled), true),
        tool_payloads,
        tool_payload_window: count("window").and_then(|count| count.try_into().ok()),
        tool_timeout: count("timeout").filter(|seconds| *seconds > 0),
        instructions: toggle("instructions", old.and_then(|old| old.instructions), true),
        yolo: toggle("yolo", old.and_then(|old| old.yolo), false),
    })
}

/// Splits a command into words. Quotes keep spaces together. Everything else stands for
/// itself, including backslashes, as they are in paths on Windows.
fn split_command(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    if let Some(quote) = quote {
        return Err(format!("The closing {quote} is missing"));
    }
    words.extend(word);
    match words.first() {
        Some(program) if !program.is_empty() => Ok(words),
        _ => Err("Enter the name of a program".to_owned()),
    }
}

fn command_line(server: &McpServerConfig) -> String {
    let words = server.command.iter().chain(server.args.iter().flatten());
    let words: Vec<_> = words.map(|word| quoted(word)).collect();
    words.join(" ")
}

fn quoted(word: &str) -> String {
    let is_special = |c: char| c.is_whitespace() || c == '"' || c == '\'';
    if !word.is_empty() && !word.contains(is_special) {
        return word.to_owned();
    }
    // Only double quotes themselves need the other kind.
    let parts = word.split('"').map(|part| format!("\"{part}\""));
    parts.collect::<Vec<_>>().join("'\"'")
}

fn parse_pairs(
    text: &str,
    separator: char,
    example: &str,
) -> Result<HashMap<String, String>, String> {
    let mut pairs = HashMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let pair = line.split_once(separator);
        let pair = pair.map(|(name, value)| (name.trim(), value.trim()));
        match pair.filter(|(name, _)| !name.is_empty() && !name.contains(char::is_whitespace)) {
            Some((name, value)) => pairs.insert(name.to_owned(), value.to_owned()),
            None => return Err(format!("Enter {example}, not '{}'", line.trim())),
        };
    }
    Ok(pairs)
}

fn parse_headers(text: &str) -> Result<HashMap<String, String>, String> {
    let headers = parse_pairs(text, ':', "Name: value")?;
    for (name, value) in &headers {
        let is_valid = reqwest::header::HeaderName::try_from(name).is_ok()
            && reqwest::header::HeaderValue::try_from(value).is_ok();
        if !is_valid {
            return Err(format!("'{name}' is not a valid header"));
        }
    }
    Ok(headers)
}

fn pair_lines(pairs: Option<&HashMap<String, String>>, separator: &str) -> String {
    let pairs = pairs.into_iter().flatten();
    let mut lines: Vec<_> = pairs
        .map(|(name, value)| format!("{name}{separator}{value}"))
        .collect();
    lines.sort();
    lines.join("\n")
}

/// Whether to sign in with the browser after saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserSignIn {
    Never,
    IfNeeded,
    Now,
}

/// What happened to the access token.
struct Saved {
    server: McpServerConfig,
    has_new_access: bool,
    sign_in: BrowserSignIn,
    /// Why the access couldn't be changed. The settings are saved then.
    problem: Option<String>,
}

fn write(subject: &Subject, values: &Values, store: &McpTokenStore) -> Result<Saved, String> {
    let old = subject.server.as_ref();
    let id = match old {
        Some(old) => old.id.clone(),
        None => match values.text("id") {
            "" => id_for_name(values.text("name"), "server", &subject.taken),
            id => id.to_owned(),
        },
    };
    let server = server_from(id, values, old)?;
    persist(subject, values, store, server)
}

fn persist(
    subject: &Subject,
    values: &Values,
    store: &McpTokenStore,
    server: McpServerConfig,
) -> Result<Saved, String> {
    crate::mcp::client::validate_private_header_endpoint(&server)?;
    let old = subject.server.as_ref();
    let saved = server.clone();
    let expected = old.cloned();
    super::blocking::save_config(move |config| {
        let mut servers = config.mcp_servers.iter_mut();
        match servers.find(|other| other.id.eq_ignore_ascii_case(&saved.id)) {
            Some(existing) if Some(&*existing) != expected.as_ref() => {
                return Err("Server changed. Reopen the form.".into())
            }
            None if expected.is_some() => return Err("Server no longer exists.".into()),
            Some(existing) => *existing = saved,
            None => config.mcp_servers.push(saved),
        }
        Ok(())
    })?;

    let is_elsewhere = old.is_some_and(|old| host_of(old) != host_of(&server));
    let choice = match values.choice("access") {
        _ if is_local(&server) => SIGN_OUT,
        choice => choice.unwrap_or(AUTOMATIC),
    };
    let sign_in = match choice {
        TOKEN | SIGN_OUT => BrowserSignIn::Never,
        AGAIN => BrowserSignIn::Now,
        _ => BrowserSignIn::IfNeeded,
    };
    let is_outdated = match subject.access {
        Access::None => false,
        // These tokens are only meant for the server that they were made for.
        Access::Browser => is_elsewhere || sign_in == BrowserSignIn::Never,
        Access::Token => choice != TOKEN,
    };
    let token = Some(values.secret("token")).filter(|text| !text.is_empty());
    let token = token.filter(|_| choice == TOKEN);
    let change = || {
        if !values.secret("private").is_empty() {
            store.set_private(&server, values.secret("private"))?;
        }
        if is_outdated {
            remove_access(store, &server.id, false)?;
        }
        if let Some(token) = token {
            store.set_token(&server.id, token)?;
        }
        Ok(())
    };
    let changed: Result<(), Box<dyn std::error::Error>> = change();
    Ok(Saved {
        problem: changed.err().map(|error| error.to_string()),
        has_new_access: is_outdated || token.is_some() || !values.secret("private").is_empty(),
        sign_in,
        server,
    })
}

fn host_of(server: &McpServerConfig) -> Option<reqwest::Url> {
    let address = server.base_url.as_deref()?;
    reqwest::Url::parse(address).ok()?.join("/").ok()
}

/// Forgets how to sign in to a server.
fn remove_access(store: &McpTokenStore, id: &str, include_private: bool) -> Result<(), String> {
    let grant = store.get_oauth_grant(id).ok().flatten();
    let removals = store.remove_credentials(id, include_private);
    // The user doesn't have to wait for this. Without it, the tokens expire on their own.
    if let (Some(grant), Ok(runtime)) = (grant, tokio::runtime::Handle::try_current()) {
        runtime.spawn(async move { revoke_grant(&grant).await });
    }
    let errors: Vec<_> = removals
        .into_iter()
        .filter_map(|removal| {
            removal
                .result
                .err()
                .map(|error| format!("{} ({error})", removal.name))
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("Couldn't remove {}", errors.join(", ")))
    }
}

fn save(subject: Subject, values: Values) -> BlockingJob {
    let job_input = (subject.clone(), values.clone());
    let form = job_input.clone();
    let has_token = values.choice("access") == Some(TOKEN) && !values.secret("token").is_empty();
    let save = BlockingJob::new(
        "Saving MCP server",
        move || write(&job_input.0, &job_input.1, &McpTokenStore::new()),
        move |app, saved, _| match saved {
            Ok(saved) => apply(app, saved, None),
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
    if !has_token && form.1.secret("private").is_empty() {
        return save;
    }
    with_key_storage(
        |_| Some(save.into()),
        |app, problem| open_form(app, form.0, form.1, Some(problem)),
    )
}

/// Uses the new settings from now on, and connects if necessary.
fn apply(app: &mut App, saved: Saved, setup: Option<McpSetupReply>) -> Option<AppCommand> {
    let Saved {
        server,
        has_new_access,
        sign_in,
        problem,
    } = saved;
    let (id, name) = (server.id.clone(), server.display_name.clone());
    let mut servers = app.config.mcp_servers.iter_mut();
    match servers.find(|other| other.id.eq_ignore_ascii_case(&id)) {
        Some(existing) => *existing = server.clone(),
        None => app.config.mcp_servers.push(server.clone()),
    }
    let is_connected = app.mcp.put_server(server, has_new_access);

    if !is_connected {
        app.mcp_permissions.clear_server(&id);
    }
    if setup.is_none() {
        app.open_mcp_picker();
        app.picker.select(&id);
    }
    if let Some(problem) = problem {
        if let Some(reply) = setup {
            reply.finish("saved_credentials_failed");
        }
        let status = format!("Saved {name}, but not its credentials: {problem}");
        app.conversation().set_status(status);
        return None;
    }
    app.conversation()
        .set_status(format!("Saved MCP server: {name}"));
    if sign_in == BrowserSignIn::Now {
        return Some(app.sign_in_with_reply(&id, setup).into());
    }
    if is_connected {
        if let Some(reply) = setup {
            reply.report(app, &id);
        }
        return None;
    }
    let command = app.connect_with_reply(&id, setup)?;
    if sign_in == BrowserSignIn::IfNeeded {
        app.mcp_sign_ins.expect(&id);
    }
    app.conversation()
        .set_status(format!("Saved. Connecting to {name}…"));
    Some(command)
}

fn delete(server: McpServerConfig, reply: Option<McpSetupReply>) -> BlockingJob {
    let (id, name) = (server.id.clone(), server.display_name.clone());
    BlockingJob::new(
        "Deleting MCP server",
        move || {
            super::blocking::save_config(|config| {
                if config.get_mcp_server(&server.id) != Some(&server) {
                    return Err("Server changed. Review it again.".into());
                }
                let servers = &mut config.mcp_servers;
                servers.retain(|other| !other.id.eq_ignore_ascii_case(&server.id));
                Ok(())
            })?;
            let store = McpTokenStore::new();
            Ok(remove_access(&store, &server.id, server.secret_name.is_some()).err())
        },
        move |app, deleted: Result<_, String>, _| {
            let show_picker = reply.is_none();
            if let Some(reply) = reply {
                reply.finish(match &deleted {
                    Ok(None) => "removed",
                    Ok(Some(_)) => "removed_credentials_remain",
                    Err(_) => "failed",
                });
            }
            let status = match deleted {
                Ok(problem) => {
                    let servers = &mut app.config.mcp_servers;
                    servers.retain(|other| !other.id.eq_ignore_ascii_case(&id));
                    app.mcp.remove_server(&id);
                    app.mcp_permissions.clear_server(&id);
                    match problem {
                        None => format!("Deleted MCP server: {name}"),
                        Some(error) => {
                            format!("Deleted {name}. {error}")
                        }
                    }
                }
                Err(error) => format!("Couldn't delete the server: {error}"),
            };
            if show_picker {
                app.open_mcp_picker();
            }
            app.conversation().set_status(status);
            None
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(toml: &str) -> McpServerConfig {
        toml::from_str(&format!("id = \"a\"\ndisplay_name = \"A\"\n{toml}")).unwrap()
    }

    #[test]
    fn commands_survive_being_split_and_joined() {
        for (text, words) in [
            ("npx -y some-server", vec!["npx", "-y", "some-server"]),
            (
                r#""C:\Program Files\x.exe" C:\a"#,
                vec![r"C:\Program Files\x.exe", r"C:\a"],
            ),
            (r#"a --x='b "c"' ''"#, vec!["a", "--x=b \"c\"", ""]),
        ] {
            let split = split_command(text).unwrap();
            assert_eq!(split, words);
            let joined: Vec<_> = split.iter().map(|word| quoted(word)).collect();
            assert_eq!(split_command(&joined.join(" ")).unwrap(), words);
        }
        assert!(split_command("a 'b").unwrap_err().contains("closing '"));
        assert!(split_command("''").is_err());
    }

    #[test]
    fn pairs_need_a_name() {
        let env = parse_pairs("A=b=c\n\n B = d ", '=', "KEY=value").unwrap();
        assert_eq!((env["A"].as_str(), env["B"].as_str()), ("b=c", "d"));
        assert!(parse_pairs("=x", '=', "KEY=value").is_err());
        assert!(parse_headers("X-Team: docs").is_ok());
        for wrong in ["X-Team docs", "X Team: docs", "X(: docs"] {
            assert!(parse_headers(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn unchanged_settings_stay_as_they_were_written() {
        for toml in [
            "base_url = \"https://a.example/mcp\"",
            "transport = \"http\"\nbase_url = \"https://a.example/mcp\"\nenabled = true\nyolo = false\ninstructions = true\ntool_payloads = \"turn\"\nallowed_tools = []\n[headers]\nX = \"1\"",
            "transport = \"stdio\"\ncommand = \"a b\"\nargs = [\"c\", \"\"]\nenabled = false\nallowed_tools = [\"t\"]\ntool_timeout = 5\ntool_payloads = \"window\"\ntool_payload_window = 3\n[env]\nPEM = \"x\\ny\"",
        ] {
            let old = server(toml);
            let values = values_of(&old);
            let new = server_from("a".into(), &values, Some(&old)).unwrap();
            let text = |server| toml::Value::try_from(server).unwrap();
            assert_eq!(text(&new), text(&old));
        }
    }

    #[test]
    fn picker_rejects_rebinding_a_private_header_to_remote_http_before_saving() {
        let _config = crate::utils::test_utils::TestConfigEnv::new();
        let store = McpTokenStore::new_in_memory();
        let original = server(
            r#"base_url = "https://example.org/mcp"
secret_name = "X-Api-Key""#,
        );
        Config::mutate(|config| {
            config.mcp_servers.push(original.clone());
            Ok(())
        })
        .unwrap();
        store.set_private(&original, "original").unwrap();
        let subject = Subject {
            server: Some(original.clone()),
            access: Access::None,
            taken: vec![],
        };
        let mut values = subject.values();
        values.put_text("address", "http://example.org/mcp");
        values.put(
            "private",
            FieldValue::Secret(crate::ui::form::Secret("replacement".into())),
        );
        assert!(matches!(write(&subject,&values,&store), Err(error) if error.contains("HTTPS")));
        assert_eq!(Config::load().unwrap().get_mcp_server("a"), Some(&original));
        assert_eq!(store.private(&original).unwrap(), "original");

        values.put_text("address", "http://127.0.0.2:3000/mcp");
        let saved = write(&subject, &values, &store).unwrap();
        assert_eq!(store.private(&saved.server).unwrap(), "replacement");
    }

    #[test]
    fn tokens_stay_with_the_server_they_are_for() {
        let _config = crate::utils::test_utils::TestConfigEnv::new();
        let store = McpTokenStore::new_in_memory();
        let write = |old: Option<McpServerConfig>, address: &str, access: &str, token: &str| {
            let mut subject = Subject {
                access: Access::None,
                taken: Vec::new(),
                server: old,
            };
            if let Some(server) = &subject.server {
                subject.access = Access::load(&server.id, &store);
            }
            let mut values = subject.values();
            values.put_text("name", "A");
            values.put_text("address", address);
            values.put_choice("access", access);
            if !token.is_empty() {
                let secret = crate::ui::form::Secret(token.to_owned());
                values.put("token", FieldValue::Secret(secret));
            }
            super::write(&subject, &values, &store).unwrap()
        };
        let stored = || Access::load("a", &store);
        let (one, two) = ("https://a.example/1", "https://a.example/2");
        let elsewhere = "https://b.example/1";

        let saved = write(None, one, TOKEN, "secret");
        assert!(saved.has_new_access && saved.problem.is_none());
        assert_eq!(saved.sign_in, BrowserSignIn::Never);
        assert_eq!(store.get_token("a").unwrap().as_deref(), Some("secret"));
        // An empty field keeps the token.
        let saved = write(Some(saved.server), two, TOKEN, "");
        assert!(!saved.has_new_access);
        assert_eq!(stored(), Access::Token);
        let saved = write(Some(saved.server), two, AUTOMATIC, "");
        assert!(saved.has_new_access);
        assert_eq!(saved.sign_in, BrowserSignIn::IfNeeded);
        assert_eq!(stored(), Access::None);

        let sign_in = || {
            let grant = serde_json::from_str("{\"access_token\": \"b\"}").unwrap();
            store.set_oauth_grant("a", &grant).unwrap();
        };
        sign_in();
        let saved = write(Some(saved.server), one, SIGNED_IN, "");
        assert!(!saved.has_new_access);
        let saved = write(Some(saved.server), one, AGAIN, "");
        assert_eq!(saved.sign_in, BrowserSignIn::Now);
        assert_eq!(stored(), Access::Browser, "until the new one has worked");
        let saved = write(Some(saved.server), elsewhere, SIGNED_IN, "");
        assert_eq!(saved.sign_in, BrowserSignIn::IfNeeded);
        assert_eq!(stored(), Access::None);
        sign_in();
        let saved = write(Some(saved.server), elsewhere, SIGN_OUT, "");
        assert_eq!(saved.sign_in, BrowserSignIn::Never);
        assert_eq!(stored(), Access::None);
        assert_eq!(Config::load().unwrap().mcp_servers.len(), 1);
    }

    #[test]
    fn another_connection_drops_the_settings_of_the_old_one() {
        let old = server("base_url = \"https://a.example\"\n[headers]\nX = \"1\"");
        let mut values = values_of(&old);
        values.put_choice("connection", LOCAL);
        values.put_text("command", "run it");
        let new = server_from("a".into(), &values, Some(&old)).unwrap();
        assert!(is_local(&new) && new.base_url.is_none() && new.headers.is_none());
        assert_eq!(new.args, Some(vec!["it".to_owned()]));
    }
}
