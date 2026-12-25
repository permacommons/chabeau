//! Image attachment parsing and validation shared by provider, MCP, and UI
//! rendering paths.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::path::Path;
use std::sync::OnceLock;

/// Maximum decoded image size accepted from remote payloads.
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum image dimension accepted for inline display.
pub const MAX_IMAGE_DIMENSION: u32 = 16_384;
const MAX_IMAGES_PER_RESULT: usize = 32;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// An image attached to a transcript message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageAttachment {
    pub mime_type: String,
    /// Base64-encoded image bytes.
    pub data: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
    #[serde(skip)]
    cached_info: OnceLock<Result<ImageInfo, ImageError>>,
}

impl PartialEq for ImageAttachment {
    fn eq(&self, other: &Self) -> bool {
        self.mime_type == other.mime_type && self.data == other.data && self.alt == other.alt
    }
}

impl Eq for ImageAttachment {}

impl Hash for ImageAttachment {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mime_type.hash(state);
        self.alt.hash(state);
        self.data.len().hash(state);
        const SAMPLE: usize = 64;
        let bytes = self.data.as_bytes();
        if bytes.len() <= SAMPLE * 3 {
            bytes.hash(state);
        } else {
            let mid = bytes.len() / 2;
            bytes[..SAMPLE].hash(state);
            bytes[mid - SAMPLE / 2..mid + SAMPLE / 2].hash(state);
            bytes[bytes.len() - SAMPLE..].hash(state);
        }
    }
}

impl ImageAttachment {
    pub fn new(mime_type: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            mime_type: mime_type.into(),
            data: data.into(),
            alt: None,
            cached_info: OnceLock::new(),
        }
    }

    pub(crate) fn from_encoded_with_info(
        mime_type: impl Into<String>,
        data: impl Into<String>,
        alt: Option<String>,
        info: ImageInfo,
    ) -> Self {
        let cached_info = OnceLock::new();
        let _ = cached_info.set(Ok(info));
        Self {
            mime_type: mime_type.into(),
            data: data.into(),
            alt,
            cached_info,
        }
    }

    pub fn with_alt(mut self, alt: impl Into<String>) -> Self {
        let alt = alt.into();
        if !alt.trim().is_empty() {
            self.alt = Some(alt);
        }
        self
    }

    /// Stable content-derived id that models use to refer to this image.
    ///
    /// Returns `None` for payloads that cannot be decoded as a supported image.
    pub fn reference_id(&self) -> Option<String> {
        inspect_image(self)
            .ok()
            .map(|info| format!("img_{:016x}", info.content_hash))
    }

    /// Base64 payload without embedded whitespace, for provider requests.
    pub fn compact_data(&self) -> String {
        self.data
            .chars()
            .filter(|ch| !ch.is_ascii_whitespace())
            .collect()
    }

    /// Data URI for provider requests, using the MIME type detected from the
    /// image bytes when available.
    pub fn to_data_uri(&self) -> String {
        let mime_type = inspect_image(self).map_or_else(
            |_| normalized_mime(&self.mime_type),
            |info| info.format.mime_type(),
        );
        format!("data:{mime_type};base64,{}", self.compact_data())
    }
}

/// Supported inline image formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Png,
    Jpeg,
    WebP,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::WebP => "image/webp",
        }
    }
}

/// Metadata inspected from an inline image header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImageInfo {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub content_hash: u64,
}

/// Decoded image pixels in row-major RGBA8 order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    TooLarge,
    InvalidBase64,
    UnsupportedFormat(String),
    InvalidImage,
}

impl std::fmt::Display for ImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImageError::TooLarge => write!(f, "image data is too large"),
            ImageError::InvalidBase64 => write!(f, "image data is not valid base64"),
            ImageError::UnsupportedFormat(mime) => {
                write!(f, "inline preview is unavailable for {mime}")
            }
            ImageError::InvalidImage => write!(f, "image data is not valid"),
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

fn is_supported_inline_mime(mime: &str) -> bool {
    matches!(
        mime.to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/webp"
    )
}

/// Detect an inline image format from its leading bytes.
pub fn detect_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(PNG_SIGNATURE) {
        Some(ImageFormat::Png)
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        Some(ImageFormat::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::WebP)
    } else {
        None
    }
}

fn inspect_png_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 33 || &bytes[..8] != PNG_SIGNATURE {
        return None;
    }
    let chunk_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if chunk_len != 13 || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let stored_crc = u32::from_be_bytes([bytes[29], bytes[30], bytes[31], bytes[32]]);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[12..29]);
    if hasher.finalize() != stored_crc {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (width > 0 && height > 0).then_some((width, height))
}

fn inspect_jpeg_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut index = 2usize;
    while index < bytes.len() {
        if bytes[index] != 0xFF {
            return None;
        }
        while index < bytes.len() && bytes[index] == 0xFF {
            index += 1;
        }
        let marker = *bytes.get(index)?;
        index += 1;
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        let segment_length = usize::from(u16::from_be_bytes([
            *bytes.get(index)?,
            *bytes.get(index + 1)?,
        ]));
        if segment_length < 2 || index.checked_add(segment_length)? > bytes.len() {
            return None;
        }
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if segment_length < 7 {
                return None;
            }
            let height = u32::from(u16::from_be_bytes([bytes[index + 3], bytes[index + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[index + 5], bytes[index + 6]]));
            return (width > 0 && height > 0).then_some((width, height));
        }
        index += segment_length;
    }
    None
}

fn read_le_u24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

fn inspect_webp_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 20 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let chunk = &bytes[12..16];
    let data = &bytes[20..];
    let (width, height) = match chunk {
        b"VP8 " => {
            if data.len() < 10 || data[3..6] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width = u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3FFF);
            (width, height)
        }
        b"VP8L" => {
            if data.len() < 5 || data[0] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
            ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
        }
        b"VP8X" => {
            if data.len() < 10 {
                return None;
            }
            (read_le_u24(&data[4..7]) + 1, read_le_u24(&data[7..10]) + 1)
        }
        _ => return None,
    };
    (width > 0 && height > 0).then_some((width, height))
}

fn inspect_format_dimensions(bytes: &[u8], format: ImageFormat) -> Option<(u32, u32)> {
    match format {
        ImageFormat::Png => inspect_png_bytes(bytes),
        ImageFormat::Jpeg => inspect_jpeg_bytes(bytes),
        ImageFormat::WebP => inspect_webp_bytes(bytes),
    }
}

/// Inspect an attachment and return format, dimensions, and a stable content hash.
pub fn inspect_image(attachment: &ImageAttachment) -> Result<ImageInfo, ImageError> {
    attachment
        .cached_info
        .get_or_init(|| inspect_image_uncached(attachment))
        .clone()
}

fn inspect_image_uncached(attachment: &ImageAttachment) -> Result<ImageInfo, ImageError> {
    let mime = normalized_mime(&attachment.mime_type);
    if !mime.is_empty() && !is_supported_inline_mime(mime) {
        return Err(ImageError::UnsupportedFormat(mime.to_string()));
    }
    let bytes = decode_image_bytes(attachment)?;
    inspect_image_bytes(&bytes, mime)
}

pub(crate) fn inspect_image_bytes(bytes: &[u8], mime_type: &str) -> Result<ImageInfo, ImageError> {
    let mime = normalized_mime(mime_type);
    if !mime.is_empty() && !is_supported_inline_mime(mime) {
        return Err(ImageError::UnsupportedFormat(mime.to_string()));
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ImageError::TooLarge);
    }
    let format = detect_image_format(bytes).ok_or(ImageError::InvalidImage)?;
    let (width, height) =
        inspect_format_dimensions(bytes, format).ok_or(ImageError::InvalidImage)?;
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(ImageError::InvalidImage);
    }
    Ok(ImageInfo {
        format,
        width,
        height,
        content_hash: fnv1a64(bytes),
    })
}

const MAX_DECODE_PIXELS: u64 = 16_777_216;

/// Decode supported image bytes into row-major RGBA8 pixels.
pub fn decode_rgba_from_bytes(bytes: &[u8]) -> Result<DecodedImage, ImageError> {
    let format = detect_image_format(bytes).ok_or(ImageError::InvalidImage)?;
    let (width, height) =
        inspect_format_dimensions(bytes, format).ok_or(ImageError::InvalidImage)?;
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(ImageError::InvalidImage);
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_DECODE_PIXELS {
        return Err(ImageError::TooLarge);
    }
    match format {
        ImageFormat::Png => decode_png_rgba(bytes),
        ImageFormat::Jpeg => decode_jpeg_rgba(bytes),
        ImageFormat::WebP => decode_webp_rgba(bytes),
    }
}

/// Decode a supported image, using reduced JPEG decoding when the image will
/// be downscaled for display.
pub fn decode_rgba_from_bytes_fitted(
    bytes: &[u8],
    target_width: u32,
    target_height: u32,
) -> Result<DecodedImage, ImageError> {
    if detect_image_format(bytes) == Some(ImageFormat::Jpeg) {
        if let Ok(decoded) = decode_jpeg_rgba_scaled(bytes, target_width, target_height) {
            return Ok(decoded);
        }
    }
    decode_rgba_from_bytes(bytes)
}

fn decode_jpeg_rgba_scaled(
    bytes: &[u8],
    target_width: u32,
    target_height: u32,
) -> Result<DecodedImage, ImageError> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::{JpegDecoder, JpegScale};

    let (width, height) = inspect_jpeg_bytes(bytes).ok_or(ImageError::InvalidImage)?;
    if width <= target_width && height <= target_height {
        return Err(ImageError::InvalidImage);
    }
    let candidates = [
        JpegScale::Eighth,
        JpegScale::Quarter,
        JpegScale::ThreeEighths,
        JpegScale::Half,
        JpegScale::FiveEighths,
        JpegScale::ThreeQuarters,
        JpegScale::SevenEighths,
    ];
    let scale = candidates
        .into_iter()
        .find(|scale| {
            let numerator = scale.numerator() as u64;
            let denominator = scale.denominator() as u64;
            (u64::from(width) * numerator / denominator) >= u64::from(target_width)
                && (u64::from(height) * numerator / denominator) >= u64::from(target_height)
        })
        .ok_or(ImageError::InvalidImage)?;
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .jpeg_set_scale(scale);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().map_err(|_| ImageError::InvalidImage)?;
    let (width, height) = decoder
        .output_dimensions()
        .ok_or(ImageError::InvalidImage)?;
    if width == 0 || height == 0 || pixels.len() < width.saturating_mul(height).saturating_mul(4) {
        return Err(ImageError::InvalidImage);
    }
    Ok(DecodedImage {
        width: width as u32,
        height: height as u32,
        pixels,
    })
}

fn decode_png_rgba(bytes: &[u8]) -> Result<DecodedImage, ImageError> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().map_err(|_| ImageError::InvalidImage)?;
    let (width, height) = reader.info().size();
    if width == 0 || height == 0 {
        return Err(ImageError::InvalidImage);
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_DECODE_PIXELS {
        return Err(ImageError::TooLarge);
    }
    let buffer_size = reader.output_buffer_size().ok_or(ImageError::TooLarge)?;
    let mut buffer = vec![0u8; buffer_size];
    let info = reader
        .next_frame(&mut buffer)
        .map_err(|_| ImageError::InvalidImage)?;
    let data = &buffer[..info.buffer_size()];
    if info.bit_depth != png::BitDepth::Eight {
        return Err(ImageError::InvalidImage);
    }
    let pixel_count = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or(ImageError::TooLarge)?;
    let pixels = match info.color_type {
        png::ColorType::Rgba => {
            if data.len() < pixel_count.saturating_mul(4) {
                return Err(ImageError::InvalidImage);
            }
            data[..pixel_count * 4].to_vec()
        }
        png::ColorType::Rgb => {
            if data.len() < pixel_count.saturating_mul(3) {
                return Err(ImageError::InvalidImage);
            }
            let mut rgba = Vec::with_capacity(pixel_count * 4);
            for pixel in data[..pixel_count * 3].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], u8::MAX]);
            }
            rgba
        }
        png::ColorType::Grayscale => {
            if data.len() < pixel_count {
                return Err(ImageError::InvalidImage);
            }
            let mut rgba = Vec::with_capacity(pixel_count * 4);
            for &value in &data[..pixel_count] {
                rgba.extend_from_slice(&[value, value, value, u8::MAX]);
            }
            rgba
        }
        png::ColorType::GrayscaleAlpha => {
            if data.len() < pixel_count.saturating_mul(2) {
                return Err(ImageError::InvalidImage);
            }
            let mut rgba = Vec::with_capacity(pixel_count * 4);
            for pixel in data[..pixel_count * 2].as_chunks::<2>().0 {
                rgba.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]]);
            }
            rgba
        }
        png::ColorType::Indexed => return Err(ImageError::InvalidImage),
    };
    Ok(DecodedImage {
        width,
        height,
        pixels,
    })
}

fn decode_jpeg_rgba(bytes: &[u8]) -> Result<DecodedImage, ImageError> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::JpegDecoder;

    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|_| ImageError::InvalidImage)?;
    let info = decoder.info().ok_or(ImageError::InvalidImage)?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    if width == 0 || height == 0 {
        return Err(ImageError::InvalidImage);
    }
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(ImageError::InvalidImage);
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_DECODE_PIXELS {
        return Err(ImageError::TooLarge);
    }
    let pixel_count = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or(ImageError::TooLarge)?;
    let buffer_size = decoder.output_buffer_size().ok_or(ImageError::TooLarge)?;
    if buffer_size != pixel_count.saturating_mul(4) {
        return Err(ImageError::InvalidImage);
    }
    let mut pixels = vec![0u8; buffer_size];
    decoder
        .decode_into(&mut pixels)
        .map_err(|_| ImageError::InvalidImage)?;
    Ok(DecodedImage {
        width,
        height,
        pixels,
    })
}

fn decode_webp_rgba(bytes: &[u8]) -> Result<DecodedImage, ImageError> {
    let mut decoder =
        image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(|_| ImageError::InvalidImage)?;
    decoder.set_memory_limit(
        usize::try_from(MAX_DECODE_PIXELS)
            .ok()
            .and_then(|pixels| pixels.checked_mul(4))
            .and_then(|bytes| bytes.checked_add(1024 * 1024))
            .unwrap_or(usize::MAX),
    );
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(ImageError::InvalidImage);
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_DECODE_PIXELS {
        return Err(ImageError::TooLarge);
    }
    let has_alpha = decoder.has_alpha();
    let pixel_count = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or(ImageError::TooLarge)?;
    let buffer_size = decoder.output_buffer_size().ok_or(ImageError::TooLarge)?;
    let mut buffer = vec![0u8; buffer_size];
    decoder
        .read_image(&mut buffer)
        .map_err(|_| ImageError::InvalidImage)?;
    let pixels = if has_alpha {
        if buffer.len() < pixel_count.saturating_mul(4) {
            return Err(ImageError::InvalidImage);
        }
        buffer
    } else {
        if buffer.len() < pixel_count.saturating_mul(3) {
            return Err(ImageError::InvalidImage);
        }
        let mut rgba = Vec::with_capacity(pixel_count * 4);
        for pixel in buffer[..pixel_count * 3].as_chunks::<3>().0 {
            rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], u8::MAX]);
        }
        rgba
    };
    Ok(DecodedImage {
        width,
        height,
        pixels,
    })
}

/// Encode RGBA8 pixels as a PNG payload suitable for Kitty graphics uploads.
pub fn encode_png_rgba(image: &DecodedImage) -> Result<Vec<u8>, ImageError> {
    encode_png(
        image,
        png::ColorType::Rgba,
        &image.pixels,
        png::Compression::Fastest,
    )
}

/// Encode a PNG for upload, favoring size over speed and omitting the alpha
/// channel of opaque images.
fn encode_compact_png(image: &DecodedImage) -> Result<Vec<u8>, ImageError> {
    let (pixels, _) = image.pixels.as_chunks::<4>();
    if pixels.iter().any(|pixel| pixel[3] != u8::MAX) {
        return encode_png(
            image,
            png::ColorType::Rgba,
            &image.pixels,
            png::Compression::Balanced,
        );
    }
    let rgb: Vec<u8> = pixels
        .iter()
        .flat_map(|[red, green, blue, _]| [*red, *green, *blue])
        .collect();
    encode_png(image, png::ColorType::Rgb, &rgb, png::Compression::Balanced)
}

fn encode_png(
    image: &DecodedImage,
    color: png::ColorType,
    data: &[u8],
    compression: png::Compression,
) -> Result<Vec<u8>, ImageError> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
        encoder.set_color(color);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(compression);
        let mut writer = encoder
            .write_header()
            .map_err(|_| ImageError::InvalidImage)?;
        writer
            .write_image_data(data)
            .map_err(|_| ImageError::InvalidImage)?;
    }
    Ok(bytes)
}

/// Longest edge sent to models that view an image.
const MAX_MODEL_IMAGE_EDGE: u32 = 1568;
/// Largest payload sent to models that view an image (5 MB as base64).
const MAX_MODEL_IMAGE_BYTES: usize = 3_750_000;

/// Prepare an image for a model to view, scaling it down when its dimensions or
/// payload exceed what providers commonly accept.
pub fn fit_image_for_model(attachment: &ImageAttachment) -> Result<ImageAttachment, ImageError> {
    fit_image(attachment, MAX_MODEL_IMAGE_EDGE, MAX_MODEL_IMAGE_BYTES)
}

fn fit_image(
    attachment: &ImageAttachment,
    max_edge: u32,
    max_bytes: usize,
) -> Result<ImageAttachment, ImageError> {
    let info = inspect_image(attachment)?;
    let bytes = decode_image_bytes(attachment)?;
    let mut edge = info.width.max(info.height).min(max_edge);
    if edge == info.width.max(info.height) && bytes.len() <= max_bytes {
        return Ok(ImageAttachment::from_encoded_with_info(
            info.format.mime_type(),
            attachment.compact_data(),
            attachment.alt.clone(),
            info,
        ));
    }

    let (width, height) = scale_to_edge(info.width, info.height, edge);
    let mut image = decode_rgba_from_bytes_fitted(&bytes, width, height)?;
    loop {
        let (width, height) = scale_to_edge(info.width, info.height, edge);
        image = downscale(image, width, height);
        let png = encode_compact_png(&image)?;
        if png.len() <= max_bytes {
            let info = inspect_image_bytes(&png, "image/png")?;
            return Ok(ImageAttachment::from_encoded_with_info(
                "image/png",
                base64::prelude::BASE64_STANDARD.encode(png),
                attachment.alt.clone(),
                info,
            ));
        }
        edge = edge * 3 / 4;
    }
}

/// Dimensions with the given longest edge and the same aspect ratio.
fn scale_to_edge(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let longest = u64::from(width.max(height)).max(1);
    let scale = |side: u32| {
        let scaled = (u64::from(side) * u64::from(edge) + longest / 2) / longest;
        u32::try_from(scaled).unwrap_or(edge).max(1)
    };
    (scale(width), scale(height))
}

/// Downscale in halving steps so every source pixel contributes to the result.
fn downscale(mut image: DecodedImage, width: u32, height: u32) -> DecodedImage {
    while image.width / 2 >= width && image.height / 2 >= height {
        let (half_width, half_height) = (image.width / 2, image.height / 2);
        image = resize_bilinear(&image, half_width, half_height);
    }
    resize_bilinear(&image, width, height)
}

pub(crate) fn resize_bilinear(
    source: &DecodedImage,
    target_width: u32,
    target_height: u32,
) -> DecodedImage {
    if source.width == target_width && source.height == target_height {
        return source.clone();
    }
    let mut pixels = vec![0u8; (target_width as usize) * (target_height as usize) * 4];
    let scale_x = f64::from(source.width) / f64::from(target_width);
    let scale_y = f64::from(source.height) / f64::from(target_height);
    let max_x = f64::from(source.width.saturating_sub(1));
    let max_y = f64::from(source.height.saturating_sub(1));
    let sample = |x: u32, y: u32| -> [u8; 4] {
        let offset = ((y as usize) * (source.width as usize) + x as usize) * 4;
        [
            source.pixels[offset],
            source.pixels[offset + 1],
            source.pixels[offset + 2],
            source.pixels[offset + 3],
        ]
    };
    for y in 0..target_height {
        let sy = ((f64::from(y) + 0.5) * scale_y - 0.5).clamp(0.0, max_y);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(source.height - 1);
        let fy = sy - f64::from(y0);
        for x in 0..target_width {
            let sx = ((f64::from(x) + 0.5) * scale_x - 0.5).clamp(0.0, max_x);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(source.width - 1);
            let fx = sx - f64::from(x0);
            let neighbors = [
                (sample(x0, y0), (1.0 - fx) * (1.0 - fy)),
                (sample(x1, y0), fx * (1.0 - fy)),
                (sample(x0, y1), (1.0 - fx) * fy),
                (sample(x1, y1), fx * fy),
            ];
            let mut alpha = 0.0f64;
            let mut red = 0.0f64;
            let mut green = 0.0f64;
            let mut blue = 0.0f64;
            for (pixel, weight) in neighbors {
                let weight_alpha = weight * f64::from(pixel[3]);
                alpha += weight_alpha;
                red += f64::from(pixel[0]) * weight_alpha;
                green += f64::from(pixel[1]) * weight_alpha;
                blue += f64::from(pixel[2]) * weight_alpha;
            }
            let offset = ((y as usize) * (target_width as usize) + x as usize) * 4;
            if alpha <= 0.0 {
                pixels[offset..offset + 4].fill(0);
            } else {
                pixels[offset] = (red / alpha).round().clamp(0.0, 255.0) as u8;
                pixels[offset + 1] = (green / alpha).round().clamp(0.0, 255.0) as u8;
                pixels[offset + 2] = (blue / alpha).round().clamp(0.0, 255.0) as u8;
                pixels[offset + 3] = alpha.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    DecodedImage {
        width: target_width,
        height: target_height,
        pixels,
    }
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

const INLINE_IMAGE_OMITTED_PREFIX: &str = "[inline image omitted from text input:";

/// Replace inline image base64 payloads in a serialized tool result with short
/// text placeholders so they are not counted as model input text. Placeholders
/// for valid images carry the image's reference id.
pub fn sanitize_tool_payload_images(payload: &str) -> String {
    let Ok(mut value) = serde_json::from_str::<Value>(payload) else {
        return payload.to_string();
    };
    if !sanitize_image_data_values(&mut value) {
        return payload.to_string();
    }
    serde_json::to_string(&value).unwrap_or_else(|_| payload.to_string())
}

fn sanitize_image_data_values(value: &mut Value) -> bool {
    match value {
        Value::Object(map) => {
            let declared_mime = map
                .get("mimeType")
                .or_else(|| map.get("mime_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|mime| !mime.is_empty());
            let is_image_block = map
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("image"));
            let image_mime = declared_mime
                .filter(|mime| mime.to_ascii_lowercase().starts_with("image/"))
                .map(str::to_string)
                .or_else(|| is_image_block.then(|| "image/png".to_string()));
            let mut changed = false;
            if let Some(mime) = image_mime {
                for key in ["data", "blob"] {
                    if let Some(Value::String(raw)) = map.get_mut(key) {
                        let trimmed = raw.trim();
                        if !trimmed.is_empty() && !trimmed.starts_with(INLINE_IMAGE_OMITTED_PREFIX)
                        {
                            let image_id = ImageAttachment::new(mime.as_str(), trimmed)
                                .reference_id()
                                .map(|id| format!(", image_id: {id}"))
                                .unwrap_or_default();
                            *raw = format!(
                                "{INLINE_IMAGE_OMITTED_PREFIX} {mime}, {} base64 chars{image_id}]",
                                trimmed.len()
                            );
                            changed = true;
                        }
                    }
                }
            }
            for child in map.values_mut() {
                changed |= sanitize_image_data_values(child);
            }
            changed
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= sanitize_image_data_values(item);
            }
            changed
        }
        _ => false,
    }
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
    fn inspect_image_reads_dimensions_and_hash() {
        let info = inspect_image(&png_attachment(640, 480)).expect("valid png");
        assert_eq!(info.width, 640);
        assert_eq!(info.height, 480);
        assert_ne!(info.content_hash, 0);
    }

    #[test]
    fn image_attachment_caches_inspection_across_clone_and_serde() {
        let attachment = png_attachment(64, 32);
        let info = inspect_image(&attachment).expect("valid png");
        let cloned = attachment.clone();
        assert_eq!(attachment, cloned);
        assert_eq!(inspect_image(&cloned).expect("cloned png"), info);

        let json = serde_json::to_string(&attachment).expect("serialize attachment");
        let decoded: ImageAttachment = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(attachment, decoded);
        assert_eq!(inspect_image(&decoded).expect("decoded png"), info);
    }

    #[test]
    fn inspect_image_rejects_invalid_and_unsupported_images() {
        let invalid = ImageAttachment::new("image/png", "not base64!");
        assert_eq!(inspect_image(&invalid), Err(ImageError::InvalidBase64));

        let gif = ImageAttachment::new(
            "image/gif",
            base64::prelude::BASE64_STANDARD.encode([1u8, 2, 3]),
        );
        assert_eq!(
            inspect_image(&gif),
            Err(ImageError::UnsupportedFormat("image/gif".into()))
        );
        let bad_jpeg = ImageAttachment::new(
            "image/jpeg",
            base64::prelude::BASE64_STANDARD.encode([1u8, 2, 3]),
        );
        assert_eq!(inspect_image(&bad_jpeg), Err(ImageError::InvalidImage));

        let bad_dimensions = png_attachment(0, 10);
        assert_eq!(
            inspect_image(&bad_dimensions),
            Err(ImageError::InvalidImage)
        );
    }

    #[test]
    fn inspect_and_decode_jpeg_and_webp_images() {
        use crate::utils::test_utils::{
            test_jpeg_attachment, test_webp_attachment, test_webp_lossless_attachment,
        };
        for (attachment, expected_format, label) in [
            (test_jpeg_attachment(), ImageFormat::Jpeg, "JPEG"),
            (test_webp_attachment(), ImageFormat::WebP, "WebP"),
            (test_webp_lossless_attachment(), ImageFormat::WebP, "WebP"),
        ] {
            let info = inspect_image(&attachment).expect("image info");
            assert_eq!(info.format, expected_format);
            assert_eq!((info.width, info.height), (4, 2));
            assert_eq!(info.format.label(), label);
            assert_ne!(info.content_hash, 0);
            let bytes = decode_image_bytes(&attachment).expect("image bytes");
            let decoded = decode_rgba_from_bytes(&bytes).expect("decoded image");
            assert_eq!((decoded.width, decoded.height), (4, 2));
            assert_eq!(decoded.pixels.len(), 4 * 2 * 4);
            assert!(decoded
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 255));
            let png = encode_png_rgba(&decoded).expect("png encode");
            assert_eq!(detect_image_format(&png), Some(ImageFormat::Png));
            let png_decoded = decode_rgba_from_bytes(&png).expect("png decode");
            assert_eq!(
                (png_decoded.width, png_decoded.height),
                (decoded.width, decoded.height)
            );
        }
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
    fn inspect_image_rejects_corrupt_crc_and_excessive_dimensions() {
        let mut bytes = sample_png(16, 16, b"");
        bytes[30] ^= 0xff;
        let corrupt =
            ImageAttachment::new("image/png", base64::prelude::BASE64_STANDARD.encode(bytes));
        assert_eq!(inspect_image(&corrupt), Err(ImageError::InvalidImage));

        let huge = png_attachment(MAX_IMAGE_DIMENSION + 1, 10);
        assert_eq!(inspect_image(&huge), Err(ImageError::InvalidImage));
    }

    #[test]
    fn inspect_image_accepts_mime_case_and_whitespace_base64() {
        let encoded = crate::utils::test_utils::test_png_attachment(8, 4).data;
        let wrapped = format!("{}\n{}", &encoded[..8], &encoded[8..]);
        let image = ImageAttachment::new("IMAGE/PNG; charset=binary", wrapped);
        let info = inspect_image(&image).expect("valid png");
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
    fn reference_ids_follow_image_content() {
        let bytes = sample_png(4, 4, b"");
        let encoded = base64::prelude::BASE64_STANDARD.encode(&bytes);
        let image = ImageAttachment::new("image/png", encoded.clone()).with_alt("first");
        let id = image.reference_id().expect("id");
        assert_eq!(id, format!("img_{:016x}", content_hash(&bytes)));

        let (head, tail) = encoded.split_at(8);
        let wrapped = ImageAttachment::new("image/png", format!("{head}\n{tail}"));
        assert_eq!(wrapped.reference_id(), Some(id.clone()));
        assert_eq!(
            wrapped.to_data_uri(),
            format!("data:image/png;base64,{encoded}")
        );

        let other = ImageAttachment::new(
            "image/png",
            base64::prelude::BASE64_STANDARD.encode(sample_png(5, 4, b"")),
        );
        assert_ne!(other.reference_id(), Some(id.clone()));
        assert_eq!(
            ImageAttachment::new("image/png", "AAAA").reference_id(),
            None
        );

        let payload = json!({
            "content": [{"type": "image", "data": encoded, "mimeType": "image/png"}]
        })
        .to_string();
        let sanitized = sanitize_tool_payload_images(&payload);
        assert!(sanitized.contains(&format!("image_id: {id}")));
        assert_eq!(sanitize_tool_payload_images(&sanitized), sanitized);
    }

    #[test]
    fn images_are_scaled_to_model_limits() {
        let encode = |image: &DecodedImage| {
            ImageAttachment::new(
                "image/png",
                base64::prelude::BASE64_STANDARD.encode(encode_png_rgba(image).expect("png")),
            )
            .with_alt("chart")
        };
        let solid = |width: u32, height: u32| DecodedImage {
            width,
            height,
            pixels: [10, 20, 30, 255].repeat((width * height) as usize),
        };

        let small = encode(&solid(40, 20));
        assert_eq!(fit_image_for_model(&small).expect("small"), small);

        let wide = encode(&solid(MAX_MODEL_IMAGE_EDGE * 4, 100));
        let fitted = fit_image_for_model(&wide).expect("wide");
        let info = inspect_image(&fitted).expect("info");
        assert_eq!((info.width, info.height), (MAX_MODEL_IMAGE_EDGE, 25));
        assert_eq!(fitted.alt.as_deref(), Some("chart"));
        let pixels =
            decode_rgba_from_bytes(&decode_image_bytes(&fitted).expect("bytes")).expect("pixels");
        assert_eq!(pixels.pixels[..4], [10, 20, 30, 255]);

        let mut state = 1u32;
        let noise = DecodedImage {
            width: 64,
            height: 48,
            pixels: (0..64 * 48 * 4)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 24) as u8
                })
                .collect(),
        };
        let fitted = fit_image(&encode(&noise), 64, 4096).expect("noisy");
        assert!(decode_image_bytes(&fitted).expect("bytes").len() <= 4096);
        let info = inspect_image(&fitted).expect("info");
        assert!(
            info.width < 64 && info.width * 3 / 4 == info.height,
            "{info:?}"
        );

        assert!(fit_image_for_model(&ImageAttachment::new("image/png", "AAAA")).is_err());
    }

    #[test]
    fn sanitize_tool_payload_images_replaces_base64_with_placeholders() {
        let payload = json!({
            "content": [
                {"type": "text", "text": "Generated 2 images."},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "resource", "resource": {
                    "uri": "file:///chart.webp",
                    "mimeType": "image/webp",
                    "blob": "BBBBBBBB"
                }},
                {"type": "resource", "resource": {
                    "uri": "file:///notes.txt",
                    "mimeType": "text/plain",
                    "blob": "not-an-image"
                }}
            ],
            "isError": false
        })
        .to_string();
        let sanitized = sanitize_tool_payload_images(&payload);
        assert!(!sanitized.contains("AAAA"));
        assert!(!sanitized.contains("BBBBBBBB"));
        assert!(sanitized.contains("inline image omitted"));
        assert!(sanitized.contains("image/png"));
        assert!(sanitized.contains("image/webp"));
        assert!(sanitized.contains("Generated 2 images."));
        assert!(sanitized.contains("notes.txt"));
        assert!(sanitized.contains("not-an-image"));
        assert_eq!(sanitize_tool_payload_images(&sanitized), sanitized);
        assert_eq!(sanitize_tool_payload_images("not json"), "not json");
        let plain = json!({"content": [{"type": "text", "text": "hello"}]}).to_string();
        assert_eq!(sanitize_tool_payload_images(&plain), plain);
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
