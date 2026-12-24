//! Background preparation of terminal image payloads.

use base64::Engine as _;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, LazyLock, Mutex};
use std::thread;

use crate::core::image::{
    decode_image_bytes, decode_rgba_from_bytes_fitted, encode_png_rgba, inspect_image,
    DecodedImage, ImageAttachment, ImageFormat,
};
use crate::ui::image::cell_pixel_size;
use crate::ui::osc_state::OscImage;
use crate::ui::sixel::{
    decode_resized_sixel_source, encode_image_to_sixel_region, encode_sixel_crop_from_source,
    resize_bilinear,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PreparedKitty {
    pub(crate) encoded: Arc<str>,
    pub(crate) dims: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct KittyPrepKey {
    pub(crate) hash: u64,
    pub(crate) target_width: u32,
    pub(crate) target_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SixelPrepKey {
    pub(crate) hash: u64,
    pub(crate) full_cols: u16,
    pub(crate) full_rows: u16,
    pub(crate) crop_left: u16,
    pub(crate) crop_top: u16,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PendingKey {
    Kitty(KittyPrepKey),
    Sixel(SixelPrepKey),
}

enum ImageJob {
    Kitty(KittyPrepKey, OscImage),
    Sixel(SixelPrepKey, Arc<ImageAttachment>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SixelSourceKey {
    hash: u64,
    full_width: u32,
    full_height: u32,
}

#[derive(Default)]
struct CacheState {
    kitty: HashMap<KittyPrepKey, Result<PreparedKitty, String>>,
    sixel: HashMap<SixelPrepKey, Result<String, String>>,
    sixel_sources: HashMap<SixelSourceKey, Result<Arc<DecodedImage>, String>>,
    pending: HashSet<PendingKey>,
}

struct PrepareService {
    tx: mpsc::Sender<ImageJob>,
    state: Arc<Mutex<CacheState>>,
    generation: Arc<AtomicU64>,
}

const MAX_PREPARED_ENTRIES: usize = 256;
const MAX_SIXEL_SOURCES: usize = 128;

static SERVICE: LazyLock<PrepareService> = LazyLock::new(PrepareService::new);

impl PrepareService {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel::<ImageJob>();
        let state = Arc::new(Mutex::new(CacheState::default()));
        let generation = Arc::new(AtomicU64::new(0));
        let rx = Arc::new(Mutex::new(rx));
        let workers = thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(2)
            .clamp(2, 4);
        for index in 0..workers {
            let rx = Arc::clone(&rx);
            let state = Arc::clone(&state);
            let generation = Arc::clone(&generation);
            let _ = thread::Builder::new()
                .name(format!("chabeau-image-{index}"))
                .spawn(move || loop {
                    let job = {
                        let Ok(receiver) = rx.lock() else {
                            break;
                        };
                        receiver.recv()
                    };
                    let Ok(job) = job else {
                        break;
                    };
                    match job {
                        ImageJob::Kitty(key, image) => {
                            let result = prepare_kitty_upload(&image)
                                .map(|(encoded, dims)| PreparedKitty { encoded, dims })
                                .ok_or_else(|| "image preparation failed".to_string());
                            let Ok(mut state) = state.lock() else {
                                break;
                            };
                            if state.kitty.len() >= MAX_PREPARED_ENTRIES {
                                state.kitty.clear();
                            }
                            state.kitty.insert(key, result);
                            state.pending.remove(&PendingKey::Kitty(key));
                        }
                        ImageJob::Sixel(key, attachment) => {
                            let result = prepare_sixel_sequence_cached(&state, &attachment, key);
                            let Ok(mut state) = state.lock() else {
                                break;
                            };
                            if state.sixel.len() >= MAX_PREPARED_ENTRIES {
                                state.sixel.clear();
                            }
                            state.sixel.insert(key, result);
                            state.pending.remove(&PendingKey::Sixel(key));
                        }
                    }
                    generation.fetch_add(1, Ordering::Release);
                });
        }
        Self {
            tx,
            state,
            generation,
        }
    }

    fn request(&self, pending_key: PendingKey, job: ImageJob) {
        {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if let PendingKey::Sixel(key) = pending_key {
                let already_pending = state.pending.iter().any(|pending| {
                    matches!(pending, PendingKey::Sixel(existing) if existing.hash == key.hash)
                });
                if already_pending {
                    return;
                }
            }
            if !state.pending.insert(pending_key) {
                return;
            }
        }
        if self.tx.send(job).is_err() {
            if let Ok(mut state) = self.state.lock() {
                state.pending.remove(&pending_key);
            }
        }
    }
}

pub(crate) fn generation() -> u64 {
    SERVICE.generation.load(Ordering::Acquire)
}

pub(crate) fn has_pending() -> bool {
    SERVICE
        .state
        .lock()
        .map(|state| !state.pending.is_empty())
        .unwrap_or(false)
}

pub(crate) fn kitty_key(image: &OscImage) -> KittyPrepKey {
    let (cell_width, cell_height) = cell_pixel_size();
    KittyPrepKey {
        hash: image.content_hash,
        target_width: u32::from(image.full_cols.max(1))
            .saturating_mul(cell_width)
            .max(1),
        target_height: u32::from(image.full_rows.max(1))
            .saturating_mul(cell_height)
            .max(1),
    }
}

pub(crate) fn cached_kitty(key: KittyPrepKey) -> Option<Result<PreparedKitty, String>> {
    SERVICE
        .state
        .lock()
        .ok()
        .and_then(|state| state.kitty.get(&key).cloned())
}

pub(crate) fn request_kitty(key: KittyPrepKey, image: &OscImage) {
    SERVICE.request(PendingKey::Kitty(key), ImageJob::Kitty(key, image.clone()));
}

pub(crate) fn cached_sixel(key: SixelPrepKey) -> Option<Result<String, String>> {
    SERVICE
        .state
        .lock()
        .ok()
        .and_then(|state| state.sixel.get(&key).cloned())
}

pub(crate) fn request_sixel(key: SixelPrepKey, attachment: Arc<ImageAttachment>) {
    SERVICE.request(PendingKey::Sixel(key), ImageJob::Sixel(key, attachment));
}

fn normalized_base64_payload(data: &str) -> String {
    if data.bytes().any(|byte| byte.is_ascii_whitespace()) {
        data.chars()
            .filter(|ch| !ch.is_ascii_whitespace())
            .collect()
    } else {
        data.to_string()
    }
}

pub(crate) fn prepare_kitty_upload(image: &OscImage) -> Option<(Arc<str>, (u32, u32))> {
    let info = inspect_image(&image.attachment).ok()?;
    let (cell_width, cell_height) = cell_pixel_size();
    let target_width = u32::from(image.full_cols.max(1))
        .saturating_mul(cell_width)
        .max(1);
    let target_height = u32::from(image.full_rows.max(1))
        .saturating_mul(cell_height)
        .max(1);
    let fits_target = info.width <= target_width && info.height <= target_height;
    if info.format == ImageFormat::Png && fits_target {
        return Some((
            Arc::from(normalized_base64_payload(&image.attachment.data)),
            (info.width, info.height),
        ));
    }
    let bytes = decode_image_bytes(&image.attachment).ok()?;
    let decoded = decode_rgba_from_bytes_fitted(&bytes, target_width, target_height).ok()?;
    let (resized, dims) = if fits_target {
        (decoded, (info.width, info.height))
    } else {
        (
            resize_bilinear(&decoded, target_width, target_height),
            (target_width, target_height),
        )
    };
    let png = encode_png_rgba(&resized).ok()?;
    Some((
        Arc::from(base64::prelude::BASE64_STANDARD.encode(png)),
        dims,
    ))
}

pub(crate) fn prepare_sixel_sequence(
    attachment: &ImageAttachment,
    key: SixelPrepKey,
) -> Result<String, String> {
    let bytes = decode_image_bytes(attachment).map_err(|error| error.to_string())?;
    encode_image_to_sixel_region(
        &bytes,
        key.full_cols,
        key.full_rows,
        key.crop_left,
        key.crop_top,
        key.cols,
        key.rows,
    )
}

fn prepare_sixel_sequence_cached(
    shared: &Arc<Mutex<CacheState>>,
    attachment: &ImageAttachment,
    key: SixelPrepKey,
) -> Result<String, String> {
    let (cell_width, cell_height) = cell_pixel_size();
    let full_width = u32::from(key.full_cols).saturating_mul(cell_width).max(1);
    let full_height = u32::from(key.full_rows).saturating_mul(cell_height).max(1);
    let source_key = SixelSourceKey {
        hash: key.hash,
        full_width,
        full_height,
    };
    let cached = shared
        .lock()
        .ok()
        .and_then(|state| state.sixel_sources.get(&source_key).cloned());
    let source = match cached {
        Some(Ok(source)) => source,
        Some(Err(error)) => return Err(error),
        None => {
            let result = decode_image_bytes(attachment)
                .map_err(|error| error.to_string())
                .and_then(|bytes| decode_resized_sixel_source(&bytes, key.full_cols, key.full_rows))
                .map(Arc::new);
            if let Ok(mut state) = shared.lock() {
                if state.sixel_sources.len() >= MAX_SIXEL_SOURCES {
                    state.sixel_sources.clear();
                }
                state.sixel_sources.insert(source_key, result.clone());
            }
            result?
        }
    };
    encode_sixel_crop_from_source(
        &source,
        key.full_cols,
        key.full_rows,
        key.crop_left,
        key.crop_top,
        key.cols,
        key.rows,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn background_kitty_preparation_completes_and_caches() {
        let image = OscImage {
            placement_id: 77,
            content_hash: 0xA11C_E123,
            attachment: Arc::new(crate::utils::test_utils::test_png_attachment(64, 32)),
            x: 0,
            y: 0,
            cols: 8,
            rows: 2,
            full_cols: 8,
            full_rows: 2,
            crop_left: 0,
            crop_top: 0,
        };
        let key = kitty_key(&image);
        if cached_kitty(key).is_some() {
            return;
        }
        request_kitty(key, &image);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = cached_kitty(key) {
                assert!(result.is_ok());
                break;
            }
            assert!(Instant::now() < deadline, "image preparation timed out");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(cached_kitty(key).is_some_and(|result| result.is_ok()));
    }
}
