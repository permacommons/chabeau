//! Binary data that came with a tool result, kept apart from its text.
//!
//! Base64 data is taken out of a result once, when the result arrives. A
//! placeholder with the attachment's id stays in the text.

use crate::core::export::ExportError;
use crate::core::image::{
    content_hash, decode_image_bytes, extension_for_mime, inspect_image, normalized_mime,
    ImageAttachment,
};
use base64::Engine as _;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A file other than an image that a tool returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAttachment {
    pub hash: u64,
    pub mime_type: String,
    /// Where the tool said the file came from. Only for display: it is chosen by
    /// the tool, so it must not decide where anything is written.
    pub source: Option<String>,
    pub size: u64,
    /// `None` if a saved session has lost the file.
    pub bytes: Option<Arc<[u8]>>,
}

impl FileAttachment {
    pub fn new(mime_type: impl Into<String>, source: Option<String>, bytes: Vec<u8>) -> Self {
        Self {
            hash: content_hash(&bytes),
            mime_type: mime_type.into(),
            source,
            size: bytes.len() as u64,
            bytes: Some(bytes.into()),
        }
    }

    pub fn reference_id(&self) -> String {
        format!("file_{:016x}", self.hash)
    }
}

/// Anything from the conversation that can be exported to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attachment {
    Image(ImageAttachment),
    File(FileAttachment),
}

impl From<ImageAttachment> for Attachment {
    fn from(image: ImageAttachment) -> Self {
        Self::Image(image)
    }
}

impl From<FileAttachment> for Attachment {
    fn from(file: FileAttachment) -> Self {
        Self::File(file)
    }
}

impl Attachment {
    pub fn mime_type(&self) -> &str {
        match self {
            Self::Image(image) => &image.mime_type,
            Self::File(file) => &file.mime_type,
        }
    }

    pub fn extension(&self) -> &'static str {
        extension_for_mime(self.mime_type())
    }

    /// File name in a saved session. `None` for an image that can't be read.
    pub fn stored_name(&self) -> Option<String> {
        let hash = match self {
            Self::Image(image) => inspect_image(image).ok()?.content_hash,
            Self::File(file) => file.hash,
        };
        Some(stored_name(hash, self.mime_type()))
    }

    /// One line that identifies the attachment to the user.
    pub fn describe(&self) -> String {
        match self {
            Self::Image(image) => {
                let id = image
                    .reference_id()
                    .unwrap_or_else(|| "unreadable image".to_string());
                format!(
                    "{id}: {}, {}",
                    image.mime_type,
                    format_size(encoded_size(&image.data))
                )
            }
            Self::File(file) => {
                let source = file
                    .source
                    .as_deref()
                    .map(|source| format!(", from {source}"))
                    .unwrap_or_default();
                format!(
                    "{}: {}, {}{source}",
                    file.reference_id(),
                    file.mime_type,
                    format_size(file.size)
                )
            }
        }
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        match self {
            Self::Image(image) => {
                decode_image_bytes(image).map_err(|err| format!("invalid image data: {err}"))
            }
            Self::File(file) => file
                .bytes
                .as_deref()
                .map(<[u8]>::to_vec)
                .ok_or_else(|| format!("{} is missing from the session", file.reference_id())),
        }
    }
}

/// Name for a file in a saved session, derived from its content.
pub fn stored_name(hash: u64, mime_type: &str) -> String {
    format!("{hash:016x}.{}", extension_for_mime(mime_type))
}

/// Writes attachments to `filename`, or to numbered names derived from it if
/// there are several. Writes nothing if any of them is unreadable or, without
/// `overwrite`, any name is taken.
pub fn save_attachments(
    filename: &str,
    attachments: &[Attachment],
    overwrite: bool,
) -> Result<Vec<String>, ExportError> {
    let contents = attachments
        .iter()
        .map(Attachment::bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| ExportError::Io(std::io::Error::other(err)))?;
    let paths = output_paths(filename, attachments);
    if !overwrite && paths.iter().any(|path| Path::new(path).exists()) {
        return Err(ExportError::AlreadyExists);
    }
    for (path, bytes) in paths.iter().zip(contents) {
        crate::core::export::write_file(path, &bytes, overwrite)?;
    }
    Ok(paths)
}

/// Several attachments of one type keep the extension of `filename`. Mixed ones
/// each get their own.
fn output_paths(filename: &str, attachments: &[Attachment]) -> Vec<String> {
    if attachments.len() <= 1 {
        return vec![filename.to_string(); attachments.len()];
    }
    let mixed = attachments
        .iter()
        .any(|attachment| attachment.extension() != attachments[0].extension());
    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .map_or(filename.into(), |stem| stem.to_string_lossy());
    attachments
        .iter()
        .enumerate()
        .map(|(index, attachment)| {
            let extension = if mixed {
                Some(attachment.extension().into())
            } else {
                path.extension()
                    .map(|extension| extension.to_string_lossy())
            };
            let number = index + 1;
            let name = match extension {
                Some(extension) => format!("{stem}-{number}.{extension}"),
                None => format!("{stem}-{number}"),
            };
            path.with_file_name(name).to_string_lossy().into_owned()
        })
        .collect()
}

/// Files of the current session that are known to be on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SavedAttachments {
    pub dir: PathBuf,
    pub names: std::collections::HashSet<String>,
}

impl SavedAttachments {
    pub fn path_of(&self, attachment: &Attachment) -> Option<PathBuf> {
        let name = attachment.stored_name()?;
        self.names.contains(&name).then(|| self.dir.join(name))
    }
}

/// Text that stands in for an attachment in a tool result.
pub fn placeholder(id: Option<&str>, mime_type: &str, size: u64) -> String {
    match id {
        Some(id) => format!("[attachment {id}: {mime_type}, {}]", format_size(size)),
        None => format!(
            "[attachment: {mime_type}, {}, unreadable]",
            format_size(size)
        ),
    }
}

pub fn is_placeholder(text: &str) -> bool {
    text.starts_with("[attachment ") || text.starts_with("[attachment: ")
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let size = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if size < MB {
        format!("{:.0} KB", size / KB)
    } else {
        format!("{:.1} MB", size / MB)
    }
}

/// Decoded size of base64 data.
pub fn encoded_size(data: &str) -> u64 {
    let digits = data
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace() && *byte != b'=')
        .count();
    (digits * 3 / 4) as u64
}

/// Takes files other than images out of a serialized MCP result.
///
/// Text files stay in place, since the model may be able to use them.
pub fn extract_files(payload: String) -> (String, Vec<FileAttachment>) {
    let Ok(mut value) = serde_json::from_str::<Value>(&payload) else {
        return (payload, Vec::new());
    };
    let mut files = Vec::new();
    take_files(&mut value, &mut files);
    if files.is_empty() {
        (payload, files)
    } else {
        (value.to_string(), files)
    }
}

fn take_files(value: &mut Value, files: &mut Vec<FileAttachment>) {
    match value {
        Value::Object(map) => {
            let text_of = |key: &str| map.get(key).and_then(Value::as_str);
            let mime = text_of("mimeType")
                .or_else(|| text_of("mime_type"))
                .map(normalized_mime)
                .filter(|mime| !mime.is_empty())
                .unwrap_or("application/octet-stream")
                .to_ascii_lowercase();
            let source = text_of("uri").map(str::to_string);
            // MCP defines `blob` as base64. `data` is only that in media blocks.
            let is_media = text_of("type") == Some("audio")
                || mime.starts_with("audio/")
                || mime.starts_with("video/");
            let is_image = mime.starts_with("image/") || text_of("type") == Some("image");
            if !is_image && !is_text_mime(&mime) {
                for (key, expected) in [("blob", true), ("data", is_media)] {
                    let Some(Value::String(raw)) = map.get_mut(key) else {
                        continue;
                    };
                    if !expected || raw.is_empty() {
                        continue;
                    }
                    let compact: String =
                        raw.chars().filter(|ch| !ch.is_ascii_whitespace()).collect();
                    let Ok(bytes) = base64::prelude::BASE64_STANDARD.decode(compact) else {
                        continue;
                    };
                    let file = FileAttachment::new(mime.as_str(), source.clone(), bytes);
                    *raw = placeholder(Some(&file.reference_id()), &mime, file.size);
                    if !files.iter().any(|known| known.hash == file.hash) {
                        files.push(file);
                    }
                }
            }
            for child in map.values_mut() {
                take_files(child, files);
            }
        }
        Value::Array(items) => {
            for item in items {
                take_files(item, files);
            }
        }
        _ => {}
    }
}

fn is_text_mime(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || matches!(
            mime,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/yaml"
                | "application/toml"
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::test_png_attachment;
    use serde_json::json;

    #[test]
    fn binary_files_leave_a_placeholder_and_text_stays() {
        let pdf = base64::prelude::BASE64_STANDARD.encode(b"%PDF-1.7 fake");
        let payload = json!({"content": [
            {"type": "text", "text": "Here is the report."},
            {"type": "resource", "resource": {
                "uri": "file:///report.pdf", "mimeType": "application/pdf", "blob": pdf}},
            {"type": "audio", "mimeType": "audio/wav", "data": "UklGRg=="},
            {"type": "resource", "resource": {
                "uri": "file:///notes.txt", "mimeType": "text/plain", "blob": "bm90ZXM="}},
        ], "structuredContent": {"mimeType": "application/zip", "data": "true"}})
        .to_string();

        let (text, files) = extract_files(payload);

        assert_eq!(files.len(), 2);
        assert_eq!(files[0].bytes.as_deref(), Some(&b"%PDF-1.7 fake"[..]));
        assert_eq!(files[0].source.as_deref(), Some("file:///report.pdf"));
        assert!(!text.contains(&pdf));
        let id = files[0].reference_id();
        assert!(text.contains(&format!("[attachment {id}: application/pdf, 13 bytes]")));
        for kept in ["Here is the report.", "bm90ZXM=", "\"true\""] {
            assert!(text.contains(kept), "{kept}");
        }
        assert_eq!(extract_files(text.clone()), (text, Vec::new()));
    }

    #[test]
    fn results_without_files_are_returned_unchanged() {
        for payload in ["plain text", r#"{ "content" : [] }"#] {
            assert_eq!(
                extract_files(payload.to_string()),
                (payload.to_string(), Vec::new())
            );
        }
    }

    #[test]
    fn mixed_attachments_are_saved_with_their_own_extensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("out.bin");
        let attachments = [
            Attachment::from(test_png_attachment(4, 4)),
            FileAttachment::new("application/pdf", None, b"pdf".to_vec()).into(),
        ];

        let saved = save_attachments(target.to_str().unwrap(), &attachments, false).expect("save");

        let names: Vec<_> = saved
            .iter()
            .map(|path| Path::new(path).file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["out-1.png", "out-2.pdf"]);
        assert_eq!(std::fs::read(&saved[1]).unwrap(), b"pdf");
        assert!(matches!(
            save_attachments(target.to_str().unwrap(), &attachments, false),
            Err(ExportError::AlreadyExists)
        ));
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(format_size(13), "13 bytes");
        assert_eq!(format_size(14 * 1024), "14 KB");
        assert_eq!(format_size(1024 * 1024 * 5 / 4), "1.2 MB");
        assert_eq!(encoded_size("AAAA AA=="), 4);
    }
}
