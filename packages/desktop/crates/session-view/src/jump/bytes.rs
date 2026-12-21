//! Approximate heap byte accounting for [`Ends`] (`"app.timeline.fx"` in `memory.breakdown`).

use super::{Ends, Look, LiftSlot, Moved};
use crate::follow::Follow;
use crate::returning::Returning;

impl Ends {
    /// Approximate heap bytes owned by `Ends` (`follow`, `far_sessions`, `recall`, `returning`,
    /// `saved`, `held`, and `looks`).
    pub fn estimated_bytes(&self) -> usize {
        let mut total = self
            .follow
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Follow>() + 1)
            .saturating_add(
                self.saved
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<(String, f32)>() + 1),
            )
            .saturating_add(self.recall.estimated_bytes());
        for k in self.follow.keys() {
            total = total.saturating_add(k.capacity());
        }
        for (k, (row, _)) in &self.saved {
            total = total.saturating_add(k.capacity()).saturating_add(row.capacity());
        }
        if let Ok(far) = self.far_sessions.try_borrow() {
            total = total.saturating_add(far.capacity().saturating_mul(size_of::<String>() + 1));
            for k in far.iter() {
                total = total.saturating_add(k.capacity());
            }
        }
        if let Ok(held) = self.held.try_borrow() {
            total = total.saturating_add(
                held.capacity()
                    .saturating_mul(size_of::<String>() + size_of::<(String, f32)>() + 1),
            );
            for (k, (row, _)) in held.iter() {
                total = total.saturating_add(k.capacity()).saturating_add(row.capacity());
            }
        }
        if let Ok(looks) = self.looks.try_borrow() {
            total = total.saturating_add(
                looks
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Look>() + 1),
            );
            let look_rc_bytes = size_of::<Moved>() + size_of::<(LiftSlot, LiftSlot)>();
            for k in looks.keys() {
                total = total.saturating_add(k.capacity()).saturating_add(look_rc_bytes);
            }
        }
        if let Ok(gliding) = self.gliding.try_borrow()
            && let Some(w) = gliding.as_ref()
        {
            total = total.saturating_add(w.session.capacity());
        }
        match &self.returning {
            Returning::Idle => {}
            Returning::Due { session, row, .. } | Returning::Waiting { session, row, .. } => {
                total = total.saturating_add(session.capacity()).saturating_add(row.capacity());
            }
        }
        total
    }
}