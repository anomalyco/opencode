//! Explicit state machine tracking timeline top proximity across `El::on_near_top_if`,
//! bottom-pinned short-overflow sessions (`max < 200 pt`), and post-page-load anchoring frames.

#![forbid(unsafe_code)]

use opencode_kit::model::Transcript;

/// Explicit state machine tracking timeline top proximity across `El::on_near_top_if`,
/// bottom-pinned short-overflow sessions (`max < 200 pt`), and post-page-load anchoring frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::session::pages) enum NearTopState {
    #[default]
    Far,
    /// Scrollport reported `offset < NEAR_TOP_PT` while pinned at the bottom (`at_end || due`).
    AtBottomNear(String),
    /// Actively near top and off bottom (`!at_end && !due`).
    Near(String),
    /// A history page / cold unpack just landed; wait one post-layout frame before reconciling.
    Settling { session: String, raw_still_near: bool },
}

impl NearTopState {
    #[inline]
    pub(in crate::session::pages) fn active_str(&self) -> &str {
        match self {
            Self::Near(s) => s.as_str(),
            Self::Far | Self::AtBottomNear(_) | Self::Settling { .. } => "",
        }
    }

    #[inline]
    pub(in crate::session::pages) fn is_active_for(&self, id: &str) -> bool {
        matches!(self, Self::Near(s) if s == id)
    }

    #[inline]
    pub(in crate::session::pages) fn wants_poll(&self, id: &str) -> bool {
        matches!(self, Self::Near(s) | Self::Settling { session: s, .. } if s == id)
    }

    /// Updates from an `El::on_near_top_if` crossing; returns whether `active_str()` changed.
    pub(in crate::session::pages) fn on_raw(&mut self, id: &str, raw_near: bool, at_end_or_due: bool) -> bool {
        let was_active_for_id = self.is_active_for(id);
        let was_active_any = matches!(self, Self::Near(_));
        if raw_near {
            *self = if at_end_or_due { Self::AtBottomNear(id.to_owned()) } else { Self::Near(id.to_owned()) };
            (was_active_any && !was_active_for_id) || self.is_active_for(id) != was_active_for_id
        } else {
            if self.matches_session(id) { *self = Self::Far; }
            was_active_for_id
        }
    }

    /// Enters `Settling` after a history page or cold chunk lands; returns whether active changed.
    pub(in crate::session::pages) fn on_page_landed(&mut self, id: &str) -> bool {
        let was_active = self.is_active_for(id);
        let raw_still_near = matches!(
            self,
            Self::Near(s) | Self::AtBottomNear(s) if s == id
        ) || matches!(self, Self::Settling { session: s, raw_still_near: true } if s == id);
        if raw_still_near || was_active {
            *self = Self::Settling { session: id.to_owned(), raw_still_near };
        }
        was_active
    }

    /// Clears state for `id` (or all sessions when `None`); returns whether active changed.
    pub(in crate::session::pages) fn clear(&mut self, id: Option<&str>) -> bool {
        let was_active = match id {
            Some(id) => self.is_active_for(id),
            None => matches!(self, Self::Near(_)),
        };
        let hit = match id {
            Some(id) => self.matches_session(id),
            None => !matches!(self, Self::Far),
        };
        if hit {
            *self = Self::Far;
        }
        was_active
    }

    /// Reconciles effective near-top state during `load_older`, returning `(is_near, active_changed)`.
    pub(in crate::session::pages) fn reconcile_poll(
        &mut self,
        id: &str,
        at_end_or_due: bool,
        landed_this_poll: bool,
        rect_near: Option<bool>,
    ) -> (bool, bool) {
        let was_active = self.is_active_for(id);
        if at_end_or_due {
            if matches!(self, Self::Near(s) if s == id) {
                *self = Self::AtBottomNear(id.to_owned());
            }
            return (false, self.is_active_for(id) != was_active);
        }
        match self {
            Self::Near(s) if s == id => (true, false),
            Self::AtBottomNear(s) if s == id => {
                if rect_near != Some(false) {
                    *self = Self::Near(id.to_owned());
                    (true, true)
                } else {
                    *self = Self::Far;
                    (false, false)
                }
            }
            Self::Settling { session, raw_still_near } if session == id => {
                if landed_this_poll {
                    return (false, false);
                }
                if rect_near.unwrap_or(*raw_still_near) {
                    *self = Self::Near(id.to_owned());
                    (true, true)
                } else {
                    *self = Self::Far;
                    (false, false)
                }
            }
            _ => {
                if !landed_this_poll && rect_near == Some(true) {
                    *self = Self::Near(id.to_owned());
                    (true, true)
                } else {
                    (false, false)
                }
            }
        }
    }

    #[inline]
    fn matches_session(&self, id: &str) -> bool {
        matches!(
            self,
            Self::Near(s) | Self::AtBottomNear(s) | Self::Settling { session: s, .. } if s == id
        )
    }
}

/// Finds the earliest cold chunk matching any `"msg_..."` token embedded in a saved `row_key`.
pub(super) fn due_row_cold_chunk(t: &Transcript, row_key: &str) -> Option<usize> {
    let is_id_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = row_key.as_bytes();
    let mut earliest: Option<usize> = None;
    let mut start = 0usize;
    while let Some(rel) = row_key[start..].find("msg_") {
        let pos = start + rel;
        let left_ok = pos == 0 || !is_id_byte(bytes[pos - 1]);
        let mut end = pos + 4;
        while end < bytes.len() && is_id_byte(bytes[end]) {
            end += 1;
        }
        if left_ok
            && end > pos + 4
            && let Some(idx) = t.cold.chunk_index_of(&row_key[pos..end])
        {
            earliest = Some(earliest.map_or(idx, |e| e.min(idx)));
        }
        start = end;
    }
    earliest
}
