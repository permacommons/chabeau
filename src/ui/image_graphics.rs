//! Inline image protocol state for terminal graphics backends.
//!
//! Kitty graphics uploads image data once and places it with placement IDs.
//! Sixel has no persistent image registry, so the encoded sequence is cached
//! and re-emitted whenever a placement changes or its cells are redrawn.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Write};

use ratatui::crossterm::{cursor::MoveTo, queue, style::Print};

use crate::ui::image::ImageProtocol;
use crate::ui::image_prepare::{self, SixelPrepKey};
use crate::ui::osc_state::OscImage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacementRect {
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlacementSpec {
    rect: PlacementRect,
    full_cols: u16,
    full_rows: u16,
    crop_left: u16,
    crop_top: u16,
}

#[derive(Debug, Default)]
struct KittyState {
    image_ids: HashMap<u64, u32>,
    uploaded_hashes: HashSet<u64>,
    image_dims: HashMap<u64, (u32, u32)>,
    next_image_id: u32,
    placements: HashMap<(u64, u32), PlacementSpec>,
}

#[derive(Debug, Default)]
struct SixelState {
    encoded: HashMap<SixelPrepKey, String>,
    placements: HashMap<(u64, u32), PlacementSpec>,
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
            .filter_map(|(key, spec)| match desired.get(key) {
                Some(image) if placement_spec(image) == *spec => None,
                _ => Some(spec.rect),
            })
            .collect();
        rects.sort_by_key(|rect| (rect.y, rect.x, rect.cols, rect.rows));
        rects.dedup();
        rects
    }

    pub fn clear_rects<W: Write>(&self, rects: &[PlacementRect], writer: &mut W) -> io::Result<()> {
        clear_rects(writer, rects)
    }

    /// Emit the images for this frame.
    ///
    /// Payloads are prepared by background workers. An image that is not ready
    /// yet is requested and skipped; `image_prepare::generation` changes when
    /// a redraw can pick it up.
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

    /// Whether the workers have finished preparing every image for this protocol.
    #[cfg(test)]
    pub(crate) fn payloads_ready(&self, images: &[OscImage]) -> bool {
        images.iter().all(|image| match self.state {
            ProtocolState::Disabled => true,
            ProtocolState::Kitty(_) => {
                image_prepare::cached_kitty(image_prepare::kitty_key(image)).is_some()
            }
            ProtocolState::Sixel(_) => {
                image_prepare::cached_sixel(sixel_key(image.content_hash, &placement_spec(image)))
                    .is_some()
            }
        })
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
                state.image_dims.clear();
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

fn placement_spec(image: &OscImage) -> PlacementSpec {
    let full_cols = image.full_cols.max(image.cols).max(1);
    let full_rows = image.full_rows.max(image.rows).max(1);
    PlacementSpec {
        rect: placement_rect(image),
        full_cols,
        full_rows,
        crop_left: image.crop_left.min(full_cols.saturating_sub(image.cols)),
        crop_top: image.crop_top.min(full_rows.saturating_sub(image.rows)),
    }
}

fn sixel_key(hash: u64, spec: &PlacementSpec) -> SixelPrepKey {
    SixelPrepKey {
        hash,
        full_cols: spec.full_cols,
        full_rows: spec.full_rows,
        crop_left: spec.crop_left,
        crop_top: spec.crop_top,
        cols: spec.rect.cols,
        rows: spec.rect.rows,
    }
}

fn spec_is_cropped(spec: &PlacementSpec) -> bool {
    spec.crop_left > 0
        || spec.crop_top > 0
        || spec.rect.cols != spec.full_cols
        || spec.rect.rows != spec.full_rows
}

fn kitty_source_rect(
    spec: &PlacementSpec,
    pixel_width: u32,
    pixel_height: u32,
) -> Option<(u32, u32, u32, u32)> {
    if pixel_width == 0 || pixel_height == 0 || spec.full_cols == 0 || spec.full_rows == 0 {
        return None;
    }
    let map_axis = |start_cell: u16, cell_count: u16, full_cells: u16, pixels: u32| {
        let full = u64::from(full_cells);
        let pixels = u64::from(pixels);
        let start = (u64::from(start_cell) * pixels / full) as u32;
        let end =
            (((u64::from(start_cell) + u64::from(cell_count)) * pixels).div_ceil(full)) as u32;
        let end = end.min(pixels as u32);
        let start = start.min(end.saturating_sub(1));
        let width = end
            .saturating_sub(start)
            .max(1)
            .min((pixels as u32).saturating_sub(start));
        (start, width)
    };
    let (x, w) = map_axis(spec.crop_left, spec.rect.cols, spec.full_cols, pixel_width);
    let (y, h) = map_axis(spec.crop_top, spec.rect.rows, spec.full_rows, pixel_height);
    Some((x, y, w, h))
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

    let mut upload_targets: Vec<(u64, &OscImage)> = Vec::new();
    let mut seen_uploads = HashSet::new();
    for ((hash, _), image) in &desired {
        if !state.uploaded_hashes.contains(hash) && seen_uploads.insert(*hash) {
            upload_targets.push((*hash, *image));
        }
    }

    for (hash, image) in upload_targets {
        let key = image_prepare::kitty_key(image);
        match image_prepare::cached_kitty(key) {
            Some(Ok(prepared)) => {
                let image_id = allocate_image_id(state);
                queue_image_upload(writer, image_id, prepared.encoded.as_ref())?;
                state.image_ids.insert(hash, image_id);
                state.uploaded_hashes.insert(hash);
                state.image_dims.insert(hash, prepared.dims);
            }
            Some(Err(_)) => {
                state.uploaded_hashes.insert(hash);
            }
            None => image_prepare::request_kitty(key, image),
        }
    }

    for ((hash, placement_id), image) in desired {
        let Some(image_id) = state.image_ids.get(&hash).copied() else {
            continue;
        };
        let spec = placement_spec(image);
        if state.placements.get(&(hash, placement_id)) == Some(&spec) {
            continue;
        }
        queue!(writer, MoveTo(spec.rect.x, spec.rect.y))?;
        let mut control = format!("a=p,i={image_id},p={placement_id}");
        if spec_is_cropped(&spec) {
            if let Some((pixel_width, pixel_height)) = state.image_dims.get(&hash).copied() {
                if let Some((x, y, w, h)) = kitty_source_rect(&spec, pixel_width, pixel_height) {
                    control.push_str(&format!(",x={x},y={y},w={w},h={h}"));
                }
            }
        }
        control.push_str(&format!(
            ",c={},r={},C=1,q=2",
            spec.rect.cols, spec.rect.rows
        ));
        queue_apc(writer, &control, None)?;
        state.placements.insert((hash, placement_id), spec);
    }
    Ok(())
}

fn clear_sixel_placements<W: Write>(state: &mut SixelState, writer: &mut W) -> io::Result<()> {
    if state.placements.is_empty() {
        return Ok(());
    }
    let mut rects: Vec<PlacementRect> = state.placements.values().map(|spec| spec.rect).collect();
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
        let spec = placement_spec(image);
        let unchanged = state.placements.get(&key) == Some(&spec)
            && !rect_contains_changed(spec.rect, changed_cells);
        if unchanged {
            continue;
        }
        let cache_key = sixel_key(hash, &spec);
        if let Entry::Vacant(entry) = state.encoded.entry(cache_key) {
            match image_prepare::cached_sixel(cache_key) {
                Some(Ok(sequence)) => {
                    entry.insert(sequence);
                }
                Some(Err(_)) => {}
                None => image_prepare::request_sixel(cache_key, image.attachment.clone()),
            }
        }
        let Some(sequence) = state.encoded.get(&cache_key) else {
            state.placements.remove(&key);
            continue;
        };
        queue!(writer, MoveTo(spec.rect.x, spec.rect.y))?;
        writer.write_all(sequence.as_bytes())?;
        state.placements.insert(key, spec);
    }
    Ok(())
}
