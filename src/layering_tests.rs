//! Checks that modules only depend on the layers below them.

use std::path::{Path, PathBuf};

/// Top-level modules from the lowest layer to the highest. Modules in one layer
/// may use each other.
const LAYERS: [&[&str]; 5] = [
    &["api", "auth", "character", "core", "mcp", "utils"],
    &["ui"],
    &["app", "commands"],
    &["chat_loop"],
    &["cli"],
];

fn layer_of(module: &str) -> Option<usize> {
    LAYERS.iter().position(|layer| layer.contains(&module))
}

fn source_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("source directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            source_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

/// Test code may use any layer.
fn is_test_path(path: &Path) -> bool {
    path.iter()
        .any(|part| part.to_string_lossy().contains("test"))
}

/// The code without comments and without inline test modules, which come last.
fn production_code(source: &str) -> String {
    let mut code = String::new();
    let mut after_cfg_test = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if after_cfg_test && trimmed.starts_with("mod ") && trimmed.ends_with('{') {
            break;
        }
        after_cfg_test = trimmed == "#[cfg(test)]";
        if !trimmed.starts_with("//") {
            code.push_str(line);
            code.push('\n');
        }
    }
    code
}

/// Names that directly follow `crate::`, including each one in `crate::{…}`.
fn used_modules(code: &str) -> Vec<String> {
    let mut modules = Vec::new();
    for (start, prefix) in code.match_indices("crate::") {
        let rest = &code[start + prefix.len()..];
        let Some(group) = rest.strip_prefix('{') else {
            modules.push(leading_name(rest));
            continue;
        };
        let mut depth = 0;
        let mut item_start = 0;
        for (index, c) in group.char_indices() {
            match c {
                '{' => depth += 1,
                ',' | '}' if depth == 0 => {
                    modules.push(leading_name(&group[item_start..index]));
                    item_start = index + 1;
                    if c == '}' {
                        break;
                    }
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
    }
    modules
}

fn leading_name(path: &str) -> String {
    path.trim_start()
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect()
}

#[test]
fn modules_only_depend_on_lower_layers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    source_files(&root, &mut files);

    let mut violations = Vec::new();
    for file in files {
        let path = file.strip_prefix(&root).expect("source path");
        let top = path.iter().next().expect("name").to_string_lossy();
        if path.components().count() == 1 || is_test_path(path) {
            continue;
        }
        let layer = layer_of(&top).unwrap_or_else(|| panic!("add `{top}` to LAYERS"));
        let code = production_code(&std::fs::read_to_string(&file).expect("source"));
        for module in used_modules(&code) {
            if layer_of(&module).is_some_and(|used| used > layer) {
                violations.push(format!("{} uses crate::{module}", path.display()));
            }
        }
    }
    violations.sort();
    violations.dedup();
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

#[test]
fn used_modules_finds_nested_and_plain_paths() {
    let code = "use crate::{\n    core::{a, b::{c}},\n    ui,\n};\nlet x = crate::app::App::new();";
    assert_eq!(used_modules(code), ["core", "ui", "", "app"]);
}

#[test]
fn keyring_entries_are_only_opened_in_one_place() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    source_files(&root, &mut files);

    for file in files {
        let path = file.strip_prefix(&root).expect("source path");
        if path == Path::new("core/keyring.rs") || path == Path::new("layering_tests.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&file).expect("source");
        assert!(
            !source.contains("keyring::Entry") && !source.contains("keyring::{Entry"),
            "{} must use core::keyring::open_entry",
            path.display()
        );
    }
}
