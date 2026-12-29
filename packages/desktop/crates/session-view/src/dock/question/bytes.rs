//! Export-time heap byte estimator and read-only membership helpers for [`Dock`].

use rune::TextEdit;

use super::{ArrivalGuard, Dock, State};
use crate::dock::permission;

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
    /// Whether [`Self::forget`] has any state for `form` to clear, letting callers skip a reactive
    /// slot bump when `form` is absent (zero allocations).
    pub fn has_request(&self, form: &str) -> bool {
        let has_key = |k: &String| k.strip_prefix(form).is_some_and(|r| r.starts_with('/'));
        self.state.for_form(form).is_some()
            || matches!(
                &self.permission,
                permission::QueueState::Showing { request_id, .. } if request_id == form
            )
            || self.picks.keys().any(has_key)
            || self.reading_images(form)
            || self.images.keys().any(has_key)
            || self.typed.keys().any(has_key)
            || self.custom.iter().any(has_key)
            || matches!(
                &*self.arrival_guard.borrow(),
                ArrivalGuard::Guarding { form: cur, .. } | ArrivalGuard::Ready { form: cur } if cur == form
            )
            || self.confirm.is_for(form)
            || self.rendered.borrow().as_ref().is_some_and(|r| r.bound.id == form)
    }

    /// Approximate heap bytes owned by the active question/permission dock answers and
    /// synchronization guards.
    pub fn estimated_bytes(&self) -> usize {
        let mut total = hash_table_bytes::<String, Vec<String>>(self.picks.capacity())
            .saturating_add(hash_table_bytes::<String, TextEdit>(self.typed.capacity()))
            .saturating_add(hash_table_bytes::<String, ()>(self.custom.capacity()));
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
        for (k, files) in &self.images {
            total = total.saturating_add(k.capacity());
            for f in files {
                total = total.saturating_add(f.bytes.len()).saturating_add(f.name.capacity()).saturating_add(f.mime.capacity());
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
            ..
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
        if let super::confirm::ConfirmState::Pending { bound, value, .. } = &self.confirm {
            total = total
                .saturating_add(bound.id.capacity())
                .saturating_add(bound.session.capacity())
                .saturating_add(bound.server.as_ref().map_or(0, String::capacity))
                .saturating_add(bound.active_session.as_ref().map_or(0, String::capacity))
                .saturating_add(value.capacity());
        }
        total
    }
}
