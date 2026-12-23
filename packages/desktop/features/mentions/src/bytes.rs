//! Approximate heap byte accounting for [`Mentions`] (`"app.mentions"` in `memory.breakdown`).
//!
//! Walks `Mentions::by_server` directly (including stale/removed server entries), counting
//! collection capacities alongside `search`, `directory.search`, `file_index`, `fixture_paths`,
//! `cache`, and `scratch_search`, while deduplicating shared session interner handles via
//! `seen_bytes`.

use std::collections::HashSet;
use std::sync::Arc;

use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;

use crate::{Mentions, Reference, ServerMentions, Skill, search};

#[inline]
pub(crate) fn server_key_bytes(key: &ServerKey, seen_bytes: &mut HashSet<usize>) -> usize {
    if !key.0.is_empty() && seen_bytes.insert(Arc::as_ptr(&key.0).cast::<()>().addr()) {
        key.0.len()
    } else {
        0
    }
}

impl Mentions {
    /// Approximate heap bytes retained by all server-scoped mention catalogs, active searches,
    /// fixture path index, projection cache, and fallback search editor, deduplicating shared
    /// `ServerKey` and session interner handles via `seen_bytes`.
    pub fn estimated_bytes(
        &self,
        seen_bytes: &mut HashSet<usize>,
        session_bytes: fn(&SessionInfo, &mut HashSet<usize>) -> usize,
    ) -> usize {
        let (undo, redo) = self.scratch_search.history_len();
        let mut total = self
            .by_server
            .capacity()
            .saturating_mul(size_of::<ServerKey>() + size_of::<ServerMentions>() + 1)
            .saturating_add(self.catalog_server.as_ref().map_or(0, |k| server_key_bytes(k, seen_bytes)))
            .saturating_add(self.search_server.as_ref().map_or(0, |k| server_key_bytes(k, seen_bytes)))
            .saturating_add(self.search_directory.as_ref().map_or(0, String::capacity))
            .saturating_add(mention_search_bytes(&self.search))
            .saturating_add(self.directory.server().map_or(0, |k| server_key_bytes(k, seen_bytes)))
            .saturating_add(self.directory.directory_capacity())
            .saturating_add(mention_search_bytes(&self.directory.search))
            .saturating_add(self.file_index.capacity().saturating_mul(size_of::<String>()))
            .saturating_add(self.fixture_paths.try_borrow().map_or(0, |p| p.estimated_bytes()))
            .saturating_add(self.cache.try_borrow().map_or(0, |c| c.estimated_bytes(seen_bytes)))
            .saturating_add(self.scratch_search.text.capacity())
            .saturating_add(undo.saturating_add(redo).saturating_mul(64));

        for path in &self.file_index {
            total = total.saturating_add(path.capacity());
        }

        for (server, entry) in &self.by_server {
            total = total
                .saturating_add(server_key_bytes(server, seen_bytes))
                .saturating_add(
                    entry.agents.capacity().saturating_mul(size_of::<(String, String)>()),
                )
                .saturating_add(entry.agents_directory.as_ref().map_or(0, String::capacity))
                .saturating_add(entry.skills.capacity().saturating_mul(size_of::<Skill>()))
                .saturating_add(entry.skills_directory.as_ref().map_or(0, String::capacity))
                .saturating_add(entry.references.capacity().saturating_mul(size_of::<Reference>()))
                .saturating_add(entry.references_directory.as_ref().map_or(0, String::capacity))
                .saturating_add(entry.found.capacity().saturating_mul(size_of::<SessionInfo>()))
                .saturating_add(catalog_bytes(&entry.catalog));
            for (name, desc) in &entry.agents {
                total = total.saturating_add(name.capacity()).saturating_add(desc.capacity());
            }
            for skill in &entry.skills {
                total = total
                    .saturating_add(skill.id.capacity())
                    .saturating_add(skill.name.capacity())
                    .saturating_add(skill.description.capacity());
            }
            for r in &entry.references {
                total = total
                    .saturating_add(r.name.capacity())
                    .saturating_add(r.path.capacity())
                    .saturating_add(r.description.capacity());
            }
            for s in &entry.found {
                total = total.saturating_add(session_bytes(s, seen_bytes));
            }
        }

        total
    }
}

fn catalog_bytes(catalog: &search::Catalog) -> usize {
    match catalog {
        search::Catalog::Unread => 0,
        search::Catalog::Reading { directory, .. }
        | search::Catalog::Read { directory }
        | search::Catalog::Failed { directory } => directory.capacity(),
    }
}

fn mention_search_bytes(search: &search::Search) -> usize {
    let search::Search::Active { query, root, files, sessions } = search else {
        return 0;
    };
    let mut total = query.capacity().saturating_add(root.estimated_bytes());
    let found = match files {
        search::Files::Idle => None,
        search::Files::Debouncing { last, .. } | search::Files::Loading { last, .. } => {
            last.as_ref()
        }
        search::Files::Settled(found) => Some(found),
    };
    if let Some(found) = found {
        total = total
            .saturating_add(found.query.capacity())
            .saturating_add(found.root.estimated_bytes())
            .saturating_add(found.paths.capacity().saturating_mul(size_of::<String>()));
        for path in &found.paths {
            total = total.saturating_add(path.capacity());
        }
    }
    match sessions {
        search::Sessions::Disabled => {}
        search::Sessions::Loading { word, .. } | search::Sessions::Settled { word } => {
            total = total.saturating_add(word.capacity());
        }
    }
    total
}
