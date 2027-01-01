//! End-to-end key flows: keys go through `route_keyboard_event`, queued
//! actions are applied until the queue is empty (as the event loop does), and
//! assertions run against app state and a rendered frame.

use super::*;
use crate::app::actions::{AppActionEnvelope, AppCommand};
use crate::app::picker::PickerMode;
use crate::app::ui_state::EditSelectTarget;
use crate::app::{App, BlockingAction, ExitPrompt};
use crate::core::config::data::{Config, Persona};
use crate::core::message::{Message, TranscriptRole};
use crate::core::session_store::{save_session, SessionSaveData, SessionSummary};
use crate::ui::builtin_themes::find_builtin_theme;
use crate::ui::theme::Theme;
use crate::utils::test_utils::{create_test_app, TestEnvVarGuard};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use std::sync::Arc;
use tokio::sync::Mutex;

const TERM_WIDTH: u16 = 80;
const TERM_HEIGHT: u16 = 24;
const MAX_SETTLE_ROUNDS: usize = 32;

/// Drives an app through the real key routing and action reducers.
///
/// Commands that would spawn background work (streams, model loads, MCP
/// calls) are recorded instead of executed so tests stay offline. Blocking
/// jobs do run, before the next key.
struct KeyFlow {
    app: AppHandle,
    registry: ModeAwareRegistry,
    dispatcher: AppActionDispatcher,
    action_rx: Inbox<AppActionEnvelope>,
    queue: ActionQueue,
    commands: Vec<&'static str>,
    exit_requested: bool,
}

impl KeyFlow {
    fn new(app: App) -> Self {
        let (tx, action_rx) = mpsc::unbounded_channel();
        let (stream_service, _stream_rx) = ChatStreamService::new();
        Self {
            app: AppHandle::new(Arc::new(Mutex::new(app))),
            registry: build_mode_aware_registry(Arc::new(stream_service)),
            dispatcher: AppActionDispatcher::new(tx),
            action_rx: Inbox::new(action_rx),
            queue: ActionQueue::default(),
            commands: Vec::new(),
            exit_requested: false,
        }
    }

    fn with_default_app() -> Self {
        Self::new(create_test_app())
    }

    async fn press(&mut self, code: KeyCode) -> KeyResult {
        self.press_with(code, KeyModifiers::NONE).await
    }

    async fn press_with(&mut self, code: KeyCode, modifiers: KeyModifiers) -> KeyResult {
        let outcome = route_keyboard_event(
            &self.app,
            &self.registry,
            &self.dispatcher,
            KeyEvent::new(code, modifiers),
            Size::new(TERM_WIDTH, TERM_HEIGHT),
        )
        .await;
        self.exit_requested |= outcome == KeyResult::Exit;
        self.settle().await;
        outcome
    }

    async fn paste(&mut self, text: &str) {
        handle_paste_event(&self.dispatcher, TERM_WIDTH, TERM_HEIGHT, text.into()).await;
        self.settle().await;
    }

    async fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.press(KeyCode::Char(ch)).await;
        }
    }

    /// Applies queued actions until none remain, including actions that
    /// reducers enqueue while handling earlier ones.
    async fn settle(&mut self) {
        for _ in 0..MAX_SETTLE_ROUNDS {
            while let Ok(envelope) = self.action_rx.try_recv() {
                self.queue.push(envelope);
            }
            if !self.queue.has_ready() {
                return;
            }
            let queue = &mut self.queue;
            let commands = self.app.update(|app| queue.apply_ready(app)).await;
            for command in commands {
                match command {
                    AppCommand::Blocking(job) => self.dispatcher.dispatch_many(
                        [BlockingAction::Finished {
                            description: job.description(),
                            completion: job.run(),
                        }],
                        AppActionContext {
                            term_width: TERM_WIDTH,
                            term_height: TERM_HEIGHT,
                        },
                    ),
                    command => self.commands.push(command_name(&command)),
                }
            }
        }
        panic!("action queue did not settle after {MAX_SETTLE_ROUNDS} rounds");
    }

    async fn read<R>(&self, f: impl FnOnce(&App) -> R) -> R {
        self.app.read(f).await
    }

    async fn update<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        self.app.update(f).await
    }

    async fn input(&self) -> String {
        self.read(|app| app.ui.get_input_text().to_string()).await
    }

    async fn status(&self) -> Option<String> {
        self.read(|app| app.ui.status.clone()).await
    }

    async fn selected_label(&self) -> Option<String> {
        self.read(|app| {
            app.picker_state()
                .and_then(|state| state.get_selected_item())
                .map(|item| item.label.clone())
        })
        .await
    }

    /// Draws one frame at the given size and returns the input cursor position,
    /// or `None` when the renderer leaves the cursor hidden.
    async fn cursor_at_size(&self, width: u16, height: u16) -> Option<(u16, u16)> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        self.app
            .update(|app| {
                terminal.draw(|f| ui(f, app)).expect("frame should render");
            })
            .await;
        let backend = terminal.backend();
        backend
            .cursor_visible()
            .then(|| (backend.cursor_position().x, backend.cursor_position().y))
    }

    /// Draws one frame with the real renderer and returns the screen as text.
    async fn render(&self) -> String {
        let backend = TestBackend::new(TERM_WIDTH, TERM_HEIGHT);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        self.app
            .update(|app| {
                terminal.draw(|f| ui(f, app)).expect("frame should render");
            })
            .await;
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        buffer
            .content
            .chunks(width)
            .map(|row| {
                let line: String = row.iter().map(|cell| cell.symbol()).collect();
                line.trim_end().to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn command_name(cmd: &AppCommand) -> &'static str {
    match cmd {
        AppCommand::Blocking(_) => "Blocking",
        AppCommand::SpawnStream(_) => "SpawnStream",
        AppCommand::GenerateImage(_) => "GenerateImage",
        AppCommand::LoadModelPicker(_) => "LoadModelPicker",
        AppCommand::ResolveModelSelection(..) => "ResolveModelSelection",
        AppCommand::LoadEffortLevels { .. } => "LoadEffortLevels",
        AppCommand::RunMcpTool(..) => "RunMcpTool",
        AppCommand::RunBuiltinTool(..) => "RunBuiltinTool",
        AppCommand::Compact(..) => "Compact",
        AppCommand::RunMcpPrompt(_) => "RunMcpPrompt",
        AppCommand::RunMcpSampling(_) => "RunMcpSampling",
        AppCommand::SendMcpServerError { .. } => "SendMcpServerError",
        AppCommand::AnswerMcpServer { .. } => "AnswerMcpServer",
        AppCommand::ReloadMcpLists { .. } => "ReloadMcpLists",
        AppCommand::RefreshMcp { .. } => "RefreshMcp",
        AppCommand::SignInMcp { .. } => "SignInMcp",
    }
}

/// Opens the theme picker the way a user would: typing `/theme` and Enter.
async fn open_theme_picker(flow: &mut KeyFlow) {
    flow.type_text("/theme").await;
    flow.press(KeyCode::Enter).await;
    let mode = flow.read(|app| app.current_picker_mode()).await;
    assert_eq!(
        mode,
        Some(PickerMode::Theme),
        "/theme should open the theme picker"
    );
}

/// Marks the currently selected picker item as the saved default, matching
/// how pickers label defaults with a trailing `*`.
async fn mark_selected_as_default(flow: &KeyFlow) -> String {
    flow.update(|app| {
        let state = app.picker_state_mut().expect("picker open");
        let item = &mut state.items[state.selected];
        item.label.push('*');
        item.label.clone()
    })
    .await
}

#[tokio::test]
async fn typing_and_enter_submits_message_and_starts_stream() {
    let mut flow = KeyFlow::with_default_app();

    flow.type_text("Hello there").await;
    assert_eq!(flow.input().await, "Hello there");

    flow.press(KeyCode::Enter).await;

    assert_eq!(flow.input().await, "", "input clears after submit");
    let last_user = flow
        .read(|app| {
            app.ui
                .messages
                .iter()
                .rev()
                .find(|m| m.role == TranscriptRole::User)
                .map(|m| m.content.clone())
        })
        .await;
    assert_eq!(last_user.as_deref(), Some("Hello there"));
    assert_eq!(flow.commands, vec!["SpawnStream"]);
    assert!(flow.render().await.contains("Hello there"));
}

#[tokio::test]
async fn shift_tab_does_not_insert_text_while_typing() {
    let mut flow = KeyFlow::with_default_app();

    flow.type_text("ab").await;
    flow.press_with(KeyCode::BackTab, KeyModifiers::SHIFT).await;
    flow.type_text("c").await;

    assert_eq!(flow.input().await, "abc");
}

#[tokio::test]
async fn shift_tab_does_not_insert_tab_in_file_prompt() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| app.ui.start_file_prompt_dump("dump".into()))
        .await;

    flow.press_with(KeyCode::BackTab, KeyModifiers::SHIFT).await;
    flow.type_text(".md").await;

    assert_eq!(flow.input().await, "dump.md");
}

#[tokio::test]
async fn theme_picker_navigates_and_escape_closes_without_applying() {
    let mut flow = KeyFlow::with_default_app();
    let theme_before = flow.read(|app| app.ui.current_theme_id.clone()).await;

    open_theme_picker(&mut flow).await;
    assert_eq!(flow.input().await, "", "command text is consumed");
    let first = flow.selected_label().await.expect("selection");

    flow.press(KeyCode::Down).await;
    let second = flow.selected_label().await.expect("selection");
    assert_ne!(first, second, "Down moves the selection");

    flow.press(KeyCode::Up).await;
    assert_eq!(flow.selected_label().await.as_deref(), Some(first.as_str()));

    flow.press(KeyCode::Esc).await;
    let (picker_open, theme_after) = flow
        .read(|app| {
            (
                app.active_picker().is_some(),
                app.ui.current_theme_id.clone(),
            )
        })
        .await;
    assert!(!picker_open, "Esc closes the picker");
    assert_eq!(theme_after, theme_before, "Esc keeps the original theme");
}

#[tokio::test]
async fn picker_typing_filters_instead_of_editing_input() {
    let mut flow = KeyFlow::with_default_app();
    open_theme_picker(&mut flow).await;

    flow.type_text("zzz-no-such-theme").await;

    assert_eq!(flow.input().await, "", "keys go to the picker filter");
    let visible = flow
        .read(|app| app.picker_state().map(|s| s.items.len()).unwrap_or(0))
        .await;
    assert_eq!(visible, 0, "filter hides non-matching themes");

    for _ in 0.."zzz-no-such-theme".len() {
        flow.press(KeyCode::Backspace).await;
    }
    let restored = flow
        .read(|app| app.picker_state().map(|s| s.items.len()).unwrap_or(0))
        .await;
    assert!(restored > 1, "clearing the filter restores the list");
}

#[tokio::test]
async fn every_letter_can_be_searched_in_a_picker() {
    let mut flow = KeyFlow::with_default_app();
    open_theme_picker(&mut flow).await;

    let letters: String = ('a'..='z').collect();
    flow.type_text(&letters).await;

    let filter = flow
        .read(|app| {
            app.theme_picker_state()
                .map(|state| state.search_filter.clone())
        })
        .await;
    assert_eq!(filter, Some(letters));
}

#[tokio::test]
async fn delete_on_non_default_picker_item_explains_and_keeps_picker_open() {
    let mut flow = KeyFlow::with_default_app();
    open_theme_picker(&mut flow).await;
    let before = flow.selected_label().await.expect("selection");
    assert!(!before.ends_with('*'), "test config has no default theme");

    flow.press(KeyCode::Delete).await;

    assert_eq!(
        flow.status().await.as_deref(),
        Some("Not the default, so nothing to remove")
    );
    assert_eq!(flow.selected_label().await, Some(before));
    assert_eq!(
        flow.read(|app| app.current_picker_mode()).await,
        Some(PickerMode::Theme)
    );
    assert!(flow
        .render()
        .await
        .contains("Not the default, so nothing to remove"));
}

#[tokio::test]
async fn delete_on_default_theme_clears_default_and_refreshes_picker() {
    let mut flow = KeyFlow::with_default_app();
    open_theme_picker(&mut flow).await;
    flow.press(KeyCode::Down).await;
    let default_label = mark_selected_as_default(&flow).await;
    let default_id = flow
        .read(|app| {
            app.picker_state()
                .and_then(|s| s.selected_id())
                .map(str::to_string)
        })
        .await
        .expect("selection");

    flow.press(KeyCode::Delete).await;

    assert_eq!(
        flow.status().await,
        Some(format!("Removed default: {default_id}"))
    );
    let (mode, labels) = flow
        .read(|app| {
            (
                app.current_picker_mode(),
                app.picker_state()
                    .map(|s| s.items.iter().map(|i| i.label.clone()).collect::<Vec<_>>())
                    .unwrap_or_default(),
            )
        })
        .await;
    assert_eq!(mode, Some(PickerMode::Theme), "picker stays open after Del");
    assert!(
        labels.iter().all(|label| !label.ends_with('*')),
        "refreshed picker no longer marks a default: {labels:?}"
    );
    assert!(!labels.contains(&default_label));
    assert!(flow.render().await.contains("Removed default"));
}

#[tokio::test]
async fn tab_autocompletes_slash_commands() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("/he").await;

    let outcome = flow.press(KeyCode::Tab).await;

    assert_ne!(outcome, KeyResult::NotHandled);
    assert_eq!(flow.input().await, "/help ");
    assert!(flow.read(|app| app.ui.is_input_focused()).await);
}

/// A directory with an image, `my chart.png`, and a text file, `notes.txt`.
fn files_to_attach() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let png = crate::utils::test_utils::test_png_bytes(4, 4);
    std::fs::write(dir.path().join("my chart.png"), png).expect("write");
    std::fs::write(dir.path().join("notes.txt"), "remember").expect("write");
    let path = dir.path().to_str().expect("path").to_string();
    (dir, path)
}

async fn input_text(flow: &KeyFlow) -> String {
    flow.app
        .read(|app| app.ui.get_input_text().to_string())
        .await
}

#[tokio::test]
async fn files_are_attached_completed_and_sent() {
    let (_dir, path) = files_to_attach();
    let mut flow = KeyFlow::with_default_app();
    flow.type_text(&format!("/attach {path}/my")).await;
    flow.press(KeyCode::Tab).await;
    assert_eq!(
        input_text(&flow).await,
        format!("/attach {path}/my chart.png")
    );
    flow.press(KeyCode::Enter).await;
    assert_eq!(input_text(&flow).await, "[Image #1] ");

    // A command can follow what is already attached.
    flow.type_text("/att").await;
    flow.press(KeyCode::Tab).await;
    assert_eq!(input_text(&flow).await, "[Image #1] /attach ");
    flow.type_text(&format!("{path}/n")).await;
    flow.press(KeyCode::Tab).await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(input_text(&flow).await, "[Image #1] [File #1: notes.txt] ");

    flow.type_text("explain").await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.commands, ["SpawnStream"]);
    flow.app
        .update(|app| {
            let messages = app.conversation().api_messages_from_history();
            let message = messages
                .iter()
                .rfind(|message| message.role == crate::api::Role::User)
                .expect("user message");
            assert_eq!(message.images.len(), 1);
            assert_eq!(
                message.content,
                "[Image #1] [File #1: notes.txt] explain\n\n\
                 <attached_file placeholder=\"[File #1: notes.txt]\">\nremember\n</attached_file>"
            );
            assert!(app.ui.get_input_text().is_empty());
        })
        .await;
}

/// Terminals send an empty paste when the clipboard holds an image.
#[tokio::test]
async fn empty_paste_attaches_a_clipboard_image() {
    for (mode, mut flow) in text_mode_flows("see", 3).await {
        flow.paste("").await;
        let expected = if mode.contains("prompt") {
            "see"
        } else {
            "see [Image #1] "
        };
        assert_eq!(input_text(&flow).await, expected, "{mode}");
    }

    let mut flow = KeyFlow::with_default_app();
    open_theme_picker(&mut flow).await;
    flow.paste("").await;
    assert_eq!(input_text(&flow).await, "");
}

#[tokio::test]
async fn deleted_placeholders_are_not_sent() {
    let (_dir, path) = files_to_attach();
    let mut flow = KeyFlow::with_default_app();
    flow.type_text(&format!("/attach {path}/notes.txt")).await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::Backspace).await;
    flow.press(KeyCode::Backspace).await;
    assert_eq!(input_text(&flow).await, "");
    flow.type_text("hi").await;
    flow.press(KeyCode::Enter).await;
    let files = flow.app.read(|app| app.ui.messages[0].files.len()).await;
    assert_eq!(files, 0);
}

#[tokio::test]
async fn editing_a_message_keeps_only_the_remaining_attachments() {
    let (_dir, path) = files_to_attach();
    let mut flow = KeyFlow::with_default_app();
    flow.type_text(&format!("/attach \"{path}/my chart.png\" {path}/notes.txt"))
        .await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("hi").await;
    flow.press(KeyCode::Enter).await;

    compose(&mut flow, 'p', KeyModifiers::NONE).await;
    flow.press(KeyCode::Char('e')).await;
    flow.press(KeyCode::Home).await;
    flow.press(KeyCode::Delete).await;
    assert_eq!(input_text(&flow).await, " [File #1: notes.txt] hi");
    flow.press(KeyCode::Enter).await;
    flow.app
        .update(|app| {
            let message = &app.ui.messages[0];
            assert_eq!((message.images.len(), message.files.len()), (0, 1));
        })
        .await;
}

#[tokio::test]
async fn media_is_attached_and_sent_in_its_original_format() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut large = b"%PDF-1.7".to_vec();
    large.resize(6 * 1024 * 1024, 0);
    std::fs::write(dir.path().join("a.pdf"), large).expect("write");
    std::fs::write(dir.path().join("b.mp3"), b"ID3\x04").expect("write");
    let path = dir.path().to_str().expect("path");

    let mut flow = KeyFlow::with_default_app();
    flow.type_text(&format!("/attach {path}/a.pdf {path}/b.mp3"))
        .await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(
        input_text(&flow).await,
        "[PDF #1: a.pdf] [Audio #1: b.mp3] "
    );
    let status = flow.status().await.expect("status");
    assert!(status.contains("sent again with each message"), "{status}");

    flow.type_text("compare").await;
    flow.press(KeyCode::Enter).await;
    flow.app
        .update(|app| {
            let messages = app.conversation().api_messages_from_history();
            let message = messages.last().expect("message");
            let types: Vec<_> = message.media.iter().map(|file| file.mime_type).collect();
            assert_eq!(types, ["application/pdf", "audio/mpeg"]);
            assert_eq!(message.content, "[PDF #1: a.pdf] [Audio #1: b.mp3] compare");
        })
        .await;
}

#[tokio::test]
async fn attached_status_goes_away_with_the_file() {
    let (_dir, path) = files_to_attach();
    let mut flow = KeyFlow::with_default_app();
    flow.type_text(&format!("/attach {path}/notes.txt")).await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("hi").await;
    let status = flow.status().await;
    assert_eq!(status.as_deref(), Some("Attached [File #1: notes.txt]"));

    for _ in 0..4 {
        flow.press(KeyCode::Backspace).await;
    }
    assert_eq!(input_text(&flow).await, "");
    assert_eq!(flow.status().await, None);
}

#[tokio::test]
async fn files_the_model_rejects_are_marked_before_sending() {
    use crate::api::adapters::AdapterKind;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("a.mp3");
    std::fs::write(&path, b"ID3\x04").expect("write");

    let mut flow = KeyFlow::with_default_app();
    let set_adapter =
        |adapter| move |app: &mut App| app.session.provider_protocol.adapter = adapter;
    flow.update(set_adapter(AdapterKind::AnthropicMessages))
        .await;
    flow.type_text(&format!("/attach {}", path.display())).await;
    flow.press(KeyCode::Enter).await;
    let warning = "[Audio #1: a.mp3] won't be sent";
    assert!(flow.render().await.contains(warning));

    flow.update(set_adapter(AdapterKind::OpenaiChatCompletions))
        .await;
    assert!(!flow.render().await.contains(warning));

    flow.update(set_adapter(AdapterKind::AnthropicMessages))
        .await;
    flow.press(KeyCode::Backspace).await;
    flow.press(KeyCode::Backspace).await;
    assert!(!flow.render().await.contains(warning));
}

#[tokio::test]
async fn unreadable_files_are_reported() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("/attach /no/such/file.png").await;
    flow.press(KeyCode::Enter).await;
    let status = flow.app.read(|app| app.ui.status.clone()).await;
    assert!(status
        .expect("status")
        .starts_with("Can't attach /no/such/file.png"));
    assert_eq!(input_text(&flow).await, "");
}

#[tokio::test]
async fn tab_toggles_focus_without_slash_prefix() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| app.ui.focus_transcript()).await;

    let outcome = flow.press(KeyCode::Tab).await;
    assert_ne!(outcome, KeyResult::NotHandled);
    assert!(flow.read(|app| app.ui.is_input_focused()).await);

    let outcome = flow.press(KeyCode::Tab).await;
    assert_ne!(outcome, KeyResult::NotHandled);
    assert!(flow.read(|app| app.ui.is_transcript_focused()).await);
}

#[tokio::test]
async fn session_picker_character_keys_do_not_fall_through_to_input() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.picker.open_saved_session_picker(vec![SessionSummary {
            id: "sess-alpha".to_string(),
            name: "Alpha Session".to_string(),
            ..Default::default()
        }]);
    })
    .await;

    flow.press(KeyCode::Char('a')).await;

    assert_eq!(flow.input().await, "");
    assert!(flow.read(|app| app.active_picker().is_some()).await);
}

fn save_session_fixture(id: &str, name: &str) {
    save_session(SessionSaveData {
        session_id: id,
        name,
        provider: "test",
        model: "test-model",
        base_url: "https://example.invalid",
        ..Default::default()
    })
    .expect("save session");
}

#[test]
fn session_picker_deletes_only_after_confirmation() {
    let data_dir = tempfile::tempdir().expect("tempdir");
    let mut env_guard = TestEnvVarGuard::new();
    env_guard.set_var("CHABEAU_DATA_DIR", data_dir.path());
    save_session_fixture("sess-alpha", "Alpha");
    save_session_fixture("sess-beta", "Beta");
    let alpha = data_dir.path().join("sessions/sess-alpha");
    let beta = data_dir.path().join("sessions/sess-beta");

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let mut flow = KeyFlow::with_default_app();
        flow.type_text("/sessions").await;
        flow.press(KeyCode::Enter).await;
        flow.type_text("alpha").await;
        assert_eq!(flow.selected_label().await.as_deref(), Some("Alpha"));
        assert!(flow.render().await.contains("Del delete"));

        // Holding Delete never confirms.
        for _ in 0..3 {
            flow.press(KeyCode::Delete).await;
        }
        let screen = flow.render().await;
        assert!(screen.contains("Delete session \"Alpha\"?"), "{screen}");
        assert!(
            screen.contains("Y delete  Any other key go back"),
            "{screen}"
        );
        assert!(alpha.exists());

        // Pasted text cancels instead of standing in for the confirming key.
        flow.paste("y").await;
        assert_eq!(flow.status().await.as_deref(), Some("Deletion cancelled"));
        assert_eq!(flow.selected_label().await.as_deref(), Some("Alpha"));
        assert!(alpha.exists());

        // Enter and Esc cancel without loading a session or closing the picker.
        for key in [KeyCode::Enter, KeyCode::Esc, KeyCode::Char('n')] {
            flow.press(KeyCode::Delete).await;
            flow.press(key).await;
            assert_eq!(flow.status().await.as_deref(), Some("Deletion cancelled"));
            assert_eq!(flow.selected_label().await.as_deref(), Some("Alpha"));
            assert!(alpha.exists());
        }

        flow.press(KeyCode::Delete).await;
        flow.press(KeyCode::Char('y')).await;
        assert!(!alpha.exists());
        assert!(beta.exists());
        assert_eq!(
            flow.status().await.as_deref(),
            Some("Deleted session: Alpha")
        );

        // The filter survives, so clear it to reach the remaining session.
        for _ in 0.."alpha".len() {
            flow.press(KeyCode::Backspace).await;
        }
        assert_eq!(flow.selected_label().await.as_deref(), Some("Beta"));
        flow.press(KeyCode::Delete).await;
        flow.press(KeyCode::Char('y')).await;
        assert!(!beta.exists());
        assert!(flow.read(|app| app.active_picker().is_none()).await);
    });
}

#[test]
fn failed_session_delete_reports_error_and_keeps_picker() {
    let data_dir = tempfile::tempdir().expect("tempdir");
    let mut env_guard = TestEnvVarGuard::new();
    env_guard.set_var("CHABEAU_DATA_DIR", data_dir.path());
    save_session_fixture("sess-gone", "Gone");

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let mut flow = KeyFlow::with_default_app();
        flow.type_text("/sessions").await;
        flow.press(KeyCode::Enter).await;
        std::fs::remove_dir_all(data_dir.path().join("sessions/sess-gone"))
            .expect("remove session");

        flow.press(KeyCode::Delete).await;
        flow.press(KeyCode::Char('y')).await;

        let status = flow.status().await.unwrap_or_default();
        assert!(status.starts_with("Delete error:"), "{status}");
        assert_eq!(flow.selected_label().await.as_deref(), Some("Gone"));
    });
}

#[tokio::test]
async fn tab_does_not_switch_focus_in_edit_select_mode() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::User, "hello"));
        app.ui.enter_edit_select_mode(EditSelectTarget::User);
    })
    .await;

    let outcome = flow.press(KeyCode::Tab).await;

    assert_eq!(outcome, KeyResult::NotHandled);
    let (focus_is_transcript, in_edit_select) = flow
        .read(|app| (app.ui.is_transcript_focused(), app.ui.in_edit_select_mode()))
        .await;
    assert!(focus_is_transcript);
    assert!(in_edit_select);
}

#[tokio::test]
async fn tab_does_not_switch_focus_in_assistant_edit_select_mode() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::Assistant, "response"));
        app.ui.enter_edit_select_mode(EditSelectTarget::Assistant);
    })
    .await;

    let outcome = flow.press(KeyCode::Tab).await;

    assert_eq!(outcome, KeyResult::NotHandled);
    let (focus_is_transcript, in_edit_select, target_is_assistant) = flow
        .read(|app| {
            (
                app.ui.is_transcript_focused(),
                app.ui.in_edit_select_mode(),
                app.ui.edit_select_target() == Some(EditSelectTarget::Assistant),
            )
        })
        .await;
    assert!(focus_is_transcript);
    assert!(in_edit_select);
    assert!(target_is_assistant);
}

#[tokio::test]
async fn tab_does_not_switch_focus_in_block_select_mode() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| app.ui.enter_block_select_mode(0)).await;

    let outcome = flow.press(KeyCode::Tab).await;

    assert_eq!(outcome, KeyResult::NotHandled);
    let (focus_is_transcript, in_block_select) = flow
        .read(|app| {
            (
                app.ui.is_transcript_focused(),
                app.ui.in_block_select_mode(),
            )
        })
        .await;
    assert!(focus_is_transcript);
    assert!(in_block_select);
}

#[tokio::test]
async fn arrow_key_in_file_prompt_keeps_transcript_focus() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.ui.start_file_prompt_dump("dump.txt".into());
        app.ui.focus_transcript();
    })
    .await;

    flow.press(KeyCode::Up).await;

    assert!(flow.read(|app| app.ui.is_transcript_focused()).await);
    assert_eq!(
        flow.input().await,
        "dump.txt",
        "arrow does not edit the prompt"
    );
}

#[tokio::test]
async fn typing_in_file_prompt_refocuses_input() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.ui.start_file_prompt_dump("dump".into());
        app.ui.focus_transcript();
    })
    .await;

    let outcome = flow.press(KeyCode::Char('z')).await;

    assert_ne!(outcome, KeyResult::NotHandled);
    assert_eq!(flow.input().await, "dumpz");
    assert!(flow.read(|app| app.ui.is_input_focused()).await);
}

#[tokio::test]
async fn ctrl_t_requests_editor_handoff_without_launching_it() {
    let mut flow = KeyFlow::with_default_app();

    let outcome = flow
        .press_with(KeyCode::Char('t'), KeyModifiers::CONTROL)
        .await;

    assert_eq!(outcome, KeyResult::LaunchExternalEditor);
}

#[test]
fn inspect_shortcuts_apply_only_to_tool_call_views() {
    use crate::app::{ToolInspectKind, ToolInspectView};

    let tool_calls = |kind| InspectMode::ToolCalls {
        index: 0,
        view: ToolInspectView::Result,
        kind,
    };
    let result = tool_calls(ToolInspectKind::Result);
    let shortcut = |code, modifiers, mode| inspect_shortcut(&KeyEvent::new(code, modifiers), mode);

    assert!(matches!(
        shortcut(KeyCode::Tab, KeyModifiers::NONE, result),
        Some(InspectAction::ToggleView)
    ));
    assert!(matches!(
        shortcut(KeyCode::Char('c'), KeyModifiers::NONE, result),
        Some(InspectAction::Copy)
    ));
    assert!(matches!(
        shortcut(KeyCode::Char('D'), KeyModifiers::SHIFT, result),
        Some(InspectAction::ToggleDecode)
    ));
    let pending = tool_calls(ToolInspectKind::Pending);
    assert!(shortcut(KeyCode::Tab, KeyModifiers::NONE, pending).is_none());
    assert!(shortcut(KeyCode::Char('c'), KeyModifiers::CONTROL, result).is_none());
    assert!(shortcut(KeyCode::Char('d'), KeyModifiers::ALT, result).is_none());
    assert!(shortcut(KeyCode::Char('c'), KeyModifiers::NONE, InspectMode::Static).is_none());
}

#[tokio::test]
async fn submit_keys_complete_in_place_edit_in_compose_mode() {
    for (code, modifiers) in [
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
        (KeyCode::Enter, KeyModifiers::ALT),
    ] {
        let mut flow = KeyFlow::with_default_app();
        flow.update(|app| {
            app.ui.compose_mode = true;
            app.ui
                .messages
                .push_back(Message::new(TranscriptRole::User, "first"));
            app.ui
                .messages
                .push_back(Message::new(TranscriptRole::Assistant, "reply"));
        })
        .await;

        compose(&mut flow, 'p', KeyModifiers::NONE).await;
        flow.press(KeyCode::Char('e')).await;
        flow.type_text("!").await;
        flow.press_with(code, modifiers).await;

        let (contents, edit_index) = flow
            .read(|app| {
                let contents: Vec<String> = app
                    .ui
                    .messages
                    .iter()
                    .map(|message| message.content.clone())
                    .collect();
                (contents, app.ui.in_place_edit_index())
            })
            .await;
        assert_eq!(contents, ["first!", "reply"], "{modifiers:?}+{code:?}");
        assert_eq!(edit_index, None);
        assert_eq!(flow.input().await, "");
        assert!(flow.commands.is_empty(), "{:?}", flow.commands);
    }
}

fn numbered_lines(count: usize) -> String {
    (0..count)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn input_cursor_stays_visible_when_terminal_is_resized() {
    let flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.ui.focus_input();
        app.ui.set_input_text("word ".repeat(200));
    })
    .await;

    for width in [80, 160, 40, 80] {
        let cursor = flow.cursor_at_size(width, TERM_HEIGHT).await;
        let (_, row) = cursor.unwrap_or_else(|| panic!("cursor hidden at width {width}"));
        assert_eq!(row, TERM_HEIGHT - 2, "cursor row at width {width}");
    }
}

#[tokio::test]
async fn editing_a_long_message_scrolls_to_the_cursor() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::User, numbered_lines(14)));
    })
    .await;

    compose(&mut flow, 'p', KeyModifiers::NONE).await;
    flow.press(KeyCode::Enter).await;

    assert_eq!(flow.input().await, numbered_lines(14));
    assert!(flow.cursor_at_size(TERM_WIDTH, TERM_HEIGHT).await.is_some());
    assert!(flow.render().await.contains("line 13"));
}

#[tokio::test]
async fn filename_prompt_is_visible_after_a_scrolled_draft() {
    let flow = KeyFlow::with_default_app();
    flow.update(|app| app.ui.set_input_text(numbered_lines(14)))
        .await;
    assert!(flow.render().await.contains("line 13"));

    flow.update(|app| {
        app.ui
            .start_file_prompt_save_block("block.sh".into(), "ls".into())
    })
    .await;

    assert!(flow.render().await.contains("block.sh"));
}

/// Starts a conversation with one exchange and types an unsent draft.
async fn flow_with_draft(draft: &str) -> KeyFlow {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::User, "question"));
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::Assistant, "answer"));
    })
    .await;
    flow.type_text(draft).await;
    flow
}

#[tokio::test]
async fn draft_returns_after_in_place_edit() {
    for finish in [KeyCode::Esc, KeyCode::Enter] {
        let mut flow = flow_with_draft("my draft").await;
        flow.press(KeyCode::Left).await;

        compose(&mut flow, 'p', KeyModifiers::NONE).await;
        flow.press(KeyCode::Char('e')).await;
        assert_eq!(flow.input().await, "question");
        flow.press(finish).await;

        assert_eq!(flow.input().await, "my draft", "after {finish:?}");
        // The cursor and undo history come back with the text.
        flow.type_text("!").await;
        assert_eq!(flow.input().await, "my draf!t");
        for expected in ["my draft", "my"] {
            flow.press_with(KeyCode::Char('z'), KeyModifiers::CONTROL)
                .await;
            assert_eq!(flow.input().await, expected);
        }
    }
}

#[tokio::test]
async fn draft_returns_after_rewound_message_is_sent() {
    for (select, loaded) in [('p', "question"), ('r', "answer")] {
        let mut flow = flow_with_draft("my draft").await;

        compose(&mut flow, select, KeyModifiers::NONE).await;
        flow.press(KeyCode::Enter).await;
        assert_eq!(flow.input().await, loaded);
        flow.type_text("!").await;
        flow.press(KeyCode::Enter).await;

        assert_eq!(flow.input().await, "my draft", "after Ctrl+{select}");
        let edited = format!("{loaded}!");
        assert!(
            flow.read(|app| app.ui.messages.iter().any(|m| m.content == edited))
                .await
        );
        assert!(!flow.read(|app| app.ui.is_editing_assistant_message()).await);
    }
}

#[tokio::test]
async fn draft_returns_after_filename_prompt() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("block.sh");
    let filename = path.to_str().expect("utf-8 path").to_string();

    for finish in [KeyCode::Esc, KeyCode::Enter] {
        let mut flow = flow_with_draft("my draft").await;
        flow.update(|app| {
            app.ui
                .start_file_prompt_save_block(filename.clone(), "ls".into())
        })
        .await;
        flow.press(finish).await;

        assert_eq!(flow.input().await, "my draft", "after {finish:?}");
        assert_eq!(path.exists(), finish == KeyCode::Enter);
    }
}

#[tokio::test]
async fn nested_prompts_restore_drafts_in_order() {
    let mut flow = flow_with_draft("my draft").await;

    compose(&mut flow, 'r', KeyModifiers::NONE).await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("!").await;
    flow.update(|app| app.ui.start_file_prompt_dump("dump.txt".into()))
        .await;
    flow.press(KeyCode::Esc).await;

    assert_eq!(flow.input().await, "answer!");
    assert!(flow.read(|app| app.ui.is_editing_assistant_message()).await);

    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.input().await, "my draft");
}

const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

/// An app in each mode that accepts text, with `text` in the input and the
/// cursor at `cursor`.
async fn text_mode_flows(text: &str, cursor: usize) -> Vec<(&'static str, KeyFlow)> {
    let mut flows = Vec::new();
    for mode in ["typing", "in-place edit", "file prompt"] {
        let flow = KeyFlow::with_default_app();
        flow.update(|app| {
            app.ui.focus_input();
            match mode {
                "in-place edit" => {
                    app.ui
                        .messages
                        .push_back(Message::new(TranscriptRole::User, "question"));
                    app.ui.start_in_place_edit(0);
                }
                "file prompt" => app.ui.start_file_prompt_dump("dump.txt".into()),
                _ => {}
            }
            app.ui.set_input_text_with_cursor(text.to_string(), cursor);
        })
        .await;
        flows.push((mode, flow));
    }
    flows
}

async fn input_with_cursor(flow: &KeyFlow) -> String {
    flow.read(|app| {
        let mut text = app.ui.get_input_text().to_string();
        text.insert(app.ui.input().cursor(), '|');
        text
    })
    .await
}

#[tokio::test]
async fn editing_keys_work_in_every_text_mode() {
    let text = "one two\nthree four\nfive six";
    let cursor = "one two\nthree fo".chars().count();
    let keys = [
        (KeyCode::Left, CTRL, "one two\nthree |four\nfive six"),
        (KeyCode::Left, ALT, "one two\nthree |four\nfive six"),
        (KeyCode::Char('b'), ALT, "one two\nthree |four\nfive six"),
        (KeyCode::Right, CTRL, "one two\nthree four\n|five six"),
        (
            KeyCode::Backspace,
            KeyModifiers::NONE,
            "one two\nthree f|ur\nfive six",
        ),
        (KeyCode::Backspace, SHIFT, "one two\nthree f|ur\nfive six"),
        (KeyCode::Char('h'), CTRL, "one two\nthree f|ur\nfive six"),
        (KeyCode::Backspace, CTRL, "one two\nthree |ur\nfive six"),
        (KeyCode::Backspace, ALT, "one two\nthree |ur\nfive six"),
        (KeyCode::Char('w'), CTRL, "one two\nthree |ur\nfive six"),
        (
            KeyCode::Delete,
            KeyModifiers::NONE,
            "one two\nthree fo|r\nfive six",
        ),
        (KeyCode::Char('d'), CTRL, "one two\nthree fo|r\nfive six"),
        (KeyCode::Delete, CTRL, "one two\nthree fo|\nfive six"),
        (
            KeyCode::Home,
            KeyModifiers::NONE,
            "one two\n|three four\nfive six",
        ),
        (KeyCode::Char('a'), CTRL, "one two\n|three four\nfive six"),
        (
            KeyCode::End,
            KeyModifiers::NONE,
            "one two\nthree four|\nfive six",
        ),
        (KeyCode::Home, CTRL, "|one two\nthree four\nfive six"),
        (KeyCode::End, CTRL, "one two\nthree four\nfive six|"),
        (KeyCode::Char('u'), CTRL, "one two\n|ur\nfive six"),
        (KeyCode::Char('k'), CTRL, "one two\nthree fo|\nfive six"),
        (
            KeyCode::Up,
            KeyModifiers::NONE,
            "one two|\nthree four\nfive six",
        ),
        (
            KeyCode::Down,
            KeyModifiers::NONE,
            "one two\nthree four\nfive six|",
        ),
        (
            KeyCode::Char('v'),
            CTRL,
            "one two\nthree foclip|ur\nfive six",
        ),
        (
            KeyCode::Char('v'),
            ALT,
            "one two\nthree foclip|ur\nfive six",
        ),
    ];

    for (code, modifiers, expected) in keys {
        for (mode, mut flow) in text_mode_flows(text, cursor).await {
            flow.press_with(code, modifiers).await;
            assert_eq!(
                input_with_cursor(&flow).await,
                expected,
                "{modifiers:?}+{code:?} in {mode}"
            );
            assert!(!flow.exit_requested);
        }
    }
}

#[tokio::test]
async fn undo_and_redo_step_through_edits() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("hi").await;
    flow.press_with(KeyCode::Char('u'), CTRL).await;
    assert_eq!(flow.input().await, "");

    for (key, expected) in [
        ('z', "hi"),
        ('z', ""),
        ('z', ""),
        ('y', "hi"),
        ('y', ""),
        ('y', ""),
    ] {
        flow.press_with(KeyCode::Char(key), CTRL).await;
        assert_eq!(flow.input().await, expected, "after Ctrl+{key}");
    }
}

#[tokio::test]
async fn shift_movement_selects_and_typing_replaces() {
    for (mode, mut flow) in text_mode_flows("chat-log.txt", 12).await {
        for _ in 0..4 {
            flow.press_with(KeyCode::Left, SHIFT).await;
        }
        assert_eq!(
            flow.read(|app| app.ui.input().selection()).await,
            Some(8..12),
            "{mode}"
        );
        flow.press(KeyCode::Char('X')).await;
        assert_eq!(input_with_cursor(&flow).await, "chat-logX|", "{mode}");
        flow.press_with(KeyCode::Char('z'), CTRL).await;
        assert_eq!(flow.input().await, "chat-log.txt", "{mode}");
    }
}

#[tokio::test]
async fn plain_movement_drops_the_selection() {
    for (code, expected) in [
        (KeyCode::Left, "a|bcd"),
        (KeyCode::Right, "abc|d"),
        (KeyCode::Home, "|abcd"),
    ] {
        let mut flow = KeyFlow::with_default_app();
        flow.type_text("abcd").await;
        flow.press(KeyCode::Left).await;
        for _ in 0..2 {
            flow.press_with(KeyCode::Left, SHIFT).await;
        }
        flow.press(code).await;
        assert_eq!(input_with_cursor(&flow).await, expected);
        assert_eq!(flow.read(|app| app.ui.input().selection()).await, None);
    }
}

/// Presses Ctrl+X and a letter.
async fn compose(flow: &mut KeyFlow, letter: char, modifiers: KeyModifiers) {
    flow.press_with(KeyCode::Char('x'), CTRL).await;
    flow.press_with(KeyCode::Char(letter), modifiers).await;
}

/// Acts as if Ctrl+X had been pressed long enough ago for the panel to show.
async fn wait_for_compose_panel(flow: &KeyFlow) {
    flow.update(|app| {
        let started = app.ui.compose_started.as_mut().expect("Ctrl+X pressed");
        *started -= Duration::from_secs(1);
    })
    .await;
}

#[tokio::test]
async fn compose_key_copies_cuts_and_pastes() {
    for modifiers in [KeyModifiers::NONE, CTRL] {
        for (mode, mut flow) in text_mode_flows("one two", 7).await {
            flow.press_with(KeyCode::Left, CTRL | SHIFT).await;
            compose(&mut flow, 'c', modifiers).await;
            assert_eq!(flow.status().await.as_deref(), Some("Copied selection"));
            assert_eq!(input_with_cursor(&flow).await, "one |two", "{mode}");

            compose(&mut flow, 'v', modifiers).await;
            assert_eq!(input_with_cursor(&flow).await, "one clip|two", "{mode}");

            compose(&mut flow, 'a', modifiers).await;
            compose(&mut flow, 'x', modifiers).await;
            assert_eq!(flow.input().await, "", "{mode}");
            assert_eq!(flow.status().await.as_deref(), Some("Cut selection"));

            compose(&mut flow, 'c', modifiers).await;
            assert_eq!(flow.status().await.as_deref(), Some("Nothing selected"));
            assert!(!flow.exit_requested, "{mode}");
        }
    }
}

#[tokio::test]
async fn compose_key_shows_its_options_and_cancels_cleanly() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("draft").await;

    for cancel in [
        KeyCode::Esc,
        KeyCode::Char('q'),
        KeyCode::Tab,
        KeyCode::Enter,
    ] {
        flow.press_with(KeyCode::Char('x'), CTRL).await;
        let screen = flow.render().await;
        assert!(screen.contains("Ctrl+X then a key"));
        assert!(!screen.contains("a Select all"), "the panel comes later");
        wait_for_compose_panel(&flow).await;
        assert!(flow.render().await.contains("a Select all"));

        flow.press(cancel).await;
        assert!(!flow.render().await.contains("a Select all"));
        assert_eq!(flow.input().await, "draft", "after {cancel:?}");
        assert!(flow.read(|app| app.ui.is_input_focused()).await);
    }
    assert!(flow.commands.is_empty());
}

#[tokio::test]
async fn compose_commands_do_not_depend_on_the_focus() {
    use crate::app::ui_state::UiFocus;
    for focus in [UiFocus::Input, UiFocus::Transcript] {
        let mut flow = KeyFlow::with_default_app();
        for (letter, expected) in [
            ('l', "No reply to copy"),
            ('t', "Nothing to copy"),
            ('k', "No thinking to copy"),
            ('p', "No user messages"),
            ('r', "No assistant messages"),
        ] {
            flow.update(|app| app.ui.focus = focus).await;
            compose(&mut flow, letter, KeyModifiers::NONE).await;
            assert_eq!(flow.status().await.as_deref(), Some(expected));
        }

        flow.update(|app| {
            for (role, text) in [
                (TranscriptRole::User, "question"),
                (TranscriptRole::Assistant, "answer"),
            ] {
                app.ui.messages.push_back(Message::new(role, text));
            }
            app.ui.thinking.push("Hm");
        })
        .await;
        for (letter, expected) in [
            ('l', "Copied reply"),
            ('t', "Copied transcript"),
            ('k', "Copied thinking"),
        ] {
            flow.update(|app| app.ui.focus = focus).await;
            compose(&mut flow, letter, KeyModifiers::NONE).await;
            assert_eq!(flow.status().await.as_deref(), Some(expected));
        }
    }
}

#[tokio::test]
async fn compose_key_selects_and_steps_through_messages() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        for role in [TranscriptRole::User, TranscriptRole::Assistant].repeat(2) {
            app.ui.messages.push_back(Message::new(role, "text"));
        }
    })
    .await;
    for (letter, expected) in [('r', 3), ('r', 1), ('r', 3), ('p', 2), ('p', 0), ('r', 3)] {
        compose(&mut flow, letter, CTRL).await;
        let selected = flow.read(|app| app.ui.selected_edit_message_index()).await;
        assert_eq!(selected, Some(expected));
    }
    for (letter, expected) in [('r', 1), ('r', 3), ('p', 2), ('p', 0), ('p', 2), ('r', 3)] {
        flow.press(KeyCode::Char(letter)).await;
        let selected = flow.read(|app| app.ui.selected_edit_message_index()).await;
        assert_eq!(selected, Some(expected), "{letter}");
    }
    assert!(flow.commands.is_empty());
    compose(&mut flow, 'x', CTRL).await;
    assert_eq!(
        flow.status().await.as_deref(),
        Some("Finish or cancel the selection first")
    );
}

#[tokio::test]
async fn alt_arrows_step_through_messages_and_replies() {
    let selected = |app: &App| app.ui.selected_edit_message_index();
    let mut flow = flow_with_draft("my draft").await;
    flow.update(|app| {
        app.ui.messages.clear();
        for role in [
            TranscriptRole::User,
            TranscriptRole::Assistant,
            TranscriptRole::ToolCall,
            TranscriptRole::AppInfo,
            TranscriptRole::User,
        ] {
            app.ui.messages.push_back(Message::new(role, "text"));
        }
    })
    .await;

    flow.press_with(KeyCode::Down, ALT).await;
    assert_eq!(
        flow.read(selected).await,
        None,
        "nothing to go forward from"
    );
    for (code, modifiers, expected, title) in [
        (KeyCode::Up, ALT, 4, "↑/↓/M"),
        (KeyCode::Up, ALT, 1, "Select assistant"),
        (KeyCode::Char('m'), KeyModifiers::NONE, 0, "Select user"),
        (KeyCode::Up, KeyModifiers::NONE, 4, "Select user"),
        (KeyCode::Down, ALT, 0, "Select user"),
        (KeyCode::Down, KeyModifiers::NONE, 1, "Select assistant"),
        // The arrow keys stay with one kind after its letter, but not with Alt.
        (KeyCode::Char('p'), KeyModifiers::NONE, 4, "↑/↓/P"),
        (KeyCode::Up, KeyModifiers::NONE, 0, "↑/↓/P"),
        (KeyCode::Down, ALT, 1, "↑/↓/M"),
    ] {
        flow.press_with(code, modifiers).await;
        assert_eq!(flow.read(selected).await, Some(expected), "{code:?}");
        assert!(flow.render().await.contains(title), "{title}");
    }
    flow.press(KeyCode::Esc).await;
    assert_eq!(flow.input().await, "my draft");

    compose(&mut flow, 'm', CTRL).await;
    assert_eq!(flow.read(selected).await, Some(4));
}

#[tokio::test]
async fn alt_arrows_leave_unfinished_edits_alone() {
    for (mode, mut flow) in text_mode_flows("one\ntwo", 7).await {
        flow.press_with(KeyCode::Up, ALT).await;
        let is_selecting = flow.read(|app| app.ui.in_edit_select_mode()).await;
        assert!(!is_selecting, "{mode}");
        assert_eq!(input_with_cursor(&flow).await, "one\ntwo|", "{mode}");
    }
}

#[tokio::test]
async fn compose_panel_covers_links() {
    use crate::ui::osc_state::take_render_state;
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        let links = "[link](https://a.example)\n\n".repeat(30);
        let reply = Message::new(TranscriptRole::Assistant, links);
        app.ui.messages.push_back(reply);
    })
    .await;
    flow.render().await;
    let all = take_render_state().spans;

    flow.press_with(KeyCode::Char('x'), CTRL).await;
    wait_for_compose_panel(&flow).await;
    let screen = flow.render().await;
    let panel = screen
        .lines()
        .position(|line| line.starts_with(" Commands"));
    let panel = panel.expect("the panel is shown") as u16;
    let visible = take_render_state().spans;
    assert!(all.iter().any(|link| link.y >= panel));
    assert!(!visible.is_empty() && visible.iter().all(|link| link.y < panel));
}

#[tokio::test]
async fn compose_panel_fits_narrow_and_low_terminals() {
    let mut flow = KeyFlow::with_default_app();
    flow.press_with(KeyCode::Char('x'), CTRL).await;
    wait_for_compose_panel(&flow).await;

    for (width, height, expected) in [
        (80, 24, true),
        (30, 24, true),
        (24, 24, true),
        (80, 7, false),
    ] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        flow.update(|app| {
            terminal.draw(|f| ui(f, app)).expect("frame should render");
        })
        .await;
        let cells = &terminal.backend().buffer().content;
        let screen: String = cells.iter().map(|cell| cell.symbol()).collect();
        for label in [
            "c Copy",
            "a Select all",
            "k Thinking",
            "p Your",
            "r Replies",
        ] {
            assert_eq!(
                screen.contains(label),
                expected,
                "{label} at {width}×{height}"
            );
        }
    }
}

/// Text drawn in reverse video in the input area, one entry per row.
async fn highlighted_rows(flow: &KeyFlow) -> Vec<String> {
    use ratatui::style::Modifier;
    let mut terminal = Terminal::new(TestBackend::new(40, TERM_HEIGHT)).expect("test terminal");
    flow.app
        .update(|app| {
            terminal.draw(|f| ui(f, app)).expect("frame should render");
        })
        .await;
    terminal
        .backend()
        .buffer()
        .content
        .chunks(40)
        .map(|row| {
            row.iter()
                .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
                .map(|cell| cell.symbol())
                .collect::<String>()
        })
        .filter(|row| !row.is_empty())
        .collect()
}

#[tokio::test]
async fn selection_is_highlighted_across_wrapped_and_blank_lines() {
    let flow = KeyFlow::with_default_app();
    let text = format!("{}\n\nabc👍🏽def", "x".repeat(40));
    flow.update(|app| {
        app.ui.focus_input();
        app.ui.set_input_text_with_cursor(text, 38);
        app.ui.edit_input(|input| {
            input.start_selection();
            input.set_cursor(53);
        });
    })
    .await;

    // 35 columns fit: the split line has no break to show, unlike the line end
    // and the blank line, which each show one extra cell.
    assert_eq!(
        highlighted_rows(&flow).await,
        ["xx ", " ", "abc👍🏽"].map(String::from)
    );
}

#[tokio::test]
async fn cursor_and_deletion_treat_graphemes_as_units() {
    for (grapheme, width) in [
        ("👨\u{200d}👩\u{200d}👧", 2),
        ("❤\u{fe0f}", 2),
        ("👍🏽", 2),
        ("e\u{301}", 1),
    ] {
        let mut flow = KeyFlow::with_default_app();
        flow.update(|app| {
            app.ui.focus_input();
            app.ui.set_input_text(format!("a{grapheme}b"));
        })
        .await;
        let column = |flow: &KeyFlow| {
            let app = flow.app.clone();
            async move {
                app.update(|app| app.ui.input().cursor_place(usize::from(TERM_WIDTH) - 5).1)
                    .await
            }
        };

        assert_eq!(column(&flow).await, width + 2);
        flow.press(KeyCode::Left).await;
        assert_eq!(column(&flow).await, width + 1);
        flow.press(KeyCode::Left).await;
        assert_eq!(column(&flow).await, 1);
        flow.press(KeyCode::Right).await;
        assert_eq!(column(&flow).await, width + 1);

        flow.press(KeyCode::Backspace).await;
        assert_eq!(input_with_cursor(&flow).await, "a|b");
        flow.press_with(KeyCode::Char('z'), CTRL).await;
        assert_eq!(input_with_cursor(&flow).await, format!("a{grapheme}|b"));
        flow.press(KeyCode::Left).await;
        flow.press(KeyCode::Delete).await;
        assert_eq!(input_with_cursor(&flow).await, "a|b");
    }
}

#[tokio::test]
async fn end_reaches_past_the_last_character_of_a_split_line() {
    // 75 columns fit at the test width.
    for (text, per_row) in [("a".repeat(200), 75), ("漢".repeat(100), 37 * "漢".len())] {
        let mut flow = KeyFlow::with_default_app();
        flow.update(|app| {
            app.ui.focus_input();
            app.ui.set_input_text_with_cursor(text, 3);
        })
        .await;
        let start = flow.cursor_at_size(TERM_WIDTH, TERM_HEIGHT).await.unwrap();

        flow.press(KeyCode::End).await;
        let end = flow.cursor_at_size(TERM_WIDTH, TERM_HEIGHT).await.unwrap();
        assert_eq!(end.1, start.1, "cursor stays on its row");
        assert_eq!(flow.read(|app| app.ui.input().cursor()).await, per_row);

        // Down keeps to the line ends, and Home returns to this row's start.
        flow.press(KeyCode::Down).await;
        assert_eq!(flow.read(|app| app.ui.input().cursor()).await, per_row * 2);
        flow.press(KeyCode::Home).await;
        assert_eq!(flow.read(|app| app.ui.input().cursor()).await, per_row);

        flow.press(KeyCode::End).await;
        flow.press(KeyCode::Char('X')).await;
        let typed_at = flow.input().await.find('X');
        assert_eq!(typed_at, Some(per_row * 2));
    }
}

#[tokio::test]
async fn cursor_moves_past_the_16_bit_column_limit() {
    let mut flow = KeyFlow::with_default_app();
    let len = usize::from(u16::MAX) + 100;
    flow.update(|app| {
        app.ui.focus_input();
        app.ui.set_input_text("a".repeat(len));
    })
    .await;

    flow.press(KeyCode::Left).await;
    flow.press(KeyCode::Char('X')).await;

    assert_eq!(flow.input().await.find('X'), Some(len - 1));
}

#[tokio::test]
async fn paste_filters_the_open_picker() {
    let mut flow = KeyFlow::with_default_app();
    open_theme_picker(&mut flow).await;
    let count = |app: &App| app.picker_state().map_or(0, |state| state.items.len());
    let all = flow.read(count).await;

    flow.type_text("d").await;
    flow.paste("\n  ark \nsecond line").await;
    let pasted = flow.read(count).await;
    assert_eq!(flow.input().await, "", "the input stays untouched");
    assert!(pasted > 0 && pasted < all, "{pasted} of {all} themes");

    // The result matches typing the same filter, and Backspace edits it.
    for _ in 0.."dark".len() {
        flow.press(KeyCode::Backspace).await;
    }
    assert_eq!(flow.read(count).await, all);
    flow.type_text("dark").await;
    assert_eq!(flow.read(count).await, pasted);
}

#[tokio::test]
async fn paste_is_ignored_where_text_is_not_accepted() {
    for select in ['p', 'r'] {
        let mut flow = flow_with_draft("my draft").await;
        compose(&mut flow, select, KeyModifiers::NONE).await;
        flow.paste("stray").await;
        flow.press(KeyCode::Esc).await;
        assert_eq!(flow.input().await, "my draft");

        flow.paste("!").await;
        assert_eq!(flow.input().await, "my draft!");
    }
}

/// Rewinds to the second assistant reply and starts editing it.
async fn flow_with_assistant_edit() -> KeyFlow {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        for (role, content) in [
            (TranscriptRole::User, "question"),
            (TranscriptRole::Assistant, "answer"),
            (TranscriptRole::User, "follow-up"),
            (TranscriptRole::Assistant, "second answer"),
        ] {
            app.ui.messages.push_back(Message::new(role, content));
        }
    })
    .await;
    compose(&mut flow, 'r', KeyModifiers::NONE).await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("!").await;
    flow
}

#[tokio::test]
async fn assistant_edit_survives_message_selection() {
    // Cancel the selection, or edit another message in place and cancel that.
    for select in ['p', 'r'] {
        for keys in [&[KeyCode::Esc][..], &[KeyCode::Char('e'), KeyCode::Esc]] {
            let mut flow = flow_with_assistant_edit().await;
            compose(&mut flow, select, KeyModifiers::NONE).await;
            for key in keys {
                flow.press(*key).await;
            }
            flow.press(KeyCode::Enter).await;

            let last = flow
                .read(|app| {
                    let message = app.ui.messages.back().expect("message");
                    (message.role, message.content.clone())
                })
                .await;
            assert_eq!(
                last,
                (TranscriptRole::Assistant, "second answer!".to_string()),
                "after Ctrl+X {select}, {keys:?}"
            );
            assert!(flow.commands.is_empty(), "{:?}", flow.commands);
        }
    }
}

#[tokio::test]
async fn choosing_a_user_message_replaces_an_assistant_edit() {
    let mut flow = flow_with_assistant_edit().await;
    compose(&mut flow, 'p', KeyModifiers::NONE).await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.input().await, "follow-up");
    flow.press(KeyCode::Enter).await;

    // The user message is sent as one, and the assistant edit comes back as a draft.
    assert_eq!(flow.commands, ["SpawnStream"]);
    assert_eq!(flow.input().await, "second answer!");
    assert!(flow.read(|app| app.ui.is_editing_assistant_message()).await);
}

/// Presses Ctrl+Z until nothing changes and returns each text on the way, then
/// checks that Ctrl+Y retraces the same steps.
async fn undo_all(flow: &mut KeyFlow) -> Vec<String> {
    let mut texts = vec![flow.input().await];
    loop {
        flow.press_with(KeyCode::Char('z'), CTRL).await;
        let text = flow.input().await;
        if texts.last() == Some(&text) {
            break;
        }
        texts.push(text);
    }
    for expected in texts.iter().rev().skip(1) {
        flow.press_with(KeyCode::Char('y'), CTRL).await;
        assert_eq!(&flow.input().await, expected, "redo");
    }
    texts.split_off(1)
}

#[tokio::test]
async fn undo_steps_back_by_word_in_every_text_mode() {
    for (mode, mut flow) in text_mode_flows("", 0).await {
        flow.type_text("one two  three, four").await;
        assert_eq!(
            undo_all(&mut flow).await,
            ["one two  three,", "one two", "one", ""],
            "{mode}"
        );
    }
}

#[tokio::test]
async fn undo_separates_lines_and_cjk_clauses() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("one").await;
    for _ in 0..2 {
        flow.press_with(KeyCode::Enter, ALT).await;
    }
    flow.type_text("two").await;
    assert_eq!(undo_all(&mut flow).await, ["one\n", "one", ""]);

    let mut flow = KeyFlow::with_default_app();
    flow.type_text("你好，世界。再见").await;
    assert_eq!(undo_all(&mut flow).await, ["你好，世界", "你好", ""]);
}

#[tokio::test]
async fn undo_groups_repeated_deletions_by_word() {
    for (key, cursor, expected) in [
        (KeyCode::Backspace, 13, ["one", "one two", "one two three"]),
        (KeyCode::Delete, 0, ["three", "two three", "one two three"]),
    ] {
        let mut flow = KeyFlow::with_default_app();
        flow.update(|app| {
            app.ui.focus_input();
            app.ui
                .set_input_text_with_cursor("one two three".into(), cursor);
        })
        .await;
        for _ in 0..13 {
            flow.press(key).await;
        }
        assert_eq!(flow.input().await, "");
        assert_eq!(undo_all(&mut flow).await, expected, "{key:?}");
    }
}

#[tokio::test]
async fn undo_starts_a_new_step_when_the_kind_of_edit_changes() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("abc").await;
    flow.press(KeyCode::Backspace).await;
    flow.type_text("d").await;
    flow.press(KeyCode::Left).await;
    flow.type_text("e").await;
    flow.paste("two words").await;
    flow.type_text("f").await;
    assert_eq!(
        undo_all(&mut flow).await,
        ["abetwo wordsd", "abed", "abd", "ab", "abc", ""]
    );
}

#[tokio::test]
async fn pasting_over_a_selection_is_one_undo_step() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("one two").await;
    flow.press_with(KeyCode::Left, CTRL | SHIFT).await;
    flow.paste("three\nfour").await;
    assert_eq!(flow.input().await, "one three\nfour");
    assert_eq!(undo_all(&mut flow).await, ["one two", "one", ""]);
}

#[tokio::test]
async fn typing_after_undo_discards_redo() {
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("one two").await;
    flow.press_with(KeyCode::Char('z'), CTRL).await;
    flow.type_text("!").await;
    flow.press_with(KeyCode::Char('y'), CTRL).await;
    assert_eq!(flow.input().await, "one!");
    assert_eq!(undo_all(&mut flow).await, ["one", ""]);
}

#[tokio::test]
async fn undo_steps_survive_stashing_a_draft() {
    let mut flow = flow_with_draft("").await;
    flow.type_text("one two").await;
    flow.update(|app| app.ui.start_in_place_edit(0)).await;
    flow.update(|app| {
        app.ui.stash_draft();
        app.ui.set_input_text("other".into());
    })
    .await;
    flow.press(KeyCode::Esc).await;
    assert_eq!(undo_all(&mut flow).await, ["one", ""]);
}

#[tokio::test]
async fn ctrl_c_quits_while_a_picker_action_waits_for_a_job() {
    let mut flow = KeyFlow::with_default_app();
    open_theme_picker(&mut flow).await;
    let ctx = AppActionContext::default();
    flow.dispatcher.dispatch_picker_many(
        [crate::app::PickerAction::PickerApplySelection { persistent: false }],
        ctx,
    );
    flow.queue
        .push(flow.action_rx.try_recv().expect("queued action"));
    let queue = &mut flow.queue;
    let commands = flow.app.update(|app| queue.apply_ready(app)).await;
    assert!(matches!(commands[..], [AppCommand::Blocking(_)]));

    flow.press(KeyCode::Down).await;
    assert!(!flow.queue.has_ready(), "picker keys wait for the job");
    flow.press_with(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .await;
    assert!(flow.exit_requested);
}

/// Sends keys that all arrived before the event loop looked at them, then runs
/// the loop's steps until everything is handled.
async fn press_at_once(flow: &mut KeyFlow, keys: &[KeyCode]) {
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    let mut event_rx = Inbox::new(event_rx);
    for code in keys {
        let key = KeyEvent::new(*code, KeyModifiers::NONE);
        event_tx
            .send(UiEvent::Crossterm(Event::Key(key)))
            .expect("event");
    }
    while !event_rx.is_empty() {
        process_ui_events(
            &flow.app,
            &mut event_rx,
            &flow.action_rx,
            &flow.registry,
            &flow.dispatcher,
            Size::new(TERM_WIDTH, TERM_HEIGHT),
        )
        .await;
        flow.settle().await;
    }
}

#[tokio::test]
async fn text_typed_right_after_enter_goes_into_the_next_message() {
    let mut flow = KeyFlow::with_default_app();
    let keys: Vec<KeyCode> = "one\ntwo\nthree"
        .chars()
        .map(|c| match c {
            '\n' => KeyCode::Enter,
            c => KeyCode::Char(c),
        })
        .collect();

    press_at_once(&mut flow, &keys).await;

    let sent = flow
        .read(|app| {
            let messages = app.ui.messages.iter().filter(|message| message.is_user());
            messages.map(|m| m.content.clone()).collect::<Vec<_>>()
        })
        .await;
    assert_eq!(sent, ["one", "two"]);
    assert_eq!(flow.input().await, "three");
}

async fn flow_with_two_turns() -> KeyFlow {
    let flow = KeyFlow::with_default_app();
    flow.update(|app| {
        for (role, content) in [
            (TranscriptRole::User, "first question"),
            (TranscriptRole::Assistant, "first answer"),
            (TranscriptRole::User, "second question"),
            (TranscriptRole::Assistant, "second answer"),
        ] {
            app.ui.messages.push_back(Message::new(role, content));
        }
    })
    .await;
    flow
}

async fn contents(flow: &KeyFlow) -> Vec<String> {
    flow.read(|app| app.ui.messages.iter().map(|m| m.content.clone()).collect())
        .await
}

#[tokio::test]
async fn late_text_of_a_deleted_answer_is_dropped() {
    for (code, input) in [(KeyCode::Delete, ""), (KeyCode::Enter, "second question")] {
        let mut flow = flow_with_two_turns().await;
        let stream_id = flow
            .update(|app| app.conversation().start_new_stream().1)
            .await;

        compose(&mut flow, 'p', KeyModifiers::NONE).await;
        flow.press(code).await;
        flow.dispatcher.dispatch_streaming_many(
            [StreamingAction::AppendResponseChunk {
                content: " late".into(),
                stream_id,
            }],
            AppActionContext::default(),
        );
        flow.settle().await;

        assert_eq!(contents(&flow).await, ["first question", "first answer"]);
        assert_eq!(flow.input().await, input);
    }
}

#[tokio::test]
async fn retrying_after_deleting_a_refined_answer_does_not_bring_it_back() {
    let mut flow = flow_with_two_turns().await;
    flow.update(|app| {
        app.conversation()
            .prepare_refine("shorter".into(), 20, TERM_WIDTH, false)
            .expect("refine");
        app.conversation().finalize_response();
    })
    .await;

    compose(&mut flow, 'p', KeyModifiers::NONE).await;
    flow.press(KeyCode::Delete).await;
    let request = flow
        .update(|app| app.conversation().prepare_retry(20, TERM_WIDTH))
        .await
        .expect("retry");

    let sent: Vec<_> = request
        .iter()
        .filter(|message| message.role != crate::api::Role::System)
        .map(|message| message.content.clone())
        .collect();
    assert_eq!(sent, ["first question"]);
}

async fn flow_with_conversation() -> KeyFlow {
    let flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.session.session_id = "sess-exit".into();
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::User, "Hello".to_string()));
    })
    .await;
    flow
}

async fn exit_state(flow: &KeyFlow) -> (Option<ExitPrompt>, bool, bool) {
    flow.read(|app| {
        (
            app.ui.exit_prompt,
            app.ui.exit_requested,
            app.ui.print_transcript_on_exit,
        )
    })
    .await
}

#[tokio::test]
async fn ctrl_c_asks_for_confirmation_only_with_an_active_transcript() {
    let mut flow = KeyFlow::with_default_app();
    flow.press_with(KeyCode::Char('c'), CTRL).await;
    assert!(flow.exit_requested);

    let mut flow = flow_with_conversation().await;
    flow.press_with(KeyCode::Char('c'), CTRL).await;
    assert!(!flow.exit_requested);
    let screen = flow.render().await;
    assert!(screen.contains("Ctrl+C quit  Esc cancel"), "{screen}");

    // Typing withdraws the question and is not lost.
    flow.type_text("hi").await;
    assert_eq!(flow.input().await, "hi");
    assert_eq!(exit_state(&flow).await.0, None);

    flow.press_with(KeyCode::Char('c'), CTRL).await;
    assert!(!flow.exit_requested);
    flow.press_with(KeyCode::Char('c'), CTRL).await;
    assert!(flow.exit_requested);
    assert!(!exit_state(&flow).await.2, "no transcript is printed");
}

#[tokio::test]
async fn ctrl_c_prompt_is_visible_over_pickers_and_keeps_keys_from_them() {
    let mut flow = flow_with_conversation().await;
    open_theme_picker(&mut flow).await;
    let selected = flow.selected_label().await;

    flow.press_with(KeyCode::Char('c'), CTRL).await;
    assert!(flow.render().await.contains("Ctrl+C quit  Esc cancel"));
    flow.press(KeyCode::Down).await;

    assert_eq!(exit_state(&flow).await.0, None);
    assert_eq!(flow.selected_label().await, selected);
}

#[tokio::test]
async fn ctrl_d_can_be_declined_or_cancelled() {
    let mut flow = KeyFlow::with_default_app();
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert!(flow.exit_requested, "nothing to save");

    let mut flow = flow_with_conversation().await;
    for cancel in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('q')] {
        flow.press_with(KeyCode::Char('d'), CTRL).await;
        assert!(flow
            .render()
            .await
            .contains("Save session before quitting?"));
        flow.press(cancel).await;
        assert_eq!(exit_state(&flow).await, (None, false, false));
        assert_eq!(flow.input().await, "");
    }
    assert!(!flow.exit_requested);

    flow.press_with(KeyCode::Char('d'), CTRL).await;
    flow.press(KeyCode::Char('n')).await;
    assert!(flow.exit_requested);
    assert!(exit_state(&flow).await.2, "the transcript is printed");
}

#[test]
fn ctrl_d_pressed_twice_saves_and_quits() {
    let data_dir = tempfile::tempdir().expect("tempdir");
    let mut env_guard = TestEnvVarGuard::new();
    env_guard.set_var("CHABEAU_DATA_DIR", data_dir.path());

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let mut flow = flow_with_conversation().await;
        flow.press_with(KeyCode::Char('d'), CTRL).await;
        assert!(flow.read(|app| app.has_unsaved_conversation()).await);
        flow.press_with(KeyCode::Char('d'), CTRL).await;
        assert!(!flow.read(|app| app.has_unsaved_conversation()).await);
        assert_eq!(exit_state(&flow).await, (None, true, true));
    });
}

#[test]
fn ctrl_d_saves_and_quits_only_if_saving_succeeds() {
    let data_dir = tempfile::tempdir().expect("tempdir");
    let mut env_guard = TestEnvVarGuard::new();
    // A file in place of the data directory makes saving fail.
    let blocked = data_dir.path().join("blocked");
    std::fs::write(&blocked, "").expect("write file");
    env_guard.set_var("CHABEAU_DATA_DIR", &blocked);

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let mut flow = flow_with_conversation().await;
        flow.press_with(KeyCode::Char('d'), CTRL).await;
        flow.press(KeyCode::Char('y')).await;
        assert_eq!(exit_state(&flow).await, (None, false, false));
        let status = flow.status().await.unwrap_or_default();
        assert!(status.starts_with("Save error:"), "{status}");

        env_guard.set_var("CHABEAU_DATA_DIR", data_dir.path());
        flow.type_text("/save Named").await;
        flow.press(KeyCode::Enter).await;
        assert!(!flow.read(|app| app.has_unsaved_conversation()).await);

        // Saving on exit keeps the name.
        flow.update(|app| {
            app.ui
                .messages
                .push_back(Message::new(TranscriptRole::User, "More".to_string()))
        })
        .await;
        flow.press_with(KeyCode::Char('d'), CTRL).await;
        flow.press(KeyCode::Char('y')).await;
        assert_eq!(exit_state(&flow).await, (None, true, true));
        let saved = crate::core::session_store::load_session("sess-exit").expect("saved session");
        assert_eq!(saved.name, "Named");
        assert_eq!(saved.messages.len(), 2);

        // Nothing is left to ask about.
        flow.press_with(KeyCode::Char('c'), CTRL).await;
        assert!(flow.exit_requested);
    });
}

#[tokio::test]
async fn tab_and_shift_tab_reach_the_thinking_panel() {
    use crate::app::ui_state::UiFocus;
    let mut app = create_test_app();
    app.ui.thinking.enabled = true;
    app.ui.thinking.push(&"Hm\n".repeat(50));
    app.ui.set_terminal_size(Size::new(TERM_WIDTH, TERM_HEIGHT));
    app.ui.focus_input();
    let mut flow = KeyFlow::new(app);

    let shift = KeyModifiers::SHIFT;
    for (code, modifiers, expected) in [
        (KeyCode::BackTab, shift, UiFocus::Thinking),
        (KeyCode::BackTab, shift, UiFocus::Transcript),
        (KeyCode::BackTab, shift, UiFocus::Input),
        (KeyCode::Tab, KeyModifiers::NONE, UiFocus::Transcript),
        (KeyCode::Tab, KeyModifiers::NONE, UiFocus::Thinking),
    ] {
        flow.press_with(code, modifiers).await;
        assert_eq!(flow.read(|app| app.ui.focus).await, expected);
    }

    assert!(flow.render().await.contains("› Thinking"));
    flow.press(KeyCode::Up).await;
    assert!(flow.render().await.contains("(scrolled up)"));
    flow.press(KeyCode::End).await;
    assert!(!flow.render().await.contains("(scrolled up)"));
}

#[tokio::test]
async fn modals_keep_their_text_inside_with_the_thinking_panel_open() {
    let mut app = create_test_app();
    app.ui.thinking.enabled = true;
    app.ui.set_terminal_size(Size::new(120, 30));
    app.open_theme_picker();
    let draw = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| ui(f, app)).unwrap();
        terminal.backend().to_string()
    };
    let boxed = |screen: &str, text: &str| {
        let line = screen.lines().find(|line| line.contains(text));
        let line = line.unwrap_or_else(|| panic!("{text} is missing:\n{screen}"));
        let (before, _) = line.split_once(text).unwrap();
        assert!(
            before.contains('│'),
            "{text} is outside of the box:\n{screen}"
        );
    };
    let theme = app.picker_state().unwrap().get_selected_item().unwrap();
    let label = theme.label.clone();
    let screen = draw(&mut app);
    boxed(&screen, &label);
    assert!(screen.contains("Thinking, not saved"));

    app.close_picker();
    app.open_inspect("Details".to_string(), "Inspected text".to_string());
    boxed(&draw(&mut app), "Inspected text");
}

#[tokio::test]
async fn open_forms_take_all_input_and_leave_the_draft_alone() {
    use crate::ui::form::{Field, Form};
    let mut flow = KeyFlow::with_default_app();
    flow.type_text("My draft").await;
    flow.app
        .update(|app| {
            let form = Form::new("Alpha asks").field(Field::text("name", "Name", ""));
            app.forms.open_unexpected(form, |app, outcome, _| {
                app.ui.status = Some(format!("{outcome:?}"));
                None
            });
        })
        .await;
    flow.type_text(" goes on").await;
    flow.app.update(|app| app.forms.skip_pause()).await;
    flow.type_text("Ada").await;
    flow.press(KeyCode::Tab).await;
    flow.paste(" L.").await;
    let screen = flow.render().await;
    assert!(
        screen.contains("Alpha asks") && screen.contains("Ada L."),
        "{screen}"
    );

    flow.press_with(KeyCode::Char('c'), KeyModifiers::CONTROL)
        .await;
    assert!(flow.exit_requested);
    flow.press(KeyCode::Enter).await;
    let (status, draft) = flow
        .app
        .read(|app| (app.ui.status.clone(), app.ui.get_input_text().to_string()))
        .await;
    assert_eq!(status.unwrap(), r#"Submitted([("name", Text("Ada L."))])"#);
    assert_eq!(draft, "My draft");
}

#[tokio::test]
async fn external_editor_opens_for_texts_in_forms() {
    use crate::ui::form::{Field, Form};
    let mut flow = flow_with_draft("draft").await;
    flow.update(|app| {
        let form = Form::new("Alpha asks")
            .field(Field::text("name", "Name", "Ada L."))
            .field(Field::toggle("sure", "Sure", true));
        app.forms.open(form, |_, _, _| None);
    })
    .await;
    let opened = flow.press_with(KeyCode::Char('t'), CTRL).await;
    assert_eq!(opened, KeyResult::LaunchExternalEditor);
    flow.press(KeyCode::Tab).await;
    let opened = flow.press_with(KeyCode::Char('t'), CTRL).await;
    assert_eq!(opened, KeyResult::Handled, "there is no text here");
}

#[tokio::test]
async fn compose_commands_work_in_forms() {
    use crate::ui::form::{Field, Form};
    let mut flow = flow_with_draft("draft").await;
    flow.update(|app| {
        let form = Form::new("Alpha asks")
            .field(Field::text("name", "Name", "Ada L."))
            .field(Field::toggle("sure", "Sure", true));
        app.forms.open(form, |app, outcome, _| {
            app.ui.status = Some(format!("{outcome:?}"));
            None
        });
    })
    .await;
    let field = |app: &App| app.edited_text().map(|text| text.text().to_string());

    for (letter, status, text) in [
        ('c', "Nothing selected", "Ada L."),
        ('a', "Nothing selected", "Ada L."),
        ('c', "Copied selection", "Ada L."),
        ('v', "Copied selection", "Ada L.clip"),
        ('a', "Copied selection", "Ada L.clip"),
        ('x', "Cut selection", ""),
        ('a', "No text to select", ""),
        ('p', "Finish or cancel this first", ""),
        ('l', "Copied reply", ""),
    ] {
        compose(&mut flow, letter, KeyModifiers::NONE).await;
        assert_eq!(flow.status().await.as_deref(), Some(status), "{letter}");
        assert_eq!(flow.read(field).await.as_deref(), Some(text), "{letter}");
    }
    assert_eq!(flow.input().await, "draft");

    // What was cut is still there if the system clipboard can't be read.
    assert!(flow.update(|app| app.paste_own_clipboard()).await);
    assert_eq!(flow.read(field).await.as_deref(), Some("Ada L.clip"));

    // Esc only cancels Ctrl+X, and the panel is drawn over the form.
    flow.press_with(KeyCode::Char('x'), CTRL).await;
    wait_for_compose_panel(&flow).await;
    let screen = flow.render().await;
    assert!(
        screen.contains("a Select all") && screen.contains("Alpha asks"),
        "{screen}"
    );
    flow.press(KeyCode::Esc).await;
    assert!(flow.read(|app| app.forms.is_open()).await);

    flow.press(KeyCode::Tab).await;
    compose(&mut flow, 'v', KeyModifiers::NONE).await;
    assert_eq!(flow.status().await.as_deref(), Some("Can't paste here"));
    flow.press_with(KeyCode::Char('p'), CTRL).await;
    assert!(flow.read(|app| app.active_picker().is_none()).await);
}

#[tokio::test]
async fn compose_keys_meant_for_the_chat_do_not_reach_a_new_form() {
    use crate::ui::form::{Field, Form};
    let mut flow = KeyFlow::with_default_app();
    flow.press_with(KeyCode::Char('x'), CTRL).await;
    flow.update(|app| {
        let form = Form::new("Alpha asks").field(Field::text("name", "Name", ""));
        app.forms.open_unexpected(form, |_, _, _| None);
    })
    .await;
    flow.press(KeyCode::Char('v')).await;
    flow.update(|app| app.forms.skip_pause()).await;
    let text = flow.read(|app| app.edited_text().unwrap().text().to_string());
    assert_eq!(text.await, "");
}

#[tokio::test]
async fn read_only_tools_have_a_key_of_their_own() {
    use crate::app::ui_state::ToolPromptRequest;
    use crate::mcp::tools::McpToolHint;
    let mut flow = KeyFlow::new(create_test_app());
    for (hint, expected) in [
        (Some(McpToolHint::ReadOnly), KeyResult::Handled),
        (Some(McpToolHint::Destructive), KeyResult::NotHandled),
        (None, KeyResult::NotHandled),
    ] {
        flow.update(|app| {
            app.ui.start_tool_prompt(ToolPromptRequest {
                server_id: "alpha".into(),
                server_name: "Alpha".into(),
                tool_name: "read".into(),
                display_name: Some("Allow Alpha to run read?".into()),
                raw_arguments: String::new(),
                hint,
            })
        })
        .await;
        let screen = flow.render().await;
        assert_eq!(
            screen.contains("R all read-only"),
            hint == Some(McpToolHint::ReadOnly)
        );
        assert_eq!(flow.press(KeyCode::Char('r')).await, expected);
    }
}

#[tokio::test]
async fn long_questions_scroll_until_the_focus_moves() {
    use crate::app::ui_state::ToolPromptRequest;
    let mut flow = KeyFlow::new(create_test_app());
    let ask = |command: String| {
        move |app: &mut App| {
            app.ui.set_terminal_size(Size::new(80, 24));
            app.ui.set_input_text("/he".into());
            app.ui.start_tool_prompt(ToolPromptRequest {
                server_id: "alpha".into(),
                server_name: "Alpha".into(),
                tool_name: crate::core::builtin_tools::EXECUTE_COMMAND_TOOL.into(),
                display_name: None,
                raw_arguments: serde_json::json!({ "command": command }).to_string(),
                hint: None,
            });
        }
    };
    flow.update(ask("ls".into())).await;
    assert!(flow.read(|app| app.ui.is_transcript_focused()).await);

    let lines: Vec<_> = (1..=20).map(|it| format!("step{it}.")).collect();
    flow.update(ask(lines.join("\n"))).await;
    let screen = flow.render().await;
    assert!(screen.contains("› step1."), "{screen}");
    assert!(screen.contains("… 13 more lines, ↓ to scroll"), "{screen}");
    assert!(!screen.contains("step8."), "{screen}");

    for (key, first, last) in [
        (KeyCode::Down, 2, 8),
        (KeyCode::PageDown, 9, 15),
        (KeyCode::Up, 8, 14),
        (KeyCode::End, 13, 20),
        (KeyCode::Down, 13, 20),
        (KeyCode::Up, 12, 18),
        (KeyCode::Home, 1, 7),
    ] {
        assert_eq!(flow.press(key).await, KeyResult::Handled);
        let screen = flow.render().await;
        let shows = |step: usize| screen.contains(&format!("step{step}."));
        assert!(shows(first) && !shows(first - 1), "{key:?}: {screen}");
        assert!(shows(last) && !shows(last + 1), "{key:?}: {screen}");
        assert_eq!(screen.contains("more lines"), last < 20, "{key:?}");
    }

    // The keys go to the chat then.
    flow.press(KeyCode::Tab).await;
    flow.press(KeyCode::Down).await;
    let screen = flow.render().await;
    assert!(screen.contains("· step1."), "{screen}");
    assert!(
        screen.contains("more lines, Tab and ↓ to scroll"),
        "{screen}"
    );
    assert_eq!(flow.input().await, "/he");
}

/// The names of the commands in the palette, and the selected one.
async fn palette(flow: &KeyFlow) -> (Vec<String>, String) {
    flow.read(|app| {
        assert_eq!(app.current_picker_mode(), Some(PickerMode::Commands));
        let state = app.picker_state().expect("palette");
        let labels: Vec<_> = state.items.iter().map(|item| item.label.clone()).collect();
        let selected = labels.get(state.selected).cloned().unwrap_or_default();
        (labels, selected)
    })
    .await
}

async fn run_from_palette(flow: &mut KeyFlow, search: &str) -> KeyResult {
    flow.press_with(KeyCode::Char('p'), CTRL).await;
    flow.type_text(search).await;
    flow.press(KeyCode::Enter).await
}

#[tokio::test]
async fn palette_opens_from_every_focus_and_closes_again() {
    use crate::app::ui_state::UiFocus;
    let mut flow = flow_with_draft("my draft").await;
    for focus in [UiFocus::Input, UiFocus::Transcript] {
        for close in [
            (KeyCode::Esc, KeyModifiers::NONE),
            (KeyCode::Char('p'), CTRL),
        ] {
            flow.update(|app| app.ui.focus = focus).await;
            flow.press_with(KeyCode::Char('p'), CTRL).await;
            assert_eq!(palette(&flow).await.1, "Load session");
            let screen = flow.render().await;
            for expected in ["Commands", "Conversation", "/load", "Ctrl+R", "Enter run"] {
                assert!(screen.contains(expected), "{expected}: {screen}");
            }
            flow.press_with(close.0, close.1).await;
            assert!(flow.read(|app| app.active_picker().is_none()).await);
        }
    }
    assert_eq!(flow.input().await, "my draft");

    // The palette doesn't depend on what is being selected.
    compose(&mut flow, 'p', KeyModifiers::NONE).await;
    flow.press_with(KeyCode::Char('p'), CTRL).await;
    palette(&flow).await;
}

#[tokio::test]
async fn palette_search_prefers_names_and_usable_commands() {
    let mut flow = flow_with_draft("").await;
    flow.press_with(KeyCode::Char('p'), CTRL).await;
    flow.type_text("copy").await;
    let (labels, selected) = palette(&flow).await;
    assert_eq!(selected, "Copy last reply");
    assert_eq!(
        labels[..4],
        [
            "Copy last reply",
            "Copy transcript",
            "Copy thinking",
            "Copy selected text"
        ]
    );
    assert!(labels.contains(&"Select code blocks".to_string()));
    let screen = flow.render().await;
    for expected in ["Commands: copy", "Ctrl+X l", "No thinking to copy"] {
        assert!(screen.contains(expected), "{expected}: {screen}");
    }

    for (search, expected) in [
        ("/model", "Switch model"),
        ("markdown", "Turn Markdown off"),
        ("yolo tools", "Run built-in tools without asking"),
        ("retry", "Retry last reply"),
    ] {
        flow.press(KeyCode::Esc).await;
        flow.press_with(KeyCode::Char('p'), CTRL).await;
        flow.type_text(search).await;
        assert_eq!(palette(&flow).await.1, expected, "{search}");
    }
    flow.type_text("zzz").await;
    assert!(flow.render().await.contains("No matching commands"));
    flow.press(KeyCode::Enter).await;
    assert!(palette(&flow).await.0.is_empty());
}

#[tokio::test]
async fn palette_runs_commands_and_keeps_the_draft() {
    let mut flow = flow_with_draft("my draft").await;
    run_from_palette(&mut flow, "markdown off").await;
    assert!(!flow.read(|app| app.ui.markdown_enabled).await);
    run_from_palette(&mut flow, "markdown on").await;
    assert!(flow.read(|app| app.ui.markdown_enabled).await);

    run_from_palette(&mut flow, "compose mode on").await;
    assert!(flow.read(|app| app.ui.compose_mode).await);
    run_from_palette(&mut flow, "compose mode off").await;

    run_from_palette(&mut flow, "/theme").await;
    let mode = flow.read(|app| app.current_picker_mode()).await;
    assert_eq!(mode, Some(PickerMode::Theme));
    flow.press(KeyCode::Esc).await;

    run_from_palette(&mut flow, "your messages").await;
    let selected = flow.read(|app| app.ui.selected_edit_message_index()).await;
    assert_eq!(selected, Some(0));

    // Works like the shortcut in the chat, even though a message is selected.
    flow.update(|app| app.session.last_retry_time -= Duration::from_secs(1))
        .await;
    run_from_palette(&mut flow, "retry").await;
    assert_eq!(flow.commands, ["SpawnStream"]);
    let result = run_from_palette(&mut flow, "editor").await;
    assert_eq!(result, KeyResult::LaunchExternalEditor);
    assert_eq!(flow.input().await, "my draft");
}

#[tokio::test]
async fn palette_does_not_run_unavailable_commands() {
    let mut flow = KeyFlow::with_default_app();
    run_from_palette(&mut flow, "retry").await;
    assert_eq!(palette(&flow).await.1, "Retry last reply");
    assert_eq!(flow.status().await.as_deref(), Some("No reply to retry"));
    assert!(flow.commands.is_empty());
}

#[tokio::test]
async fn palette_leaves_unfinished_edits_alone() {
    let mut flow = flow_with_draft("").await;
    compose(&mut flow, 'p', KeyModifiers::NONE).await;
    flow.press(KeyCode::Char('e')).await;
    for search in ["attach", "clear conversation", "retry"] {
        run_from_palette(&mut flow, search).await;
        let status = flow.status().await;
        assert_eq!(status.as_deref(), Some("Finish or cancel this first"));
        flow.press(KeyCode::Esc).await;
    }
    assert_eq!(flow.input().await, "question");
    assert_eq!(flow.read(|app| app.ui.in_place_edit_index()).await, Some(0));
}

#[tokio::test]
async fn palette_commands_that_need_text_are_completed_in_the_input() {
    let (_dir, path) = files_to_attach();
    let mut flow = flow_with_draft("my draft").await;
    run_from_palette(&mut flow, "attach").await;
    assert_eq!(flow.input().await, "/attach ");
    assert!(flow.render().await.contains("Complete the command"));

    // Choosing another one replaces it.
    run_from_palette(&mut flow, "refine").await;
    assert_eq!(flow.input().await, "/refine ");
    flow.press(KeyCode::Esc).await;
    assert_eq!(flow.input().await, "my draft");
    assert!(!flow.render().await.contains("Complete the command"));

    run_from_palette(&mut flow, "attach").await;
    flow.type_text(&format!("{path}/notes.txt")).await;
    flow.press(KeyCode::Enter).await;
    let input = flow.input().await;
    assert!(
        input.contains("my draft") && input.contains("notes.txt]"),
        "{input}"
    );
}

#[tokio::test]
async fn palette_lists_the_settings_of_mcp_servers() {
    let mut app = create_test_app();
    let server = toml::from_str("id = \"files\"\ndisplay_name = \"My Files\"\ncommand = \"x\"");
    app.config.mcp_servers.push(server.expect("server"));
    app.mcp = crate::mcp::client::McpClientManager::from_config(&app.config);
    let mut flow = KeyFlow::new(app);

    flow.press_with(KeyCode::Char('p'), CTRL).await;
    flow.type_text("files").await;
    let (labels, _) = palette(&flow).await;
    assert_eq!(
        labels
            .iter()
            .filter(|label| label.contains("My Files"))
            .count(),
        6
    );
    flow.press(KeyCode::Esc).await;

    run_from_palette(&mut flow, "run tools my files").await;
    let is_yolo = |app: &App| app.mcp.server("files").expect("server").config.is_yolo();
    assert!(flow.read(is_yolo).await);
}

#[tokio::test]
async fn palette_fits_small_terminals() {
    let mut flow = KeyFlow::with_default_app();
    flow.press_with(KeyCode::Char('p'), CTRL).await;
    for (width, height) in [(80, 24), (30, 12), (10, 6), (3, 2)] {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        flow.update(|app| {
            terminal.draw(|frame| ui(frame, app)).expect("draw");
        })
        .await;
    }
}

#[tokio::test]
async fn chat_fades_behind_dialogs_but_not_behind_the_theme_list() {
    for (command, fades) in [("/theme", false), ("/usage", true)] {
        let mut flow = KeyFlow::with_default_app();
        let title_color = async |flow: &KeyFlow| {
            let backend = TestBackend::new(TERM_WIDTH, TERM_HEIGHT);
            let mut terminal = Terminal::new(backend).expect("test terminal");
            flow.app
                .update(|app| {
                    app.ui.theme = Theme::from_spec(&find_builtin_theme("dracula").expect("theme"));
                    terminal.draw(|f| ui(f, app)).expect("frame should render");
                })
                .await;
            terminal.backend().buffer()[(2, 0)].fg
        };
        let before = title_color(&flow).await;
        flow.type_text(command).await;
        flow.press(KeyCode::Enter).await;
        assert_eq!(title_color(&flow).await != before, fades, "{command}");
    }
}

#[tokio::test]
async fn personas_are_created_changed_and_deleted_in_their_list() {
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    let saved = || Config::load().expect("config").personas;
    let editor = |app: &App| app.edited_text().map(|text| text.text().to_string());

    // Without personas, the list only offers to create one.
    flow.type_text("/persona").await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.selected_label().await.unwrap(), "[New persona]");
    assert!(flow.render().await.contains("Enter create  Esc close"));
    flow.press(KeyCode::Enter).await;
    flow.type_text("Ada L.").await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("Writes").await;
    flow.press_with(KeyCode::Enter, KeyModifiers::ALT).await;
    flow.type_text("programs").await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.status().await.unwrap(), "Saved persona: Ada L.");
    let ada = Persona {
        id: "ada-l".into(),
        display_name: "Ada L.".into(),
        bio: Some("Writes\nprograms".into()),
    };
    assert_eq!(saved(), [ada]);

    assert!(flow.render().await.contains("F2 edit"));

    // It is selected, so that Enter turns it on. Alt+Enter makes it the default.
    assert_eq!(flow.selected_label().await.unwrap(), "Ada L. (ada-l)");
    flow.press_with(KeyCode::Enter, KeyModifiers::ALT).await;
    assert_eq!(
        flow.read(|app| app.ui.user_display_name.clone()).await,
        "Ada L."
    );

    // Changes apply to the active one and to defaults.
    flow.type_text("/persona").await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::F(2)).await;
    flow.type_text("!").await;
    flow.press(KeyCode::Up).await;
    flow.press(KeyCode::BackTab).await;
    assert_eq!(flow.read(editor).await.unwrap(), "ada-l");
    flow.type_text(" x").await;
    flow.press(KeyCode::Enter).await;
    assert!(flow.render().await.contains("Enter an ID without spaces"));
    for _ in 0..7 {
        flow.press(KeyCode::Backspace).await;
    }
    flow.type_text("off").await;
    flow.press(KeyCode::Enter).await;
    assert!(flow.render().await.contains("'off' is in use already"));
    flow.type_text("ice").await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.status().await.unwrap(), "Saved persona: Ada L.!");
    assert_eq!(saved()[0].id, "office");
    flow.read(|app| {
        let active = app.persona_manager.get_active_persona().unwrap();
        assert_eq!(
            (active.id.as_str(), active.display_name.as_str()),
            ("office", "Ada L.!")
        );
        assert_eq!(app.ui.user_display_name, "Ada L.!");
        let (provider, model) = (&app.session.provider_name, &app.session.model);
        let default = app
            .persona_manager
            .get_default_for_provider_model(provider, model);
        assert_eq!(default, Some("office"));
    })
    .await;

    // Esc goes back to the list, and deleting takes a second Ctrl+D.
    flow.press(KeyCode::F(2)).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert!(flow.render().await.contains("Delete this persona?"));
    flow.press(KeyCode::Esc).await;
    flow.press(KeyCode::Esc).await;
    assert_eq!(flow.selected_label().await.unwrap(), "Ada L.! (office)*");
    flow.press(KeyCode::F(2)).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert_eq!(flow.status().await.unwrap(), "Deleted persona: office");
    assert_eq!(flow.selected_label().await.unwrap(), "[New persona]");
    assert_eq!(
        flow.read(|app| app.ui.user_display_name.clone()).await,
        "You"
    );
    let config = Config::load().expect("config");
    assert!(config.personas.is_empty() && config.default_personas.is_empty());
}

#[tokio::test]
async fn providers_are_added_changed_and_deleted_in_their_list() {
    use crate::api::adapters::AdapterKind;
    use crate::auth::AuthManager;
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    let saved = || Config::load().expect("config").custom_providers;
    let key = |id: &str| {
        let auth = AuthManager::new().expect("auth");
        auth.get_token(id).expect("keyring")
    };

    flow.type_text("/provider").await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::End).await;
    assert_eq!(flow.selected_label().await.unwrap(), "[New provider]");
    flow.press(KeyCode::Enter).await;
    flow.type_text("other").await;
    let screen = flow.render().await;
    assert!(screen.contains("Address") && screen.contains("▸ More settings"));
    flow.press(KeyCode::Enter).await;
    flow.type_text("Form Test").await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("https://form.example/v1/").await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::Right).await;
    flow.press(KeyCode::Right).await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("first-key").await;
    assert!(!flow.render().await.contains("first-key"));
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    assert_eq!(flow.status().await.unwrap(), "Saved provider: Form Test");
    let provider = saved().remove(0);
    assert_eq!(provider.id, "form-test");
    assert_eq!(provider.base_url, "https://form.example/v1");
    assert_eq!(provider.adapter, AdapterKind::AnthropicMessages);
    assert_eq!(provider.mode.as_deref(), Some("anthropic"));
    assert_eq!(key("form-test").as_deref(), Some("first-key"));
    let config = toml::to_string(&Config::load().unwrap()).unwrap();
    assert!(!config.contains("first-key"));

    // The one in use takes over changes, and can't be deleted.
    flow.update(|app| app.session.provider_name = "form-test".into())
        .await;
    assert_eq!(flow.selected_label().await.unwrap(), "Form Test (custom)");
    flow.press(KeyCode::F(2)).await;
    let screen = flow.render().await;
    assert!(screen.contains("You are using this provider") && !screen.contains("Ctrl+D"));
    flow.type_text("!").await;
    for _ in 0..3 {
        flow.press(KeyCode::Down).await;
    }
    flow.type_text("second-key").await;
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    flow.read(|app| {
        assert_eq!(app.session.api_key, "second-key");
        assert_eq!(app.session.provider_display_name, "Form Test!");
        assert_eq!(app.session.base_url, "https://form.example/v1");
        assert_eq!(app.config.custom_providers[0].display_name, "Form Test!");
    })
    .await;

    flow.update(|app| app.session.provider_name = "another".into())
        .await;
    flow.press(KeyCode::F(2)).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert_eq!(flow.status().await.unwrap(), "Deleted provider: Form Test!");
    assert!(saved().is_empty());
    assert_eq!(key("form-test"), None);
}

#[tokio::test]
async fn mcp_servers_are_added_changed_and_deleted_in_their_list() {
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    let saved = || Config::load().expect("config").mcp_servers;

    flow.type_text("/mcp").await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.selected_label().await.unwrap(), "[New MCP server]");
    flow.press(KeyCode::Enter).await;
    flow.type_text("Form Test").await;
    flow.press(KeyCode::Enter).await;
    let screen = flow.render().await;
    assert!(screen.contains("Address") && !screen.contains("Command"));
    flow.press(KeyCode::Enter).await;
    flow.type_text("https://form.example/mcp").await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::Right).await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("first-token").await;
    assert!(!flow.render().await.contains("first-token"));
    flow.press_with(KeyCode::Char('s'), CTRL).await;

    // It connects right away, and the list says how that is going.
    assert_eq!(flow.commands.pop(), Some("RefreshMcp"));
    assert!(flow.render().await.contains("connecting"));
    let server = saved().remove(0);
    assert_eq!(server.id, "form-test");
    assert_eq!(server.base_url.as_deref(), Some("https://form.example/mcp"));
    assert_eq!(server.enabled, Some(true));
    let config = toml::to_string(&Config::load().unwrap()).unwrap();
    assert!(!config.contains("first-token"));
    let finish = |app: &mut App, error: Option<&str>| {
        let mut server = app.mcp.server("form-test").expect("server").clone();
        server.connected = error.is_none();
        server.last_error = error.map(str::to_owned);
        let action = crate::app::StreamingAction::McpRefreshCompleted {
            setup: None,
            server: Some(Box::new(server)),
        };
        let ctx = AppActionContext::default();
        crate::app::apply_actions(
            app,
            [crate::app::actions::AppActionEnvelope {
                action: action.into(),
                context: ctx,
            }],
        );
    };
    flow.update(|app| finish(app, Some("no such host"))).await;
    let screen = flow.render().await;
    assert!(screen.contains("error") && screen.contains("no such host"));
    flow.press_with(KeyCode::Char('o'), CTRL).await;
    let screen = flow.render().await;
    assert!(screen.contains("reload") && screen.contains("no such host"));
    flow.press(KeyCode::Esc).await;
    flow.update(|app| finish(app, None)).await;
    assert_eq!(flow.status().await.unwrap(), "Connected to Form Test");
    assert!(flow.read(|app| app.ui.messages.is_empty()).await);

    // A name has nothing to do with the connection, unlike the address.
    flow.press(KeyCode::F(2)).await;
    flow.type_text("!").await;
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    assert_eq!(flow.commands.pop(), None);
    assert_eq!(flow.status().await.unwrap(), "Saved MCP server: Form Test!");
    assert!(flow.render().await.contains("connected"));
    flow.press(KeyCode::F(2)).await;
    flow.press(KeyCode::Down).await;
    flow.press(KeyCode::Down).await;
    flow.type_text("2").await;
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    assert_eq!(flow.commands.pop(), Some("RefreshMcp"));

    // The details follow along, and lead back to the list.
    flow.update(|app| finish(app, None)).await;
    flow.press(KeyCode::Enter).await;
    assert!(flow.render().await.contains("has no tools"));
    flow.press(KeyCode::Char('r')).await;
    assert_eq!(flow.commands.pop(), Some("RefreshMcp"));
    flow.update(|app| finish(app, Some("went away"))).await;
    assert!(flow.render().await.contains("went away"));
    flow.press(KeyCode::Esc).await;
    assert_eq!(flow.selected_label().await.unwrap(), "Form Test!");

    // Space works in both.
    flow.press(KeyCode::Char(' ')).await;
    assert_eq!(flow.status().await.unwrap(), "Turned off Form Test!");
    assert_eq!(saved()[0].enabled, Some(false));
    let screen = flow.render().await;
    assert!(screen.contains("turn on") && !screen.contains("went away"));
    flow.press(KeyCode::Enter).await;
    assert!(!flow.render().await.contains("reload"));
    flow.press(KeyCode::Char(' ')).await;
    assert_eq!(flow.commands.pop(), Some("RefreshMcp"));
    assert_eq!(saved()[0].enabled, Some(true));
    assert!(flow.render().await.contains("connecting"));
    assert!(flow.read(|app| app.ui.messages.is_empty()).await);
    flow.press(KeyCode::Esc).await;
    flow.press(KeyCode::F(2)).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert_eq!(
        flow.status().await.unwrap(),
        "Deleted MCP server: Form Test!"
    );
    assert!(saved().is_empty());
    assert!(flow.read(|app| app.mcp.servers().next().is_none()).await);
}

#[tokio::test]
async fn built_in_presets_can_be_changed_and_restored() {
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    let ids = || -> Vec<String> {
        let config = Config::load().expect("config");
        config.presets.into_iter().map(|preset| preset.id).collect()
    };
    let active = |app: &App| app.preset_manager.get_active_preset().cloned();

    flow.type_text("/preset short").await;
    flow.press(KeyCode::Enter).await;
    let original = flow.read(active).await.expect("built-in presets");

    // The entry for a new one isn't in the way of a search.
    flow.type_text("/preset").await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("casual").await;
    let labels = |app: &App| -> Vec<String> {
        let items = app.picker_state().unwrap().items.iter();
        items.map(|item| item.label.clone()).collect()
    };
    assert_eq!(flow.read(labels).await, ["[Turn off preset]", "casual"]);
    flow.type_text("???").await;
    assert_eq!(
        flow.read(labels).await,
        ["[Turn off preset]", "[New preset]"]
    );
    flow.press(KeyCode::Esc).await;

    // Another ID makes a copy.
    flow.type_text("/preset").await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::F(2)).await;
    assert!(flow.render().await.contains("comes with Chabeau"));
    flow.type_text("er").await;
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    assert_eq!(flow.status().await.unwrap(), "Saved preset: shorter");
    assert_eq!(flow.read(active).await, Some(original.clone()));

    flow.press(KeyCode::Up).await;
    assert_eq!(flow.selected_label().await.unwrap(), "short");
    flow.press(KeyCode::F(2)).await;
    flow.press(KeyCode::Tab).await;
    flow.press_with(KeyCode::Char('x'), CTRL).await;
    flow.press(KeyCode::Char('a')).await;
    flow.type_text("Be brief.").await;
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    assert_eq!(ids(), ["shorter", "short"]);
    assert_eq!(flow.read(active).await.unwrap().pre, "Be brief.");

    flow.press(KeyCode::F(2)).await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert!(flow.render().await.contains("restore the original?"));
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert_eq!(flow.status().await.unwrap(), "Restored preset: short");
    assert_eq!(ids(), ["shorter"]);
    assert_eq!(flow.read(active).await, Some(original));
}

#[tokio::test]
async fn the_form_stays_if_a_persona_cannot_be_saved() {
    let config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    flow.press_with(KeyCode::Char('p'), CTRL).await;
    flow.type_text("new persona").await;
    flow.press(KeyCode::Enter).await;
    flow.type_text("Ada").await;
    let path = config.config_root().join("chabeau/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "broken = [").unwrap();
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    let screen = flow.render().await;
    assert!(
        screen.contains("Couldn't save") && screen.contains("Ada"),
        "{screen}"
    );
    flow.press(KeyCode::Esc).await;
    assert!(flow.render().await.contains("Discard your changes?"));

    std::fs::write(&path, "").unwrap();
    flow.press(KeyCode::Enter).await;
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    assert_eq!(Config::load().unwrap().personas[0].id, "ada");
}

/// The state of a first start, where Chabeau knows no provider.
async fn start_without_providers(flow: &mut KeyFlow) {
    crate::auth::clear_test_tokens();
    flow.update(|app| {
        app.picker.startup_requires_provider = true;
        app.session.model.clear();
        app.session.provider_name.clear();
        let job = app.provider_picker_job();
        app.run_job_inline(job, AppActionContext::default());
    })
    .await;
}

#[tokio::test]
async fn the_first_start_leads_to_a_provider_and_its_models() {
    use crate::app::PickerAction;
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    start_without_providers(&mut flow).await;
    let screen = flow.render().await;
    assert!(
        screen.contains("Welcome to Chabeau") && screen.contains("Esc quit"),
        "{screen}"
    );

    flow.type_text("Groq").await;
    flow.press(KeyCode::Tab).await;
    flow.type_text("first-key").await;
    flow.press_with(KeyCode::Char('s'), CTRL).await;
    assert_eq!(flow.commands.pop(), Some("LoadModelPicker"));
    flow.read(|app| {
        assert_eq!(app.session.provider_name, "groq");
        assert_eq!(app.session.api_key, "first-key");
    })
    .await;

    // A wrong key can be corrected.
    let fail = |app: &mut App| {
        let error = "Unauthorized".to_owned();
        let action = PickerAction::ModelPickerLoadFailed { error }.into();
        let context = AppActionContext::default();
        crate::app::apply_actions(
            app,
            [crate::app::actions::AppActionEnvelope { action, context }],
        );
    };
    flow.update(fail).await;
    assert!(flow.render().await.contains("Unauthorized"));
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert!(flow.render().await.contains("Edit Groq"));
    flow.type_text("second-key").await;
    flow.press(KeyCode::Enter).await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.commands.pop(), Some("LoadModelPicker"));
    let key = flow.read(|app| app.session.api_key.clone()).await;
    assert_eq!(key, "second-key");

    // Some servers have no list of models.
    flow.update(fail).await;
    flow.type_text("my-model").await;
    flow.press(KeyCode::Enter).await;
    flow.read(|app| {
        assert_eq!(app.session.model, "my-model");
        assert!(!app.forms.is_open() && app.active_picker().is_none());
        assert!(!app.picker.startup_requires_model);
    })
    .await;
    flow.update(fail).await;
    assert!(!flow.read(|app| app.forms.is_open()).await, "not needed");
}

#[tokio::test]
async fn closing_the_first_form_quits() {
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    start_without_providers(&mut flow).await;
    flow.press(KeyCode::Esc).await;
    assert!(flow.read(|app| app.ui.exit_requested).await);
}

#[tokio::test]
async fn a_default_provider_without_a_key_asks_for_it() {
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| app.picker.startup_edit_provider = Some("groq".into()))
        .await;
    start_without_providers(&mut flow).await;
    let screen = flow.render().await;
    assert!(screen.contains("Edit Groq") && screen.contains("There is no API key"));
    flow.type_text("new-key").await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(flow.commands.pop(), Some("LoadModelPicker"));
}

#[tokio::test]
async fn character_cards_are_imported_in_their_list() {
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut flow = KeyFlow::with_default_app();
    let card = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/hypatia.json");

    flow.type_text("/character").await;
    flow.press(KeyCode::Enter).await;
    assert_eq!(
        flow.selected_label().await.unwrap(),
        "[Import character card]"
    );
    flow.press(KeyCode::Enter).await;
    flow.type_text("/no/such card.json").await;
    flow.press(KeyCode::Enter).await;
    assert!(flow.render().await.contains("no file"));
    flow.press_with(KeyCode::Char('a'), CTRL).await;
    flow.press_with(KeyCode::Char('k'), CTRL).await;
    flow.type_text(card).await;
    flow.press(KeyCode::Enter).await;
    let status = flow.status().await.unwrap();
    assert!(
        status.starts_with("Imported character: Hypatia"),
        "{status}"
    );
    assert!(flow.selected_label().await.unwrap().contains("Hypatia"));

    // Replacing one takes a decision.
    flow.press(KeyCode::End).await;
    flow.press(KeyCode::Enter).await;
    flow.type_text(card).await;
    flow.press(KeyCode::Enter).await;
    assert!(flow.render().await.contains("You already have a card"));
    flow.press(KeyCode::Tab).await;
    flow.press(KeyCode::Char(' ')).await;
    flow.press(KeyCode::Enter).await;
    assert!(!flow.read(|app| app.forms.is_open()).await);
}

#[tokio::test]
async fn the_key_for_web_searches_is_set_and_removed_in_the_tools_list() {
    let _config = crate::utils::test_utils::TestConfigEnv::new();
    let mut env = crate::utils::test_utils::TestEnvVarGuard::new();
    env.remove_var("BRAVE_SEARCH_API_KEY");
    env.remove_var("BRAVE_API_KEY");
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| {
        app.open_tools_picker();
        app.picker.select("fetch_url");
    })
    .await;

    flow.press(KeyCode::F(2)).await;
    assert!(!flow.read(|app| app.forms.is_open()).await, "no settings");
    flow.update(|app| app.picker.select("web_search")).await;
    assert!(flow.render().await.contains("F2 search key"));

    flow.press(KeyCode::F(2)).await;
    flow.press(KeyCode::Enter).await;
    assert!(flow.read(|app| app.forms.is_open()).await, "needs a key");
    flow.type_text("my-search-key").await;
    assert!(!flow.render().await.contains("my-search-key"));
    flow.press(KeyCode::Enter).await;
    let status = flow.status().await;
    assert_eq!(status.as_deref(), Some("Saved key for Brave Search"));
    assert_eq!(
        flow.read(|app| app.current_picker_mode()).await,
        Some(crate::app::PickerMode::Tools)
    );

    // A stored key stays, unless its removal is confirmed.
    flow.update(|app| app.open_search_form_with_stored_key())
        .await;
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    assert!(flow.render().await.contains("Remove the stored API key?"));
    assert!(flow.read(|app| app.forms.is_open()).await);
    flow.press_with(KeyCode::Char('d'), CTRL).await;
    let status = flow.status().await;
    assert_eq!(status.as_deref(), Some("Removed key for Brave Search"));

    env.set_var("BRAVE_API_KEY", "from-env");
    flow.press(KeyCode::F(2)).await;
    assert!(flow.render().await.contains("BRAVE_API_KEY is used"));
}

#[tokio::test]
async fn ctrl_n_repeats_the_last_refinement_if_there_is_one() {
    let mut flow = flow_with_two_turns().await;
    flow.press_with(KeyCode::Char('n'), CTRL).await;
    let status = flow.status().await;
    assert_eq!(
        status.as_deref(),
        Some("No refine prompt yet (/refine <prompt>).")
    );

    flow.update(|app| app.session.last_refine_prompt = Some("Shorter".into()))
        .await;
    flow.press_with(KeyCode::Char('n'), CTRL).await;
    assert_eq!(flow.commands, ["SpawnStream"]);

    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| app.session.last_refine_prompt = Some("Shorter".into()))
        .await;
    flow.press_with(KeyCode::Char('n'), CTRL).await;
    let status = flow.status().await;
    assert_eq!(status.as_deref(), Some("No previous message to refine."));
}

#[tokio::test]
async fn arrow_keys_scroll_the_focused_transcript_sideways() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| app.ui.set_input_text("hi".into())).await;
    flow.press(KeyCode::Right).await;
    let state = |app: &App| (app.ui.input().cursor(), app.ui.horizontal_scroll_offset);
    assert_eq!(flow.read(state).await, (2, 1));
}

#[tokio::test]
async fn ctrl_l_clears_the_status_and_f4_toggles_compose_mode() {
    let mut flow = KeyFlow::with_default_app();
    flow.update(|app| app.conversation().set_status("Busy"))
        .await;
    flow.press_with(KeyCode::Char('l'), CTRL).await;
    assert_eq!(flow.status().await, None);

    for is_on in [true, false] {
        flow.press(KeyCode::F(4)).await;
        assert_eq!(flow.read(|app| app.ui.compose_mode).await, is_on);
    }
}

#[tokio::test]
async fn esc_ends_prompts_edits_and_requests() {
    let mut flow = flow_with_two_turns().await;
    flow.update(|app| {
        app.ui
            .start_file_prompt_save_block("snippet.rs".into(), "fn main() {}".into())
    })
    .await;
    flow.press(KeyCode::Esc).await;
    assert!(flow.read(|app| app.ui.file_prompt().is_none()).await);
    assert_eq!(flow.input().await, "");

    flow.update(|app| {
        app.ui.start_in_place_edit(0);
        app.ui.set_input_text("editing".into());
    })
    .await;
    flow.press(KeyCode::Esc).await;
    assert!(
        flow.read(|app| app.ui.in_place_edit_index().is_none())
            .await
    );
    assert_eq!(flow.input().await, "");

    let start_stream = |app: &mut App| {
        app.conversation().start_new_stream();
    };
    let start_mcp = |app: &mut App| {
        app.begin_mcp_operation();
    };
    for start in [start_stream as fn(&mut App), start_mcp] {
        flow.update(|app| {
            start(app);
            assert!(app.has_interruptible_activity());
        })
        .await;
        flow.press(KeyCode::Esc).await;
        flow.read(|app| {
            assert!(!app.has_interruptible_activity() && !app.ui.is_streaming);
            assert!(app.session.stream_cancel_token.is_none());
            assert!(app.ui.stream_interrupted);
        })
        .await;
    }
}
