//! Files that the user attaches to a message, and the placeholders that stand for
//! them in its text.

use crate::core::image::{detect_image_format, fit_image_for_model, ImageAttachment};
use crate::core::image::{ImageError, MAX_IMAGE_BYTES};
use base64::Engine as _;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

/// Largest text file that can be attached. It is sent with every request.
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_NAME_CHARS: usize = 40;

/// A text file that is part of a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// The placeholder in the message.
    pub label: String,
    pub text: Arc<str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserAttachment {
    Image(ImageAttachment),
    Text(TextFile),
}

/// The content of a file before it has a place in a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedFile {
    Image(ImageAttachment),
    Text { name: String, text: Arc<str> },
}

impl UserAttachment {
    /// The placeholder that stands for it. Unique among a conversation's
    /// attachments.
    pub fn label(&self) -> &str {
        match self {
            Self::Image(image) => image.label.as_deref().unwrap_or_default(),
            Self::Text(file) => &file.label,
        }
    }
}

impl LoadedFile {
    /// Reads an image or a text file.
    pub fn read(path: &Path) -> Result<Self, String> {
        let metadata = std::fs::metadata(path).map_err(|err| err.to_string())?;
        if metadata.is_dir() {
            return Err("it is a directory".to_string());
        }
        if !metadata.is_file() {
            return Err("it is not a regular file".to_string());
        }
        if metadata.len() > MAX_IMAGE_BYTES as u64 {
            return Err(too_large(MAX_IMAGE_BYTES));
        }
        let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
        let name = path
            .file_name()
            .map(|name| display_name(&name.to_string_lossy()))
            .unwrap_or_default();
        if detect_image_format(&bytes).is_some() {
            return Self::image(&bytes, Some(name));
        }
        if bytes.starts_with(b"%PDF-") {
            return Err("PDFs can't be attached yet".to_string());
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => return Err("only text files and PNG, JPEG or WebP images work".to_string()),
        };
        if text.len() > MAX_TEXT_BYTES {
            return Err(format!("{} for a text file", too_large(MAX_TEXT_BYTES)));
        }
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if text.trim().is_empty() {
            return Err("it is empty".to_string());
        }
        Ok(Self::Text {
            name,
            text: text.into(),
        })
    }

    /// An image, scaled down to a size that models accept.
    pub fn image(bytes: &[u8], name: Option<String>) -> Result<Self, String> {
        let format = detect_image_format(bytes)
            .ok_or_else(|| ImageError::InvalidImage.to_string())?
            .mime_type();
        let data = base64::prelude::BASE64_STANDARD.encode(bytes);
        let image = ImageAttachment::new(format, data).with_alt(name.unwrap_or_default());
        fit_image_for_model(&image)
            .map(Self::Image)
            .map_err(|err| err.to_string())
    }

    /// Gives it a placeholder with a number that `existing` labels don't use.
    pub fn into_attachment<'a>(self, existing: impl Iterator<Item = &'a str>) -> UserAttachment {
        let kind = match self {
            Self::Image(_) => "Image",
            Self::Text { .. } => "File",
        };
        let number = existing
            .filter_map(|label| label_number(label, kind))
            .max()
            .unwrap_or(0)
            + 1;
        match self {
            Self::Image(mut image) => {
                image.label = Some(format!("[Image #{number}]"));
                UserAttachment::Image(image)
            }
            Self::Text { name, text } => UserAttachment::Text(TextFile {
                label: format!("[File #{number}: {name}]"),
                text,
            }),
        }
    }
}

fn too_large(limit: usize) -> String {
    format!(
        "it is larger than {}, the limit",
        crate::core::attachments::format_size(limit as u64)
    )
}

/// A file name that is safe inside a placeholder.
fn display_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| match c {
            '[' => '(',
            ']' => ')',
            '"' | '<' | '>' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    crate::utils::text::truncate_chars(&name, MAX_NAME_CHARS)
}

fn label_number(label: &str, kind: &str) -> Option<u32> {
    let rest = label.strip_prefix('[')?.strip_prefix(kind)?;
    let rest = rest.strip_prefix(" #")?;
    let end = rest.find([':', ']'])?;
    rest[..end].parse().ok()
}

/// Byte ranges of the placeholders in a text, in order.
pub fn placeholder_ranges<'a>(
    text: &str,
    labels: impl Iterator<Item = &'a str>,
) -> Vec<Range<usize>> {
    let mut ranges: Vec<_> = labels
        .filter(|label| !label.is_empty())
        .flat_map(|label| {
            text.match_indices(label)
                .map(move |(start, _)| start..start + label.len())
        })
        .collect();
    ranges.sort_by_key(|range| range.start);
    ranges.dedup();
    ranges
}

/// The attachments that a text refers to, in the order of their placeholders.
pub fn used_in(text: &str, attachments: &[UserAttachment]) -> Vec<UserAttachment> {
    let mut used: Vec<_> = attachments
        .iter()
        .filter(|attachment| !attachment.label().is_empty())
        .filter_map(|attachment| Some((text.find(attachment.label())?, attachment)))
        .collect();
    used.sort_by_key(|(position, _)| *position);
    let mut result: Vec<UserAttachment> = Vec::with_capacity(used.len());
    for (_, attachment) in used {
        if !result.iter().any(|kept| kept.label() == attachment.label()) {
            result.push(attachment.clone());
        }
    }
    result
}

/// Adds the content of text files to a message for a model.
pub fn append_files(message: &str, files: &[TextFile]) -> String {
    let mut text = message.to_string();
    for file in files {
        text.push_str(&format!(
            "\n\n<attached_file placeholder=\"{}\">\n{}\n</attached_file>",
            file.label,
            file.text.trim_end_matches('\n')
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::test_utils::test_png_bytes;

    #[test]
    fn files_are_read_by_content() {
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            LoadedFile::read(&path)
        };
        let large = crate::core::image::encode_png_rgba(&crate::core::image::DecodedImage {
            width: 3000,
            height: 30,
            pixels: vec![200; 3000 * 30 * 4],
        })
        .unwrap();
        let Ok(LoadedFile::Image(image)) = read("wrong.txt", &large) else {
            panic!("expected an image");
        };
        let info = crate::core::image::inspect_image(&image).unwrap();
        assert_eq!((info.width, info.height), (1568, 16));
        assert_eq!(image.alt.as_deref(), Some("wrong.txt"));

        assert_eq!(
            read("a[1].rs", "\u{feff}fn main() {}\n".as_bytes()),
            Ok(LoadedFile::Text {
                name: "a(1).rs".into(),
                text: "fn main() {}\n".into(),
            })
        );
        for (name, bytes, expected) in [
            ("a.pdf", &b"%PDF-1.7"[..], "PDFs"),
            ("a.gif", &b"GIF89a\x00\xff"[..], "only text files"),
            ("zero", &b"a\0b"[..], "only text files"),
            ("empty", &b" \n"[..], "empty"),
            ("big", &vec![b'a'; MAX_TEXT_BYTES + 1][..], "larger than"),
        ] {
            let error = read(name, bytes).unwrap_err();
            assert!(error.contains(expected), "{name}: {error}");
        }
        assert!(LoadedFile::read(dir.path())
            .unwrap_err()
            .contains("directory"));
    }

    #[test]
    fn labels_are_numbered_per_kind() {
        let text = |name: &str| LoadedFile::Text {
            name: name.into(),
            text: "x".into(),
        };
        let labels = ["[Image #7]", "[File #2: a #9]", "junk"];
        let label = |file: LoadedFile| file.into_attachment(labels.into_iter()).label().to_string();
        assert_eq!(label(text("b.txt")), "[File #3: b.txt]");
        let image = LoadedFile::image(&test_png_bytes(4, 4), None).unwrap();
        assert_eq!(label(image), "[Image #8]");
    }

    #[test]
    fn used_attachments_follow_the_text() {
        let file = |label: &str| {
            UserAttachment::Text(TextFile {
                label: label.into(),
                text: "x".into(),
            })
        };
        let all = [
            file("[File #1: a]"),
            file("[File #2: b]"),
            file("[File #3: c]"),
        ];
        let used = used_in("[File #3: c] and [File #1: a], [File #3: c]", &all);
        let labels: Vec<_> = used.iter().map(UserAttachment::label).collect();
        assert_eq!(labels, ["[File #3: c]", "[File #1: a]"]);
    }
}
