use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Write};

use ratatui::{
    backend::{Backend, ClearType, CrosstermBackend, IntoCrossterm, WindowSize},
    buffer::Cell,
    crossterm::{
        cursor::MoveTo,
        execute, queue,
        style::{
            Attribute as CAttribute, Color as CColor, Colors, Print, SetAttribute,
            SetBackgroundColor, SetColors, SetForegroundColor,
        },
        terminal::{Clear, ClearType as CrosstermClearType},
    },
    layout::{Position, Size},
    style::{Color, Modifier},
};

use base64::Engine as _;

use crate::core::image::decode_image_bytes;
use crate::ui::image::supports_kitty_graphics;
use crate::ui::osc_state::{take_render_state, OscImage, OscRenderState};

/// Crossterm backend wrapper that injects OSC8 hyperlinks while preserving ratatui invariants.
#[derive(Debug)]
pub struct OscBackend<W: Write> {
    inner: CrosstermBackend<W>,
    cached_cells: HashMap<(u16, u16), Cell>,
    prev_links: LinkEvents,
    inline_graphics: bool,
    image_ids: HashMap<u64, u32>,
    uploaded_hashes: HashSet<u64>,
    next_image_id: u32,
    prev_placements: HashMap<(u64, u32), PlacementRect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlacementRect {
    x: u16,
    y: u16,
    cols: u16,
    rows: u16,
}

#[derive(Debug, Clone, Default)]
struct LinkEvents {
    starts: HashMap<(u16, u16), Vec<String>>,
    ends: HashMap<(u16, u16), Vec<String>>,
    spans: HashSet<LinkSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LinkSpan {
    href: String,
    end: (u16, u16),
}

impl<W> OscBackend<W>
where
    W: Write,
{
    pub fn new(writer: W) -> Self {
        Self::with_inline_graphics(writer, supports_kitty_graphics())
    }

    pub fn with_inline_graphics(writer: W, inline_graphics: bool) -> Self {
        Self {
            inner: CrosstermBackend::new(writer),
            cached_cells: HashMap::new(),
            prev_links: LinkEvents {
                starts: HashMap::new(),
                ends: HashMap::new(),
                spans: HashSet::new(),
            },
            inline_graphics,
            image_ids: HashMap::new(),
            uploaded_hashes: HashSet::new(),
            next_image_id: 1,
            prev_placements: HashMap::new(),
        }
    }

    fn hyperlink_events(&self, state: &OscRenderState) -> LinkEvents {
        let mut starts: HashMap<(u16, u16), Vec<String>> = HashMap::new();
        let mut ends: HashMap<(u16, u16), Vec<String>> = HashMap::new();
        let mut spans: HashSet<LinkSpan> = HashSet::new();

        for span in &state.spans {
            let start = (*span.x_range.start(), span.y);
            let end = (*span.x_range.end(), span.y);
            let href = span.href.href().to_string();
            starts.entry(start).or_default().push(href.clone());
            ends.entry(end).or_default().push(href.clone());
            spans.insert(LinkSpan { href, end });
        }

        LinkEvents {
            starts,
            ends,
            spans,
        }
    }

    fn queue_prefix(&mut self, href: &str) -> io::Result<()> {
        queue!(self.inner, Print("\x1b]8;;"))?;
        queue!(self.inner, Print(href))?;
        queue!(self.inner, Print("\x1b\\"))
    }

    fn queue_suffix(&mut self) -> io::Result<()> {
        queue!(self.inner, Print("\x1b]8;;\x1b\\"))
    }

    fn queue_apc(&mut self, control: &str, payload: Option<&str>) -> io::Result<()> {
        let mut sequence =
            String::with_capacity(3 + control.len() + payload.map_or(0, |p| p.len() + 1) + 2);
        sequence.push_str("\x1b_G");
        sequence.push_str(control);
        if let Some(payload) = payload {
            sequence.push(';');
            sequence.push_str(payload);
        }
        sequence.push_str("\x1b\\");
        queue!(self.inner, Print(sequence))
    }

    fn allocate_image_id(&mut self) -> u32 {
        let mut id = self.next_image_id.max(1);
        while self.image_ids.values().any(|existing| *existing == id) {
            id = id.wrapping_add(1).max(1);
        }
        self.next_image_id = id.wrapping_add(1).max(1);
        id
    }

    fn queue_image_upload(&mut self, image_id: u32, encoded: &str) -> io::Result<()> {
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
            self.queue_apc(&control, Some(&encoded[start..end]))?;
            start = end;
        }
        Ok(())
    }

    fn queue_placement_delete(&mut self, image_id: u32, placement_id: u32) -> io::Result<()> {
        let control = format!("a=d,d=i,i={image_id},p={placement_id},q=2");
        self.queue_apc(&control, None)
    }

    pub fn inline_graphics_enabled(&self) -> bool {
        self.inline_graphics
    }

    /// Remove all Kitty graphics images created by this backend.
    pub fn cleanup_graphics(&mut self) -> io::Result<()> {
        if !self.inline_graphics {
            return Ok(());
        }
        if !self.prev_placements.is_empty() {
            self.queue_apc("a=d,d=a,q=2", None)?;
            self.prev_placements.clear();
        }
        let mut ids: Vec<u32> = self
            .uploaded_hashes
            .iter()
            .filter_map(|hash| self.image_ids.get(hash).copied())
            .collect();
        ids.sort_unstable();
        for image_id in ids {
            self.queue_apc(&format!("a=d,d=I,i={image_id},q=2"), None)?;
        }
        self.uploaded_hashes.clear();
        self.image_ids.clear();
        Ok(())
    }

    fn apply_images(&mut self, images: &[OscImage]) -> io::Result<()> {
        if !self.inline_graphics {
            return Ok(());
        }
        let mut desired: BTreeMap<(u64, u32), &OscImage> = BTreeMap::new();
        for image in images {
            if image.cols > 0 && image.rows > 0 {
                desired.insert((image.content_hash, image.placement_id), image);
            }
        }

        let mut stale: Vec<(u64, u32)> = self
            .prev_placements
            .keys()
            .filter(|key| !desired.contains_key(key))
            .copied()
            .collect();
        stale.sort_unstable();
        for (hash, placement_id) in stale {
            self.prev_placements.remove(&(hash, placement_id));
            if let Some(image_id) = self.image_ids.get(&hash).copied() {
                self.queue_placement_delete(image_id, placement_id)?;
            }
        }

        for ((hash, placement_id), image) in desired {
            if !self.uploaded_hashes.contains(&hash) {
                let Ok(bytes) = decode_image_bytes(&image.attachment) else {
                    continue;
                };
                let image_id = self.allocate_image_id();
                let encoded = base64::prelude::BASE64_STANDARD.encode(bytes);
                self.queue_image_upload(image_id, &encoded)?;
                self.image_ids.insert(hash, image_id);
                self.uploaded_hashes.insert(hash);
            }
            let Some(image_id) = self.image_ids.get(&hash).copied() else {
                continue;
            };
            let rect = PlacementRect {
                x: image.x,
                y: image.y,
                cols: image.cols,
                rows: image.rows,
            };
            if self.prev_placements.get(&(hash, placement_id)) == Some(&rect) {
                continue;
            }
            queue!(self.inner, MoveTo(image.x, image.y))?;
            let control = format!(
                "a=p,i={image_id},p={placement_id},c={},r={},C=1,q=2",
                image.cols, image.rows
            );
            self.queue_apc(&control, None)?;
            self.prev_placements.insert((hash, placement_id), rect);
        }
        Ok(())
    }
}

impl<W> Write for OscBackend<W>
where
    W: Write,
{
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        std::io::Write::flush(&mut self.inner)
    }
}

impl<W> Backend for OscBackend<W>
where
    W: Write,
{
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let render_state = take_render_state();
        let events = self.hyperlink_events(&render_state);
        let prev_links = std::mem::take(&mut self.prev_links);

        let mut forced_cells: HashSet<(u16, u16)> = HashSet::new();
        let mut pre_prefix_closures: HashMap<(u16, u16), usize> = HashMap::new();
        let mut stale_closure_counts: HashMap<(u16, u16), usize> = HashMap::new();

        let mut stale_spans: Vec<LinkSpan> = prev_links
            .spans
            .difference(&events.spans)
            .cloned()
            .collect();
        stale_spans.sort_by_key(|a| (a.end.1, a.end.0));
        for span in &stale_spans {
            *stale_closure_counts.entry(span.end).or_insert(0) += 1;
        }

        for position in prev_links
            .starts
            .keys()
            .chain(events.starts.keys())
            .copied()
        {
            if prev_links.starts.get(&position) != events.starts.get(&position) {
                forced_cells.insert(position);
            }
        }

        for position in prev_links.ends.keys().chain(events.ends.keys()).copied() {
            if prev_links.ends.get(&position) != events.ends.get(&position) {
                forced_cells.insert(position);
            }
        }

        for (position, prev_hrefs) in &prev_links.ends {
            let mut prev_counts: HashMap<&str, usize> = HashMap::new();
            for href in prev_hrefs {
                *prev_counts.entry(href.as_str()).or_insert(0) += 1;
            }

            if let Some(next_hrefs) = events.ends.get(position) {
                for href in next_hrefs {
                    if let Some(count) = prev_counts.get_mut(href.as_str()) {
                        if *count > 0 {
                            *count -= 1;
                        }
                    }
                }
            }

            let leftover = prev_counts.values().copied().sum::<usize>();
            if leftover > 0 {
                forced_cells.insert(*position);
                pre_prefix_closures.insert(*position, leftover);
            }
        }

        for (position, count) in &stale_closure_counts {
            if let Some(existing) = pre_prefix_closures.get_mut(position) {
                if *existing > *count {
                    *existing -= *count;
                } else {
                    *existing = 0;
                }
            }
        }
        pre_prefix_closures.retain(|_, count| *count > 0);

        let mut changed_cells: Vec<(u16, u16, Cell)> = content
            .map(|(x, y, cell)| {
                let cell_clone = cell.clone();
                self.cached_cells.insert((x, y), cell_clone.clone());
                (x, y, cell_clone)
            })
            .collect();

        let mut changed_positions: HashSet<(u16, u16)> =
            changed_cells.iter().map(|(x, y, _)| (*x, *y)).collect();

        for position in forced_cells {
            if changed_positions.contains(&position) {
                continue;
            }

            if let Some(cell) = self.cached_cells.get(&position).cloned() {
                changed_cells.push((position.0, position.1, cell));
                changed_positions.insert(position);
            }
        }

        changed_cells.sort_by_key(|a| (a.1, a.0));

        let mut fg = Color::Reset;
        let mut bg = Color::Reset;
        let mut modifier = Modifier::empty();
        let mut last_pos: Option<Position> = None;

        for span in &stale_spans {
            let position = Position {
                x: span.end.0,
                y: span.end.1,
            };
            if !matches!(last_pos, Some(p) if p.x == position.x && p.y == position.y) {
                queue!(self.inner, MoveTo(position.x, position.y))?;
            }
            last_pos = Some(position);
            self.queue_suffix()?;
        }

        for (x, y, cell) in changed_cells {
            if !matches!(last_pos, Some(p) if x == p.x + 1 && y == p.y) {
                queue!(self.inner, MoveTo(x, y))?;
            }
            last_pos = Some(Position { x, y });

            if let Some(count) = pre_prefix_closures.get(&(x, y)) {
                for _ in 0..*count {
                    self.queue_suffix()?;
                }
            }

            if let Some(hrefs) = events.starts.get(&(x, y)) {
                for href in hrefs {
                    self.queue_prefix(href)?;
                }
            }

            if cell.modifier != modifier {
                let diff = ModifierDiff {
                    from: modifier,
                    to: cell.modifier,
                };
                diff.queue(&mut self.inner)?;
                modifier = cell.modifier;
            }
            if cell.fg != fg || cell.bg != bg {
                queue!(
                    self.inner,
                    SetColors(Colors::new(
                        cell.fg.into_crossterm(),
                        cell.bg.into_crossterm()
                    ))
                )?;
                fg = cell.fg;
                bg = cell.bg;
            }
            queue!(self.inner, Print(cell.symbol()))?;

            if let Some(hrefs) = events.ends.get(&(x, y)) {
                for _ in hrefs {
                    self.queue_suffix()?;
                }
            }

            self.cached_cells.insert((x, y), cell.clone());
        }

        self.prev_links = events;

        queue!(
            self.inner,
            SetForegroundColor(CColor::Reset),
            SetBackgroundColor(CColor::Reset),
            SetAttribute(CAttribute::Reset),
        )?;
        self.apply_images(&render_state.images)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.cleanup_graphics()?;
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        if self.inline_graphics && !self.prev_placements.is_empty() {
            self.queue_apc("a=d,d=a,q=2", None)?;
            self.prev_placements.clear();
        }
        execute!(
            self.inner,
            Clear(match clear_type {
                ClearType::All => CrosstermClearType::All,
                ClearType::AfterCursor => CrosstermClearType::FromCursorDown,
                ClearType::BeforeCursor => CrosstermClearType::FromCursorUp,
                ClearType::CurrentLine => CrosstermClearType::CurrentLine,
                ClearType::UntilNewLine => CrosstermClearType::UntilNewLine,
            })
        )
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.inner.append_lines(n)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}

struct ModifierDiff {
    from: Modifier,
    to: Modifier,
}

impl ModifierDiff {
    fn queue<W>(&self, mut w: W) -> io::Result<()>
    where
        W: io::Write,
    {
        let removed = self.from - self.to;
        if removed.contains(Modifier::REVERSED) {
            queue!(w, SetAttribute(CAttribute::NoReverse))?;
        }
        if removed.contains(Modifier::BOLD) {
            queue!(w, SetAttribute(CAttribute::NormalIntensity))?;
            if self.to.contains(Modifier::DIM) {
                queue!(w, SetAttribute(CAttribute::Dim))?;
            }
        }
        if removed.contains(Modifier::ITALIC) {
            queue!(w, SetAttribute(CAttribute::NoItalic))?;
        }
        if removed.contains(Modifier::UNDERLINED) {
            queue!(w, SetAttribute(CAttribute::NoUnderline))?;
        }
        if removed.contains(Modifier::DIM) {
            queue!(w, SetAttribute(CAttribute::NormalIntensity))?;
        }
        if removed.contains(Modifier::CROSSED_OUT) {
            queue!(w, SetAttribute(CAttribute::NotCrossedOut))?;
        }
        if removed.contains(Modifier::SLOW_BLINK) || removed.contains(Modifier::RAPID_BLINK) {
            queue!(w, SetAttribute(CAttribute::NoBlink))?;
        }

        let added = self.to - self.from;
        if added.contains(Modifier::REVERSED) {
            queue!(w, SetAttribute(CAttribute::Reverse))?;
        }
        if added.contains(Modifier::BOLD) {
            queue!(w, SetAttribute(CAttribute::Bold))?;
        }
        if added.contains(Modifier::ITALIC) {
            queue!(w, SetAttribute(CAttribute::Italic))?;
        }
        if added.contains(Modifier::UNDERLINED) {
            queue!(w, SetAttribute(CAttribute::Underlined))?;
        }
        if added.contains(Modifier::DIM) {
            queue!(w, SetAttribute(CAttribute::Dim))?;
        }
        if added.contains(Modifier::CROSSED_OUT) {
            queue!(w, SetAttribute(CAttribute::CrossedOut))?;
        }
        if added.contains(Modifier::SLOW_BLINK) {
            queue!(w, SetAttribute(CAttribute::SlowBlink))?;
        }
        if added.contains(Modifier::RAPID_BLINK) {
            queue!(w, SetAttribute(CAttribute::RapidBlink))?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::osc_state::{set_render_state, OscRenderState, OscSpan};
    use crate::ui::span::LinkMeta;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::{Arc, LazyLock, Mutex};

    static TEST_RENDER_STATE_GUARD: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

    fn cell_with_symbol(symbol: &str) -> Cell {
        let mut cell = Cell::default();
        cell.set_symbol(symbol);
        cell
    }

    #[derive(Clone)]
    struct RecordingWriter(Rc<RefCell<Vec<u8>>>);

    impl Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn backend_with_recorder() -> (OscBackend<RecordingWriter>, Rc<RefCell<Vec<u8>>>) {
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        (OscBackend::new(writer), storage)
    }

    fn span(href: &str, x: u16, y: u16) -> OscSpan {
        OscSpan {
            href: Arc::new(LinkMeta::new(href)),
            y,
            x_range: x..=x,
        }
    }

    fn apc_sequences(output: &str) -> Vec<(String, String)> {
        let mut sequences = Vec::new();
        let mut rest = output;
        while let Some(start) = rest.find("\x1b_G") {
            let after = &rest[start + 3..];
            let Some(end) = after.find("\x1b\\") else {
                break;
            };
            let body = &after[..end];
            let (control, payload) = body.split_once(';').unwrap_or((body, ""));
            sequences.push((control.to_string(), payload.to_string()));
            rest = &after[end + 2..];
        }
        sequences
    }

    fn image_at(hash: u64, placement_id: u32, x: u16, y: u16) -> OscImage {
        OscImage {
            placement_id,
            content_hash: hash,
            attachment: Arc::new(crate::utils::test_utils::test_png_attachment(64, 32)),
            x,
            y,
            cols: 8,
            rows: 2,
        }
    }

    #[test]
    fn redraws_cell_when_hyperlink_changes_without_buffer_diff() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let (mut backend, storage) = backend_with_recorder();
        let cell = cell_with_symbol("A");

        set_render_state(OscRenderState {
            images: Vec::new(),
            spans: vec![span("https://old.example", 0, 0)],
        });

        let cells = [(0u16, 0u16, cell.clone())];
        backend
            .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();

        storage.borrow_mut().clear();

        set_render_state(OscRenderState {
            spans: vec![span("https://new.example", 0, 0)],
            images: Vec::new(),
        });

        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();

        let output = storage.borrow();
        let output = String::from_utf8_lossy(&output);
        assert!(output.contains("\x1b]8;;https://new.example\x1b\\"));
        assert!(output.contains("\x1b]8;;\x1b\\"));

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn closes_stale_hyperlink_even_without_cell_diff() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let (mut backend, storage) = backend_with_recorder();
        let cell = cell_with_symbol("A");

        set_render_state(OscRenderState {
            spans: vec![span("https://old.example", 0, 0)],
            images: Vec::new(),
        });

        let cells = [(0u16, 0u16, cell.clone())];
        backend
            .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();

        storage.borrow_mut().clear();

        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: Vec::new(),
        });

        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();

        let output = storage.borrow();
        let output = String::from_utf8_lossy(&output);
        assert!(!output.contains("https://old.example"));
        assert!(output.contains("\x1b]8;;\x1b\\"));

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn closes_hyperlink_removed_by_scroll_without_touching_endpoint() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let (mut backend, storage) = backend_with_recorder();
        let top_cell = cell_with_symbol("A");
        let scrolled_cell = cell_with_symbol("B");

        set_render_state(OscRenderState {
            spans: vec![span("https://scroll.example", 0, 0)],
            images: Vec::new(),
        });

        let initial_cells = [(0u16, 0u16, top_cell.clone())];
        backend
            .draw(initial_cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();

        storage.borrow_mut().clear();

        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: Vec::new(),
        });

        let scrolled_cells = [(0u16, 1u16, scrolled_cell.clone())];
        backend
            .draw(scrolled_cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();

        let output = storage.borrow();
        let output = String::from_utf8_lossy(&output);
        assert!(output.contains("\x1b]8;;\x1b\\"));

        set_render_state(OscRenderState::default());
    }
    #[test]
    fn kitty_upload_chunks_png_and_places_image() {
        use base64::Engine as _;

        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_inline_graphics(writer, true);

        let mut bytes = crate::utils::test_utils::test_png_bytes(16, 16);
        bytes.extend(std::iter::repeat_n(b'x', 9000));
        let expected = base64::prelude::BASE64_STANDARD.encode(&bytes);
        assert!(expected.len() > 8192);
        let attachment = crate::core::image::ImageAttachment::new("image/png", expected.clone());
        let image = OscImage {
            placement_id: 3,
            content_hash: 7,
            attachment: Arc::new(attachment),
            x: 2,
            y: 4,
            cols: 5,
            rows: 2,
        };

        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: vec![image],
        });
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        let output = String::from_utf8_lossy(&storage.borrow()).into_owned();
        let apcs = apc_sequences(&output);
        assert_eq!(apcs.len(), 4, "expected upload chunks plus placement");
        assert_eq!(apcs[0].0, "a=t,f=100,i=1,q=2,m=1");
        assert_eq!(apcs[1].0, "q=2,m=1");
        assert_eq!(apcs[2].0, "q=2,m=0");
        assert_eq!(apcs[0].1.len(), 4096);
        assert_eq!(apcs[1].1.len(), 4096);
        assert_eq!(apcs[0].1.len() % 4, 0);
        assert_eq!(apcs[1].1.len() % 4, 0);
        assert!(apcs[2].1.len() <= 4096);
        assert_eq!(
            format!("{}{}{}", apcs[0].1, apcs[1].1, apcs[2].1),
            expected,
            "uploaded chunks should reconstruct normalized base64"
        );
        assert_eq!(apcs[3].0, "a=p,i=1,p=3,c=5,r=2,C=1,q=2");
        assert!(
            output.contains("\x1b[5;3H"),
            "placement should move cursor to image origin"
        );

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_reuses_uploads_and_updates_stale_placements() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_inline_graphics(writer, true);

        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: vec![image_at(11, 1, 0, 0), image_at(11, 2, 4, 0)],
        });
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        let first = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert_eq!(
            first
                .iter()
                .filter(|(control, _)| control.starts_with("a=t,"))
                .count(),
            1,
            "identical image data should upload once"
        );
        assert_eq!(
            first
                .iter()
                .filter(|(control, _)| control.starts_with("a=p,"))
                .count(),
            2
        );
        assert!(first
            .iter()
            .any(|(control, _)| control == "a=p,i=1,p=2,c=8,r=2,C=1,q=2"));

        storage.borrow_mut().clear();
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        assert!(apc_sequences(&String::from_utf8_lossy(&storage.borrow())).is_empty());

        storage.borrow_mut().clear();
        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: vec![image_at(11, 2, 9, 3)],
        });
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        let moved = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert_eq!(
            moved,
            vec![
                ("a=d,d=i,i=1,p=1,q=2".to_string(), String::new()),
                ("a=p,i=1,p=2,c=8,r=2,C=1,q=2".to_string(), String::new()),
            ]
        );

        storage.borrow_mut().clear();
        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: vec![image_at(22, 2, 9, 3)],
        });
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        let replaced = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert!(replaced
            .iter()
            .any(|(control, _)| control == "a=d,d=i,i=1,p=2,q=2"));
        assert!(replaced
            .iter()
            .any(|(control, _)| control.starts_with("a=t,f=100,i=2,q=2,m=0")));
        assert!(replaced
            .iter()
            .any(|(control, _)| control == "a=p,i=2,p=2,c=8,r=2,C=1,q=2"));

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_cleanup_and_region_clears_remove_graphics() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_inline_graphics(writer, true);

        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: vec![image_at(1, 1, 0, 0)],
        });
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        storage.borrow_mut().clear();

        backend.clear_region(ClearType::All).expect("clear region");
        let region = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert_eq!(region, vec![("a=d,d=a,q=2".to_string(), String::new())]);

        storage.borrow_mut().clear();
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        let redrawn = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert_eq!(redrawn.len(), 1);
        assert_eq!(redrawn[0].0, "a=p,i=1,p=1,c=8,r=2,C=1,q=2");

        storage.borrow_mut().clear();
        backend.cleanup_graphics().expect("cleanup");
        let cleanup = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert_eq!(
            cleanup
                .iter()
                .map(|(control, _)| control.as_str())
                .collect::<Vec<_>>(),
            vec!["a=d,d=a,q=2", "a=d,d=I,i=1,q=2"]
        );

        storage.borrow_mut().clear();
        backend.cleanup_graphics().expect("second cleanup");
        assert!(apc_sequences(&String::from_utf8_lossy(&storage.borrow())).is_empty());

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_graphics_are_disabled_when_inline_flag_is_false() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_inline_graphics(writer, false);

        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: vec![image_at(1, 1, 0, 0)],
        });
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
        backend.cleanup_graphics().expect("cleanup");
        assert!(apc_sequences(&String::from_utf8_lossy(&storage.borrow())).is_empty());

        set_render_state(OscRenderState::default());
    }
}
