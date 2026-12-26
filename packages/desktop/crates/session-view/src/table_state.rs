//! Per-session, per-table collapse and hidden-column state for Markdown tables in the timeline.

use std::collections::VecDeque;
use std::mem::size_of;
use std::rc::Rc;

use rustc_hash::FxHashMap;

/// Hard upper bound on tracked table overrides so long-lived desktop windows stay bounded.
const MAX_ENTRIES: usize = 256;
const SHRINK_MIN_CAP: usize = 64;
const SEP: char = '\0';

/// Identifies one Markdown table inside a rendered timeline row scope.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TableTarget {
    pub scope: String,
    pub block_key: String,
    pub sub_index: usize,
}

impl TableTarget {
    pub fn new(scope: impl Into<String>, block_key: impl Into<String>, sub_index: usize) -> Self {
        Self { scope: scope.into(), block_key: block_key.into(), sub_index }
    }

    fn storage_key(&self) -> String {
        storage_key_parts(&self.scope, &self.block_key, self.sub_index)
    }
}

fn storage_key_parts(scope: &str, block_key: &str, sub_index: usize) -> String {
    format!("{scope}{SEP}{block_key}{SEP}{sub_index}")
}

fn split_storage_key(key: &str) -> Option<(&str, &str, usize)> {
    let mut parts = key.split(SEP);
    let scope = parts.next()?;
    let block_key = parts.next()?;
    let sub = parts.next()?.parse::<usize>().ok()?;
    parts.next().is_none().then_some((scope, block_key, sub))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TableEntry {
    collapsed: bool,
    hidden: Vec<usize>,
}

impl TableEntry {
    fn is_default(&self) -> bool {
        !self.collapsed && self.hidden.is_empty()
    }
}

/// Compact per-row snapshot handed into `Markdown::table_collapsed` / `table_column_hidden`.
#[derive(Clone, Debug, Default)]
pub(crate) struct ScopedTables {
    pub(crate) stamp: u64,
    entries: Vec<(Box<str>, usize, TableEntry)>,
}

impl ScopedTables {
    pub(crate) fn is_collapsed(&self, block_key: &str, sub_index: usize) -> bool {
        self.entries
            .iter()
            .find(|(k, s, _)| k.as_ref() == block_key && *s == sub_index)
            .is_some_and(|(_, _, e)| e.collapsed)
    }

    pub(crate) fn is_column_hidden(&self, block_key: &str, sub_index: usize, col: usize) -> bool {
        self.entries
            .iter()
            .find(|(k, s, _)| k.as_ref() == block_key && *s == sub_index)
            .is_some_and(|(_, _, e)| e.hidden.binary_search(&col).is_ok())
    }
}

/// Bounded map of collapsed tables and hidden columns with O(1) session and row-scope stamps.
#[derive(Default)]
pub struct Tables {
    entries: FxHashMap<String, TableEntry>,
    order: VecDeque<String>,
    key_sessions: FxHashMap<String, String>,
    session_vers: FxHashMap<String, u64>,
    by_scope: FxHashMap<String, u64>,
    fallback: u64,
}

impl Tables {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub fn session_stamp(&self, session: &str) -> u64 {
        self.session_vers.get(session).copied().unwrap_or(0) ^ self.fallback
    }

    #[inline]
    pub fn row_stamp(&self, scope: &str) -> u64 {
        if self.by_scope.is_empty() {
            return 0;
        }
        self.by_scope.get(scope).copied().unwrap_or(0)
    }

    pub(crate) fn scoped(&self, scope: &str) -> Option<Rc<ScopedTables>> {
        let stamp = self.row_stamp(scope);
        if stamp == 0 || self.entries.is_empty() {
            return None;
        }
        let mut entries = Vec::new();
        for (k, v) in &self.entries {
            if let Some((s, blk, sub)) = split_storage_key(k)
                && s == scope
            {
                entries.push((Box::<str>::from(blk), sub, v.clone()));
            }
        }
        (!entries.is_empty()).then(|| Rc::new(ScopedTables { stamp, entries }))
    }

    pub fn is_column_hidden(&self, target: &TableTarget, col: usize) -> bool {
        self.entries
            .get(&target.storage_key())
            .is_some_and(|e| e.hidden.binary_search(&col).is_ok())
    }

    pub fn hidden_count(&self, target: &TableTarget) -> usize {
        self.entries.get(&target.storage_key()).map_or(0, |e| e.hidden.len())
    }

    pub fn toggle_collapsed(&mut self, session: Option<&str>, target: &TableTarget) -> bool {
        self.mutate(session, target, |entry| {
            entry.collapsed = !entry.collapsed;
            true
        })
    }

    pub fn set_column_hidden(
        &mut self,
        session: Option<&str>,
        target: &TableTarget,
        col: usize,
        total_cols: usize,
        hide: bool,
    ) -> bool {
        if total_cols == 0 || col >= total_cols {
            return false;
        }
        self.mutate(session, target, |entry| match entry.hidden.binary_search(&col) {
            Ok(pos) if !hide => {
                entry.hidden.remove(pos);
                true
            }
            Err(pos) if hide && entry.hidden.len() + 1 < total_cols => {
                entry.hidden.insert(pos, col);
                true
            }
            _ => false,
        })
    }

    pub fn toggle_column(
        &mut self,
        session: Option<&str>,
        target: &TableTarget,
        col: usize,
        total_cols: usize,
    ) -> bool {
        let hide = !self.is_column_hidden(target, col);
        self.set_column_hidden(session, target, col, total_cols, hide)
    }

    fn mutate(
        &mut self,
        session: Option<&str>,
        target: &TableTarget,
        f: impl FnOnce(&mut TableEntry) -> bool,
    ) -> bool {
        let key = target.storage_key();
        let mut entry = self.entries.get(&key).cloned().unwrap_or_default();
        if !f(&mut entry) {
            return false;
        }
        let sid_opt = session.filter(|s| !s.is_empty());
        if entry.is_default() {
            self.entries.remove(&key);
            self.key_sessions.remove(&key);
            self.order.retain(|k| k != &key);
            self.maybe_shrink();
        } else {
            let is_new = !self.entries.contains_key(&key);
            self.entries.insert(key.clone(), entry);
            match sid_opt {
                Some(sid) => {
                    self.key_sessions.insert(key.clone(), sid.to_owned());
                }
                None => {
                    self.key_sessions.remove(&key);
                }
            }
            if is_new {
                self.order.push_back(key);
                self.evict_overflow();
            }
        }
        self.bump_scope(&target.scope);
        self.bump_session(sid_opt);
        true
    }

    fn bump_scope(&mut self, scope: &str) {
        if let Some(v) = self.by_scope.get_mut(scope) {
            *v = v.wrapping_add(1).max(1);
        } else {
            self.by_scope.insert(scope.to_owned(), 1);
        }
        if self.by_scope.len() > MAX_ENTRIES * 2 {
            self.by_scope.retain(|s, _| {
                self.entries.keys().any(|k| split_storage_key(k).is_some_and(|(ks, _, _)| ks == s))
            });
            self.maybe_shrink();
        }
    }

    fn bump_session(&mut self, sid: Option<&str>) {
        match sid {
            Some(sid) => {
                if let Some(v) = self.session_vers.get_mut(sid) {
                    *v = v.wrapping_add(1);
                } else {
                    self.session_vers.insert(sid.to_owned(), 1);
                }
            }
            None => self.fallback = self.fallback.wrapping_add(1),
        }
    }

    fn evict_overflow(&mut self) {
        while self.entries.len() > MAX_ENTRIES {
            let Some(oldest) = self.order.pop_front() else { break };
            if self.entries.remove(&oldest).is_some() {
                let sid = self.key_sessions.remove(&oldest);
                if let Some((scope, _, _)) = split_storage_key(&oldest) {
                    self.bump_scope(scope);
                }
                self.bump_session(sid.as_deref());
            }
        }
    }

    pub fn has_prunable_sessions(&self, keep: impl Fn(&str) -> bool) -> bool {
        self.key_sessions.values().any(|sid| !keep(sid)) || self.session_vers.keys().any(|sid| !keep(sid))
    }

    pub fn forget_session(&mut self, session: &str) -> bool {
        self.retain_sessions(|sid| sid != session)
    }

    pub fn retain_sessions(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        let mut removed = Vec::new();
        self.key_sessions.retain(|k, sid| {
            let stay = keep(sid);
            if !stay {
                removed.push(k.clone());
            }
            stay
        });
        for k in &removed {
            self.entries.remove(k);
            if let Some((scope, _, _)) = split_storage_key(k) {
                self.by_scope.remove(scope);
            }
        }
        if !removed.is_empty() {
            self.order.retain(|k| self.entries.contains_key(k));
        }
        let ver_before = self.session_vers.len();
        self.session_vers.retain(|sid, _| keep(sid));
        let changed = !removed.is_empty() || self.session_vers.len() != ver_before;
        if changed {
            self.maybe_shrink();
        }
        changed
    }

    fn maybe_shrink(&mut self) {
        if self.entries.capacity() > SHRINK_MIN_CAP && self.entries.len() * 4 <= self.entries.capacity() {
            self.entries.shrink_to(self.entries.len().max(SHRINK_MIN_CAP));
            self.key_sessions.shrink_to(self.key_sessions.len().max(SHRINK_MIN_CAP));
            self.order.shrink_to(self.order.len().max(SHRINK_MIN_CAP));
            self.by_scope.shrink_to(self.by_scope.len().max(SHRINK_MIN_CAP));
            self.session_vers.shrink_to(self.session_vers.len().max(16));
        }
    }

    pub fn estimated_bytes(&self) -> usize {
        let entry_bytes: usize = self
            .entries
            .iter()
            .map(|(k, v)| k.capacity() + v.hidden.capacity() * size_of::<usize>())
            .sum();
        let meta_bytes: usize = self
            .key_sessions
            .iter()
            .map(|(k, v)| k.capacity() + v.capacity())
            .chain(self.order.iter().map(String::capacity))
            .chain(self.by_scope.keys().map(String::capacity))
            .chain(self.session_vers.keys().map(String::capacity))
            .sum();
        entry_bytes
            + meta_bytes
            + self.entries.capacity() * size_of::<(String, TableEntry)>()
            + self.key_sessions.capacity() * size_of::<(String, String)>()
            + self.order.capacity() * size_of::<String>()
            + self.by_scope.capacity() * size_of::<(String, u64)>()
            + self.session_vers.capacity() * size_of::<(String, u64)>()
    }
}