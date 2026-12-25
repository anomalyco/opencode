//! Approximate heap byte accounting for [`Switcher`] (`"app.switcher"` in `memory.breakdown`).
//!
//! Deduplicates shared `Arc<str>` / `Arc<ModelRef>` payloads against `seen_bytes` so rows never
//! double-count interned strings already charged to `app.sessions` or `app.inbox`. Never walks
//! `SessionSearch` (attributed separately under `app.servers.search`).

use std::collections::HashSet;
use std::sync::Arc;

use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_search::query::Highlight;

use crate::{Restore, Switcher, order, shown};

fn server_key_bytes(server: &ServerKey, seen_bytes: &mut HashSet<usize>) -> usize {
    if !server.0.is_empty() && seen_bytes.insert(Arc::as_ptr(&server.0).cast::<()>().addr()) {
        server.0.len()
    } else {
        0
    }
}

fn project_heap_bytes(p: &Project, seen_bytes: &mut HashSet<usize>) -> usize {
    p.id.capacity()
        .saturating_add(p.name.capacity())
        .saturating_add(p.directory.capacity())
        .saturating_add(p.icon.url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.override_url.heap_bytes(seen_bytes))
        .saturating_add(p.icon.color.heap_bytes(seen_bytes))
}

pub(crate) fn projects_vec_bytes(projects: &Vec<Project>, seen_bytes: &mut HashSet<usize>) -> usize {
    let base = projects.capacity().saturating_mul(size_of::<Project>());
    projects.iter().fold(base, |acc, p| acc.saturating_add(project_heap_bytes(p, seen_bytes)))
}

impl Switcher {
    /// Approximate heap bytes retained by the command/file/session palette (`loaded` sessions,
    /// cross-server `remotes`, settled file/session search buffers, display `order`, `shown`,
    /// `restore` fallback, and `search` text buffer), deduplicating shared session interner
    /// handles via `seen_bytes`.
    pub fn estimated_bytes(
        &self,
        seen_bytes: &mut HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
    ) -> usize {
        let (undo, redo) = self.search.history_len();
        let mut total = self
            .search
            .text
            .capacity()
            .saturating_add(undo.saturating_add(redo).saturating_mul(64));

        if let Some(filter) = &self.filter {
            total = total.saturating_add(filter.id.capacity());
        }
        if let Some(pick) = &self.pick {
            total = total.saturating_add(pick.saved.capacity());
        }

        if let Highlight::Chosen { key, .. } = &self.active {
            total = total.saturating_add(key.capacity());
        }

        total = total.saturating_add(self.loaded.capacity().saturating_mul(size_of::<SessionInfo>()));
        for s in &self.loaded {
            total = total.saturating_add(session_bytes(s, seen_bytes));
        }

        if let Ok(ord) = self.order.try_borrow()
            && let order::Order::Showing { query, keys } = &*ord
        {
            total = total
                .saturating_add(query.capacity())
                .saturating_add(keys.capacity().saturating_mul(size_of::<(String, &'static str)>()));
            for (k, _) in keys {
                total = total.saturating_add(k.capacity());
            }
        }

        total = total
            .saturating_add(self.sessions.estimated_bytes(|_| 0))
            .saturating_add(self.files.estimated_bytes(String::capacity));

        if let Some((_, reply)) = &self.fixture_find
            && let Ok(items) = &reply.items
        {
            total = total.saturating_add(items.capacity().saturating_mul(size_of::<String>()));
            for item in items {
                total = total.saturating_add(item.capacity());
            }
        }

        let shown_query = match &self.shown {
            shown::Shown::Rows { query }
            | shown::Shown::Nothing { query }
            | shown::Shown::Failed { query }
            | shown::Shown::Waiting { query, .. }
            | shown::Shown::Loading { query } => query,
        };
        total = total.saturating_add(shown_query.capacity());

        match &self.restore {
            Restore::Idle => {}
            Restore::Restoring { server, session, fallback, .. } => {
                total = total
                    .saturating_add(server_key_bytes(server, seen_bytes))
                    .saturating_add(session.capacity());
                if let Some(fb) = fallback {
                    total = total
                        .saturating_add(size_of::<SessionInfo>())
                        .saturating_add(session_bytes(fb, seen_bytes));
                }
            }
            Restore::Detached { server, session, fallback } => {
                total = total
                    .saturating_add(server_key_bytes(server, seen_bytes))
                    .saturating_add(session.capacity())
                    .saturating_add(size_of::<SessionInfo>())
                    .saturating_add(session_bytes(fallback, seen_bytes));
            }
        }

        total = total.saturating_add(
            self.remotes.capacity().saturating_mul(size_of::<crate::servers::Remote>()),
        );
        for remote in &self.remotes {
            total = total.saturating_add(remote.estimated_bytes(seen_bytes, session_bytes));
        }

        if let Ok(prefetched) = self.prefetched.try_borrow()
            && let Some(id) = prefetched.as_ref()
        {
            total = total.saturating_add(id.capacity());
        }

        total
    }
}
