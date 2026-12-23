//! Read only the last drawn timeline. Row estimates stay warm across tab switches.
use opencode_kit::model::{ToolStatus, Transcript};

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

fn subagent_row_matches(
    r: &RowSpec,
    transcript: Option<&Transcript>,
    is_running: &mut impl FnMut(&str, Option<&str>, Option<&ToolStatus>) -> bool,
) -> bool {
    let RowContent::Turn { start, end, detail, .. } = &r.content else {
        return false;
    };
    let key_id = r.key.strip_prefix("a-").unwrap_or(&r.key);
    match &detail.kind {
        TurnRowKind::Subagent { loc } => {
            if let Some(t) = transcript {
                let hi = start.saturating_add(loc.entry as usize).saturating_add(1).min(*end).min(t.messages.len());
                if let Some(slice) = t.messages.get(*start..hi)
                    && let Some(step) = loc.step(slice, false)
                {
                    let Some(tool) = step.tool_ref() else {
                        // Notice report rows never render a live elapsed timer.
                        return false;
                    };
                    let call_id = if tool.id.is_empty() { key_id } else { tool.id };
                    return is_running(call_id, tool.summary().subagent_session(), Some(tool.status));
                }
            }
            is_running(key_id, None, None)
        }
        TurnRowKind::Fallback { fold: None } if r.key.starts_with("a-") => {
            is_running(key_id, None, None)
        }
        _ => false,
    }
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

    /// Whether the last drawn virtual-row window contains a subagent row matching `is_running`
    /// (called with `(call_id, child_session_id, tool_status)`). Returns `None` when no live
    /// `Projection` is retained (before the first `on_visible_rows` or after a projection
    /// generation swap) and the last visible-key list cannot rule out subagent rows, so callers
    /// can consult their last known drawn state instead of blindly re-arming 1 Hz ticks.
    pub fn has_drawn_subagent_row_matching(
        &self,
        transcript: Option<&Transcript>,
        mut is_running: impl FnMut(&str, Option<&str>, Option<&ToolStatus>) -> bool,
    ) -> Option<bool> {
        if let Some((rows, shown)) = self.drawn_rows() {
            return Some(
                shown
                    .filter_map(|i| rows.get(i))
                    .any(|r| subagent_row_matches(r, transcript, &mut is_running)),
            );
        }
        let visible = self.visible.borrow();
        let keys = visible.as_slice();
        if !keys.is_empty() && !keys.iter().any(|k| k.starts_with("a-")) {
            return Some(false);
        }
        None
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

    /// Whether `session`'s last drawn virtual-row window contains a subagent row matching
    /// `is_running`. Returns `None` when no live projection is retained yet.
    pub fn has_drawn_subagent_row_matching(
        &self,
        session: &str,
        transcript: Option<&Transcript>,
        is_running: impl FnMut(&str, Option<&str>, Option<&ToolStatus>) -> bool,
    ) -> Option<bool> {
        self.get(session)?.has_drawn_subagent_row_matching(transcript, is_running)
    }
}
