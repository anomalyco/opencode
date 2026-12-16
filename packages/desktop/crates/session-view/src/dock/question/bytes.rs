//! Export-time heap byte estimator for [`Dock`].

use rune::TextEdit;

use super::{ArrivalGuard, Dock, State};
use crate::dock::{permission, secret};

#[inline]
fn hash_table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let raw = cap
        .saturating_mul(8)
        .saturating_add(6)
        .saturating_div(7)
        .max(4);
    raw.checked_next_power_of_two()
        .unwrap_or(raw)
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
        .saturating_add(16)
}

impl Dock {
    /// Approximate heap bytes owned by the active question/permission/secret dock answers and
    /// synchronization guards.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = hash_table_bytes::<String, Vec<String>>(self.picks.capacity())
            .saturating_add(hash_table_bytes::<String, TextEdit>(self.typed.capacity()))
            .saturating_add(hash_table_bytes::<String, ()>(self.custom.capacity()))
            .saturating_add(hash_table_bytes::<String, secret::Draft>(
                self.secret.drafts.capacity(),
            ));
        if let State::Active(active) = &self.state {
            total = total.saturating_add(active.form.capacity());
        }
        for (k, vals) in &self.picks {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(vals.capacity().saturating_mul(size_of::<String>()));
            for v in vals {
                total = total.saturating_add(v.capacity());
            }
        }
        for (k, edit) in &self.typed {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(edit.text.capacity());
        }
        for k in &self.custom {
            total = total.saturating_add(k.capacity());
        }
        if let permission::QueueState::Showing {
            session,
            request_id,
        } = &self.permission
        {
            total = total
                .saturating_add(session.capacity())
                .saturating_add(request_id.capacity());
        }
        if let Ok(sync) = self.permission_sync.try_borrow()
            && let Some(s) = sync.as_ref()
        {
            total = total
                .saturating_add(s.session.capacity())
                .saturating_add(s.pinned.as_ref().map_or(0, String::capacity));
        }
        if let Ok(guard) = self.arrival_guard.try_borrow() {
            match &*guard {
                ArrivalGuard::Idle => {}
                ArrivalGuard::Guarding { form, .. } | ArrivalGuard::Ready { form } => {
                    total = total.saturating_add(form.capacity());
                }
            }
        }
        for (k, draft) in &self.secret.drafts {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(draft.edit.text.capacity())
                .saturating_add(draft.error.as_ref().map_or(0, String::capacity));
        }
        total
    }
}
