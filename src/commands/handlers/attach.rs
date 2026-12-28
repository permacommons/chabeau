//! `/attach`: reading files into the message being written, and completing paths.

use super::usage_status;
use crate::app::{App, BlockingJob};
use crate::commands::registry::CommandInvocation;
use crate::commands::CommandResult;
use crate::core::user_attachments::LoadedFile;
use std::path::{is_separator, Path, PathBuf};

const USAGE_ATTACH: &str = "Usage: /attach <file> [<file>...]";
const MAX_SUGGESTIONS: usize = 6;

pub(crate) fn handle_attach(app: &mut App, invocation: CommandInvocation<'_>) -> CommandResult {
    if invocation.args_text().is_empty() {
        return usage_status(app, USAGE_ATTACH);
    }
    let args = invocation.args_text().to_string();
    CommandResult::Blocking(BlockingJob::new(
        "Reading files",
        move || {
            let paths = parse_paths(&args)?;
            Ok(paths
                .into_iter()
                .map(|name| read_file(&expand_home(&name)))
                .collect())
        },
        |app, files: Result<Vec<_>, String>, _| {
            match files {
                Ok(files) => attach_files(app, files),
                Err(error) => app.conversation().set_status(error),
            }
            CommandResult::Continue
        },
    ))
}

/// Reads a file to attach, or says why it can't be attached.
pub(crate) fn read_file(path: &Path) -> Result<LoadedFile, String> {
    LoadedFile::read(path).map_err(|err| format!("Can't attach {}: {err}", path.display()))
}

/// Puts files into the input and reports the ones that could not be read.
pub(crate) fn attach_files(app: &mut App, files: Vec<Result<LoadedFile, String>>) {
    if !app.ui.accepts_attachments() {
        app.conversation()
            .set_status("Files can only be attached to a message you are writing");
        return;
    }
    let mut labels = Vec::new();
    let mut attached = Vec::new();
    let mut errors = Vec::new();
    for file in files {
        match file {
            Ok(file) => {
                let size = match &file {
                    LoadedFile::Media(file) => file.notable_size(),
                    _ => None,
                };
                let label = app.ui.attach(file);
                attached.push(match size {
                    Some(size) => format!("{label} ({size}, sent again with each message)"),
                    None => label.clone(),
                });
                labels.push(label);
            }
            Err(error) => errors.push(error),
        }
    }
    if errors.is_empty() {
        let status = format!("Attached {}", attached.join(", "));
        app.ui.set_attached_status(status, labels);
    } else {
        app.conversation().set_status(errors.join(" • "));
    }
}

/// Reads the arguments as one path if there is such a file, so that names with
/// spaces need no quotes. Otherwise they are separated by spaces.
fn parse_paths(args: &str) -> Result<Vec<String>, String> {
    if expand_home(args).exists() {
        return Ok(vec![args.to_string()]);
    }
    split_args(args)
}

/// Reads an argument that names one file, which may be quoted.
pub(crate) fn single_path(text: &str) -> Result<PathBuf, String> {
    match parse_paths(text)?.as_slice() {
        [path] => Ok(expand_home(path)),
        _ => Err(format!("There is no file '{text}'")),
    }
}

#[cfg(not(windows))]
fn split_args(args: &str) -> Result<Vec<String>, String> {
    shell_words::split(args).map_err(|error| format!("Can't read the file names: {error}"))
}

/// Backslashes separate directories here, so they don't escape anything.
#[cfg(windows)]
fn split_args(args: &str) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    for (index, part) in args.split('"').enumerate() {
        if index % 2 == 1 {
            paths.push(part.to_string());
        } else {
            paths.extend(part.split_whitespace().map(str::to_string));
        }
    }
    Ok(paths)
}

fn expand_home(path: &str) -> PathBuf {
    let home = || directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    match path.strip_prefix('~') {
        Some("") => home().unwrap_or_else(|| path.into()),
        Some(rest) if rest.starts_with(is_separator) => home()
            .map(|home| home.join(rest.trim_start_matches(is_separator)))
            .unwrap_or_else(|| path.into()),
        _ => path.into(),
    }
}

/// The part of the input that names files for `/attach`, if the cursor is at its
/// end.
pub(crate) fn path_argument(app: &App) -> Option<&str> {
    let input = app.ui.get_input_text();
    if !app.ui.accepts_attachments() || app.ui.input().cursor() != input.len() {
        return None;
    }
    let command = &input[app.ui.leading_placeholders(input)..];
    let (name, args) = command.split_once(char::is_whitespace)?;
    name.eq_ignore_ascii_case("/attach")
        .then(|| args.trim_start())
}

/// Completes the last path of `/attach`, or lists the possible ones.
pub(crate) fn complete_path_job(app: &App) -> Option<BlockingJob> {
    let args = path_argument(app)?.to_string();
    let input = app.ui.get_input_text().to_string();
    Some(BlockingJob::new(
        "Reading directory",
        move || complete_path(&args),
        move |app, (completion, matches), _| {
            if app.ui.get_input_text() != input {
                return None;
            }
            if !completion.is_empty() {
                app.ui.insert_input_text(&completion);
            } else if matches.is_empty() {
                app.conversation().set_status("No matching files");
            } else if matches.len() > 1 {
                let more = if matches.len() > MAX_SUGGESTIONS {
                    ", …"
                } else {
                    ""
                };
                let shown = &matches[..matches.len().min(MAX_SUGGESTIONS)];
                let status = format!("Files: {}{more}", shown.join(", "));
                app.conversation().set_status(status);
            }
            None
        },
    ))
}

/// Text to add to the last path, and the names that match it. The path may
/// contain spaces if there is only one.
fn complete_path(args: &str) -> (String, Vec<String>) {
    let last = args.rsplit(char::is_whitespace).next().unwrap_or(args);
    let mut matches = matching_names(args);
    let mut typed = args;
    if matches.is_empty() && last != args {
        matches = matching_names(last);
        typed = last;
    }
    let typed = typed.rsplit(is_separator).next().unwrap_or(typed);
    let names: Vec<&str> = matches.iter().map(String::as_str).collect();
    let common = crate::utils::text::longest_common_prefix(&names);
    let addition = common.get(typed.len()..).unwrap_or_default().to_string();
    (addition, matches)
}

/// Names in the directory of a partial path that start with its last part.
/// Directories end in a separator.
fn matching_names(path: &str) -> Vec<String> {
    let split = path.rfind(is_separator).map_or(0, |index| index + 1);
    let (dir, prefix) = path.split_at(split);
    let dir = if dir.is_empty() {
        PathBuf::from(".")
    } else {
        expand_home(dir)
    };
    let Ok(entries) = std::fs::read_dir(Path::new(&dir)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let hidden = name.starts_with('.') && !prefix.starts_with('.');
            if hidden || !name.starts_with(prefix) {
                return None;
            }
            Some(if entry.path().is_dir() {
                format!("{name}/")
            } else {
                name
            })
        })
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_can_contain_spaces_or_be_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let spaced = dir.path().join("my notes.txt");
        std::fs::write(&spaced, "x").unwrap();
        let spaced = spaced.to_str().unwrap();
        assert_eq!(parse_paths(spaced), Ok(vec![spaced.to_string()]));
        assert_eq!(
            parse_paths(&format!("a.txt \"{spaced}\"")),
            Ok(vec!["a.txt".to_string(), spaced.to_string()])
        );
    }

    #[test]
    fn home_is_expanded_only_as_a_directory() {
        assert_eq!(expand_home("~user/a"), PathBuf::from("~user/a"));
        assert!(expand_home("~/a").ends_with("a"));
        assert_ne!(expand_home("~/a"), PathBuf::from("~/a"));
    }

    #[test]
    fn paths_are_completed() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["chart one.png", "chart two.png", "note.md", ".hidden"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let base = dir.path().to_str().unwrap();
        let complete = |rest: &str| complete_path(&format!("{base}/{rest}"));

        assert_eq!(complete("no").0, "te.md");
        assert_eq!(complete("su").0, "b/");
        assert_eq!(complete("ch").0, "art ");
        assert_eq!(complete("chart o").0, "ne.png");
        assert_eq!(complete("chart ").1.len(), 2);
        assert_eq!(complete("").1.len(), 4);
        assert_eq!(complete(".h").0, "idden");
        assert_eq!(complete("zzz"), (String::new(), Vec::new()));
        assert_eq!(complete_path(&format!("a.txt {base}/no")).0, "te.md");
    }
}
