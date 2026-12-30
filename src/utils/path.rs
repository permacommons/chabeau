//! Paths that users and models write.

use std::path::{is_separator, PathBuf};

/// Replaces a `~` at the start with the home directory, as a shell would.
pub(crate) fn expand_home(path: &str) -> PathBuf {
    let home = || directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf());
    match path.strip_prefix('~') {
        Some("") => home().unwrap_or_else(|| path.into()),
        Some(rest) if rest.starts_with(is_separator) => home()
            .map(|home| home.join(rest.trim_start_matches(is_separator)))
            .unwrap_or_else(|| path.into()),
        _ => path.into(),
    }
}
