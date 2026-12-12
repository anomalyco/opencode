//! Approximate heap byte accounting for [`Recall`] and [`Marks`] (`"app.timeline.fx"`).

use std::rc::Rc;

use super::{Marks, Recall, RowMark, StickyMark};

impl Recall {
    /// Approximate heap bytes owned by `Recall` and every retained session's [`Marks`].
    pub fn estimated_bytes(&self) -> usize {
        let Ok(marks) = self.marks.try_borrow() else {
            return 0;
        };
        let mut total = marks
            .capacity()
            .saturating_mul(size_of::<String>() + size_of::<Rc<Marks>>() + 1);
        for (sid, m) in marks.iter() {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(size_of::<Marks>())
                .saturating_add(m.estimated_bytes());
        }
        total
    }
}

impl Marks {
    /// Approximate heap bytes owned by this session's `rows`, `sticky`, `visible`, and `tail_sight`.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(rows) = self.rows.try_borrow() {
            total = total.saturating_add(
                rows.capacity()
                    .saturating_mul(size_of::<String>() + size_of::<RowMark>() + 1),
            );
            for k in rows.keys() {
                total = total.saturating_add(k.capacity());
            }
        }
        if let Ok(sticky) = self.sticky.try_borrow() {
            total = total.saturating_add(
                sticky
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<StickyMark>() + 1),
            );
            for (k, m) in sticky.iter() {
                total = total
                    .saturating_add(k.capacity())
                    .saturating_add(m.contact.as_ref().map_or(0, |_| size_of::<super::GroupContact>()));
            }
        }
        if let Ok(visible) = self.visible.try_borrow() {
            total = total.saturating_add(visible.capacity().saturating_mul(size_of::<String>()));
            for k in visible.iter() {
                total = total.saturating_add(k.capacity());
            }
        }
        if let Ok(sight) = self.tail_sight.try_borrow()
            && let Some(ts) = sight.as_ref()
        {
            total = total
                .saturating_add(ts.session.capacity())
                .saturating_add(ts.group.capacity())
                .saturating_add(ts.step.as_ref().map_or(0, String::capacity));
        }
        total
    }
}