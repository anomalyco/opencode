//! Export-time heap byte estimator for [`Menus`].

use std::collections::HashSet;
use std::sync::Arc;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;

use crate::{Menus, Target, delete, rename, rename_dialog};

#[inline]
pub(crate) fn server_key_bytes(key: &ServerKey, seen_bytes: &mut HashSet<usize>) -> usize {
    if !key.0.is_empty() && seen_bytes.insert(Arc::as_ptr(&key.0).cast::<()>().addr()) {
        key.0.len()
    } else {
        0
    }
}

fn target_bytes(t: &Target, seen_bytes: &mut HashSet<usize>) -> usize {
    t.id.capacity()
        .saturating_add(server_key_bytes(&t.server, seen_bytes))
}

impl Menus {
    /// Approximate heap bytes owned by per-window session menu/rename/delete/export state,
    /// deduplicating shared `ServerKey` and `SessionInfo` handles against `seen_bytes`.
    pub fn estimated_bytes(
        &self,
        seen_bytes: &mut HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
    ) -> usize {
        let mut total = self
            .exports
            .estimated_bytes(seen_bytes)
            .saturating_add(self.accounts.estimated_bytes(seen_bytes))
            .saturating_add(self.on.as_ref().map_or(0, |t| target_bytes(t, seen_bytes)))
            .saturating_add(self.edit.text.capacity())
            .saturating_add(self.dialog_edit.text.capacity())
            .saturating_add(self.generating.estimated_bytes(seen_bytes))
            .saturating_add(self.sent.estimated_bytes(seen_bytes, session_bytes))
            .saturating_add(self.hot.as_ref().map_or(0, String::capacity));
        if let rename::Edit::Arming { target, initial }
        | rename::Edit::Editing { target, initial } = &self.rename
        {
            total = total
                .saturating_add(target_bytes(target, seen_bytes))
                .saturating_add(initial.capacity());
        }
        if let rename::Save::Saving(saving) = &self.save {
            total = total
                .saturating_add(size_of::<rename::SavingTitle>())
                .saturating_add(saving.session.capacity())
                .saturating_add(server_key_bytes(&saving.server, seen_bytes))
                .saturating_add(saving.optimistic.capacity())
                .saturating_add(saving.confirmed.capacity());
        }
        if let Some((sid, title)) = &self.gave_up {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(title.capacity());
        }
        match &self.dialog {
            rename_dialog::State::Closed => {}
            rename_dialog::State::Editing {
                target,
                initial,
                late,
            } => {
                total = total
                    .saturating_add(target_bytes(target, seen_bytes))
                    .saturating_add(initial.capacity())
                    .saturating_add(late.as_ref().map_or(0, String::capacity));
            }
            rename_dialog::State::Saving {
                target,
                initial,
                title,
                ..
            } => {
                total = total
                    .saturating_add(target_bytes(target, seen_bytes))
                    .saturating_add(initial.capacity())
                    .saturating_add(title.capacity());
            }
        }
        if let delete::Delete::Confirming { asked } = &self.delete {
            total = total
                .saturating_add(asked.session.capacity())
                .saturating_add(server_key_bytes(&asked.server, seen_bytes))
                .saturating_add(asked.title.capacity());
        }
        total
    }
}
