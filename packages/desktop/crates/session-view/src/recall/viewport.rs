//! Read only the last drawn timeline. Row estimates stay warm across tab switches.
use super::{Marks, Recall, ScrollFacts};
use crate::timeline::{RowContent, RowSpec, TurnRowKind};

fn is_subagent_row(r: &RowSpec) -> bool {
    matches!(
        &r.content,
        RowContent::Turn { detail, .. }
            if matches!(detail.kind, TurnRowKind::Subagent { .. })
                || (matches!(detail.kind, TurnRowKind::Fallback { fold: None })
                    && r.key.starts_with("a-"))
    )
}

impl Marks {
    /// Whether the last drawn virtual-row window may contain a subagent row. Returns `true` when
    /// no drawn projection is retained yet (before the first `on_visible_rows` or after a
    /// projection generation swap) so live timers never freeze during mount or growth.
    pub fn has_drawn_subagent_row(&self) -> bool {
        let Some((rows, shown)) = self.drawn_rows() else {
            return true;
        };
        shown.filter_map(|i| rows.get(i)).any(is_subagent_row)
    }
}

impl Recall {
    /// At most one point of travel: even at offset zero Rune still reports bottom.
    /// Height, unlike the origin, is unaffected by scroll slack as the composer shrinks.
    pub fn fits_viewport(&self, session: &str) -> bool {
        let Some(m) = self.get(session) else { return false };
        let height = m.stack.get()[3];
        !m.facts.get().has(ScrollFacts::NO_LIST)
            && height > 0.0
            && m.viewport_height().is_some_and(|h| height + m.header_h.get() <= h + 1.001)
    }

    /// Wait for a fresh paint before using this page to decide whether to read another.
    pub fn clear_viewport(&self, session: &str) {
        if let Some(m) = self.get(session) {
            m.view.store_quiet([0.0; 4]);
            m.stack.store_quiet([0.0; 4]);
        }
    }

    /// Current vertical scroll offset of `session`'s timeline from quiet `drawn_rect_into` rects.
    pub fn scroll_offset(&self, session: &str) -> Option<f32> {
        self.get(session)?.scroll_offset()
    }

    /// Whether `session`'s last drawn virtual-row window may contain a subagent row.
    /// Returns `true` when no drawn projection is retained yet.
    pub fn has_drawn_subagent_row(&self, session: &str) -> bool {
        self.get(session).is_none_or(|m| m.has_drawn_subagent_row())
    }
}
