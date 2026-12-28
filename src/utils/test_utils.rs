#[cfg(test)]
use crate::app::App;
#[cfg(test)]
use crate::core::config::data::Config;
#[cfg(test)]
use crate::core::message::Message;
#[cfg(test)]
use crate::ui::theme::Theme;
#[cfg(test)]
use std::cell::Cell;
#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::env;
#[cfg(test)]
use std::ffi::{OsStr, OsString};
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::sync::{LazyLock, Mutex, MutexGuard};
#[cfg(test)]
use tempfile::TempDir;

#[cfg(test)]
static TEST_CONFIG_ENV_GUARD: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[cfg(test)]
async fn read_mock_http_headers(
    stream: &mut tokio::io::BufReader<tokio::net::TcpStream>,
) -> String {
    use tokio::io::AsyncBufReadExt;

    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            return headers;
        }
        headers.push_str(&line);
    }
}

/// Complete `200 OK` response that closes the connection after `body`.
#[cfg(test)]
pub fn mock_http_ok(content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
pub async fn reply_to_mock_http_get(listener: &tokio::net::TcpListener, reply: &str) -> String {
    use tokio::io::{AsyncWriteExt, BufReader};

    let (stream, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::new(stream);
    let headers = read_mock_http_headers(&mut stream).await;
    stream.write_all(reply.as_bytes()).await.unwrap();
    headers
}

#[cfg(test)]
pub async fn mock_json_http(
    content_type: &'static str,
    response: impl AsRef<[u8]> + Send + 'static,
) -> (String, tokio::task::JoinHandle<(String, serde_json::Value)>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let headers = read_mock_http_headers(&mut stream).await;
        let length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        let response = response.as_ref();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(response).await.unwrap();
        let body = match length {
            0 => serde_json::Value::Null,
            _ => serde_json::from_slice(&body).unwrap(),
        };
        (headers, body)
    });
    (base_url, server)
}

#[cfg(test)]
static TEST_ENV_GUARD: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// The directory variables as they were before any test changed them.
#[cfg(test)]
static INHERITED_DIR_VARS: LazyLock<Vec<(&str, Option<OsString>)>> = LazyLock::new(|| {
    ["CHABEAU_CONFIG_DIR", "CHABEAU_DATA_DIR"]
        .map(|name| (name, env::var_os(name)))
        .to_vec()
});

/// Reads a directory variable, ignoring a value inherited from the shell that
/// started the tests: it may point to real user data.
#[cfg(test)]
pub fn var_set_by_test(name: &str) -> Option<OsString> {
    let (_, inherited) = INHERITED_DIR_VARS
        .iter()
        .find(|(known, _)| *known == name)
        .expect("a known directory variable");
    env::var_os(name).filter(|value| Some(value) != inherited.as_ref())
}

#[cfg(test)]
thread_local! {
    static ENV_GUARD_DEPTH: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub struct TestConfigEnv {
    _lock: MutexGuard<'static, ()>,
    _env_guard: TestEnvVarGuard,
    temp_dir: TempDir,
}

#[cfg(test)]
impl TestConfigEnv {
    pub fn new() -> Self {
        let lock = TEST_CONFIG_ENV_GUARD
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let temp_dir = TempDir::new().expect("failed to create temp dir for config");
        let mut env_guard = TestEnvVarGuard::new();
        let config_base_dir = temp_dir.path().join("chabeau");
        env_guard.set_var("CHABEAU_CONFIG_DIR", &config_base_dir);
        let guard = Self {
            _lock: lock,
            _env_guard: env_guard,
            temp_dir,
        };

        Config::set_test_config_path(config_base_dir.join("config.toml"));

        guard
    }

    pub fn config_root(&self) -> &Path {
        self.temp_dir.path()
    }
}

#[cfg(test)]
impl Drop for TestConfigEnv {
    fn drop(&mut self) {
        Config::clear_test_config_override();
    }
}

#[cfg(test)]
impl Default for TestConfigEnv {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
pub fn with_test_config_env<F, T>(f: F) -> T
where
    F: FnOnce(&Path) -> T,
{
    let guard = TestConfigEnv::new();
    let result = f(guard.config_root());
    result
}

#[cfg(test)]
pub struct TestEnvVarGuard {
    _lock: Option<MutexGuard<'static, ()>>,
    previous_vars: Vec<(OsString, Option<OsString>)>,
}

#[cfg(test)]
impl TestEnvVarGuard {
    pub fn new() -> Self {
        let lock = ENV_GUARD_DEPTH.with(|depth| {
            let current = depth.get();
            depth.set(current + 1);
            if current == 0 {
                Some(
                    TEST_ENV_GUARD
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner()),
                )
            } else {
                None
            }
        });
        LazyLock::force(&INHERITED_DIR_VARS);
        Self {
            _lock: lock,
            previous_vars: Vec::new(),
        }
    }

    fn capture_if_needed(&mut self, key: &OsStr) {
        if self
            .previous_vars
            .iter()
            .any(|(existing, _)| existing.as_os_str() == key)
        {
            return;
        }
        let previous = env::var_os(key);
        self.previous_vars.push((key.to_os_string(), previous));
    }

    pub fn set_var<K, V>(&mut self, key: K, value: V)
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        let key_ref = key.as_ref();
        self.capture_if_needed(key_ref);
        env::set_var(key_ref, value);
    }

    pub fn remove_var<K>(&mut self, key: K)
    where
        K: AsRef<OsStr>,
    {
        let key_ref = key.as_ref();
        self.capture_if_needed(key_ref);
        env::remove_var(key_ref);
    }
}

#[cfg(test)]
impl Drop for TestEnvVarGuard {
    fn drop(&mut self) {
        for (key, value) in self.previous_vars.drain(..).rev() {
            if let Some(val) = value {
                env::set_var(&key, val);
            } else {
                env::remove_var(&key);
            }
        }

        drop(self._lock.take());
        ENV_GUARD_DEPTH.with(|depth| {
            let current = depth.get();
            depth.set(current.saturating_sub(1));
        });
    }
}

#[cfg(test)]
impl Default for TestEnvVarGuard {
    fn default() -> Self {
        Self::new()
    }
}

/// Moves a file's modification time forward so mtime-based caches see a change.
#[cfg(test)]
pub fn bump_modified_time(path: &Path) {
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(later))
        .expect("failed to set modification time");
}

#[cfg(test)]
pub fn create_test_app() -> App {
    let mut app = App::new_test_app(Theme::dark_default(), true, true);
    app.session.model = "test-model".to_string();
    app.session.api_key = "test-key".to_string();
    app.session.base_url = "https://api.test.com".to_string();
    app.session.provider_name = "test".to_string();
    app.session.provider_display_name = "Test".to_string();
    app
}

#[cfg(test)]
/// An enabled HTTP server without further settings.
pub fn test_mcp_server(id: &str) -> crate::core::config::data::McpServerConfig {
    let config = serde_json::json!({
        "id": id, "display_name": id, "base_url": "https://mcp.example.com",
    });
    serde_json::from_value(config).expect("server config")
}

pub fn create_test_message(role: &str, content: &str) -> Message {
    Message::new(
        crate::core::message::TranscriptRole::try_from(role.to_string())
            .expect("invalid test role"),
        content.to_string(),
    )
}

#[cfg(test)]
pub fn create_test_message_with_role(
    role: crate::core::message::TranscriptRole,
    content: &str,
) -> Message {
    Message::new(role, content.to_string())
}

/// Adds a completed tool call to the transcript, as made with the app's current
/// provider.
#[cfg(test)]
pub fn push_tool_call(app: &mut App, id: &str, server_id: &str, arguments: &str, content: &str) {
    use crate::core::tool_history::{
        ToolCallRecord, ToolEntry, ToolResultRecord, ToolResultStatus,
    };

    let call = ToolCallRecord {
        id: id.to_string(),
        name: "lookup".to_string(),
        arguments: arguments.to_string(),
        provider: app.session.provider_name.clone(),
    };
    app.ui
        .messages
        .push_back(Message::tool_call("lookup").with_tool(ToolEntry::Call(call)));
    let result = ToolResultRecord {
        tool_name: "lookup".to_string(),
        server_name: Some(format!("{server_id} server")),
        server_id: Some(server_id.to_string()),
        status: ToolResultStatus::Success,
        failure_kind: None,
        content: content.to_string(),
        tool_call_id: Some(id.to_string()),
        files: Vec::new(),
    };
    app.conversation().add_tool_result(result, Vec::new());
}

/// The results in the transcript, oldest first.
#[cfg(test)]
pub fn tool_results(app: &App) -> Vec<&crate::core::tool_history::ToolResultRecord> {
    crate::core::tool_history::results(&app.ui.messages)
        .into_iter()
        .map(|(_, record, _)| record)
        .collect()
}

#[cfg(test)]
pub fn create_test_messages() -> VecDeque<Message> {
    let mut messages = VecDeque::new();
    messages.push_back(create_test_message("user", "Hello"));
    messages.push_back(create_test_message("assistant", "Hi there!"));
    messages.push_back(create_test_message("user", "How are you?"));
    messages.push_back(create_test_message(
        "assistant",
        "I'm doing well, thank you for asking!",
    ));
    messages
}

#[cfg(test)]
pub const SAMPLE_HYPERTEXT_PARAGRAPH: &str = "The story of hypertext begins not with Tim Berners-Lee's World Wide Web, but with Vannevar Bush's 1945 essay \"As We May Think,\" where he envisioned the Memex - a device that would store books, records, and communications, and mechanically link them together by association. Ted Nelson, inspired by Bush's vision, coined the term \"hypertext\" in 1963 and spent decades developing [the original web proposal](https://www.example.com) - a system that would revolutionize how we think about documents, copyright, and knowledge itself. Nelson's Xanadu wasn't just about linking documents; it was about creating a [hypertext dreams](https://docs.hypertext.org) where every quotation would be automatically linked to its source, authors would be compensated for every use of their work, and the sum of human knowledge would be accessible through an elegant web of associations.";

pub fn test_png_bytes(width: u32, height: u32) -> Vec<u8> {
    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    let mut bytes = Vec::new();
    bytes.extend_from_slice(PNG_SIGNATURE);
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[12..29]);
    bytes.extend_from_slice(&hasher.finalize().to_be_bytes());
    bytes
}

pub fn test_png_attachment(width: u32, height: u32) -> crate::core::image::ImageAttachment {
    use base64::Engine as _;
    let encoded = base64::prelude::BASE64_STANDARD.encode(test_png_bytes(width, height));
    crate::core::image::ImageAttachment::new("image/png", encoded)
}

pub fn test_data_uri_png(width: u32, height: u32) -> String {
    format!(
        "data:image/png;base64,{}",
        test_png_attachment(width, height).data
    )
}

const TEST_JPEG_4X2: &str = "/9j/4AAQSkZJRgABAgAAAQABAAD//gAQTGF2YzYxLjE5LjEwMQD/2wBDAAgEBAQEBAUFBQUFBQYGBgYGBgYGBgYGBgYHBwcICAgHBwcGBgcHCAgICAkJCQgICAgJCQoKCgwMCwsODg4RERT/xABMAAEBAAAAAAAAAAAAAAAAAAAABgEBAQAAAAAAAAAAAAAAAAAABgcQAQAAAAAAAAAAAAAAAAAAAAARAQAAAAAAAAAAAAAAAAAAAAD/wAARCAACAAQDASIAAhEAAxEA/9oADAMBAAIRAxEAPwCLAFF/f//Z";
const TEST_WEBP_LOSSY_4X2: &str =
    "UklGRjgAAABXRUJQVlA4ICwAAACQAQCdASoEAAIAAgA0JaACdLoAA5gA/vmTb/+QH/+QH/+QH/8gP+IXeyAwAA==";
const TEST_WEBP_LOSSLESS_4X2: &str = "UklGRhwAAABXRUJQVlA4TA8AAAAvA0AAAAdQwMz+ByKi/wEA";

pub fn test_jpeg_attachment() -> crate::core::image::ImageAttachment {
    crate::core::image::ImageAttachment::new("image/jpeg", TEST_JPEG_4X2)
}

pub fn test_webp_attachment() -> crate::core::image::ImageAttachment {
    crate::core::image::ImageAttachment::new("image/webp", TEST_WEBP_LOSSY_4X2)
}

pub fn test_webp_lossless_attachment() -> crate::core::image::ImageAttachment {
    crate::core::image::ImageAttachment::new("image/webp", TEST_WEBP_LOSSLESS_4X2)
}
