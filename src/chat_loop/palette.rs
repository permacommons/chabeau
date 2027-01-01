//! The command palette, opened with Ctrl+P: what it lists, why an entry can't be used
//! right now, and how to run one. Entries stand for a slash command, a command of
//! Ctrl+X or a shortcut, so that nothing is implemented twice.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::compose::{is_chat_on_top, ComposeCommand, COMPOSE_GROUPS};
use super::keybindings::{
    KeyContext, KeyExecutionContext, KeyHandlingContext, KeyResult, ModeAwareRegistry,
};
use super::AppHandle;
use crate::app::picker::CommandDetails;
use crate::app::ui_state::EditSelectTarget;
use crate::app::{
    App, AppActionContext, AppActionDispatcher, CommandAction, PickerAction, PickerMode,
    StreamingAction,
};
use crate::core::tool_history;
use crate::ui::picker::PickerItem;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Run {
    Slash(String),
    /// Puts the start of a slash command into the input, to be completed there.
    Fill(&'static str),
    Key(KeyCode, KeyModifiers),
    Compose(ComposeCommand),
    /// Creates something for this list.
    Create(PickerMode),
    Stop,
    SaveAndQuit,
}

struct Entry {
    section: &'static str,
    label: String,
    /// The shortcut or slash command that does the same.
    hint: String,
    keywords: &'static str,
    unavailable: Option<&'static str>,
    run: Run,
}

impl Entry {
    fn id(&self) -> String {
        format!("{}\n{}", self.label, self.hint)
    }
}

/// Collects entries section by section.
struct Entries<'a> {
    app: &'a App,
    section: &'static str,
    list: Vec<Entry>,
}

impl Entries<'_> {
    fn add(&mut self, label: impl Into<String>, hint: impl Into<String>, run: Run) -> &mut Entry {
        // These work on the text in the input. Others would get in the way of an
        // unfinished edit or file name.
        let is_input_busy =
            self.app.ui.in_place_edit_index().is_some() || self.app.ui.file_prompt().is_some();
        let unavailable = match run {
            Run::Compose(command) => command.unavailable(self.app),
            _ => is_input_busy.then_some("Finish or cancel this first"),
        };
        self.list.push(Entry {
            section: self.section,
            label: label.into(),
            hint: hint.into(),
            keywords: "",
            unavailable,
            run,
        });
        self.list.last_mut().expect("just added")
    }

    fn slash(&mut self, label: impl Into<String>, command: impl Into<String>) -> &mut Entry {
        let command = command.into();
        self.add(label, command.clone(), Run::Slash(command))
    }

    fn fill(&mut self, label: &str, command: &'static str) -> &mut Entry {
        self.add(label, command.trim_end(), Run::Fill(command))
    }

    fn ctrl(&mut self, label: &str, letter: char) -> &mut Entry {
        let run = Run::Key(KeyCode::Char(letter), KeyModifiers::CONTROL);
        self.add(label, format!("Ctrl+{}", letter.to_ascii_uppercase()), run)
    }

    fn compose(&mut self, label: &str, command: ComposeCommand) -> &mut Entry {
        let letter = COMPOSE_GROUPS
            .iter()
            .flat_map(|group| group.commands)
            .find(|(.., other)| *other == command)
            .map_or(' ', |(letter, ..)| *letter);
        let hint = match command {
            ComposeCommand::Paste => "Ctrl+V".to_string(),
            ComposeCommand::SelectMessage(EditSelectTarget::Any) => "Alt+↑".to_string(),
            _ => format!("Ctrl+X {letter}"),
        };
        self.add(label, hint, Run::Compose(command))
    }

    /// Adds an entry for on and one for off. The one that applies already is
    /// unavailable, which also shows the current setting.
    fn on_off(&mut self, labels: [String; 2], command: &str, is_on: bool, keywords: &'static str) {
        let [on, off] = labels;
        self.slash(on, format!("{command} on"))
            .needs(!is_on, "Already on")
            .keywords(keywords);
        self.slash(off, format!("{command} off"))
            .needs(is_on, "Already off")
            .keywords(keywords);
    }
}

impl Entry {
    /// Makes the entry unavailable for this reason unless the condition holds.
    fn needs(&mut self, condition: bool, reason: &'static str) -> &mut Self {
        if !condition {
            self.unavailable.get_or_insert(reason);
        }
        self
    }

    fn keywords(&mut self, keywords: &'static str) -> &mut Self {
        self.keywords = keywords;
        self
    }
}

fn turn_on_off(what: &str) -> [String; 2] {
    [format!("Turn {what} on"), format!("Turn {what} off")]
}

/// Everything in the palette, in the order that it shows before a search.
fn entries(app: &App) -> Vec<Entry> {
    let mut all = Entries {
        app,
        section: "",
        list: Vec::new(),
    };
    add_conversation(&mut all);
    add_copy_and_select(&mut all);
    add_model_and_character(&mut all);
    add_tools(&mut all);
    add_view(&mut all);
    add_files(&mut all);
    add_mcp_servers(&mut all);
    all.list
}

fn add_conversation(all: &mut Entries) {
    let app = all.app;
    let is_image_mode = app.session.is_image_mode();
    let has_reply = app
        .ui
        .messages
        .iter()
        .any(|message| message.is_assistant() && !message.is_empty_for_history());

    all.section = "Conversation";
    all.slash("Load session", "/load")
        .keywords("sessions open resume history delete");
    all.slash("Save session", "/save").keywords("store keep");
    all.slash("Show token usage and cost", "/usage")
        .keywords("price spending statistics");
    all.slash("Compact earlier turns", "/compact")
        .needs(!is_image_mode, "Select a chat model")
        .keywords("summarize context");
    if crate::core::compaction::active(&app.ui.messages).is_some() {
        all.slash("Show context summary", "/compact show");
        all.slash("Edit context summary", "/compact edit");
        all.slash("Undo last compaction", "/compact undo");
    }
    all.ctrl("Retry last reply", 'r')
        .needs(has_reply || is_image_mode, "No reply to retry")
        .keywords("regenerate again redo");
    all.fill("Refine last reply…", "/refine ")
        .needs(has_reply, "No reply to refine")
        .keywords("change improve");
    all.ctrl("Refine again with same prompt", 'n')
        .needs(has_reply, "No reply to refine")
        .needs(
            app.session.last_refine_prompt.is_some(),
            "Nothing refined yet",
        )
        .keywords("repeat");
    all.add("Stop reply", "Esc", Run::Stop)
        .needs(app.has_interruptible_activity(), "Nothing is running")
        .keywords("interrupt cancel abort");
    all.slash("Clear conversation", "/clear")
        .needs(!app.ui.messages.is_empty(), "Nothing to clear")
        .keywords("new chat reset start over");
    all.add("Save and quit", "Ctrl+D twice", Run::SaveAndQuit)
        .needs(app.has_unsaved_conversation(), "Nothing to save")
        .keywords("exit");
    all.ctrl("Quit", 'c').keywords("exit leave close");
}

fn add_copy_and_select(all: &mut Entries) {
    all.section = "Copy and select";
    all.compose("Copy last reply", ComposeCommand::CopyReply)
        .keywords("copy answer response clipboard");
    all.compose("Copy transcript", ComposeCommand::CopyTranscript)
        .keywords("conversation chat clipboard");
    all.compose("Copy thinking", ComposeCommand::CopyThinking)
        .keywords("reasoning clipboard");
    all.compose("Copy selected text", ComposeCommand::Copy)
        .keywords("input clipboard");
    all.compose("Cut selected text", ComposeCommand::Cut)
        .keywords("input clipboard");
    all.compose("Paste", ComposeCommand::Paste)
        .keywords("clipboard image insert");
    all.compose("Select all text in input", ComposeCommand::SelectAll)
        .keywords("copy");
    all.ctrl("Select code blocks", 'b')
        .keywords("copy save snippet");
    for (label, target) in [
        ("Select your messages", EditSelectTarget::User),
        ("Select replies", EditSelectTarget::Assistant),
        ("Select any message", EditSelectTarget::Any),
    ] {
        all.compose(label, ComposeCommand::SelectMessage(target))
            .keywords("copy edit delete truncate rewind images");
    }
}

fn add_model_and_character(all: &mut Entries) {
    let app = all.app;
    let has_effort = !app.session.is_image_mode() && !app.session.model.is_empty();
    let no_effort = if app.session.is_image_mode() {
        "Image models have no effort"
    } else {
        "Select a model first"
    };

    all.section = "Model and character";
    all.slash("Switch model", "/model").keywords("llm pick");
    all.slash("Switch provider", "/provider")
        .keywords("api pick");
    all.add("New provider", "", Run::Create(PickerMode::Provider))
        .keywords("add create api key token");
    all.slash("Set reasoning effort", "/effort")
        .needs(has_effort, no_effort)
        .keywords("thinking level");
    all.slash("Use provider's default effort", "/effort default")
        .needs(has_effort, no_effort)
        .needs(app.effort().is_some(), "Already the default")
        .keywords("reasoning thinking reset");
    all.slash("Choose character", "/character")
        .keywords("card roleplay");
    all.slash("Turn character off", "/character off")
        .needs(app.session.active_character.is_some(), "None is active")
        .keywords("card roleplay");
    all.slash("Choose persona", "/persona")
        .keywords("roleplay name identity");
    all.add(
        "Import character card",
        "",
        Run::Create(PickerMode::Character),
    );
    all.add("New persona", "", Run::Create(PickerMode::Persona))
        .keywords("add create roleplay name identity");
    all.slash("Turn persona off", "/persona off")
        .needs(
            app.persona_manager.get_active_persona().is_some(),
            "None is active",
        )
        .keywords("roleplay name identity");
    all.slash("Choose preset", "/preset")
        .keywords("instructions system prompt");
    all.add("New preset", "", Run::Create(PickerMode::Preset))
        .keywords("add create instructions system prompt");
    all.slash("Turn preset off", "/preset off")
        .needs(
            app.preset_manager.get_active_preset().is_some(),
            "None is active",
        )
        .keywords("instructions system prompt");
}

fn add_tools(all: &mut Entries) {
    let app = all.app;
    let pipeline = &app.session.tool_pipeline;
    let has_tool_calls = !tool_history::results(&app.ui.messages).is_empty()
        || pipeline.active_tool_request.is_some()
        || !pipeline.pending_tool_queue.is_empty();

    all.section = "Tools";
    all.slash("Choose built-in tools", "/tools")
        .keywords("enable disable permissions");
    all.on_off(
        [
            "Run built-in tools without asking".to_string(),
            "Ask before running built-in tools".to_string(),
        ],
        "/yolo tools",
        app.config.builtin_tools.yolo,
        "permission confirm approve",
    );
    all.ctrl("Inspect tool calls", 'o')
        .needs(has_tool_calls, "No tool calls")
        .keywords("results arguments details");
    all.slash("List MCP servers", "/mcp");
}

fn add_view(all: &mut Entries) {
    let app = all.app;
    all.section = "View";
    all.on_off(
        turn_on_off("Markdown"),
        "/markdown",
        app.ui.markdown_enabled,
        "formatting rendering",
    );
    all.on_off(
        turn_on_off("syntax highlighting"),
        "/syntax",
        app.ui.syntax_enabled,
        "code colors",
    );
    all.on_off(
        turn_on_off("thinking panel"),
        "/thinking",
        app.ui.thinking.enabled,
        "show hide reasoning",
    );
    let compose_mode = app.ui.compose_mode;
    let [on, off] = turn_on_off("compose mode");
    let f4 = Run::Key(KeyCode::F(4), KeyModifiers::NONE);
    all.add(on, "F4", f4.clone())
        .needs(!compose_mode, "Already on")
        .keywords("enter new line multiline");
    all.add(off, "F4", f4)
        .needs(compose_mode, "Already off")
        .keywords("enter new line multiline");
    all.slash("Switch theme", "/theme")
        .keywords("colors dark light appearance");
    all.ctrl("Clear status message", 'l')
        .needs(app.ui.status.is_some(), "No status message");
    all.slash("Show help", "/help")
        .keywords("keys shortcuts keyboard commands");
}

fn add_files(all: &mut Entries) {
    let logging = &all.app.session.logging;
    all.section = "Files";
    all.fill("Attach files…", "/attach ")
        .keywords("image pdf upload add");
    all.ctrl("Write in your editor", 't')
        .keywords("external open vim");
    all.slash("Dump conversation to file", "/dump")
        .keywords("export write transcript");
    all.fill("Log to file…", "/log ")
        .keywords("logging start record");
    for (label, needs_active) in [("Pause logging", true), ("Resume logging", false)] {
        let reason = if needs_active {
            "Not logging"
        } else {
            "Already logging"
        };
        all.slash(label, "/log")
            .needs(logging.has_file(), "No log file yet")
            .needs(logging.is_active() == needs_active, reason)
            .keywords("stop on off");
    }
}

fn add_mcp_servers(all: &mut Entries) {
    let app = all.app;
    all.section = "MCP servers";
    all.slash("Show MCP servers", "/mcp")
        .keywords("list edit change delete settings");
    all.add("New MCP server", "", Run::Create(PickerMode::Mcp))
        .keywords("add create tools");
    for server in app.mcp.servers() {
        let config = &server.config;
        let (id, name) = (&config.id, &config.display_name);
        all.on_off(
            turn_on_off(name),
            &format!("/mcp {id}"),
            config.is_enabled(),
            "enable disable",
        );
        all.slash(
            format!("Show tools and prompts of {name}"),
            format!("/mcp {id}"),
        )
        .keywords("resources templates");
        if config.base_url.is_some() {
            all.slash(format!("Sign in to {name}"), format!("/mcp {id} sign-in"))
                .keywords("login oauth browser permissions");
        }
        all.on_off(
            [
                format!("Run tools of {name} without asking"),
                format!("Ask before running tools of {name}"),
            ],
            &format!("/yolo {id}"),
            config.is_yolo(),
            "mcp permission confirm approve",
        );
        all.slash(
            format!("Erase results of {name} and turn it off"),
            format!("/mcp {id} forget"),
        )
        .keywords("tool data cache permissions delete reset");
    }
}

fn is_open(app: &App) -> bool {
    app.current_picker_mode() == Some(PickerMode::Commands)
}

fn open(app: &mut App) {
    let commands = entries(app)
        .into_iter()
        .map(|entry| {
            let item = PickerItem {
                id: entry.id(),
                label: entry.label,
                metadata: Some(entry.hint),
                inspect_metadata: None,
                sort_key: None,
            };
            let details = CommandDetails {
                section: entry.section,
                keywords: entry.keywords,
                unavailable: entry.unavailable,
            };
            (item, details)
        })
        .collect();
    app.picker.open_command_picker(commands);
}

/// Closes the palette and returns what to run. If the selected entry can't be used,
/// says why and keeps the palette open.
fn take_selected(app: &mut App) -> Option<Run> {
    let id = app.picker_state()?.selected_id()?;
    // It may have become available or unavailable since the palette was opened.
    let entry = entries(app).into_iter().find(|entry| entry.id() == id)?;
    if let Some(reason) = entry.unavailable {
        app.conversation().set_status(reason);
        return None;
    }
    app.close_picker();
    if !matches!(entry.run, Run::Compose(_)) {
        app.ui.exit_edit_select_mode();
        app.ui.exit_block_select_mode();
    }
    Some(entry.run)
}

/// Opens and closes the palette with Ctrl+P, whatever has the focus, and runs the
/// selected entry. Returns `None` for keys that aren't for the palette.
pub async fn handle_palette_key(
    app: &AppHandle,
    mode_registry: &ModeAwareRegistry,
    dispatcher: &AppActionDispatcher,
    key: &KeyEvent,
    ctx: AppActionContext,
) -> Option<KeyResult> {
    let is_ctrl = |c| key.code == KeyCode::Char(c) && key.modifiers == KeyModifiers::CONTROL;
    let runs = key.code == KeyCode::Enter || is_ctrl('j');
    if !runs && !is_ctrl('p') {
        return None;
    }
    let run = app
        .update(|app| {
            if !is_open(app) {
                let opens = !runs && is_chat_on_top(app);
                if opens {
                    open(app);
                }
                return opens.then_some(None);
            }
            if runs {
                return Some(take_selected(app));
            }
            app.close_picker();
            Some(None)
        })
        .await?;

    match run {
        None => {}
        Some(Run::Slash(input)) => {
            dispatcher.dispatch_input_many([CommandAction::ProcessCommand { input }], ctx);
        }
        Some(Run::Fill(command)) => app.update(|app| app.ui.start_command(command)).await,
        Some(Run::Compose(command)) => {
            let action = app.update(|app| command.run(app, ctx)).await;
            dispatcher.dispatch_input_many(action, ctx);
        }
        Some(Run::Create(mode)) => {
            dispatcher.dispatch_picker_many([PickerAction::PickerCreate(mode)], ctx);
        }
        Some(Run::Stop) => {
            dispatcher.dispatch_streaming_many([StreamingAction::CancelStreaming], ctx);
        }
        Some(Run::SaveAndQuit) => {
            dispatcher.dispatch_input_many([CommandAction::SaveAndQuit], ctx);
        }
        Some(Run::Key(code, modifiers)) => {
            let execution = KeyExecutionContext { app, dispatcher };
            let handling = KeyHandlingContext {
                term_width: ctx.term_width,
                term_height: ctx.term_height,
            };
            let key = KeyEvent::new(code, modifiers);
            let result = mode_registry
                .handle_key_event(&key, KeyContext::Typing, execution, handling)
                .await;
            return Some(result);
        }
    }
    Some(KeyResult::Handled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::all_commands;
    use crate::utils::test_utils::create_test_app;

    #[test]
    fn every_slash_command_and_compose_command_is_listed() {
        let entries = entries(&create_test_app());
        for command in all_commands() {
            // These do the same as "Copy last reply" and "Load session".
            if matches!(command.name, "copy" | "sessions") {
                continue;
            }
            let start = format!("/{}", command.name);
            let is_listed = entries
                .iter()
                .any(|entry| entry.hint.split(' ').next() == Some(start.as_str()));
            assert!(is_listed, "{start} is missing");
        }
        for (_, label, command) in COMPOSE_GROUPS.iter().flat_map(|group| group.commands) {
            let is_listed = entries
                .iter()
                .any(|entry| entry.run == Run::Compose(*command));
            assert!(is_listed, "{label} is missing");
        }
    }

    #[test]
    fn entries_can_be_told_apart() {
        let mut ids: Vec<_> = entries(&create_test_app()).iter().map(Entry::id).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count);
    }
}
