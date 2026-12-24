//! Persistent global key/value memory for built-in tools.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

const MAX_KEY_CHARS: usize = 128;
const MAX_VALUE_BYTES: usize = 8 * 1024;
const MAX_STORE_BYTES: usize = 64 * 1024;

pub(crate) const MEMORY_FILE_NAME: &str = "memory.json";

pub(crate) fn data_root() -> Result<PathBuf, String> {
    if let Some(override_dir) = std::env::var_os("CHABEAU_DATA_DIR") {
        return Ok(PathBuf::from(override_dir));
    }
    let base = directories::BaseDirs::new()
        .ok_or_else(|| "Unable to determine the user data directory.".to_string())?;
    Ok(base.data_local_dir().join("chabeau"))
}

pub(crate) fn memory_file_path() -> Result<PathBuf, String> {
    Ok(data_root()?.join(MEMORY_FILE_NAME))
}

fn load_store(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => {
            return Err(format!(
                "Failed to read memory file {}: {err}",
                path.display()
            ))
        }
    };
    let value: Value = serde_json::from_str(&contents)
        .map_err(|err| format!("Memory file {} is not valid JSON: {err}", path.display()))?;
    let object = value
        .as_object()
        .ok_or_else(|| format!("Memory file {} must contain a JSON object.", path.display()))?;
    let mut store = BTreeMap::new();
    for (key, value) in object {
        let value = value.as_str().ok_or_else(|| {
            format!(
                "Memory file {} contains a non-string value for key '{key}'.",
                path.display()
            )
        })?;
        store.insert(key.clone(), value.to_string());
    }
    Ok(store)
}

fn save_store(path: &Path, store: &BTreeMap<String, String>) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "Failed to create memory directory {}: {err}",
            parent.display()
        )
    })?;

    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| format!("Failed to create temporary memory file: {err}"))?;
    serde_json::to_writer_pretty(temp.as_file_mut(), store)
        .map_err(|err| format!("Failed to serialize memory: {err}"))?;
    temp.as_file_mut()
        .write_all(b"\n")
        .map_err(|err| format!("Failed to write memory: {err}"))?;
    temp.as_file_mut()
        .sync_all()
        .map_err(|err| format!("Failed to sync memory file: {err}"))?;
    temp.persist(path).map_err(|err| {
        format!(
            "Failed to save memory file {}: {}",
            path.display(),
            err.error
        )
    })?;
    Ok(())
}

fn validate_key(key: &str) -> Result<String, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Memory key cannot be empty.".to_string());
    }
    if key.chars().count() > MAX_KEY_CHARS {
        return Err(format!(
            "Memory key is too long (maximum {MAX_KEY_CHARS} characters)."
        ));
    }
    if key.chars().any(char::is_control) {
        return Err("Memory key cannot contain control characters.".to_string());
    }
    Ok(key.to_string())
}

fn require_string<'a>(
    arguments: &'a serde_json::Map<String, Value>,
    name: &str,
) -> Result<&'a str, String> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Memory tool requires string argument '{name}'."))
}

pub(crate) async fn memory_read(
    arguments: &serde_json::Map<String, Value>,
) -> Result<String, String> {
    let Some(raw_key) = arguments.get("key").filter(|value| !value.is_null()) else {
        return list_memory_keys().await;
    };
    let raw_key = raw_key
        .as_str()
        .ok_or_else(|| "Memory tool requires string argument 'key'.".to_string())?;
    let key = validate_key(raw_key)?;
    let path = memory_file_path()?;
    let store = load_store(&path)?;
    match store.get(&key) {
        Some(value) => Ok(value.clone()),
        None => Err(format!("No memory stored for key '{key}'.")),
    }
}

async fn list_memory_keys() -> Result<String, String> {
    let path = memory_file_path()?;
    let store = load_store(&path)?;
    if store.is_empty() {
        return Ok("No memories stored.".to_string());
    }
    let mut output = String::from("Stored memory keys:\n");
    for key in store.keys() {
        output.push_str("- ");
        output.push_str(key);
        output.push('\n');
    }
    Ok(output.trim_end().to_string())
}

pub(crate) async fn memory_write(
    arguments: &serde_json::Map<String, Value>,
) -> Result<String, String> {
    let key = validate_key(require_string(arguments, "key")?)?;
    let value = require_string(arguments, "value")?;
    if value.len() > MAX_VALUE_BYTES {
        return Err(format!(
            "Memory value is too large (maximum {MAX_VALUE_BYTES} bytes)."
        ));
    }
    let path = memory_file_path()?;
    let mut store = load_store(&path)?;
    let previously_existed = store.contains_key(&key);
    store.insert(key.clone(), value.to_string());
    let serialized = serde_json::to_string_pretty(&store)
        .map_err(|err| format!("Failed to serialize memory: {err}"))?;
    if serialized.len() > MAX_STORE_BYTES {
        return Err(format!(
            "Global memory is full (maximum {MAX_STORE_BYTES} bytes)."
        ));
    }
    save_store(&path, &store)?;
    if previously_existed {
        Ok(format!("Updated global memory key '{key}'."))
    } else {
        Ok(format!("Stored global memory key '{key}'."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::TestEnvVarGuard;
    use tempfile::TempDir;

    fn args(pairs: &[(&str, &str)]) -> serde_json::Map<String, Value> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), Value::String(value.to_string())))
            .collect()
    }

    #[tokio::test]
    async fn memory_round_trip_lists_keys_and_updates() {
        let dir = TempDir::new().expect("tempdir");
        let mut env = TestEnvVarGuard::new();
        env.set_var("CHABEAU_DATA_DIR", dir.path());

        assert_eq!(
            memory_read(&serde_json::Map::new()).await.expect("list"),
            "No memories stored."
        );
        let write = memory_write(&args(&[("key", "user.name"), ("value", "Erik")]))
            .await
            .expect("write");
        assert!(write.contains("Stored"));
        assert_eq!(
            memory_read(&args(&[("key", "user.name")]))
                .await
                .expect("read"),
            "Erik"
        );

        let update = memory_write(&args(&[("key", "user.name"), ("value", "Erik R")]))
            .await
            .expect("update");
        assert!(update.contains("Updated"));
        assert_eq!(
            memory_read(&args(&[("key", "user.name")]))
                .await
                .expect("read"),
            "Erik R"
        );

        memory_write(&args(&[("key", "style"), ("value", "concise")]))
            .await
            .expect("write second");
        let keys = memory_read(&serde_json::Map::new()).await.expect("list");
        assert!(keys.contains("- style"));
        assert!(keys.contains("- user.name"));
        assert!(keys.find("- style").unwrap() < keys.find("- user.name").unwrap());

        let stored = load_store(&dir.path().join(MEMORY_FILE_NAME)).expect("stored");
        assert_eq!(stored.get("style").map(String::as_str), Some("concise"));
    }

    #[tokio::test]
    async fn memory_rejects_invalid_or_missing_keys() {
        let dir = TempDir::new().expect("tempdir");
        let mut env = TestEnvVarGuard::new();
        env.set_var("CHABEAU_DATA_DIR", dir.path());

        assert!(memory_write(&args(&[("key", " "), ("value", "x")]))
            .await
            .is_err());
        assert!(memory_read(&args(&[("key", "missing")]))
            .await
            .unwrap_err()
            .contains("No memory stored"));
        let oversized = "x".repeat(MAX_VALUE_BYTES + 1);
        assert!(
            memory_write(&args(&[("key", "big"), ("value", oversized.as_str())]))
                .await
                .is_err()
        );
    }
}
