//! PNG decoding and Sixel encoding for inline terminal images.

use std::fmt::Write as _;
use std::io::Cursor;

use crate::ui::image::{APPROX_CELL_HEIGHT_PX, APPROX_CELL_WIDTH_PX};

const CHANNEL_LEVELS: usize = 6;
const PALETTE_BUCKETS: usize = CHANNEL_LEVELS * CHANNEL_LEVELS * CHANNEL_LEVELS;
const TRANSPARENT: u16 = u16::MAX;
const MAX_SOURCE_PIXELS: u64 = 16_777_216;
const MAX_TARGET_PIXELS: u64 = 8_000_000;
const ALPHA_THRESHOLD: u8 = 128;

#[derive(Debug, Clone)]
struct RgbaImage {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

#[derive(Debug)]
struct QuantizedImage {
    width: u32,
    height: u32,
    indices: Vec<u16>,
    palette: Vec<(u8, u8, u8)>,
}

/// Decode a PNG attachment and encode it as a Sixel sequence sized for a
/// terminal cell rectangle. The output uses a transparent Sixel background
/// and a per-image 6x6x6 color palette.
pub fn encode_png_to_sixel(png_bytes: &[u8], cols: u16, rows: u16) -> Result<String, String> {
    if cols == 0 || rows == 0 {
        return Err("Sixel target size must be non-zero.".to_string());
    }
    let target_width = u32::from(cols).saturating_mul(APPROX_CELL_WIDTH_PX).max(1);
    let target_height = u32::from(rows).saturating_mul(APPROX_CELL_HEIGHT_PX).max(1);
    if u64::from(target_width).saturating_mul(u64::from(target_height)) > MAX_TARGET_PIXELS {
        return Err("Sixel target dimensions are too large.".to_string());
    }
    let source = decode_png_rgba(png_bytes)?;
    let resized = resize_bilinear(&source, target_width, target_height);
    let quantized = quantize(&resized);
    Ok(encode_sixel(&quantized))
}

fn decode_png_rgba(png_bytes: &[u8]) -> Result<RgbaImage, String> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder
        .read_info()
        .map_err(|err| format!("PNG decode failed: {err}"))?;
    let (width, height) = reader.info().size();
    if width == 0 || height == 0 {
        return Err("PNG has zero dimensions.".to_string());
    }
    if u64::from(width).saturating_mul(u64::from(height)) > MAX_SOURCE_PIXELS {
        return Err("PNG dimensions are too large for inline rendering.".to_string());
    }
    let buffer_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG dimensions are too large for inline rendering.".to_string())?;
    let mut buffer = vec![0u8; buffer_size];
    let info = reader
        .next_frame(&mut buffer)
        .map_err(|err| format!("PNG decode failed: {err}"))?;
    let data = &buffer[..info.buffer_size()];
    if info.bit_depth != png::BitDepth::Eight {
        return Err("Unsupported PNG bit depth.".to_string());
    }
    let pixel_count = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or_else(|| "PNG dimensions are too large for inline rendering.".to_string())?;
    let pixels = match info.color_type {
        png::ColorType::Rgba => {
            if data.len() < pixel_count.saturating_mul(4) {
                return Err("PNG pixel data is truncated.".to_string());
            }
            data[..pixel_count * 4].to_vec()
        }
        png::ColorType::Rgb => {
            if data.len() < pixel_count.saturating_mul(3) {
                return Err("PNG pixel data is truncated.".to_string());
            }
            let mut rgba = Vec::with_capacity(pixel_count * 4);
            for pixel in data[..pixel_count * 3].as_chunks::<3>().0 {
                rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], u8::MAX]);
            }
            rgba
        }
        png::ColorType::Grayscale => {
            if data.len() < pixel_count {
                return Err("PNG pixel data is truncated.".to_string());
            }
            let mut rgba = Vec::with_capacity(pixel_count * 4);
            for &value in &data[..pixel_count] {
                rgba.extend_from_slice(&[value, value, value, u8::MAX]);
            }
            rgba
        }
        png::ColorType::GrayscaleAlpha => {
            if data.len() < pixel_count.saturating_mul(2) {
                return Err("PNG pixel data is truncated.".to_string());
            }
            let mut rgba = Vec::with_capacity(pixel_count * 4);
            for pixel in data[..pixel_count * 2].as_chunks::<2>().0 {
                rgba.extend_from_slice(&[pixel[0], pixel[0], pixel[0], pixel[1]]);
            }
            rgba
        }
        png::ColorType::Indexed => {
            return Err("Indexed PNG output was not expanded.".to_string());
        }
    };
    Ok(RgbaImage {
        width,
        height,
        pixels,
    })
}

fn resize_bilinear(source: &RgbaImage, target_width: u32, target_height: u32) -> RgbaImage {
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
    RgbaImage {
        width: target_width,
        height: target_height,
        pixels,
    }
}

fn channel_bucket(value: u8) -> usize {
    usize::from(value) * CHANNEL_LEVELS / 256
}

fn quantize(image: &RgbaImage) -> QuantizedImage {
    let mut sums = [[0u64; 4]; PALETTE_BUCKETS];
    let pixel_count = image.pixels.len() / 4;
    let mut indices = Vec::with_capacity(pixel_count);
    for pixel in image.pixels.as_chunks::<4>().0 {
        if pixel[3] < ALPHA_THRESHOLD {
            indices.push(TRANSPARENT);
            continue;
        }
        let bucket = channel_bucket(pixel[0]) * CHANNEL_LEVELS * CHANNEL_LEVELS
            + channel_bucket(pixel[1]) * CHANNEL_LEVELS
            + channel_bucket(pixel[2]);
        let sums = &mut sums[bucket];
        sums[0] += u64::from(pixel[0]);
        sums[1] += u64::from(pixel[1]);
        sums[2] += u64::from(pixel[2]);
        sums[3] += 1;
        indices.push(bucket as u16);
    }
    let mut bucket_to_palette = [TRANSPARENT; PALETTE_BUCKETS];
    let mut palette = Vec::new();
    for (bucket, sums) in sums.iter().enumerate() {
        let count = sums[3];
        if count == 0 {
            continue;
        }
        bucket_to_palette[bucket] = palette.len() as u16;
        palette.push((
            (sums[0] / count) as u8,
            (sums[1] / count) as u8,
            (sums[2] / count) as u8,
        ));
    }
    for index in &mut indices {
        if *index != TRANSPARENT {
            *index = bucket_to_palette[*index as usize];
        }
    }
    QuantizedImage {
        width: image.width,
        height: image.height,
        indices,
        palette,
    }
}

fn channel_percent(value: u8) -> u32 {
    (u32::from(value) * 100 + 127) / 255
}

fn flush_run(output: &mut String, character: Option<u8>, count: u32) {
    let Some(character) = character else {
        return;
    };
    if count >= 4 {
        let _ = write!(output, "!{count}");
        output.push(char::from(character));
    } else {
        for _ in 0..count {
            output.push(char::from(character));
        }
    }
}

fn encode_sixel(image: &QuantizedImage) -> String {
    let width = image.width as usize;
    let height = image.height as usize;
    let mut output = String::new();
    output.push_str("\x1bP0;1;0q");
    let _ = write!(output, "\"1;1;{};{}", image.width, image.height);
    for (index, (red, green, blue)) in image.palette.iter().enumerate() {
        let _ = write!(
            output,
            "#{};2;{};{};{}",
            index,
            channel_percent(*red),
            channel_percent(*green),
            channel_percent(*blue)
        );
    }

    let band_count = height.div_ceil(6);
    let mut present = vec![false; image.palette.len()];
    let mut active_colors = Vec::new();
    for band in 0..band_count {
        let y_start = band * 6;
        present.fill(false);
        active_colors.clear();
        for y in y_start..(y_start + 6).min(height) {
            for x in 0..width {
                let index = image.indices[y * width + x];
                if index != TRANSPARENT && !present[index as usize] {
                    present[index as usize] = true;
                    active_colors.push(index);
                }
            }
        }
        active_colors.sort_unstable();
        for index in &active_colors {
            let _ = write!(output, "#{index}");
            let mut run_character = None;
            let mut run_length = 0u32;
            for x in 0..width {
                let mut bits = 0u8;
                for offset in 0..6 {
                    let y = y_start + offset;
                    if y < height && image.indices[y * width + x] == *index {
                        bits |= 1 << offset;
                    }
                }
                let character = b'?' + bits;
                if run_character == Some(character) {
                    run_length += 1;
                } else {
                    flush_run(&mut output, run_character, run_length);
                    run_character = Some(character);
                    run_length = 1;
                }
            }
            flush_run(&mut output, run_character, run_length);
            output.push('$');
        }
        if band + 1 < band_count {
            output.push('-');
        }
    }
    output.push_str("\x1b\\");
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_png(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        assert_eq!(pixels.len(), width as usize * height as usize * 4);
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("png header");
            writer.write_image_data(pixels).expect("png data");
        }
        bytes
    }

    #[test]
    fn encodes_png_as_rle_sixel_sequence() {
        let png = encode_png(1, 1, &[255, 0, 0, 255]);
        let sixel = encode_png_to_sixel(&png, 2, 1).expect("sixel");
        assert!(sixel.starts_with("\x1bP0;1;0q\"1;1;16;16"));
        assert!(sixel.contains("#0;2;100;0;0"));
        assert!(sixel.contains("!16~$"), "{sixel:?}");
        assert!(sixel.ends_with("\x1b\\"));
    }

    #[test]
    fn encodes_multiple_colors_and_transparency() {
        let pixels = [
            255, 0, 0, 255, 0, 255, 0, 0, // opaque red, transparent green
        ];
        let png = encode_png(2, 1, &pixels);
        let sixel = encode_png_to_sixel(&png, 1, 1).expect("sixel");
        assert!(sixel.contains("#0;2;100;0;0"));
        assert!(!sixel.contains(";2;0;100;0"));
        assert!(sixel.contains('?'));

        let mut two_colors = Vec::new();
        for x in 0..16 {
            if x < 8 {
                two_colors.extend_from_slice(&[255, 0, 0, 255]);
            } else {
                two_colors.extend_from_slice(&[0, 0, 255, 255]);
            }
        }
        let png = encode_png(16, 1, &two_colors);
        let sixel = encode_png_to_sixel(&png, 2, 1).expect("sixel");
        assert!(sixel.contains(";2;100;0;0"), "{sixel:?}");
        assert!(sixel.contains(";2;0;0;100"), "{sixel:?}");
        assert!(sixel.contains("#1"), "{sixel:?}");
    }

    #[test]
    fn rejects_invalid_png_and_zero_dimensions() {
        assert!(encode_png_to_sixel(b"not png", 1, 1).is_err());
        let png = encode_png(1, 1, &[0, 0, 0, 255]);
        assert!(encode_png_to_sixel(&png, 0, 1).is_err());
    }
}
