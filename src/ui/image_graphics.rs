//! Inline image protocol state for terminal graphics backends.
//!
//! Kitty graphics uploads image data once and places it with placement IDs.
//! Sixel has no persistent image registry, so the encoded sequence is cached
//! and re-emitted whenever a placement changes or its cells are redrawn.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Write};

use base64::Engine as _;
use ratatui::crossterm::{cursor::MoveTo, queue, style::Print};

use crate::core::image::{
    decode_image_bytes, decode_rgba_from_bytes, detect_image_format, encode_png_rgba, ImageFormat,
};
use crate::ui::image::ImageProtocol;
use crate::ui::osc_state::OscImage;
use crate::ui::sixel::encode_image_to_sixel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacementRect {
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Default)]
struct KittyState {
    image_ids: HashMap<u64, u32>,
    uploaded_hashes: HashSet<u64>,
    next_image_id: u32,
    placements: HashMap<(u64, u32), PlacementRect>,
}

#[derive(Debug, Default)]
struct SixelState {
    encoded: HashMap<(u64, u16, u16), String>,
    placements: HashMap<(u64, u32), PlacementRect>,
}

#[derive(Debug)]
enum ProtocolState {
    Disabled,
    Kitty(KittyState),
    Sixel(SixelState),
}

#[derive(Debug)]
pub struct ImageGraphics {
    state: ProtocolState,
}

impl ImageGraphics {
    pub fn new(protocol: Option<ImageProtocol>) -> Self {
        let state = match protocol {
            None => ProtocolState::Disabled,
            Some(ImageProtocol::Kitty) => ProtocolState::Kitty(KittyState::default()),
            Some(ImageProtocol::Sixel) => ProtocolState::Sixel(SixelState::default()),
        };
        Self { state }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self.state, ProtocolState::Disabled)
    }

    /// Old placement rectangles that must be cleared or repainted before the
    /// next frame is drawn. Sixel has no placement delete command, so stale
    /// pixels are overwritten through the normal cell path.
    pub fn stale_rects(&self, images: &[OscImage]) -> Vec<PlacementRect> {
        let ProtocolState::Sixel(state) = &self.state else {
            return Vec::new();
        };
        let desired = desired_placements(images);
        let mut rects: Vec<PlacementRect> = state
            .placements
            .iter()
            .filter_map(|(key, rect)| match desired.get(key) {
                Some(image) if placement_rect(image) == *rect => None,
                _ => Some(*rect),
            })
            .collect();
        rects.sort_by_key(|rect| (rect.y, rect.x, rect.cols, rect.rows));
        rects.dedup();
        rects
    }

    pub fn clear_rects<W: Write>(&self, rects: &[PlacementRect], writer: &mut W) -> io::Result<()> {
        clear_rects(writer, rects)
    }

    pub fn apply<W: Write>(
        &mut self,
        images: &[OscImage],
        changed_cells: &HashSet<(u16, u16)>,
        writer: &mut W,
    ) -> io::Result<()> {
        match &mut self.state {
            ProtocolState::Disabled => Ok(()),
            ProtocolState::Kitty(state) => apply_kitty(state, images, writer),
            ProtocolState::Sixel(state) => apply_sixel(state, images, changed_cells, writer),
        }
    }

    /// Remove all placements and uploaded image data owned by this backend.
    pub fn cleanup<W: Write>(&mut self, writer: &mut W) -> io::Result<()> {
        match &mut self.state {
            ProtocolState::Disabled => Ok(()),
            ProtocolState::Kitty(state) => {
                if !state.placements.is_empty() {
                    queue_apc(writer, "a=d,d=a,q=2", None)?;
                    state.placements.clear();
                }
                let mut ids: Vec<u32> = state
                    .uploaded_hashes
                    .iter()
                    .filter_map(|hash| state.image_ids.get(hash).copied())
                    .collect();
                ids.sort_unstable();
                for image_id in ids {
                    queue_apc(writer, &format!("a=d,d=I,i={image_id},q=2"), None)?;
                }
                state.uploaded_hashes.clear();
                state.image_ids.clear();
                Ok(())
            }
            ProtocolState::Sixel(state) => {
                clear_sixel_placements(state, writer)?;
                state.encoded.clear();
                Ok(())
            }
        }
    }

    /// Clear active placements before a terminal region clear command.
    pub fn clear_placements<W: Write>(&mut self, writer: &mut W) -> io::Result<()> {
        match &mut self.state {
            ProtocolState::Disabled => Ok(()),
            ProtocolState::Kitty(state) => {
                if !state.placements.is_empty() {
                    queue_apc(writer, "a=d,d=a,q=2", None)?;
                    state.placements.clear();
                }
                Ok(())
            }
            ProtocolState::Sixel(state) => clear_sixel_placements(state, writer),
        }
    }
}

fn clear_rects<W: Write>(writer: &mut W, rects: &[PlacementRect]) -> io::Result<()> {
    for rect in rects {
        for row in 0..rect.rows {
            queue!(writer, MoveTo(rect.x, rect.y.saturating_add(row)))?;
            queue!(writer, Print(" ".repeat(rect.cols as usize)))?;
        }
    }
    Ok(())
}

fn desired_placements(images: &[OscImage]) -> BTreeMap<(u64, u32), &OscImage> {
    let mut desired = BTreeMap::new();
    for image in images {
        if image.cols > 0 && image.rows > 0 {
            desired.insert((image.content_hash, image.placement_id), image);
        }
    }
    desired
}

fn placement_rect(image: &OscImage) -> PlacementRect {
    PlacementRect {
        x: image.x,
        y: image.y,
        cols: image.cols,
        rows: image.rows,
    }
}

fn rect_contains_changed(rect: PlacementRect, changed_cells: &HashSet<(u16, u16)>) -> bool {
    if changed_cells.is_empty() {
        return false;
    }
    (rect.y..rect.y.saturating_add(rect.rows)).any(|y| {
        (rect.x..rect.x.saturating_add(rect.cols)).any(|x| changed_cells.contains(&(x, y)))
    })
}

fn queue_apc<W: Write>(writer: &mut W, control: &str, payload: Option<&str>) -> io::Result<()> {
    let mut sequence =
        String::with_capacity(3 + control.len() + payload.map_or(0, |p| p.len() + 1) + 2);
    sequence.push_str("\x1b_G");
    sequence.push_str(control);
    if let Some(payload) = payload {
        sequence.push(';');
        sequence.push_str(payload);
    }
    sequence.push_str("\x1b\\");
    queue!(writer, Print(sequence))
}

fn allocate_image_id(state: &mut KittyState) -> u32 {
    let mut id = state.next_image_id.max(1);
    while state.image_ids.values().any(|existing| *existing == id) {
        id = id.wrapping_add(1).max(1);
    }
    state.next_image_id = id.wrapping_add(1).max(1);
    id
}

fn queue_image_upload<W: Write>(writer: &mut W, image_id: u32, encoded: &str) -> io::Result<()> {
    const CHUNK_SIZE: usize = 4096;
    let mut start = 0usize;
    while start < encoded.len() {
        let end = (start + CHUNK_SIZE).min(encoded.len());
        let last = end == encoded.len();
        let control = if start == 0 {
            format!("a=t,f=100,i={image_id},q=2,m={}", if last { 0 } else { 1 })
        } else {
            format!("q=2,m={}", if last { 0 } else { 1 })
        };
        queue_apc(writer, &control, Some(&encoded[start..end]))?;
        start = end;
    }
    Ok(())
}

fn queue_placement_delete<W: Write>(
    writer: &mut W,
    image_id: u32,
    placement_id: u32,
) -> io::Result<()> {
    let control = format!("a=d,d=i,i={image_id},p={placement_id},q=2");
    queue_apc(writer, &control, None)
}

fn apply_kitty<W: Write>(
    state: &mut KittyState,
    images: &[OscImage],
    writer: &mut W,
) -> io::Result<()> {
    let desired = desired_placements(images);

    let mut stale: Vec<(u64, u32)> = state
        .placements
        .keys()
        .filter(|key| !desired.contains_key(key))
        .copied()
        .collect();
    stale.sort_unstable();
    for (hash, placement_id) in stale {
        state.placements.remove(&(hash, placement_id));
        if let Some(image_id) = state.image_ids.get(&hash).copied() {
            queue_placement_delete(writer, image_id, placement_id)?;
        }
    }

    for ((hash, placement_id), image) in desired {
        if !state.uploaded_hashes.contains(&hash) {
            let Ok(bytes) = decode_image_bytes(&image.attachment) else {
                continue;
            };
            let upload_bytes = match detect_image_format(&bytes) {
                Some(ImageFormat::Png) => bytes,
                Some(_) => {
                    let Ok(decoded) = decode_rgba_from_bytes(&bytes) else {
                        continue;
                    };
                    let Ok(png) = encode_png_rgba(&decoded) else {
                        continue;
                    };
                    png
                }
                None => continue,
            };
            let image_id = allocate_image_id(state);
            let encoded = base64::prelude::BASE64_STANDARD.encode(upload_bytes);
            queue_image_upload(writer, image_id, &encoded)?;
            state.image_ids.insert(hash, image_id);
            state.uploaded_hashes.insert(hash);
        }
        let Some(image_id) = state.image_ids.get(&hash).copied() else {
            continue;
        };
        let rect = placement_rect(image);
        if state.placements.get(&(hash, placement_id)) == Some(&rect) {
            continue;
        }
        queue!(writer, MoveTo(rect.x, rect.y))?;
        let control = format!(
            "a=p,i={image_id},p={placement_id},c={},r={},C=1,q=2",
            rect.cols, rect.rows
        );
        queue_apc(writer, &control, None)?;
        state.placements.insert((hash, placement_id), rect);
    }
    Ok(())
}

fn clear_sixel_placements<W: Write>(state: &mut SixelState, writer: &mut W) -> io::Result<()> {
    if state.placements.is_empty() {
        return Ok(());
    }
    let mut rects: Vec<PlacementRect> = state.placements.values().copied().collect();
    rects.sort_by_key(|rect| (rect.y, rect.x, rect.cols, rect.rows));
    rects.dedup();
    clear_rects(writer, &rects)?;
    state.placements.clear();
    Ok(())
}

fn apply_sixel<W: Write>(
    state: &mut SixelState,
    images: &[OscImage],
    changed_cells: &HashSet<(u16, u16)>,
    writer: &mut W,
) -> io::Result<()> {
    let desired = desired_placements(images);
    state.placements.retain(|key, _| desired.contains_key(key));

    for ((hash, placement_id), image) in desired {
        let key = (hash, placement_id);
        let rect = placement_rect(image);
        let unchanged = state.placements.get(&key) == Some(&rect)
            && !rect_contains_changed(rect, changed_cells);
        if unchanged {
            continue;
        }
        let cache_key = (hash, image.cols, image.rows);
        if !state.encoded.contains_key(&cache_key) {
            let Ok(bytes) = decode_image_bytes(&image.attachment) else {
                state.placements.remove(&key);
                continue;
            };
            let Ok(sequence) = encode_image_to_sixel(&bytes, image.cols, image.rows) else {
                state.placements.remove(&key);
                continue;
            };
            state.encoded.insert(cache_key, sequence);
        }
        let Some(sequence) = state.encoded.get(&cache_key) else {
            state.placements.remove(&key);
            continue;
        };
        queue!(writer, MoveTo(rect.x, rect.y))?;
        writer.write_all(sequence.as_bytes())?;
        state.placements.insert(key, rect);
    }
    Ok(())
}
