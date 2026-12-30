use std::collections::{HashMap, HashSet};
use std::io::{self, Write};

use ratatui::{
    backend::{Backend, ClearType, CrosstermBackend, IntoCrossterm, WindowSize},
    buffer::{Cell, CellWidth},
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

use unicode_width::UnicodeWidthChar;

use crate::ui::image::{detect_image_protocol, ImageProtocol};
use crate::ui::image_graphics::ImageGraphics;
use crate::ui::osc_state::{take_render_state, OscRenderState};

/// Crossterm backend wrapper that injects OSC8 hyperlinks while preserving ratatui invariants.
#[derive(Debug)]
pub struct OscBackend<W: Write> {
    inner: CrosstermBackend<W>,
    cached_cells: HashMap<(u16, u16), Cell>,
    prev_links: LinkEvents,
    graphics: ImageGraphics,
    /// Whether the terminal fills erased cells with the background color.
    erases_in_color: bool,
    #[cfg(test)]
    test_columns: Option<u16>,
}

/// The blank end of a row.
#[derive(Debug, Clone)]
struct BlankTail {
    start: u16,
    /// What its cells look like.
    cell: Cell,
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
        Self::with_image_protocol(writer, detect_image_protocol())
    }

    pub fn with_image_protocol(writer: W, image_protocol: Option<ImageProtocol>) -> Self {
        Self {
            inner: CrosstermBackend::new(writer),
            cached_cells: HashMap::new(),
            prev_links: LinkEvents {
                starts: HashMap::new(),
                ends: HashMap::new(),
                spans: HashSet::new(),
            },
            graphics: ImageGraphics::new(image_protocol),
            // GNU Screen uses the default background instead.
            erases_in_color: std::env::var_os("STY").is_none(),
            #[cfg(test)]
            test_columns: None,
        }
    }

    fn columns(&self) -> Option<u16> {
        #[cfg(test)]
        return self.test_columns;
        #[cfg(not(test))]
        self.inner.size().ok().map(|size| size.width)
    }

    /// Finds the blank end of a row, if erasing it looks the same as writing spaces.
    /// `is_fixed` tells which cells have to be written.
    fn blank_tail(
        &self,
        y: u16,
        columns: u16,
        is_fixed: impl Fn(&(u16, u16)) -> bool,
    ) -> Option<BlankTail> {
        const EMPTY: &Cell = &Cell::EMPTY;
        let visible = Modifier::REVERSED | Modifier::UNDERLINED | Modifier::CROSSED_OUT;
        let mut start = columns;
        let mut tail: Option<&Cell> = None;
        for x in (0..columns).rev() {
            let cell = self.cached_cells.get(&(x, y)).unwrap_or(EMPTY);
            let is_blank = cell.symbol() == " " && !cell.modifier.intersects(visible);
            let continues = tail.is_none_or(|tail| tail.bg == cell.bg);
            if !is_blank || !continues || is_fixed(&(x, y)) {
                // The glyph before may reach into the blank cells.
                let end = x.saturating_add(drawn_width(cell).max(cell.cell_width()).max(1));
                start = start.max(end);
                break;
            }
            start = x;
            tail = Some(cell);
        }
        let cell = tail.filter(|_| start < columns)?.clone();
        Some(BlankTail { start, cell })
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

    /// Resolve the second column of a wide glyph to the column the glyph starts in.
    fn lead_position(&self, (x, y): (u16, u16)) -> (u16, u16) {
        match x.checked_sub(1).map(|lead_x| (lead_x, y)) {
            Some(lead)
                if self
                    .cached_cells
                    .get(&lead)
                    .is_some_and(|cell| cell.cell_width() > 1) =>
            {
                lead
            }
            _ => (x, y),
        }
    }

    /// Adds unchanged cells that a glyph covers, or may have covered before it was replaced,
    /// if the terminal draws it wider than expected.
    fn add_cells_near_spills(
        &self,
        replaced: &[(u16, u16, u16)],
        changed_cells: &mut Vec<(u16, u16, Cell)>,
        changed_positions: &mut HashSet<(u16, u16)>,
    ) {
        let mut added = Vec::new();
        if !replaced.is_empty() {
            let columns = self.columns().unwrap_or(0);
            for (x, y, width) in replaced {
                // Multiplexers can also misplace the text after such a glyph.
                let end = x.saturating_add(*width).max(columns);
                added.extend((x + 1..end).map(|column| (column, *y)));
            }
        }
        for (x, y, cell) in changed_cells.iter().filter(|(_, _, cell)| can_spill(cell)) {
            let covered = x.saturating_add(cell.cell_width())..x.saturating_add(drawn_width(cell));
            let has_text = |position: &(u16, u16)| {
                let cell = self.cached_cells.get(position);
                cell.is_some_and(|cell| cell.symbol() != " ")
            };
            added.extend(covered.map(|column| (column, *y)).filter(has_text));
        }
        for position in added {
            // Writing to the second column of a wide glyph would erase it.
            if self.lead_position(position) == position && changed_positions.insert(position) {
                let cell = self.cached_cells.get(&position);
                let cell = cell.cloned().unwrap_or_default();
                changed_cells.push((position.0, position.1, cell));
            }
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

    /// Remove all terminal graphics images created by this backend.
    pub fn cleanup_graphics(&mut self) -> io::Result<()> {
        self.graphics.cleanup(&mut self.inner)
    }
}

/// The columns that a glyph takes in terminals that draw the parts of a joined emoji, such as
/// a family, next to each other.
fn drawn_width(cell: &Cell) -> u16 {
    let widths = cell.symbol().chars().filter_map(UnicodeWidthChar::width);
    widths.sum::<usize>() as u16
}

fn can_spill(cell: &Cell) -> bool {
    cell.symbol().len() > 1 && drawn_width(cell) > cell.cell_width()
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
        let stale_sixel_rects = self.graphics.stale_rects(&render_state.images);
        if !stale_sixel_rects.is_empty() {
            self.graphics
                .clear_rects(&stale_sixel_rects, &mut self.inner)?;
        }
        let events = self.hyperlink_events(&render_state);
        let prev_links = std::mem::take(&mut self.prev_links);

        let mut forced_cells: HashSet<(u16, u16)> = HashSet::new();
        for rect in &stale_sixel_rects {
            for y in rect.y..rect.y.saturating_add(rect.rows) {
                for x in rect.x..rect.x.saturating_add(rect.cols) {
                    forced_cells.insert((x, y));
                }
            }
        }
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

        // Where glyphs that may have been wider than expected were replaced.
        let mut spills: Vec<(u16, u16, u16)> = Vec::new();
        let mut changed_cells: Vec<(u16, u16, Cell)> = content
            .map(|(x, y, cell)| {
                let previous = self.cached_cells.insert((x, y), cell.clone());
                if let Some(previous) = previous.filter(can_spill) {
                    spills.push((x, y, drawn_width(&previous)));
                }
                (x, y, cell.clone())
            })
            .collect();

        let mut changed_positions: HashSet<(u16, u16)> =
            changed_cells.iter().map(|(x, y, _)| (*x, *y)).collect();

        for position in forced_cells {
            let position = self.lead_position(position);
            if changed_positions.contains(&position) {
                continue;
            }

            if let Some(cell) = self.cached_cells.get(&position).cloned() {
                changed_cells.push((position.0, position.1, cell));
                changed_positions.insert(position);
            }
        }

        self.add_cells_near_spills(&spills, &mut changed_cells, &mut changed_positions);
        changed_cells.sort_by_key(|a| (a.1, a.0));

        let has_link_event = |position: &(u16, u16)| {
            events.starts.contains_key(position)
                || events.ends.contains_key(position)
                || pre_prefix_closures.contains_key(position)
        };

        let mut pen = Pen::default();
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

        let columns = self.columns().filter(|_| self.erases_in_color);
        // Erasing also affects cells that didn't change, which would damage images.
        let image_rows: HashSet<u16> = render_state
            .images
            .iter()
            .flat_map(|image| image.y..image.y.saturating_add(image.rows))
            .collect();
        let mut tail: Option<(u16, Option<BlankTail>)> = None;

        let mut cells = changed_cells.iter().peekable();
        while let Some((x, y, cell)) = cells.next() {
            let (x, y) = (*x, *y);

            // Terminals copy written spaces along with selected text, but not erased cells.
            if tail.as_ref().is_none_or(|(row, _)| *row != y) {
                let columns = columns.filter(|_| !image_rows.contains(&y));
                let found = columns.and_then(|columns| self.blank_tail(y, columns, has_link_event));
                tail = Some((y, found));
            }
            if let Some((_, Some(tail))) = &tail {
                if x >= tail.start {
                    queue!(self.inner, MoveTo(tail.start, y))?;
                    pen.queue_style(&tail.cell, &mut self.inner)?;
                    queue!(self.inner, Clear(CrosstermClearType::UntilNewLine))?;
                    last_pos = None;
                    while cells.next_if(|(_, next_y, _)| *next_y == y).is_some() {}
                    continue;
                }
            }

            let covered = x..x.saturating_add(cell.cell_width().max(1));
            let drawn = x..x.saturating_add(drawn_width(cell).max(cell.cell_width()));

            // Terminals disagree on how far emoji presentation sequences advance the
            // cursor, and writing to the second column of a wide glyph can erase it.
            // Clear covered columns first so that the glyph is always drawn last.
            while let Some((trailing_x, _, trailing)) = cells.next_if(|(next_x, next_y, next)| {
                let is_blank = drawn.contains(next_x)
                    && next.symbol() == " "
                    && !has_link_event(&(*next_x, *next_y));
                *next_y == y && (covered.contains(next_x) || is_blank)
            }) {
                if !matches!(last_pos, Some(p) if *trailing_x == p.x + 1 && y == p.y) {
                    queue!(self.inner, MoveTo(*trailing_x, y))?;
                }
                last_pos = Some(Position { x: *trailing_x, y });
                pen.queue_cell(trailing, &mut self.inner)?;
            }

            if !matches!(last_pos, Some(p) if x == p.x + 1 && y == p.y) {
                queue!(self.inner, MoveTo(x, y))?;
            }
            last_pos = Some(Position { x, y });

            // Link boundaries may fall on any column the glyph covers.
            for column in covered.clone() {
                for _ in 0..pre_prefix_closures.get(&(column, y)).copied().unwrap_or(0) {
                    self.queue_suffix()?;
                }
            }
            for column in covered.clone() {
                for href in events.starts.get(&(column, y)).into_iter().flatten() {
                    self.queue_prefix(href)?;
                }
            }

            pen.queue_cell(cell, &mut self.inner)?;

            for column in covered {
                for _ in events.ends.get(&(column, y)).into_iter().flatten() {
                    self.queue_suffix()?;
                }
            }
        }

        self.prev_links = events;

        queue!(
            self.inner,
            SetForegroundColor(CColor::Reset),
            SetBackgroundColor(CColor::Reset),
            SetAttribute(CAttribute::Reset),
        )?;
        self.graphics
            .apply(&render_state.images, &changed_positions, &mut self.inner)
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
        self.cached_cells.clear();
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.graphics.clear_placements(&mut self.inner)?;
        if matches!(clear_type, ClearType::All) {
            self.cached_cells.clear();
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

/// Style currently active in the terminal while a frame is drawn.
#[derive(Default)]
struct Pen {
    fg: Color,
    bg: Color,
    modifier: Modifier,
}

impl Pen {
    /// Print `cell` at the cursor, emitting only the style changes it needs.
    fn queue_cell<W: Write>(&mut self, cell: &Cell, w: &mut W) -> io::Result<()> {
        self.queue_style(cell, w)?;
        queue!(w, Print(cell.symbol()))
    }

    fn queue_style<W: Write>(&mut self, cell: &Cell, w: &mut W) -> io::Result<()> {
        if cell.modifier != self.modifier {
            let diff = ModifierDiff {
                from: self.modifier,
                to: cell.modifier,
            };
            diff.queue(&mut *w)?;
            self.modifier = cell.modifier;
        }
        if cell.fg != self.fg || cell.bg != self.bg {
            queue!(
                w,
                SetColors(Colors::new(
                    cell.fg.into_crossterm(),
                    cell.bg.into_crossterm()
                ))
            )?;
            self.fg = cell.fg;
            self.bg = cell.bg;
        }
        Ok(())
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
    use crate::ui::osc_state::{set_render_state, OscImage, OscRenderState, OscSpan};
    use crate::ui::span::LinkMeta;
    use ratatui::{buffer::Buffer, style::Style};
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

    /// Draw `images` as the event loop does: the first frame requests payloads
    /// from the background workers and a later frame picks them up.
    fn draw_images(backend: &mut OscBackend<RecordingWriter>, images: Vec<OscImage>) {
        set_render_state(OscRenderState {
            spans: Vec::new(),
            images: images.clone(),
        });
        draw_frame(backend);
        crate::ui::image_prepare::wait_until(|| backend.graphics.payloads_ready(&images));
        draw_frame(backend);
    }

    fn draw_frame(backend: &mut OscBackend<RecordingWriter>) {
        backend
            .draw(std::iter::empty::<(u16, u16, &Cell)>())
            .unwrap();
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
            full_cols: 8,
            full_rows: 2,
            crop_left: 0,
            crop_top: 0,
        }
    }

    fn valid_png_attachment(width: u32, height: u32) -> Arc<crate::core::image::ImageAttachment> {
        use base64::Engine as _;
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("png header");
            let mut pixels = Vec::with_capacity((width * height * 4) as usize);
            for y in 0..height {
                for x in 0..width {
                    pixels.extend_from_slice(&[
                        (x * 255 / width.max(1)) as u8,
                        (y * 255 / height.max(1)) as u8,
                        120,
                        255,
                    ]);
                }
            }
            writer.write_image_data(&pixels).expect("png data");
        }
        Arc::new(crate::core::image::ImageAttachment::new(
            "image/png",
            base64::prelude::BASE64_STANDARD.encode(bytes),
        ))
    }

    fn sixel_image_at(hash: u64, placement_id: u32, x: u16, y: u16) -> OscImage {
        OscImage {
            placement_id,
            content_hash: hash,
            attachment: valid_png_attachment(8, 8),
            x,
            y,
            cols: 4,
            rows: 2,
            full_cols: 4,
            full_rows: 2,
            crop_left: 0,
            crop_top: 0,
        }
    }

    #[test]
    fn links_in_messages_cannot_send_control_codes() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        for hidden in [
            "\x1b]52;c;aGk=\x07",
            "&#27;]52;c;aGk=&#7;",
            "&#x9d;52;c;aGk=&#x9c;",
        ] {
            let message = crate::core::message::Message::new(
                crate::core::message::TranscriptRole::Assistant,
                format!("[a](<https://example.com/{hidden}>)"),
            );
            let theme = crate::ui::theme::Theme::dark_default();
            let rendered = crate::ui::markdown::render_message_with_config(
                &message,
                &theme,
                crate::ui::markdown::MessageRenderConfig::markdown(true, false)
                    .with_span_metadata(),
            );
            let href = rendered.span_metadata.iter().flatten().flatten();
            let href = href.filter_map(|kind| kind.link_meta()).next().unwrap();
            let (mut backend, storage) = backend_with_recorder();
            set_render_state(OscRenderState {
                images: Vec::new(),
                spans: vec![span(href.href(), 0, 0)],
            });
            let cell = cell_with_symbol("a");
            backend.draw([(0, 0, &cell)].into_iter()).unwrap();
            let output = String::from_utf8(storage.borrow().clone()).unwrap();
            let start = "\x1b]8;;https://example.com/]52;c;aGk=\x1b\\";
            let start_c1 = "\x1b]8;;https://example.com/52;c;aGk=\x1b\\";
            assert!(
                output.contains(start) || output.contains(start_c1),
                "{output:?}"
            );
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

    fn draw_rows(prev: &str, next: &str, spans: Vec<OscSpan>) -> String {
        let (mut backend, storage) = backend_with_recorder();
        set_render_state(OscRenderState {
            spans,
            images: Vec::new(),
        });
        let prev = Buffer::with_lines([prev]);
        let mut row = Buffer::empty(prev.area);
        row.set_string(0, 0, next, Style::new());
        backend.draw(prev.diff_iter(&row)).unwrap();
        set_render_state(OscRenderState::default());
        let output = storage.borrow();
        String::from_utf8(output.clone()).unwrap()
    }

    #[test]
    fn clears_covered_column_before_drawing_emoji() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let output = draw_rows("xxxxxx", "|⚠️ab|", Vec::new());
        assert!(
            output.starts_with("\x1b[1;1H|\x1b[1;3H \x1b[1;2H⚠️\x1b[1;4Hab|"),
            "{output:?}"
        );
    }

    #[test]
    fn removes_what_wide_emoji_cover_in_some_terminals() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        set_render_state(OscRenderState::default());
        let (mut backend, storage) = backend_with_recorder();
        let rows = |text: &str| {
            let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 8, 1));
            buffer.set_string(0, 0, text, Style::new());
            buffer
        };
        let (empty, before, after) = (rows(""), rows("a👩‍💻   b"), rows("a"));
        backend.draw(empty.diff_iter(&before)).unwrap();
        storage.borrow_mut().clear();
        backend.draw(before.diff_iter(&after)).unwrap();
        let output = String::from_utf8(storage.borrow().clone()).unwrap();
        // The emoji can take columns 2 to 5. The rest depends on the size of the terminal.
        assert!(
            output.starts_with(&format!("\x1b[1;2H{}", " ".repeat(4))),
            "{output:?}"
        );
    }

    #[test]
    fn redraws_text_that_wide_emoji_cover_in_some_terminals() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        set_render_state(OscRenderState::default());
        let (mut backend, storage) = backend_with_recorder();
        let empty = Buffer::with_lines(["      "]);
        let before = Buffer::with_lines(["xxxxab"]);
        let after = Buffer::with_lines(["xx👩‍💻ab"]);
        backend.draw(empty.diff_iter(&before)).unwrap();
        storage.borrow_mut().clear();
        backend.draw(before.diff_iter(&after)).unwrap();
        let output = String::from_utf8(storage.borrow().clone()).unwrap();
        assert!(
            output.ends_with("\x1b[1;5Hab\x1b[39m\x1b[49m\x1b[0m"),
            "{output:?}"
        );
    }

    #[test]
    fn hyperlink_encloses_trailing_wide_glyph() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        for glyph in ["⚠️", "✅"] {
            let link = OscSpan {
                href: Arc::new(LinkMeta::new("https://a.example")),
                y: 0,
                x_range: 0..=2,
            };
            let output = draw_rows("xxxxxx", &format!("a{glyph}b"), vec![link]);
            let close = "\x1b]8;;\x1b\\";
            assert!(
                output.contains(&format!("{glyph}{close}\x1b[1;4Hb")),
                "{output:?}"
            );
            assert_eq!(output.matches(close).count(), 1, "{output:?}");
        }
    }

    #[test]
    fn link_change_on_covered_column_redraws_whole_glyph() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let (mut backend, storage) = backend_with_recorder();
        set_render_state(OscRenderState::default());
        let prev = Buffer::with_lines(["xxxx"]);
        let mut next = Buffer::empty(prev.area);
        next.set_string(0, 0, "a⚠️b", Style::new());
        backend.draw(prev.diff_iter(&next)).unwrap();
        storage.borrow_mut().clear();

        set_render_state(OscRenderState {
            spans: vec![span("https://a.example", 2, 0)],
            images: Vec::new(),
        });
        draw_frame(&mut backend);
        set_render_state(OscRenderState::default());

        let output = storage.borrow();
        let output = String::from_utf8_lossy(&output);
        assert!(output.starts_with("\x1b[1;2H"), "{output:?}");
        assert!(output.contains("⚠️\x1b]8;;\x1b\\"), "{output:?}");
        assert!(!output.contains("\x1b[1;3H"), "{output:?}");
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
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Kitty));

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
            full_cols: 5,
            full_rows: 2,
            crop_left: 0,
            crop_top: 0,
        };

        draw_images(&mut backend, vec![image]);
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
    fn unprepared_images_are_skipped_until_workers_finish() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        for (protocol, hash, marker) in [
            (ImageProtocol::Kitty, 0xF1A5_0001, "\x1b_Ga=p,"),
            (ImageProtocol::Sixel, 0xF1A5_0002, "\x1bP0;1;0q"),
        ] {
            let storage = Rc::new(RefCell::new(Vec::new()));
            let writer = RecordingWriter(storage.clone());
            let mut backend = OscBackend::with_image_protocol(writer, Some(protocol));
            // The crop extends past the image, so the placement is clamped.
            let mut image = sixel_image_at(hash, 1, 0, 0);
            image.crop_top = 5;

            set_render_state(OscRenderState {
                spans: Vec::new(),
                images: vec![image.clone()],
            });
            draw_frame(&mut backend);
            assert!(!String::from_utf8_lossy(&storage.borrow()).contains(marker));

            draw_images(&mut backend, vec![image]);
            assert!(String::from_utf8_lossy(&storage.borrow()).contains(marker));
        }

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_reuses_uploads_and_updates_stale_placements() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Kitty));

        draw_images(
            &mut backend,
            vec![image_at(11, 1, 0, 0), image_at(11, 2, 4, 0)],
        );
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
        draw_frame(&mut backend);
        assert!(apc_sequences(&String::from_utf8_lossy(&storage.borrow())).is_empty());

        storage.borrow_mut().clear();
        draw_images(&mut backend, vec![image_at(11, 2, 9, 3)]);
        let moved = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert_eq!(
            moved,
            vec![
                ("a=d,d=i,i=1,p=1,q=2".to_string(), String::new()),
                ("a=p,i=1,p=2,c=8,r=2,C=1,q=2".to_string(), String::new()),
            ]
        );

        storage.borrow_mut().clear();
        draw_images(&mut backend, vec![image_at(22, 2, 9, 3)]);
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
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Kitty));

        draw_images(&mut backend, vec![image_at(1, 1, 0, 0)]);
        storage.borrow_mut().clear();

        backend.clear_region(ClearType::All).expect("clear region");
        let region = apc_sequences(&String::from_utf8_lossy(&storage.borrow()));
        assert_eq!(region, vec![("a=d,d=a,q=2".to_string(), String::new())]);

        storage.borrow_mut().clear();
        draw_frame(&mut backend);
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
    fn graphics_are_disabled_when_protocol_is_none() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, None);

        draw_images(&mut backend, vec![image_at(1, 1, 0, 0)]);
        backend.cleanup_graphics().expect("cleanup");
        assert!(apc_sequences(&String::from_utf8_lossy(&storage.borrow())).is_empty());

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn sixel_renders_and_reemits_placement_changes() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Sixel));

        draw_images(&mut backend, vec![sixel_image_at(31, 1, 2, 4)]);
        let first = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(first.contains("\x1b[5;3H"), "{first:?}");
        assert!(first.contains("\x1bP0;1;0q"), "{first:?}");
        assert!(first.contains("\x1b\\"), "{first:?}");

        storage.borrow_mut().clear();
        draw_frame(&mut backend);
        let unchanged = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(!unchanged.contains("\x1bP"), "{unchanged:?}");

        storage.borrow_mut().clear();
        draw_images(&mut backend, vec![sixel_image_at(31, 1, 6, 1)]);
        let moved = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(moved.contains("\x1b[5;3H"), "{moved:?}");
        assert!(moved.contains("    "), "{moved:?}");
        assert!(moved.contains("\x1b[2;7H"), "{moved:?}");
        assert!(moved.contains("\x1bP0;1;0q"), "{moved:?}");

        storage.borrow_mut().clear();
        draw_images(&mut backend, Vec::new());
        let removed = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(removed.contains("\x1b[2;7H"), "{removed:?}");
        assert!(!removed.contains("\x1bP"), "{removed:?}");

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_converts_jpeg_to_png_before_upload() {
        use base64::Engine as _;

        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Kitty));
        let attachment = Arc::new(crate::utils::test_utils::test_jpeg_attachment());
        let hash = crate::core::image::inspect_image(&attachment)
            .expect("image info")
            .content_hash;
        draw_images(
            &mut backend,
            vec![OscImage {
                placement_id: 1,
                content_hash: hash,
                attachment,
                x: 0,
                y: 0,
                cols: 1,
                rows: 1,
                full_cols: 1,
                full_rows: 1,
                crop_left: 0,
                crop_top: 0,
            }],
        );
        let output = String::from_utf8_lossy(&storage.borrow()).into_owned();
        let apcs = apc_sequences(&output);
        let encoded: String = apcs
            .iter()
            .filter(|(_, payload)| !payload.is_empty())
            .map(|(_, payload)| payload.as_str())
            .collect();
        let uploaded = base64::prelude::BASE64_STANDARD
            .decode(encoded)
            .expect("uploaded png base64");
        assert!(uploaded.starts_with(b"\x89PNG\r\n\x1a\n"));

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn sixel_renders_jpeg_and_webp_attachments() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Sixel));
        for (hash, attachment) in [
            (51, crate::utils::test_utils::test_jpeg_attachment()),
            (52, crate::utils::test_utils::test_webp_attachment()),
        ] {
            storage.borrow_mut().clear();
            draw_images(
                &mut backend,
                vec![OscImage {
                    placement_id: 1,
                    content_hash: hash,
                    attachment: Arc::new(attachment),
                    x: 0,
                    y: 0,
                    cols: 1,
                    rows: 1,
                    full_cols: 1,
                    full_rows: 1,
                    crop_left: 0,
                    crop_top: 0,
                }],
            );
            let output = String::from_utf8_lossy(&storage.borrow()).into_owned();
            assert!(output.contains("\x1bP0;1;0q"), "{output:?}");
        }

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_uploads_and_places_multiple_distinct_images() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Kitty));
        draw_images(
            &mut backend,
            vec![
                OscImage {
                    placement_id: 1,
                    content_hash: 101,
                    attachment: valid_png_attachment(8, 8),
                    x: 0,
                    y: 0,
                    cols: 4,
                    rows: 2,
                    full_cols: 4,
                    full_rows: 2,
                    crop_left: 0,
                    crop_top: 0,
                },
                OscImage {
                    placement_id: 2,
                    content_hash: 202,
                    attachment: valid_png_attachment(16, 8),
                    x: 0,
                    y: 3,
                    cols: 8,
                    rows: 2,
                    full_cols: 8,
                    full_rows: 2,
                    crop_left: 0,
                    crop_top: 0,
                },
            ],
        );
        let output = String::from_utf8_lossy(&storage.borrow()).into_owned();
        let apcs = apc_sequences(&output);
        assert_eq!(
            apcs.iter()
                .filter(|(control, _)| control.starts_with("a=t,"))
                .count(),
            2
        );
        assert_eq!(
            apcs.iter()
                .filter(|(control, _)| control.starts_with("a=p,"))
                .count(),
            2
        );
        assert!(apcs
            .iter()
            .any(|(control, _)| control == "a=p,i=1,p=1,c=4,r=2,C=1,q=2"));
        assert!(apcs
            .iter()
            .any(|(control, _)| control == "a=p,i=2,p=2,c=8,r=2,C=1,q=2"));

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_downscales_large_images_to_placeholder_pixels() {
        use base64::Engine as _;

        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Kitty));
        draw_images(
            &mut backend,
            vec![OscImage {
                placement_id: 1,
                content_hash: 33,
                attachment: valid_png_attachment(64, 64),
                x: 0,
                y: 0,
                cols: 4,
                rows: 2,
                full_cols: 4,
                full_rows: 2,
                crop_left: 0,
                crop_top: 0,
            }],
        );
        let output = String::from_utf8_lossy(&storage.borrow()).into_owned();
        let uploaded: String = apc_sequences(&output)
            .into_iter()
            .filter(|(_, payload)| !payload.is_empty())
            .map(|(_, payload)| payload)
            .collect();
        let bytes = base64::prelude::BASE64_STANDARD
            .decode(uploaded)
            .expect("uploaded png");
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let reader = decoder.read_info().expect("png header");
        let (width, height) = reader.info().size();
        assert_eq!((width, height), (32, 32));

        storage.borrow_mut().clear();
        draw_images(
            &mut backend,
            vec![OscImage {
                placement_id: 2,
                content_hash: 33,
                attachment: valid_png_attachment(64, 64),
                x: 0,
                y: 0,
                cols: 4,
                rows: 1,
                full_cols: 4,
                full_rows: 2,
                crop_left: 0,
                crop_top: 1,
            }],
        );
        let cropped = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(apc_sequences(&cropped)
            .iter()
            .any(|(control, _)| control == "a=p,i=1,p=2,x=0,y=16,w=32,h=16,c=4,r=1,C=1,q=2"));

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn kitty_places_cropped_image_with_source_rectangle() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Kitty));
        draw_images(
            &mut backend,
            vec![OscImage {
                placement_id: 7,
                content_hash: 77,
                attachment: valid_png_attachment(8, 8),
                x: 0,
                y: 0,
                cols: 4,
                rows: 1,
                full_cols: 4,
                full_rows: 2,
                crop_left: 0,
                crop_top: 1,
            }],
        );
        let output = String::from_utf8_lossy(&storage.borrow()).into_owned();
        let apcs = apc_sequences(&output);
        assert!(apcs
            .iter()
            .any(|(control, _)| { control == "a=p,i=1,p=7,x=0,y=4,w=8,h=4,c=4,r=1,C=1,q=2" }));

        storage.borrow_mut().clear();
        draw_images(
            &mut backend,
            vec![OscImage {
                placement_id: 7,
                content_hash: 77,
                attachment: valid_png_attachment(8, 8),
                x: 0,
                y: 0,
                cols: 4,
                rows: 1,
                full_cols: 4,
                full_rows: 2,
                crop_left: 0,
                crop_top: 0,
            }],
        );
        let moved = String::from_utf8_lossy(&storage.borrow()).into_owned();
        let apcs = apc_sequences(&moved);
        assert!(apcs
            .iter()
            .any(|(control, _)| { control == "a=p,i=1,p=7,x=0,y=0,w=8,h=4,c=4,r=1,C=1,q=2" }));

        set_render_state(OscRenderState::default());
    }

    #[test]
    fn sixel_reemits_when_covering_cells_are_redrawn() {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        let storage = Rc::new(RefCell::new(Vec::new()));
        let writer = RecordingWriter(storage.clone());
        let mut backend = OscBackend::with_image_protocol(writer, Some(ImageProtocol::Sixel));
        draw_images(&mut backend, vec![sixel_image_at(41, 1, 0, 0)]);

        storage.borrow_mut().clear();
        let cell = cell_with_symbol("X");
        backend.draw(std::iter::once((1u16, 1u16, &cell))).unwrap();
        let covered = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(covered.contains("\x1bP0;1;0q"), "{covered:?}");

        storage.borrow_mut().clear();
        backend
            .draw(std::iter::once((10u16, 10u16, &cell)))
            .unwrap();
        let outside = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(!outside.contains("\x1bP"), "{outside:?}");

        storage.borrow_mut().clear();
        backend.clear_region(ClearType::CurrentLine).unwrap();
        let cleared = String::from_utf8_lossy(&storage.borrow()).into_owned();
        assert!(cleared.contains("\x1b[1;1H"), "{cleared:?}");
        assert!(cleared.contains("    "), "{cleared:?}");

        set_render_state(OscRenderState::default());
    }

    /// Draws rows as wide as the terminal, and returns what was sent.
    fn draw_full_rows(
        backend: &mut OscBackend<RecordingWriter>,
        storage: &Rc<RefCell<Vec<u8>>>,
        previous: &Buffer,
        next: &Buffer,
    ) -> String {
        let _guard = TEST_RENDER_STATE_GUARD.lock().unwrap();
        storage.borrow_mut().clear();
        backend.test_columns = Some(next.area.width);
        backend.draw(previous.diff(next).into_iter()).unwrap();
        String::from_utf8(storage.borrow().clone()).unwrap()
    }

    #[test]
    fn blank_ends_of_rows_are_erased_instead_of_written() {
        let (mut backend, storage) = backend_with_recorder();
        backend.erases_in_color = true;
        let blue = Style::default().bg(Color::Blue);
        let row = |text: &str| {
            let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 12, 1));
            buffer.set_style(buffer.area, blue);
            buffer.set_string(0, 0, text, blue);
            buffer
        };
        let empty = Buffer::empty(ratatui::layout::Rect::new(0, 0, 12, 1));

        let sent = draw_full_rows(&mut backend, &storage, &empty, &row("a   bc"));
        assert!(sent.contains("a   bc\x1b[1;7H\x1b[K"), "{sent:?}");

        // The spaces before the removed text are erased as well.
        let sent = draw_full_rows(&mut backend, &storage, &row("a   bc"), &row("a"));
        assert!(sent.contains("\x1b[1;2H"), "{sent:?}");
        assert!(sent.contains("\x1b[K") && !sent.contains(' '), "{sent:?}");

        // Text at the end of the row keeps the spaces before it.
        let sent = draw_full_rows(&mut backend, &storage, &row("a"), &row("a         │"));
        assert!(!sent.contains("\x1b[K"), "{sent:?}");
    }

    #[test]
    fn erasing_spares_glyphs_links_and_highlights() {
        let (mut backend, _) = backend_with_recorder();
        let mut set = |x, cell: Cell| backend.cached_cells.insert((x, 0), cell);
        set(0, cell_with_symbol("👩\u{200d}👩\u{200d}👧"));
        let mut underlined = cell_with_symbol(" ");
        underlined.modifier = Modifier::UNDERLINED;
        backend.cached_cells.insert((0, 1), underlined);

        let start = |y, fixed: Option<(u16, u16)>| {
            let tail = backend.blank_tail(y, 10, |position| Some(*position) == fixed);
            tail.map(|tail| tail.start)
        };
        assert_eq!(start(0, None), Some(6), "three emoji of two columns");
        assert_eq!(start(0, Some((8, 0))), Some(9));
        assert_eq!(start(1, None), Some(1));
        assert_eq!(start(2, None), Some(0));
        assert_eq!(start(2, Some((9, 2))), None);
    }
}
