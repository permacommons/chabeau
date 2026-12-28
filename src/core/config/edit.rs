//! Writes changed settings into an existing config file. Everything else in it stays as it
//! is, including comments, layout and keys that Chabeau doesn't know.

use toml_edit::{Decor, DocumentMut, Item, RawString, Table, TableLike};

use super::data::Config;

/// Other names under which entries of a list can have a setting, and the usual ones.
const ALIASES: [(&str, &str, &str); 3] = [
    ("custom_providers", "mode", "auth_mode"),
    ("custom_providers", "adapter", "api_protocol"),
    ("personas", "name", "display_name"),
];

/// Returns the contents of the file with the settings of `config`, or `None` if they can't
/// be put into it.
pub(super) fn update(contents: &str, config: &Config) -> Option<String> {
    let old: Config = toml::from_str(contents).ok()?;
    let mut document: DocumentMut = contents.parse().ok()?;
    let mut comments = Vec::new();
    merge(
        document.as_table_mut(),
        to_document(&old)?.as_table(),
        to_document(config)?.as_table(),
        -1,
        &mut comments,
    );
    comments.sort_by_key(|comment: &Comment| comment.position);
    // The last one goes first, as each is put before what is already there.
    for comment in comments.into_iter().rev() {
        comment.put_back(&mut document);
    }
    let mut updated = document.to_string();
    if contents.is_empty() {
        updated = updated.trim_start().to_string();
    }

    let written: Config = toml::from_str(&updated).ok()?;
    (comparable(written) == comparable(config.clone())).then_some(updated)
}

fn to_document(config: &Config) -> Option<DocumentMut> {
    toml::to_string_pretty(config).ok()?.parse().ok()
}

/// The settings in a form in which the order of providers and other lists doesn't matter.
fn comparable(mut config: Config) -> Option<toml::Value> {
    config.custom_providers.sort_by(|a, b| a.id.cmp(&b.id));
    config.custom_themes.sort_by(|a, b| a.id.cmp(&b.id));
    config.personas.sort_by(|a, b| a.id.cmp(&b.id));
    config.presets.sort_by(|a, b| a.id.cmp(&b.id));
    config.mcp_servers.sort_by(|a, b| a.id.cmp(&b.id));
    toml::Value::try_from(config).ok()
}

/// A comment above something that was removed, which may be about more than that.
struct Comment {
    text: String,
    /// The position in the file of the table that it was in or above.
    position: isize,
}

impl Comment {
    fn put_back(self, document: &mut DocumentMut) {
        let mut next = None;
        find_next_table(document.as_table(), self.position, &mut next);
        let is_placed = next.is_some_and(|position| {
            with_table(document.as_table_mut(), position, &mut |table| {
                prepend(table.decor_mut(), &self.text);
            })
        });
        if !is_placed {
            let trailing = document.trailing().as_str().unwrap_or_default();
            let trailing = format!("{}{trailing}", self.text);
            document.set_trailing(trailing);
        }
    }
}

fn find_next_table(table: &Table, after: isize, next: &mut Option<isize>) {
    for (_, item) in table {
        let tables: Vec<&Table> = match item {
            Item::Table(table) => vec![table],
            Item::ArrayOfTables(tables) => tables.iter().collect(),
            _ => continue,
        };
        for table in tables {
            // A table that only appears in the names of others has no place for comments.
            if let Some(position) = table.position().filter(|_| !table.is_implicit()) {
                if position > after && next.is_none_or(|next| position < next) {
                    *next = Some(position);
                }
            }
            find_next_table(table, after, next);
        }
    }
}

fn with_table(table: &mut Table, position: isize, action: &mut dyn FnMut(&mut Table)) -> bool {
    table.iter_mut().any(|(_, item)| {
        let mut check = |table: &mut Table| {
            if table.position() == Some(position) && !table.is_implicit() {
                action(table);
                return true;
            }
            with_table(table, position, action)
        };
        match item {
            Item::Table(table) => check(table),
            Item::ArrayOfTables(tables) => tables.iter_mut().any(check),
            _ => false,
        }
    })
}

fn is_same(a: &Item, b: &Item) -> bool {
    if let (Some(a), Some(b)) = (a.as_table_like(), b.as_table_like()) {
        return a.len() == b.len()
            && a.iter()
                .all(|(key, item)| b.get(key).is_some_and(|other| is_same(item, other)));
    }
    if let (Some(a), Some(b)) = (a.as_array_of_tables(), b.as_array_of_tables()) {
        let mut pairs = a.iter().zip(b.iter());
        return a.len() == b.len()
            && pairs.all(|(a, b)| is_same(&Item::Table(a.clone()), &Item::Table(b.clone())));
    }
    a.to_string() == b.to_string()
}

/// Applies the differences between two versions of a table to the one in the file.
fn merge(
    table: &mut dyn TableLike,
    old: &dyn TableLike,
    new: &dyn TableLike,
    position: isize,
    comments: &mut Vec<Comment>,
) {
    for (key, new_item) in new.iter() {
        let old_item = old.get(key);
        if old_item.is_some_and(|old_item| is_same(old_item, new_item)) {
            continue;
        }
        if let (Some(old_table), Some(new_table)) = (
            old_item.and_then(Item::as_table_like),
            new_item.as_table_like(),
        ) {
            if table.get(key).is_none() {
                let mut added = Table::new();
                added.set_implicit(true);
                added.decor_mut().set_prefix("\n");
                table.insert(key, Item::Table(added));
            }
            if let Some(item) = table.get_mut(key) {
                let position = item.as_table().and_then(Table::position);
                if let Some(table) = item.as_table_like_mut() {
                    merge(
                        table,
                        old_table,
                        new_table,
                        position.unwrap_or(-1),
                        comments,
                    );
                }
            }
            continue;
        }

        match table.get_mut(key) {
            Some(Item::ArrayOfTables(_)) => {
                merge_list(table, key, old_item, new_item, comments);
            }
            Some(Item::Value(value)) if new_item.is_value() => {
                let decor = value.decor().clone();
                if let Some(new_value) = new_item.as_value() {
                    *value = new_value.clone();
                    *value.decor_mut() = decor;
                }
            }
            _ => {
                remove(table, key, position, comments);
                table.insert(key, as_addition(new_item));
            }
        }
    }

    // In the order of the file, so that the comments stay in order.
    let removed: Vec<String> = table
        .iter()
        .map(|(key, _)| key.to_string())
        .filter(|key| old.contains_key(key) && !new.contains_key(key))
        .collect();
    for key in removed {
        remove(table, &key, position, comments);
    }
}

/// Updates a list of tables that each have an ID.
fn merge_list(
    table: &mut dyn TableLike,
    key: &str,
    old: Option<&Item>,
    new: &Item,
    comments: &mut Vec<Comment>,
) {
    let entries = |item: Option<&Item>| -> Vec<Table> {
        item.and_then(Item::as_array_of_tables)
            .map(|tables| tables.iter().cloned().collect())
            .unwrap_or_default()
    };
    let new_entries = entries(Some(new));
    let mut existing: Vec<(Table, Table)> = entries(table.get(key))
        .into_iter()
        .zip(entries(old))
        .collect();
    let id = |table: &Table| table.get("id").and_then(Item::as_str).map(str::to_owned);

    // An entry with a new ID in the place of one that is gone is the same one.
    let is_same_length = existing.len() == new_entries.len();
    let is_known = |entry: &Table| new_entries.iter().any(|new| id(new) == id(entry));
    let old_ids: Vec<_> = existing.iter().map(|(_, old)| id(old)).collect();
    let renamed_from: Vec<_> = (new_entries.iter().zip(&existing))
        .map(|(new, (_, old))| {
            let is_renamed = is_same_length && !old_ids.contains(&id(new)) && !is_known(old);
            if is_renamed {
                id(old)
            } else {
                id(new)
            }
        })
        .collect();

    let mut updated = toml_edit::ArrayOfTables::new();
    for (index, new_entry) in new_entries.iter().enumerate() {
        let old_id = renamed_from
            .get(index)
            .cloned()
            .unwrap_or_else(|| id(new_entry));
        let found = existing
            .iter()
            .position(|(_, old_entry)| id(old_entry) == old_id);
        let Some(index) = found else {
            let mut added = new_entry.clone();
            prepare_addition(&mut added);
            updated.push(added);
            continue;
        };
        let (mut entry, old_entry) = existing.remove(index);
        use_current_names(key, &mut entry, &old_entry, new_entry);
        let position = entry.position().unwrap_or(-1);
        merge(&mut entry, &old_entry, new_entry, position, comments);
        updated.push(entry);
    }

    for (entry, _) in existing {
        // The comment right above is about this entry.
        let text = prefix(Some(entry.decor()));
        if let Some((text, _)) = text.rsplit_once("\n\n") {
            keep_comment(
                format!("{text}\n"),
                entry.position().unwrap_or(-1),
                comments,
            );
        }
    }
    if updated.is_empty() {
        table.remove(key);
    } else {
        table.insert(key, Item::ArrayOfTables(updated));
    }
}

/// Renames settings that are about to change, so that they aren't in the file twice.
fn use_current_names(list: &str, entry: &mut Table, old: &Table, new: &Table) {
    for (_, alias, name) in ALIASES.iter().filter(|(key, ..)| *key == list) {
        let text = |table: &Table| table.get(name).map(Item::to_string);
        if text(old) != text(new) {
            if let Some(item) = entry.remove(alias) {
                entry.entry(name).or_insert(item);
            }
        }
    }
}

/// Removes an entry, but keeps the comment above it.
fn remove(table: &mut dyn TableLike, key: &str, position: isize, comments: &mut Vec<Comment>) {
    let next = table
        .iter()
        .skip_while(|(name, _)| *name != key)
        .skip(1)
        .find(|(_, item)| item.is_value())
        .map(|(name, _)| name.to_string());
    let key_comment = prefix(table.key(key).map(|key| key.leaf_decor()));
    match table.remove(key) {
        Some(Item::Value(_)) if has_comment(&key_comment) => {
            match next.and_then(|next| table.key_mut(&next)) {
                Some(mut next) => prepend(next.leaf_decor_mut(), &key_comment),
                None => keep_comment(key_comment, position, comments),
            }
        }
        Some(Item::Table(removed)) => {
            let position = removed.position().unwrap_or(position);
            keep_comment(prefix(Some(removed.decor())), position, comments);
        }
        _ => {}
    }
}

fn keep_comment(text: String, position: isize, comments: &mut Vec<Comment>) {
    if has_comment(&text) {
        comments.push(Comment { text, position });
    }
}

fn has_comment(text: &str) -> bool {
    !text.trim().is_empty()
}

fn prefix(decor: Option<&Decor>) -> String {
    decor
        .and_then(Decor::prefix)
        .and_then(RawString::as_str)
        .unwrap_or_default()
        .to_string()
}

fn prepend(decor: &mut Decor, text: &str) {
    let text = format!("{text}{}", prefix(Some(decor)));
    decor.set_prefix(text);
}

fn as_addition(item: &Item) -> Item {
    let mut item = item.clone();
    match &mut item {
        Item::Table(table) => prepare_addition(table),
        Item::ArrayOfTables(tables) => tables.iter_mut().for_each(prepare_addition),
        _ => {}
    }
    item
}

/// Lets a table from another document follow what is already in this one.
fn prepare_addition(table: &mut Table) {
    table.set_position(None);
    table.decor_mut().set_prefix("\n");
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(table) => prepare_addition(table),
            Item::ArrayOfTables(tables) => tables.iter_mut().for_each(prepare_addition),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::data::{Persona, Preset};

    /// Changes a config file, and checks that the file has all settings afterwards.
    fn change(contents: &str, change: impl FnOnce(&mut Config)) -> String {
        let mut config: Config = toml::from_str(contents).expect("config");
        change(&mut config);
        update(contents, &config).expect("the file can be updated")
    }

    fn sample() -> String {
        include_str!("../../../examples/config.toml.sample").replace("\r\n", "\n")
    }

    /// The lines that are only in one of the texts, in order.
    fn changed_lines(before: &str, after: &str) -> Vec<String> {
        let mut changes = Vec::new();
        let mut rest = after.lines().peekable();
        for line in before.lines() {
            if rest.clone().any(|other| other == line) {
                while let Some(other) = rest.next().filter(|other| *other != line) {
                    changes.push(format!("+{other}"));
                }
            } else {
                changes.push(format!("-{line}"));
            }
        }
        changes.extend(rest.map(|line| format!("+{line}")));
        changes
    }

    #[test]
    fn nothing_changes_without_a_change() {
        assert_eq!(change(&sample(), |_| {}), sample());
    }

    #[test]
    fn only_the_changed_setting_is_touched() {
        let contents = "# Mine\nmarkdown = true  # nicer\nfuture = 1\n\n[unknown]\nkey = 2\n";
        let updated = change(contents, |config| config.markdown = Some(false));
        assert_eq!(updated, contents.replace("true", "false"));

        let updated = change(&sample(), |config| {
            config.theme = Some("amber".into());
            config.set_default_model("poe".into(), "other".into());
            config.mcp_servers[1].enabled = Some(false);
        });
        assert_eq!(
            changed_lines(&sample(), &updated),
            [
                "-theme = \"dark\"",
                "+theme = \"amber\"",
                "-poe = \"gpt-5-chat\"",
                "+poe = \"other\"",
                "-enabled = true",
                "+enabled = false",
            ]
        );
    }

    #[test]
    fn settings_can_be_added() {
        let updated = change("# Mine\ntheme = \"dark\"\n", |config| {
            config.syntax = Some(false);
            config.builtin_tools.yolo = true;
            config.set_default_preset("poe".into(), "gpt".into(), "short".into());
            config.personas.push(Persona {
                id: "alex".into(),
                display_name: "Alex".into(),
                bio: None,
            });
        });
        assert!(updated.starts_with("# Mine\ntheme = \"dark\"\nsyntax = false\n\n["));
        assert!(updated.contains("\n\n[default_presets.poe]\ngpt = \"short\"\n"));
        assert!(updated.contains("\n\n[[personas]]\nid = \"alex\"\n"));
        assert!(updated.contains("\n\n[builtin_tools]\nyolo = true\n"));

        let first = change("", |config| config.markdown = Some(false));
        assert_eq!(first, "markdown = false\n");
    }

    #[test]
    fn comments_stay_when_a_setting_is_removed() {
        let contents = "# Header\n\n# Colors\ntheme = \"dark\"\nsyntax = true\n\n# Models\n[default_models]\npoe = \"gpt\"\n";
        let updated = change(contents, |config| config.theme = None);
        assert_eq!(updated, contents.replace("theme = \"dark\"\n", ""));

        let updated = change(contents, |config| {
            config.theme = None;
            config.syntax = None;
        });
        assert_eq!(
            updated,
            "# Header\n\n# Colors\n\n# Models\n[default_models]\npoe = \"gpt\"\n"
        );

        let updated = change("# Header\ntheme = \"dark\"\n", |config| config.theme = None);
        assert_eq!(updated, "# Header\n");
    }

    #[test]
    fn list_entries_are_removed_with_their_own_comment_only() {
        let contents = "\
# About presets

# First
[[presets]]
id = \"one\"
pre = \"1\"

# Second
[[presets]]
id = \"two\"
pre = \"2\"

# Tools
[builtin_tools]
yolo = true
";
        let updated = change(contents, |config| {
            config.presets.remove(0);
        });
        assert!(updated.contains("# About presets\n"), "{updated}");
        assert!(!updated.contains("# First"), "{updated}");
        assert!(updated.contains("# Second\n[[presets]]\nid = \"two\""));

        let updated = change(contents, |config| config.presets.clear());
        assert!(updated.contains("# About presets\n"), "{updated}");
        assert!(updated.contains("# Tools\n[builtin_tools]\nyolo = true\n"));

        let updated = change(contents, |config| {
            config.presets.insert(
                0,
                Preset {
                    id: "new".into(),
                    pre: "Several\nlines".into(),
                    post: String::new(),
                },
            );
            config.presets[2].pre = "3".into();
        });
        assert!(updated.contains("# Second\n[[presets]]\nid = \"two\"\npre = \"3\"\n"));
    }

    #[test]
    fn list_entries_keep_their_place_and_comment_with_another_id() {
        let contents = "\
# First
[[presets]]
id = \"one\"
pre = \"1\"
future = 1

# Second
[[presets]]
id = \"two\"
";
        let updated = change(contents, |config| config.presets[0].id = "new".into());
        assert_eq!(updated, contents.replace("\"one\"", "\"new\""));
    }

    #[test]
    fn other_ways_to_write_settings_work() {
        let contents = "\
default_models = { poe = \"gpt\" } # inline
personas = [{ id = \"a\", display_name = \"A\" }]

[[custom_providers]]
id = \"proxy\"
display_name = \"Proxy\"
base_url = \"https://example.invalid\"
mode = \"openai\"
";
        let updated = change(contents, |config| {
            config.set_default_model("poe".into(), "other".into());
            config.personas[0].display_name = "B".into();
            config.custom_providers[0].mode = Some("anthropic".into());
        });
        assert!(updated.contains("default_models = { poe = \"other\" } # inline\n"));
        assert!(updated.contains("auth_mode = \"anthropic\"\n"), "{updated}");
        assert!(!updated.contains("\nmode ="), "{updated}");
    }

    #[test]
    fn personas_can_have_a_name_instead_of_a_display_name() {
        let contents = "# Me\n[[personas]]\nid = \"dev\"\nname = \"Alex\"\n";
        let updated = change(contents, |config| {
            assert_eq!(config.personas[0].display_name, "Alex");
            config.personas[0].bio = Some("Writes Rust".into());
        });
        assert_eq!(updated, format!("{contents}bio = \"Writes Rust\"\n"));
        let updated = change(contents, |config| {
            config.personas[0].display_name = "Sam".into();
        });
        assert_eq!(
            updated,
            contents.replace("name = \"Alex\"", "display_name = \"Sam\"")
        );

        let both = contents.replace("name", "name = \"Other\"\ndisplay_name");
        let updated = change(&both, |config| {
            assert_eq!(config.personas[0].display_name, "Alex");
            config.personas[0].display_name = "Sam".into();
        });
        assert!(updated.contains("display_name = \"Sam\""), "{updated}");

        let neither = toml::from_str::<Config>("[[personas]]\nid = \"dev\"\n");
        assert!(neither.unwrap_err().to_string().contains("'dev'"));
    }

    #[test]
    fn every_setting_of_the_sample_can_be_removed_and_added() {
        let empty = change(&sample(), |config| *config = Config::default());
        assert!(empty.starts_with("# Sample Chabeau configuration file.\n"));
        let config: Config = toml::from_str(&sample()).expect("sample");
        assert!(update(&empty, &config).is_some());
        assert!(update("", &config).is_some());
    }

    #[test]
    fn each_setting_can_be_removed_on_its_own() {
        let settings: toml::Table = toml::from_str(&sample()).expect("sample");
        for key in settings.keys() {
            let mut others = settings.clone();
            others.remove(key);
            let others: Config = others.try_into().expect("config");
            let updated = change(&sample(), |config| *config = others);
            assert!(updated.starts_with("# Sample Chabeau configuration file.\n"));
            assert!(updated.contains("# Optional built-in tools"), "{key}");
        }
    }
}
