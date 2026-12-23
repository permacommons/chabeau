//! Image attachment parsing and validation shared by provider, MCP, and UI
//! rendering paths.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::Path;

/// Maximum decoded image size accepted from remote payloads.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum image dimension accepted for inline display.
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGES_PER_RESULT: usize = 32;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// An image attached to a transcript message.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub mime_type: String,
    /// Base64-encoded image bytes.
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
}

impl ImageAttachment {
    pub fn new(mime_type: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            mime_type: mime_type.into(),
            data: data.into(),
            alt: None,
        }
    }

    pub fn with_alt(mut self, alt: impl Into<String>) -> Self {
        let alt = alt.into();
        if !alt.trim().is_empty() {
            self.alt = Some(alt);
        }
        self
    }
}

/// Metadata decoded from a PNG header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PngInfo {
    pub width: u32,
    pub height: u32,
    pub content_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    TooLarge,
    InvalidBase64,
    UnsupportedFormat(String),
    InvalidPng,
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImageError::TooLarge => write!(f, "image data is too large"),
            ImageError::InvalidBase64 => write!(f, "image data is not valid base64"),
            ImageError::UnsupportedFormat(mime) => {
                write!(f, "inline preview is unavailable for {mime}")
            }
            ImageError::InvalidPng => write!(f, "image data is not a valid PNG"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Decode and validate the base64 payload while enforcing size limits.
pub fn decode_image_bytes(attachment: &ImageAttachment) -> Result<Vec<u8>, ImageError> {
    if !within_early_payload_bound(&attachment.data) {
        return Err(ImageError::TooLarge);
    }
    let compact: String = attachment
        .data
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace())
        .collect();
    let max_encoded = max_encoded_len();
    if compact.len() > max_encoded {
        return Err(ImageError::TooLarge);
    }
    let bytes = base64::prelude::BASE64_STANDARD
        .decode(compact.as_bytes())
        .map_err(|_| ImageError::InvalidBase64)?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    Ok(bytes)
}

/// Inspect an attachment and return PNG dimensions and a stable content hash.
pub fn inspect_png(attachment: &ImageAttachment) -> Result<PngInfo, ImageError> {
    let mime = normalized_mime(&attachment.mime_type);
    if !mime.is_empty() && !mime.eq_ignore_ascii_case("image/png") {
        return Err(ImageError::UnsupportedFormat(mime.to_string()));
    }
    let bytes = decode_image_bytes(attachment)?;
    if bytes.len() < 33 || &bytes[..8] != PNG_SIGNATURE {
        return Err(ImageError::InvalidPng);
    }
    let chunk_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if chunk_len != 13 || &bytes[12..16] != b"IHDR" {
        return Err(ImageError::InvalidPng);
    }
    let stored_crc = u32::from_be_bytes([bytes[29], bytes[30], bytes[31], bytes[32]]);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[12..29]);
    if hasher.finalize() != stored_crc {
        return Err(ImageError::InvalidPng);
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(ImageError::InvalidPng);
    }
    Ok(PngInfo {
        width,
        height,
        content_hash: fnv1a64(&bytes),
    })
}

pub fn normalized_mime(mime: &str) -> &str {
    mime.split(';').next().unwrap_or("").trim()
}

/// File extension used when saving an image with the given MIME type.
pub fn extension_for_mime(mime_type: &str) -> &'static str {
    match normalized_mime(mime_type).to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "bin",
    }
}

/// Expand one destination filename into one or more numbered paths for a
/// multi-image message.
pub fn image_output_paths(filename: &str, count: usize) -> Vec<String> {
    if count <= 1 {
        return vec![filename.to_string()];
    }
    let path = Path::new(filename);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(filename);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(file_name);
    let extension = path.extension().and_then(|extension| extension.to_str());
    (1..=count)
        .map(|index| {
            let name = match extension {
                Some(extension) => format!("{stem}-{index}.{extension}"),
                None => format!("{stem}-{index}"),
            };
            match parent {
                Some(parent) => parent.join(name).to_string_lossy().into_owned(),
                None => name,
            }
        })
        .collect()
}

#[derive(Debug)]
pub enum SaveImageError {
    InvalidImage(ImageError),
    AlreadyExists,
    Io(std::io::Error),
}

impl std::fmt::Display for SaveImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SaveImageError::InvalidImage(error) => write!(f, "invalid image data: {error}"),
            SaveImageError::AlreadyExists => write!(f, "file already exists"),
            SaveImageError::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for SaveImageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SaveImageError::InvalidImage(error) => Some(error),
            SaveImageError::Io(error) => Some(error),
            SaveImageError::AlreadyExists => None,
        }
    }
}

/// Decode and write one or more image attachments to disk. Multiple images are
/// saved with numbered filenames derived from `filename`.
pub fn save_images_to_files(
    filename: &str,
    images: &[ImageAttachment],
    overwrite: bool,
) -> Result<Vec<String>, SaveImageError> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let decoded = images
        .iter()
        .map(decode_image_bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(SaveImageError::InvalidImage)?;
    let paths = image_output_paths(filename, images.len());
    if !overwrite && paths.iter().any(|path| Path::new(path).exists()) {
        return Err(SaveImageError::AlreadyExists);
    }
    for (path, bytes) in paths.iter().zip(decoded.iter()) {
        fs::write(path, bytes).map_err(SaveImageError::Io)?;
    }
    Ok(paths)
}

fn max_encoded_len() -> usize {
    (MAX_IMAGE_BYTES / 3 + 1) * 4
}

fn within_early_payload_bound(data: &str) -> bool {
    data.len() <= max_encoded_len().saturating_mul(2)
}

pub(crate) fn content_hash(bytes: &[u8]) -> u64 {
    fnv1a64(bytes)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Extract image attachments from a serialized MCP tool/resource payload.
pub fn extract_mcp_images_from_payload(payload: &str) -> Vec<ImageAttachment> {
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return Vec::new();
    };
    let mut images = Vec::new();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for block in content {
            collect_content_block_image(block, &mut images);
        }
    }
    if let Some(contents) = value.get("contents").and_then(Value::as_array) {
        for item in contents {
            collect_resource_image(item, &mut images);
        }
    }
    images.truncate(MAX_IMAGES_PER_RESULT);
    images
}

fn collect_content_block_image(block: &Value, images: &mut Vec<ImageAttachment>) {
    if images.len() >= MAX_IMAGES_PER_RESULT {
        return;
    }
    match block.get("type").and_then(Value::as_str) {
        Some("image") => {
            let Some(data) = block.get("data").and_then(Value::as_str) else {
                return;
            };
            let mime = block
                .get("mimeType")
                .or_else(|| block.get("mime_type"))
                .and_then(Value::as_str)
                .filter(|mime| !mime.trim().is_empty())
                .unwrap_or("image/png");
            let mut image = ImageAttachment::new(mime.trim(), data.trim());
            if let Some(alt) = block.get("alt").and_then(Value::as_str) {
                image = image.with_alt(alt);
            }
            push_unique_image(images, image);
        }
        Some("resource") => {
            if let Some(resource) = block.get("resource") {
                collect_resource_image(resource, images);
            }
        }
        _ => {}
    }
}

fn collect_resource_image(resource: &Value, images: &mut Vec<ImageAttachment>) {
    if images.len() >= MAX_IMAGES_PER_RESULT {
        return;
    }
    let mime = resource
        .get("mimeType")
        .or_else(|| resource.get("mime_type"))
        .and_then(Value::as_str)
        .map(normalized_mime)
        .unwrap_or_default();
    if !mime.starts_with("image/") {
        return;
    }
    let Some(blob) = resource.get("blob").and_then(Value::as_str) else {
        return;
    };
    let mut image = ImageAttachment::new(mime, blob.trim());
    if let Some(uri) = resource.get("uri").and_then(Value::as_str) {
        image = image.with_alt(uri);
    }
    push_unique_image(images, image);
}

fn push_unique_image(images: &mut Vec<ImageAttachment>, image: ImageAttachment) {
    if image.data.is_empty() || !within_early_payload_bound(&image.data) {
        return;
    }
    if !images
        .iter()
        .any(|existing| existing.mime_type == image.mime_type && existing.data == image.data)
    {
        images.push(image);
    }
}

/// Parse a base64 image data URI into an attachment.
pub fn parse_data_uri_image(uri: &str, alt: Option<&str>) -> Option<ImageAttachment> {
    let rest = uri.strip_prefix("data:").or_else(|| {
        uri.get(..5)
            .filter(|prefix| prefix.eq_ignore_ascii_case("data:"))
            .map(|_| &uri[5..])
    })?;
    let (meta, data) = rest.split_once(',')?;
    let mut parts = meta.split(';');
    let mime = parts.next()?.trim();
    if !mime.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    let is_base64 = parts.any(|part| part.trim().eq_ignore_ascii_case("base64"));
    if !is_base64 {
        return None;
    }
    let data = data.trim();
    if data.is_empty() || data.len() > max_encoded_len() {
        return None;
    }
    let mut image = ImageAttachment::new(mime, data);
    if let Some(alt) = alt {
        image = image.with_alt(alt);
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn sample_png(width: u32, height: u32, extra: &[u8]) -> Vec<u8> {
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
        bytes.extend_from_slice(extra);
        bytes
    }

    fn png_attachment(width: u32, height: u32) -> ImageAttachment {
        let bytes = sample_png(width, height, b"payload");
        ImageAttachment::new("image/png", base64::prelude::BASE64_STANDARD.encode(&bytes))
    }

    #[test]
    fn inspect_png_reads_dimensions_and_hash() {
        let info = inspect_png(&png_attachment(640, 480)).expect("valid png");
        assert_eq!(info.width, 640);
        assert_eq!(info.height, 480);
        assert_ne!(info.content_hash, 0);
    }

    #[test]
    fn inspect_png_rejects_invalid_and_unsupported_images() {
        let invalid = ImageAttachment::new("image/png", "not base64!");
        assert_eq!(inspect_png(&invalid), Err(ImageError::InvalidBase64));

        let jpeg = ImageAttachment::new(
            "image/jpeg",
            base64::prelude::BASE64_STANDARD.encode([1u8, 2, 3]),
        );
        assert_eq!(
            inspect_png(&jpeg),
            Err(ImageError::UnsupportedFormat("image/jpeg".into()))
        );

        let bad_dimensions = png_attachment(0, 10);
        assert_eq!(inspect_png(&bad_dimensions), Err(ImageError::InvalidPng));
    }

    #[test]
    fn parse_data_uri_reads_base64_png() {
        let image =
            parse_data_uri_image("data:image/png;base64,AAAA", Some("chart")).expect("data uri");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(image.data, "AAAA");
        assert_eq!(image.alt.as_deref(), Some("chart"));
        assert!(parse_data_uri_image("data:image/png,raw", None).is_none());
        assert!(parse_data_uri_image("https://example.com/a.png", None).is_none());
    }

    #[test]
    fn extracts_mcp_image_and_resource_blocks() {
        let payload = json!({
            "content": [
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "resource", "resource": {
                    "uri": "file:///chart.png",
                    "mimeType": "image/png",
                    "blob": "BBBB"
                }}
            ],
            "contents": [
                {"uri": "file:///diagram.jpg", "mimeType": "image/jpeg", "blob": "CCCC"}
            ]
        })
        .to_string();
        let images = extract_mcp_images_from_payload(&payload);
        assert_eq!(images.len(), 3);
        assert_eq!(images[0].data, "AAAA");
        assert_eq!(images[1].alt.as_deref(), Some("file:///chart.png"));
        assert_eq!(images[2].mime_type, "image/jpeg");
    }

    #[test]
    fn inspect_png_rejects_corrupt_crc_and_excessive_dimensions() {
        let mut bytes = sample_png(16, 16, b"");
        bytes[30] ^= 0xff;
        let corrupt =
            ImageAttachment::new("image/png", base64::prelude::BASE64_STANDARD.encode(bytes));
        assert_eq!(inspect_png(&corrupt), Err(ImageError::InvalidPng));

        let huge = png_attachment(MAX_IMAGE_DIMENSION + 1, 10);
        assert_eq!(inspect_png(&huge), Err(ImageError::InvalidPng));
    }

    #[test]
    fn inspect_png_accepts_mime_case_and_whitespace_base64() {
        let encoded = crate::utils::test_utils::test_png_attachment(8, 4).data;
        let wrapped = format!("{}\n{}", &encoded[..8], &encoded[8..]);
        let image = ImageAttachment::new("IMAGE/PNG; charset=binary", wrapped);
        let info = inspect_png(&image).expect("valid png");
        assert_eq!((info.width, info.height), (8, 4));
    }

    #[test]
    fn parse_data_uri_is_case_insensitive_and_rejects_non_images() {
        let image = parse_data_uri_image("DATA:image/png;BASE64,AAAA", None)
            .expect("case-insensitive data uri");
        assert_eq!(image.mime_type, "image/png");
        assert!(parse_data_uri_image("data:text/plain;base64,AAAA", None).is_none());
        assert!(parse_data_uri_image("data:image/png;base64,", None).is_none());
    }

    #[test]
    fn extracts_nested_resource_and_ignores_non_image_resources() {
        let payload = json!({
            "content": [
                {"type": "resource", "resource": {
                    "uri": "file:///chart.png",
                    "mimeType": "image/png",
                    "blob": "AAAA"
                }},
                {"type": "resource", "resource": {
                    "uri": "file:///notes.txt",
                    "mimeType": "text/plain",
                    "blob": "BBBB"
                }},
                {"type": "resource_link", "uri": "https://example.com"}
            ]
        })
        .to_string();
        let images = extract_mcp_images_from_payload(&payload);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].data, "AAAA");
        assert_eq!(images[0].alt.as_deref(), Some("file:///chart.png"));
        assert!(extract_mcp_images_from_payload("not json").is_empty());
    }

    #[test]
    fn rejects_oversized_image_payload() {
        let oversized = ImageAttachment::new(
            "image/png",
            base64::prelude::BASE64_STANDARD.encode(vec![0u8; MAX_IMAGE_BYTES + 1]),
        );
        assert_eq!(decode_image_bytes(&oversized), Err(ImageError::TooLarge));
    }
    #[test]
    fn image_output_paths_numbers_multi_image_names_and_preserves_parent() {
        assert_eq!(image_output_paths("chart.png", 1), vec!["chart.png"]);
        assert_eq!(
            image_output_paths("chart.png", 2),
            vec!["chart-1.png", "chart-2.png"]
        );
        assert_eq!(
            image_output_paths("out/chart", 2),
            vec!["out/chart-1", "out/chart-2"]
        );
    }

    #[test]
    fn save_images_to_files_handles_single_multi_conflict_and_invalid() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = crate::utils::test_utils::test_png_attachment(16, 16);
        let second = crate::utils::test_utils::test_png_attachment(32, 16);

        let single = dir.path().join("one.png");
        let saved = save_images_to_files(
            single.to_str().unwrap(),
            std::slice::from_ref(&first),
            false,
        )
        .expect("save single");
        assert_eq!(saved, vec![single.to_string_lossy().into_owned()]);
        assert_eq!(
            fs::read(&single).unwrap(),
            decode_image_bytes(&first).unwrap()
        );
        assert!(matches!(
            save_images_to_files(
                single.to_str().unwrap(),
                std::slice::from_ref(&first),
                false
            ),
            Err(SaveImageError::AlreadyExists)
        ));
        save_images_to_files(single.to_str().unwrap(), std::slice::from_ref(&first), true)
            .expect("overwrite");

        let multi = dir.path().join("multi.png");
        let saved = save_images_to_files(multi.to_str().unwrap(), &[first, second], false)
            .expect("save multi");
        assert_eq!(
            saved,
            vec![
                dir.path()
                    .join("multi-1.png")
                    .to_string_lossy()
                    .into_owned(),
                dir.path()
                    .join("multi-2.png")
                    .to_string_lossy()
                    .into_owned(),
            ]
        );
        assert!(dir.path().join("multi-1.png").exists());
        assert!(dir.path().join("multi-2.png").exists());

        let invalid = ImageAttachment::new("image/png", "not-base64");
        let invalid_path = dir.path().join("invalid.png");
        assert!(matches!(
            save_images_to_files(invalid_path.to_str().unwrap(), &[invalid], false),
            Err(SaveImageError::InvalidImage(_))
        ));
        assert!(!invalid_path.exists());
    }
}
