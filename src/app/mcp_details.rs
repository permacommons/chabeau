//! The window with everything about an MCP server: its state, tools, resources, prompts and
//! instructions. It is put together from the state of the server whenever it is drawn, so it
//! follows along while the server connects.

use super::mcp_forms::place_of;
use super::{App, AppCommand};
use crate::core::message::AppMessageKind;
use crate::core::text_wrapping::TextWrapper;
use crate::mcp::client::McpServerState;
use crate::ui::theme::Theme;
use crate::utils::text::collapse_whitespace;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// Longer descriptions are only copied in full.
const MAX_DESCRIPTION_LINES: usize = 3;
/// Descriptions go below the names if there is less space than this.
const MIN_TABLE_WIDTH: usize = 60;
const NOT_USED: &str = "not used";

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tone {
    Muted,
    Warning,
    Error,
}

#[derive(Debug)]
struct Item {
    name: String,
    note: Option<&'static str>,
    description: String,
}

#[derive(Debug)]
struct Section {
    title: String,
    items: Vec<Item>,
}

#[derive(Debug)]
pub(crate) struct McpDetails {
    summary: Vec<(Tone, String)>,
    sections: Vec<Section>,
    /// The heading and the text.
    instructions: Option<(&'static str, String)>,
}

impl App {
    /// Opens the window for a server, and connects if that hasn't happened yet.
    pub(crate) fn open_mcp_details(&mut self, id: &str) -> Option<AppCommand> {
        let server = self.mcp.server(id)?;
        let is_new = !server.connected && self.mcp_server_status(server) == "not connected";
        let (id, name) = (server.config.id.clone(), server.config.display_name.clone());
        self.inspect.open_mcp_server(name, id.clone());
        self.conversation().clear_status();
        is_new.then(|| self.connect_mcp_server(&id)).flatten()
    }

    /// The server whose window is open.
    pub(crate) fn inspected_mcp_server(&self) -> Option<&McpServerState> {
        self.mcp.server(self.inspect_state()?.mcp_server.as_ref()?)
    }

    pub(crate) fn mcp_details(&self, server: &McpServerState) -> McpDetails {
        let config = &server.config;
        let version = server.negotiated_protocol_version.as_ref();
        let parts = [
            Some(self.mcp_server_status(server).to_owned()),
            version.map(|version| format!("MCP {version}")),
            config
                .is_yolo()
                .then(|| "runs tools without asking".to_owned()),
            Some(place_of(config)),
        ];
        let parts: Vec<_> = parts.into_iter().flatten().collect();
        let mut summary = vec![(Tone::Muted, parts.join(" • "))];
        if self.session.mcp_disabled {
            let text = "MCP is off for this session.".to_owned();
            summary.push((Tone::Warning, text));
        }
        let error = server.last_error.clone();
        summary.extend(error.map(|error| (Tone::Error, error)));
        let warning = server.too_many_tools_warning();
        summary.extend(warning.map(|warning| (Tone::Warning, warning)));
        for (tool, error) in server.disabled_tool_validation_entries() {
            let text = format!("Chabeau can't check the arguments of {tool}: {error}");
            summary.push((Tone::Warning, text));
        }

        let sections = sections(server);
        let instructions = server.instructions().map(|text| {
            let title = match config.sends_instructions() {
                true => "Instructions for models",
                false => "Instructions for models (turned off)",
            };
            (title, text.to_owned())
        });
        if server.connected && sections.is_empty() && instructions.is_none() {
            let text = "This server has no tools, resources or prompts.".to_owned();
            summary.push((Tone::Muted, text));
        }
        McpDetails {
            summary,
            sections,
            instructions,
        }
    }
}

fn sections(server: &McpServerState) -> Vec<Section> {
    fn describe(texts: [&Option<String>; 2]) -> String {
        let texts = texts.into_iter().flatten();
        let mut texts = texts.map(|text| collapse_whitespace(text));
        texts.find(|text| !text.is_empty()).unwrap_or_default()
    }
    let item = |name: &str, description| Item {
        name: name.to_owned(),
        note: None,
        description,
    };

    let used: Vec<_> = server.offered_tools().map(|tool| &tool.name).collect();
    let tools = server.cached_tools.iter().flat_map(|list| &list.tools);
    let tools: Vec<_> = tools
        .map(|tool| Item {
            note: match used.contains(&&tool.name) {
                true => tool.hint().map(|hint| hint.label()),
                false => Some(NOT_USED),
            },
            ..item(&tool.name, describe([&tool.description, &tool.title]))
        })
        .collect();
    let lists = server.cached_resources.iter();
    let resources = lists.flat_map(|list| &list.resources).map(|it| {
        let name = Some(it.name.clone());
        let title = describe([&it.title, &name]);
        item(&it.uri, describe([&it.description, &Some(title)]))
    });
    let lists = server.cached_resource_templates.iter();
    let templates = lists.flat_map(|list| &list.resource_templates).map(|it| {
        let name = Some(it.name.clone());
        let title = describe([&it.title, &name]);
        item(&it.uri_template, describe([&it.description, &Some(title)]))
    });
    let lists = server.cached_prompts.iter();
    let prompts = lists.flat_map(|list| &list.prompts).map(|it| {
        let command = format!("/{}:{}", server.config.id, it.name);
        item(&command, describe([&it.description, &it.title]))
    });

    let tools_title = match tools.len() {
        all if all == used.len() => format!("Tools ({all})"),
        all => format!("Tools ({} of {all})", used.len()),
    };
    let titled = |title: &str, items: Vec<Item>| Section {
        title: format!("{title} ({})", items.len()),
        items,
    };
    let sections = [
        Section {
            title: tools_title,
            items: tools,
        },
        titled("Resources", resources.collect()),
        titled("Resource templates", templates.collect()),
        titled("Prompts", prompts.collect()),
    ];
    let sections = sections.into_iter();
    sections.filter(|it| !it.items.is_empty()).collect()
}

impl McpDetails {
    pub(crate) fn lines(&self, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let width = width.max(1);
        let add_text = |lines: &mut Vec<_>, text: &str, style| {
            let wrapped = TextWrapper::wrap_lines(text, width, usize::MAX).into_iter();
            lines.extend(wrapped.map(|line| Line::styled(line, style)));
        };
        let text = theme.assistant_text_style;
        let title = text.add_modifier(Modifier::BOLD);
        let mut lines = Vec::new();
        for (tone, text) in &self.summary {
            let style = match tone {
                Tone::Muted => theme.dialog.muted,
                Tone::Warning => theme.app_messages.style(AppMessageKind::Warning).text_style,
                Tone::Error => theme.error_text_style,
            };
            add_text(&mut lines, text, style);
        }
        for section in &self.sections {
            lines.push(Line::default());
            add_text(&mut lines, &section.title, title);
            section.add_lines(&mut lines, width, text, theme.dialog.muted);
        }
        if let Some((heading, instructions)) = &self.instructions {
            lines.push(Line::default());
            add_text(&mut lines, heading, title);
            add_text(&mut lines, instructions, text);
        }
        lines
    }

    /// Everything as plain text, with complete descriptions.
    pub(crate) fn text(&self) -> String {
        let mut parts: Vec<_> = self.summary.iter().map(|(_, text)| text.clone()).collect();
        for section in &self.sections {
            parts.push(format!("\n{}", section.title));
            for item in &section.items {
                let note = item.note.map(|note| format!(" ({note})"));
                let mut line = format!("- {}{}", item.name, note.unwrap_or_default());
                if !item.description.is_empty() {
                    line.push_str(&format!(": {}", item.description));
                }
                parts.push(line);
            }
        }
        if let Some((title, text)) = &self.instructions {
            parts.push(format!("\n{title}\n{text}"));
        }
        parts.join("\n")
    }
}

impl Section {
    /// Adds a table of names, notes and descriptions, or a list if that doesn't fit.
    fn add_lines(
        &self,
        lines: &mut Vec<Line<'static>>,
        width: usize,
        name_style: Style,
        muted: Style,
    ) {
        const INDENT: &str = "  ";
        const GAP: usize = 2;
        let is_table = width >= MIN_TABLE_WIDTH;
        let names = self.items.iter().map(|item| item.name.width());
        // A few long names shouldn't take the space from all descriptions.
        let name_width = names.filter(|name| *name <= width / 3).max().unwrap_or(0);
        let notes = self.items.iter().filter_map(|item| item.note);
        let note_width = notes.map(|note| note.len() + GAP).max().unwrap_or(0);
        let column = match is_table {
            true if name_width > 0 => INDENT.len() + name_width + GAP + note_width,
            _ => 2 * INDENT.len(),
        };

        for item in &self.items {
            let style = match item.note {
                Some(NOT_USED) => muted,
                _ => name_style,
            };
            let room = width.saturating_sub(column).max(1);
            let texts = TextWrapper::wrap_lines(&item.description, room, MAX_DESCRIPTION_LINES);
            let mut texts = texts.into_iter();
            let note = item.note.unwrap_or_default();
            if is_table && item.name.width() <= name_width {
                let name = format!("{INDENT}{:name_width$}", item.name);
                let gap = " ".repeat(GAP);
                lines.push(Line::from(vec![
                    Span::styled(name, style),
                    Span::styled(format!("{gap}{note:note_width$}"), muted),
                    Span::styled(texts.next().unwrap_or_default(), muted),
                ]));
            } else {
                let room = width.saturating_sub(INDENT.len()).max(1);
                let name = TextWrapper::wrap_lines(&item.name, room, usize::MAX);
                let name = name.into_iter();
                lines.extend(name.map(|name| Line::styled(format!("{INDENT}{name}"), style)));
                if let (Some(last), false) = (lines.last_mut(), note.is_empty()) {
                    if last.width() + GAP + note.len() <= width {
                        last.push_span(Span::styled(format!("  {note}"), muted));
                    } else {
                        lines.push(Line::styled(format!("{INDENT}{INDENT}{note}"), muted));
                    }
                }
            }
            let indent = " ".repeat(column);
            lines.extend(texts.map(|text| Line::styled(format!("{indent}{text}"), muted)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::Config;
    use crate::utils::test_utils::{create_test_app, test_mcp_server};

    fn app() -> App {
        let mut app = create_test_app();
        app.config.mcp_servers = vec![test_mcp_server("alpha")];
        app.mcp = crate::mcp::client::McpClientManager::from_config(&Config {
            mcp_servers: app.config.mcp_servers.clone(),
            ..Config::default()
        });
        let server = app.mcp.server_mut("alpha").unwrap();
        let details = serde_json::json!({
            "protocolVersion": "2025-11-25", "capabilities": {"tools": {}},
            "instructions": "Be nice.\n# Now", "serverInfo": {"name": "a", "version": "1"},
        });
        server.server_details = Some(serde_json::from_value(details).unwrap());
        let tools = serde_json::json!({"tools": [
            {"name": "read", "inputSchema": {}, "description": "Reads\n  a file. ".repeat(20),
             "annotations": {"readOnlyHint": true}},
            {"name": "other", "inputSchema": {}},
        ]});
        server.set_cached_tools(crate::mcp::tools::McpToolList::parse(&tools).unwrap());
        let resources = serde_json::json!({"resources": [
            {"name": "Guide", "uri": format!("demo://{}", "long/".repeat(12))}
        ]});
        server.cached_resources = Some(serde_json::from_value(resources).unwrap());
        let prompts = serde_json::json!({"prompts": [{"name": "greet", "title": "Greeting"}]});
        server.cached_prompts = Some(serde_json::from_value(prompts).unwrap());
        server.connected = true;
        app
    }

    fn details(app: &App) -> McpDetails {
        app.mcp_details(app.mcp.server("alpha").unwrap())
    }

    fn lines(app: &App, width: usize) -> Vec<String> {
        let lines = details(app).lines(width, &app.ui.theme);
        assert!(lines.iter().all(|line| line.width() <= width));
        lines.iter().map(Line::to_string).collect()
    }

    #[test]
    fn descriptions_are_in_a_column_if_there_is_space() {
        let app = app();
        let wide = lines(&app, 80);
        let start = wide.iter().position(|line| line == "Tools (2)").unwrap();
        assert!(wide[0].starts_with("connected • "));
        assert!(wide[start + 1].starts_with("  read   read-only  Reads a file. Reads"));
        assert!(
            wide[start + 3].starts_with("                    ") && wide[start + 3].ends_with('…')
        );
        assert_eq!(wide[start + 4].trim_end(), "  other");
        assert!(wide.contains(&"    Guide".to_owned()));
        assert!(wide.iter().any(|line| line == "  /alpha:greet  Greeting"));
        assert!(wide.ends_with(&["Be nice.".to_owned(), "# Now".to_owned()]));

        let narrow = lines(&app, 30);
        assert!(narrow.contains(&"  read  read-only".to_owned()));
        assert!(narrow.contains(&"    Guide".to_owned()));
        details(&app).lines(1, &app.ui.theme);
    }

    #[test]
    fn copies_have_complete_descriptions() {
        let text = details(&app()).text();
        let description = "Reads a file. ".repeat(20);
        assert!(text.contains(&format!("- read (read-only): {}\n", description.trim())));
        assert!(text.contains("\n- other\n") && text.ends_with("Be nice.\n# Now"));
    }

    #[test]
    fn problems_and_restrictions_are_shown() {
        let mut app = app();
        let server = app.mcp.server_mut("alpha").unwrap();
        server.config.allowed_tools = Some(vec!["read".into()]);
        server.config.instructions = Some(false);
        server.last_error = Some("no such host".into());
        server.cached_tool_validators.insert(
            "read".into(),
            crate::mcp::client::CachedToolSchemaValidator {
                validator: None,
                compile_error: Some("bad schema".into()),
            },
        );
        let text = details(&app).text();
        for part in [
            "\nno such host\n",
            "can't check the arguments of read: bad schema",
            "Tools (1 of 2)",
            "- other (not used)",
            "(turned off)",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }

        let server = app.mcp.server_mut("alpha").unwrap();
        server.clear_runtime_state();
        server.connected = true;
        assert!(details(&app).text().contains("has no tools"));
    }

    #[test]
    fn opening_the_window_connects_only_if_necessary() {
        let mut app = app();
        assert!(app.open_mcp_details("alpha").is_none());
        app.mcp.server_mut("alpha").unwrap().clear_runtime_state();
        let command = app.open_mcp_details("ALPHA");
        assert!(matches!(command, Some(AppCommand::RefreshMcp { .. })));
        assert!(app.open_mcp_details("alpha").is_none(), "under way");
        assert_eq!(app.inspected_mcp_server().unwrap().config.id, "alpha");
        assert!(app.ui.messages.is_empty());
    }
}
