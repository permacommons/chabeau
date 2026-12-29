use std::fs;
use std::path::{Path, PathBuf};

use crate::character::loader::{get_cards_dir, load_card};

/// Errors that can occur when importing character cards.
#[derive(Debug)]
pub enum ImportError {
    /// Character card validation failed (invalid card structure or required fields missing).
    ValidationFailed(String),

    /// Destination file already exists and force overwrite was not requested.
    AlreadyExists(String),

    /// I/O error occurred while copying or writing the character card file.
    IoError(String),
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportError::ValidationFailed(msg) => {
                write!(f, "Card validation failed: {}", msg)
            }
            ImportError::AlreadyExists(name) => {
                write!(
                    f,
                    "Card '{}' already exists. Use --force to overwrite.",
                    name
                )
            }
            ImportError::IoError(msg) => {
                write!(f, "Import failed: {}", msg)
            }
        }
    }
}

impl std::error::Error for ImportError {}

/// A card that was copied to the cards directory.
#[derive(Debug)]
pub struct ImportedCard {
    pub name: String,
    pub path: PathBuf,
}

/// Import a character card file into the configured cards directory.
///
/// The cards directory defaults to the config location returned by [`get_cards_dir`]. Tests
/// override the config base directory so they can exercise the real import workflow without
/// touching the user's files.
/// The actual import work happens in `import_card_into`, which keeps filesystem details in
/// one place while leaving this public API focused on its high-level behavior.
///
/// # Arguments
/// * `source_path` - Path to the source card file (JSON or PNG)
/// * `force_overwrite` - If true, overwrite existing files without prompting
///
/// # Returns
/// * `Ok(ImportedCard)` - The name of the character and the destination path
/// * `Err(ImportError)` - Error if validation, file operations, or conflicts occur
pub fn import_card<P: AsRef<Path>>(
    source_path: P,
    force_overwrite: bool,
) -> Result<ImportedCard, ImportError> {
    let cards_dir = get_cards_dir();
    import_card_into(source_path.as_ref(), &cards_dir, force_overwrite)
}

fn import_card_into(
    source_path: &Path,
    dest_dir: &Path,
    force_overwrite: bool,
) -> Result<ImportedCard, ImportError> {
    // Validate the card first by loading it
    let card =
        load_card(source_path).map_err(|e| ImportError::ValidationFailed(format!("{}", e)))?;

    // Create destination directory if needed
    fs::create_dir_all(dest_dir)
        .map_err(|e| ImportError::IoError(format!("Failed to create cards directory: {}", e)))?;

    // Get the filename from the source path
    let filename = source_path
        .file_name()
        .ok_or_else(|| ImportError::IoError("Invalid file path".to_string()))?;

    let dest_path = dest_dir.join(filename);

    // Check if file already exists
    if dest_path.exists() && !force_overwrite {
        return Err(ImportError::AlreadyExists(
            filename.to_string_lossy().to_string(),
        ));
    }

    // Copy the file to the cards directory
    fs::copy(source_path, &dest_path)
        .map_err(|e| ImportError::IoError(format!("Failed to copy file: {}", e)))?;

    Ok(ImportedCard {
        name: card.data.name,
        path: dest_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::test_helpers::helpers::{create_temp_card_file, create_valid_card_json};
    use std::io::Write;
    use tempfile::{NamedTempFile, TempDir};

    use crate::utils::test_utils::TestEnvVarGuard;

    fn with_cards_dir<T, F>(cards_dir: &Path, f: F) -> T
    where
        F: FnOnce() -> T,
    {
        let mut env_guard = TestEnvVarGuard::new();
        if let Some(base_dir) = cards_dir.parent() {
            env_guard.set_var("CHABEAU_CONFIG_DIR", base_dir.as_os_str());
        }
        let result = f();
        drop(env_guard);
        result
    }

    fn create_valid_card_file() -> NamedTempFile {
        let mut card: crate::character::card::CharacterCard =
            serde_json::from_str(&create_valid_card_json()).unwrap();
        card.data.name = "Test Import Character".to_string();
        card.data.description = "A test character for import tests".to_string();
        card.data.personality = "Friendly".to_string();
        card.data.scenario = "Testing".to_string();
        card.data.first_mes = "Hello!".to_string();
        card.data.mes_example = "Example".to_string();
        create_temp_card_file(&card)
    }

    #[test]
    fn test_import_error_display() {
        let error = ImportError::ValidationFailed("Test error".to_string());
        assert_eq!(format!("{}", error), "Card validation failed: Test error");

        let error = ImportError::AlreadyExists("test.json".to_string());
        assert_eq!(
            format!("{}", error),
            "Card 'test.json' already exists. Use --force to overwrite."
        );

        let error = ImportError::IoError("Test IO error".to_string());
        assert_eq!(format!("{}", error), "Import failed: Test IO error");
    }

    #[test]
    fn test_import_card_missing_file() {
        let temp_dir = TempDir::new().unwrap();
        let cards_dir = temp_dir.path().join("cards");
        let result = with_cards_dir(&cards_dir, || {
            import_card("/nonexistent/path/to/card.json", false)
        });
        assert!(result.is_err());

        match result.unwrap_err() {
            ImportError::ValidationFailed(msg) => {
                assert!(msg.contains("File not found") || msg.contains("No such file"));
            }
            _ => panic!("Expected ValidationFailed error for missing file"),
        }
    }

    #[test]
    fn test_import_card_wrong_extension() {
        let temp_dir = TempDir::new().unwrap();
        let cards_dir = temp_dir.path().join("cards");
        let mut temp_file = NamedTempFile::with_suffix(".txt").unwrap();
        temp_file
            .write_all(create_valid_card_json().as_bytes())
            .unwrap();
        temp_file.flush().unwrap();

        let result = with_cards_dir(&cards_dir, || import_card(temp_file.path(), false));
        assert!(result.is_err());

        match result.unwrap_err() {
            ImportError::ValidationFailed(msg) => {
                assert!(msg.contains("must be .json or .png"));
            }
            _ => panic!("Expected ValidationFailed error for wrong extension"),
        }
    }

    #[test]
    fn cards_are_copied_and_replaced_only_if_asked_to() {
        let temp_dir = TempDir::new().unwrap();
        let cards_dir = temp_dir.path().join("cards");
        let card_file = create_valid_card_file();
        let copy = cards_dir.join(card_file.path().file_name().unwrap());

        let card = with_cards_dir(&cards_dir, || import_card(card_file.path(), false)).unwrap();
        assert_eq!(card.name, "Test Import Character");
        assert_eq!(card.path, copy);
        let content = std::fs::read(card_file.path()).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), content);

        std::fs::write(&copy, "mine").unwrap();
        let refused = with_cards_dir(&cards_dir, || import_card(card_file.path(), false));
        assert!(matches!(refused, Err(ImportError::AlreadyExists(_))));
        assert_eq!(std::fs::read(&copy).unwrap(), b"mine");

        with_cards_dir(&cards_dir, || import_card(card_file.path(), true)).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), content);
    }

    #[test]
    fn invalid_cards_are_not_copied() {
        let temp_dir = TempDir::new().unwrap();
        let cards_dir = temp_dir.path().join("cards");
        let mut card_file = NamedTempFile::with_suffix(".json").unwrap();
        card_file.write_all(b"{ invalid json }").unwrap();

        let result = with_cards_dir(&cards_dir, || import_card(card_file.path(), false));
        assert!(matches!(result, Err(ImportError::ValidationFailed(_))));
        let copy = cards_dir.join(card_file.path().file_name().unwrap());
        assert!(!copy.exists());
    }
}
