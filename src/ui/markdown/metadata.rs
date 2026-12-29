use crate::ui::span::SpanKind;
use ratatui::text::Line;

/// Extended render metadata used by the layout engine when downstream consumers
/// need per-message spans.
pub struct RenderedMessageDetails {
    pub lines: Vec<Line<'static>>,
    pub span_metadata: Option<Vec<Vec<SpanKind>>>,
}
