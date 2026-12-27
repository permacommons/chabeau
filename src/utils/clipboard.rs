//! System clipboard access through the platform's own commands.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::Engine as _;

use crate::core::image::MAX_IMAGE_BYTES;

/// A program that owns the clipboard may never answer.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg_attr(test, allow(dead_code))]
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Room for an image written as hexadecimal digits.
const MAX_OUTPUT_BYTES: usize = 2 * MAX_IMAGE_BYTES + 1024;

const TEXT_TYPES: [&str; 4] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
];
const IMAGE_TYPES: [&str; 3] = ["image/png", "image/jpeg", "image/webp"];

#[derive(Debug, PartialEq)]
pub enum ClipboardContent {
    Text(String),
    Image(Vec<u8>),
    /// Files copied in a file manager.
    Files(Vec<PathBuf>),
}

/// Reads text, an image or copied files from the clipboard. Without `attachable`,
/// only text is of use, which for files is usually their path.
pub fn read_clipboard(attachable: bool) -> Result<ClipboardContent, String> {
    let source = Source::open()?;
    if !attachable {
        return source
            .text()
            .filter(|text| !text.is_empty())
            .map(ClipboardContent::Text)
            .ok_or_else(|| "The clipboard has no text".to_string());
    }
    let mut files = source.files();
    files.retain(|path| path.exists());
    if !files.is_empty() {
        return Ok(ClipboardContent::Files(files));
    }
    choose(source.text(), || source.image())
        .ok_or_else(|| "The clipboard has no text or image".to_string())
}

pub fn read_clipboard_image() -> Result<Vec<u8>, String> {
    Source::open()?
        .image()
        .ok_or_else(|| "The clipboard has no image".to_string())
}

/// Office programs add a picture of copied text, and browsers add the address of
/// a copied image. So text wins unless it is only an address.
fn choose(
    text: Option<String>,
    image: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<ClipboardContent> {
    let text = text.filter(|text| !text.is_empty());
    let has_content = text.as_deref().is_some_and(|text| {
        let text = text.trim();
        let is_address = ["http://", "https://", "file://", "data:"]
            .iter()
            .any(|scheme| text.starts_with(scheme))
            && !text.contains(char::is_whitespace);
        !text.is_empty() && !is_address
    });
    if !has_content {
        if let Some(image) = image() {
            return Some(ClipboardContent::Image(image));
        }
    }
    text.map(ClipboardContent::Text)
}

/// Leaves the developer's clipboard alone while tests run.
#[cfg(test)]
struct Source;

#[cfg(test)]
impl Source {
    fn open() -> Result<Self, String> {
        Ok(Self)
    }

    fn files(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn text(&self) -> Option<String> {
        Some("clip".to_string())
    }

    fn image(&self) -> Option<Vec<u8>> {
        Some(crate::utils::test_utils::test_png_bytes(4, 4))
    }
}

#[cfg(not(test))]
use SystemSource as Source;

/// Where the clipboard can be read.
#[cfg_attr(test, allow(dead_code))]
enum SystemSource {
    MacOs,
    Windows,
    /// A command for Wayland or X11, and the types that the clipboard offers.
    Unix {
        tool: UnixTool,
        types: Vec<String>,
    },
}

#[derive(Clone, Copy)]
#[cfg_attr(test, allow(dead_code))]
enum UnixTool {
    WlPaste,
    Xclip,
}

#[cfg_attr(test, allow(dead_code))]
impl SystemSource {
    fn open() -> Result<Self, String> {
        if cfg!(target_os = "macos") {
            return Ok(Self::MacOs);
        }
        if cfg!(windows) {
            return Ok(Self::Windows);
        }
        let mut found = None;
        for tool in [UnixTool::WlPaste, UnixTool::Xclip] {
            let types = match tool {
                UnixTool::WlPaste => output("wl-paste", &["--list-types"]),
                UnixTool::Xclip => tool.read("TARGETS"),
            };
            match types {
                Ok(types) => {
                    let types = String::from_utf8_lossy(&types);
                    let types = types.lines().map(str::to_string).collect();
                    return Ok(Self::Unix { tool, types });
                }
                Err(ToolError::NotInstalled) => {}
                Err(ToolError::Failed) => found = Some(tool),
            }
        }
        // The commands also fail when the clipboard is empty.
        match found {
            Some(tool) => Ok(Self::Unix {
                tool,
                types: Vec::new(),
            }),
            None => Err("Can't read the clipboard (install wl-clipboard or xclip)".to_string()),
        }
    }

    fn files(&self) -> Vec<PathBuf> {
        let lines = match self {
            // Gives only the first of several files.
            Self::MacOs => output(
                "osascript",
                &[
                    "-e",
                    "if (clipboard info for «class furl») is not {} then \
                     return POSIX path of (the clipboard as «class furl»)",
                ],
            )
            .ok(),
            Self::Windows => powershell(
                "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
                 Add-Type -AssemblyName System.Windows.Forms; \
                 [Windows.Forms.Clipboard]::GetFileDropList()",
            ),
            Self::Unix { tool, types } => {
                let uris = first_offered(&["text/uri-list"], types)
                    .and_then(|kind| tool.read(kind).ok())
                    .unwrap_or_default();
                return parse_uri_list(&String::from_utf8_lossy(&uris));
            }
        };
        String::from_utf8_lossy(&lines.unwrap_or_default())
            .lines()
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    fn text(&self) -> Option<String> {
        let bytes = match self {
            Self::MacOs => output("pbpaste", &[]).ok()?,
            Self::Windows => powershell(
                "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
                 [Console]::Out.Write((Get-Clipboard -Raw))",
            )?,
            Self::Unix { tool, types } => tool.read(first_offered(&TEXT_TYPES, types)?).ok()?,
        };
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn image(&self) -> Option<Vec<u8>> {
        match self {
            Self::MacOs => {
                let data = output("osascript", &["-e", "the clipboard as «class PNGf»"]).ok()?;
                parse_applescript_data(&String::from_utf8_lossy(&data))
            }
            Self::Windows => {
                let data = powershell(
                    "Add-Type -AssemblyName System.Windows.Forms, System.Drawing; \
                     $image = [Windows.Forms.Clipboard]::GetImage(); \
                     if ($image) { \
                     $png = New-Object IO.MemoryStream; \
                     $image.Save($png, [Drawing.Imaging.ImageFormat]::Png); \
                     [Console]::Out.Write([Convert]::ToBase64String($png.ToArray())) }",
                )?;
                let bytes = base64::prelude::BASE64_STANDARD
                    .decode(data.trim_ascii())
                    .ok()?;
                (!bytes.is_empty()).then_some(bytes)
            }
            Self::Unix { tool, types } => tool.read(first_offered(&IMAGE_TYPES, types)?).ok(),
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
impl UnixTool {
    fn read(self, kind: &str) -> Result<Vec<u8>, ToolError> {
        match self {
            Self::WlPaste => output("wl-paste", &["--no-newline", "--type", kind]),
            Self::Xclip => output("xclip", &["-selection", "clipboard", "-o", "-t", kind]),
        }
    }
}

fn first_offered(wanted: &[&'static str], offered: &[String]) -> Option<&'static str> {
    wanted
        .iter()
        .find(|kind| offered.iter().any(|offer| offer == *kind))
        .copied()
}

/// The clipboard API needs a single-threaded apartment.
#[cfg_attr(test, allow(dead_code))]
fn powershell(script: &str) -> Option<Vec<u8>> {
    output(
        "powershell",
        &["-NoProfile", "-NonInteractive", "-STA", "-Command", script],
    )
    .ok()
}

/// The local files in a `text/uri-list`, which can also hold web addresses.
fn parse_uri_list(list: &str) -> Vec<PathBuf> {
    list.lines()
        .filter_map(|line| reqwest::Url::parse(line.trim()).ok())
        .filter(|url| url.scheme() == "file")
        .filter_map(|url| url.to_file_path().ok())
        .collect()
}

/// Reads the way AppleScript prints data: `«data PNGf89504E47…»`.
fn parse_applescript_data(text: &str) -> Option<Vec<u8>> {
    let (_, data) = text.split_once("PNGf")?;
    let digits: Vec<u32> = data.chars().map_while(|c| c.to_digit(16)).collect();
    let (pairs, _) = digits.as_chunks();
    let bytes = pairs.iter().map(|[high, low]| (high * 16 + low) as u8);
    (!digits.is_empty()).then(|| bytes.collect())
}

#[derive(Debug, PartialEq)]
enum ToolError {
    NotInstalled,
    Failed,
}

/// Runs a command and returns what it prints.
fn output(cmd: &str, args: &[&str]) -> Result<Vec<u8>, ToolError> {
    output_within(cmd, args, READ_TIMEOUT)
}

fn output_within(cmd: &str, args: &[&str], timeout: Duration) -> Result<Vec<u8>, ToolError> {
    let deadline = Instant::now() + timeout;
    let mut child = Command::new(cmd)
        .args(args)
        // Without this, `pbpaste` may replace characters outside ASCII.
        .env("LC_CTYPE", "UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ToolError::NotInstalled)?;

    let (tx, rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout
                .take(MAX_OUTPUT_BYTES as u64 + 1)
                .read_to_end(&mut bytes);
            let _ = tx.send(read.map(|_| bytes));
        });
    }
    let bytes = match rx.recv_timeout(timeout) {
        Ok(Ok(bytes)) if bytes.len() <= MAX_OUTPUT_BYTES => Some(bytes),
        _ => None,
    };
    while bytes.is_some() && Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return bytes.ok_or(ToolError::Failed),
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(ToolError::Failed)
}

/// Leaves the developer's clipboard alone while tests run.
#[cfg(test)]
pub fn copy_to_clipboard(_text: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(not(test))]
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let tools: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(windows) {
        // `clip` would garble characters outside the system's code page.
        &[(
            "powershell",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-Command",
                "[Console]::InputEncoding = New-Object Text.UTF8Encoding $false; \
                 Set-Clipboard -Value ([Console]::In.ReadToEnd())",
            ],
        )]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };
    copy_with(tools, text, WRITE_TIMEOUT)
}

/// Copies with the first of the tools that works.
#[cfg_attr(test, allow(dead_code))]
fn copy_with(tools: &[(&str, &[&str])], text: &str, timeout: Duration) -> Result<(), String> {
    let mut failed = Vec::new();
    for (cmd, args) in tools {
        match write_within(cmd, args, text, timeout) {
            Ok(()) => return Ok(()),
            Err(ToolError::NotInstalled) => {}
            Err(ToolError::Failed) => failed.push(*cmd),
        }
    }
    if failed.is_empty() {
        let names: Vec<&str> = tools.iter().map(|(cmd, _)| *cmd).collect();
        Err(format!("{} not found", names.join(", ")))
    } else {
        Err(format!("{} failed", failed.join(" and ")))
    }
}

/// Runs a command that reads the text.
#[cfg_attr(test, allow(dead_code))]
fn write_within(cmd: &str, args: &[&str], text: &str, timeout: Duration) -> Result<(), ToolError> {
    let deadline = Instant::now() + timeout;
    let mut child = Command::new(cmd)
        .args(args)
        .env("LC_CTYPE", "UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ToolError::NotInstalled)?;
    // A command that never reads would block this.
    if let Some(mut stdin) = child.stdin.take() {
        let text = text.to_string();
        std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    }
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(ToolError::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_wins_unless_it_only_names_the_image() {
        let choose = |text: &str, image: Option<&[u8]>| {
            choose(Some(text.to_string()), || image.map(<[u8]>::to_vec))
        };
        let text = |text: &str| Some(ClipboardContent::Text(text.to_string()));
        let image = Some(ClipboardContent::Image(b"png".to_vec()));

        assert_eq!(choose("A cell", Some(b"png")), text("A cell"));
        assert_eq!(choose("https://a.example/b.png", Some(b"png")), image);
        assert_eq!(choose(" \n", Some(b"png")), image);
        assert_eq!(choose("", Some(b"png")), image);
        assert_eq!(
            choose("https://a.example/", None),
            text("https://a.example/")
        );
        assert_eq!(choose("", None), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_local_files_are_taken_from_uri_lists() {
        assert_eq!(
            parse_uri_list("# copied\r\nfile:///tmp/my%20ch%C3%A4rt.png\r\nhttps://a.example/b.png\r\nfile:///b"),
            [PathBuf::from("/tmp/my chärt.png"), PathBuf::from("/b")]
        );
    }

    #[test]
    fn applescript_data_is_decoded() {
        assert_eq!(
            parse_applescript_data("«data PNGf89504E47»\n"),
            Some(vec![0x89, 0x50, 0x4e, 0x47])
        );
        assert_eq!(parse_applescript_data("«data PNGf»"), None);
        assert_eq!(parse_applescript_data("error"), None);
    }

    #[test]
    fn preferred_type_is_used() {
        let offered = ["TARGETS", "image/jpeg", "image/png"].map(str::to_string);
        assert_eq!(first_offered(&IMAGE_TYPES, &offered), Some("image/png"));
        assert_eq!(first_offered(&TEXT_TYPES, &offered), None);
    }

    #[cfg(unix)]
    #[test]
    fn commands_that_hang_or_fail_are_given_up() {
        assert_eq!(output("printf", &["a"]), Ok(b"a".to_vec()));
        assert_eq!(output("false", &[]), Err(ToolError::Failed));
        assert_eq!(
            output("no-such-command-here", &[]),
            Err(ToolError::NotInstalled)
        );
        let hanging = output_within("sleep", &["600"], Duration::from_millis(50));
        assert_eq!(hanging, Err(ToolError::Failed));
    }

    #[cfg(unix)]
    #[test]
    fn copying_uses_the_first_tool_that_works() {
        let copy = |tools: &[(&str, &[&str])]| copy_with(tools, "text", Duration::from_secs(5));
        let missing: (&str, &[&str]) = ("no-such-command-here", &[]);
        let reads: (&str, &[&str]) = ("sh", &["-c", "[ \"$(cat)\" = text ]"]);
        assert_eq!(copy(&[missing, ("false", &[]), reads]), Ok(()));
        let none = copy(&[missing, ("false", &[])]);
        assert_eq!(none, Err("false failed".to_string()));
        let none = copy(&[missing]);
        assert_eq!(none, Err("no-such-command-here not found".to_string()));

        let endless = "text".repeat(100_000);
        let hanging: (&str, &[&str]) = ("sleep", &["600"]);
        let result = copy_with(&[hanging], &endless, Duration::from_millis(50));
        assert_eq!(result, Err("sleep failed".to_string()));
    }
}
