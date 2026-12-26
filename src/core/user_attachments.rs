//! Files that the user attaches to a message, and the placeholders that stand for
//! them in its text.

use crate::core::image::{
    detect_image_format, fit_image_for_model, is_gif, still_gif_to_png, ImageAttachment,
};
use crate::core::image::{ImageError, MAX_IMAGE_BYTES};
use base64::Engine as _;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

/// Largest text file that can be attached. It is sent with every request.
const MAX_TEXT_BYTES: usize = 256 * 1024;
/// Largest PDF, recording or video. OpenAI accepts 50 MB of encoded files per
/// request, and encoding adds a third.
const MAX_MEDIA_BYTES: usize = 32 * 1024 * 1024;
/// Files from this size on are worth a remark, as every request includes them.
const LARGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 40;
const UNSUPPORTED: &str = "only text files, images (PNG, JPEG, WebP, GIF), PDFs, audio (MP3, WAV) \
     and video (MP4, MOV, WebM, MPEG) work";

/// A text file that is part of a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// The placeholder in the message.
    pub label: String,
    pub text: Arc<str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Pdf,
    Audio,
    Video,
}

impl MediaKind {
    /// The first word of a placeholder.
    fn word(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Audio => "Audio",
            Self::Video => "Video",
        }
    }
}

/// A file that models get in its original format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    /// The placeholder in the message.
    pub label: String,
    pub name: String,
    pub kind: MediaKind,
    pub mime_type: &'static str,
    /// In base64.
    pub data: Arc<str>,
}

impl MediaFile {
    /// A file without a placeholder, or `None` if it has none of the formats that
    /// models commonly accept.
    pub fn from_bytes(bytes: &[u8], name: String) -> Option<Self> {
        let (kind, mime_type) = detect_media(bytes)?;
        Some(Self {
            label: String::new(),
            name,
            kind,
            mime_type,
            data: base64::prelude::BASE64_STANDARD.encode(bytes).into(),
        })
    }

    pub fn to_data_uri(&self) -> String {
        format!("data:{};base64,{}", self.mime_type, self.data)
    }

    /// Size to mention to the user, if it is large.
    pub fn notable_size(&self) -> Option<String> {
        let size = self.data.len() / 4 * 3;
        (size >= LARGE_BYTES).then(|| crate::core::attachments::format_size(size as u64))
    }
}

fn detect_media(bytes: &[u8]) -> Option<(MediaKind, &'static str)> {
    let at = |offset: usize, expected: &[u8]| {
        bytes
            .get(offset..)
            .is_some_and(|rest| rest.starts_with(expected))
    };
    if at(0, b"%PDF-") {
        return Some((MediaKind::Pdf, "application/pdf"));
    }
    if at(0, b"RIFF") && at(8, b"WAVE") {
        return Some((MediaKind::Audio, "audio/wav"));
    }
    // The layer bits tell a frame of MP3 from one of AAC.
    let mp3_frame = matches!(bytes, [0xFF, second, ..] if second & 0xE6 == 0xE2);
    if at(0, b"ID3") || mp3_frame {
        return Some((MediaKind::Audio, "audio/mpeg"));
    }
    if at(4, b"ftyp") {
        let brand = bytes.get(8..12)?;
        return match brand {
            b"qt  " => Some((MediaKind::Video, "video/mov")),
            b"isom" | b"iso2" | b"iso4" | b"iso5" | b"iso6" | b"avc1" | b"mp41" | b"mp42"
            | b"M4V " | b"dash" | b"MSNV" => Some((MediaKind::Video, "video/mp4")),
            _ => None,
        };
    }
    let start = &bytes[..bytes.len().min(64)];
    if at(0, &[0x1A, 0x45, 0xDF, 0xA3]) && start.windows(4).any(|part| part == b"webm") {
        return Some((MediaKind::Video, "video/webm"));
    }
    if at(0, &[0, 0, 1, 0xBA]) {
        return Some((MediaKind::Video, "video/mpeg"));
    }
    None
}

/// Office documents: ZIP archives with known parts, or the older binary format.
fn is_office_document(bytes: &[u8], path: &Path) -> bool {
    let extension = path.extension().and_then(|extension| extension.to_str());
    let office = [
        "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp",
    ];
    let container = bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"\xD0\xCF\x11\xE0");
    container
        && extension.is_some_and(|extension| {
            office
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserAttachment {
    Image(ImageAttachment),
    Media(MediaFile),
    Text(TextFile),
}

/// The content of a file before it has a place in a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedFile {
    Image(ImageAttachment),
    /// Has no placeholder yet.
    Media(MediaFile),
    Text {
        name: String,
        text: Arc<str>,
    },
}

impl UserAttachment {
    /// Gives it a placeholder with a number that `existing` labels don't use.
    pub fn relabel<'a>(self, existing: impl Iterator<Item = &'a str>) -> Self {
        let file = match self {
            Self::Image(image) => LoadedFile::Image(image),
            Self::Media(file) => LoadedFile::Media(file),
            Self::Text(file) => LoadedFile::Text {
                name: label_name(&file.label).to_string(),
                text: file.text,
            },
        };
        file.into_attachment(existing)
    }

    /// The placeholder that stands for it. Unique among a conversation's
    /// attachments.
    pub fn label(&self) -> &str {
        match self {
            Self::Image(image) => image.label.as_deref().unwrap_or_default(),
            Self::Media(file) => &file.label,
            Self::Text(file) => &file.label,
        }
    }
}

impl LoadedFile {
    /// Reads a file in one of the formats that can be attached.
    pub fn read(path: &Path) -> Result<Self, String> {
        let metadata = std::fs::metadata(path).map_err(|err| err.to_string())?;
        if metadata.is_dir() {
            return Err("it is a directory".to_string());
        }
        if !metadata.is_file() {
            return Err("it is not a regular file".to_string());
        }
        if metadata.len() > MAX_MEDIA_BYTES as u64 {
            return Err(too_large(MAX_MEDIA_BYTES));
        }
        let bytes = std::fs::read(path).map_err(|err| err.to_string())?;
        let name = path
            .file_name()
            .map(|name| display_name(&name.to_string_lossy()))
            .unwrap_or_default();
        if is_gif(&bytes) {
            return Self::image(&still_gif_to_png(&bytes)?, Some(name));
        }
        if detect_image_format(&bytes).is_some() {
            return Self::image(&bytes, Some(name));
        }
        if let Some(file) = MediaFile::from_bytes(&bytes, name.clone()) {
            return Ok(Self::Media(file));
        }
        if is_office_document(&bytes, path) {
            return Err(
                "Office documents aren't supported; you can export it as a PDF".to_string(),
            );
        }
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => return Err(UNSUPPORTED.to_string()),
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
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(format!("{} for an image", too_large(MAX_IMAGE_BYTES)));
        }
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
        let kind = match &self {
            Self::Image(_) => "Image",
            Self::Media(file) => file.kind.word(),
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
            Self::Media(mut file) => {
                file.label = format!("[{kind} #{number}: {}]", file.name);
                UserAttachment::Media(file)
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

/// The file name in a label such as `[File #1: notes.txt]`.
fn label_name(label: &str) -> &str {
    label
        .split_once(": ")
        .map_or(label, |(_, name)| name.trim_end_matches(']'))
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
            ("a.gif", &b"GIF89a\x00\xff"[..], "GIF"),
            ("a.docx", &b"PK\x03\x04\xff"[..], "export it as a PDF"),
            ("a.zip", &b"PK\x03\x04\xff"[..], "only text files"),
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
    fn media_is_recognized_by_content() {
        for (bytes, expected) in [
            (&b"%PDF-1.7"[..], Some((MediaKind::Pdf, "application/pdf"))),
            (
                b"RIFF\x24\0\0\0WAVEfmt ",
                Some((MediaKind::Audio, "audio/wav")),
            ),
            (b"ID3\x04", Some((MediaKind::Audio, "audio/mpeg"))),
            (b"\xFF\xFB\x90\x00", Some((MediaKind::Audio, "audio/mpeg"))),
            // AAC and JPEG start with the same byte.
            (b"\xFF\xF1\x50\x80", None),
            (b"\xFF\xD8\xFF\xE0", None),
            (b"\0\0\0\x20ftypisom", Some((MediaKind::Video, "video/mp4"))),
            (b"\0\0\0\x14ftypqt  ", Some((MediaKind::Video, "video/mov"))),
            (b"\0\0\0\x20ftypM4A ", None),
            (b"\0\0\0\x20ftypheic", None),
            (
                b"\x1A\x45\xDF\xA3\x9F\x42\x82\x84webm",
                Some((MediaKind::Video, "video/webm")),
            ),
            (b"\x1A\x45\xDF\xA3\x42\x82\x88matroska", None),
            (b"\0\0\x01\xBA", Some((MediaKind::Video, "video/mpeg"))),
            (b"text", None),
        ] {
            assert_eq!(detect_media(bytes), expected, "{bytes:?}");
        }
        let file = MediaFile::from_bytes(b"%PDF-1.7", "a.pdf".into()).unwrap();
        assert_eq!(
            file.to_data_uri(),
            "data:application/pdf;base64,JVBERi0xLjc="
        );
        let labels = ["[PDF #1: b.pdf]", "[Audio #4: c.mp3]"];
        let attached = LoadedFile::Media(file).into_attachment(labels.into_iter());
        assert_eq!(attached.label(), "[PDF #2: a.pdf]");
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
