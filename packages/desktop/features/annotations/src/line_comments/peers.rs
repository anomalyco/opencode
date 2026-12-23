//! Non-generic peer-matching implementations for [`super::LineComments`], outlined behind
//! trait-object predicates so callers with distinct `same_peer`, `keep`, or `normalize` closures
//! share one compiled body per method.

use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::servers::ServerKey;

use super::{LineComments, Mode, SessionComments, Spot, Surface, host, selection, shrink_map};

pub(super) type SamePeer<'a> = dyn Fn(&ServerKey, &ServerKey) -> bool + 'a;
pub(super) type KeepSession<'a> = dyn Fn(&ServerKey, &str) -> bool + 'a;
pub(super) type NormalizePeer<'a> = dyn Fn(&ServerKey) -> ServerKey + 'a;

pub(super) fn exact_peer(a: &ServerKey, b: &ServerKey) -> bool { a == b }

impl LineComments {
    #[inline(never)]
    pub(super) fn session_matching_dyn(&self, server: &ServerKey, sid: &str, same_peer: &SamePeer<'_>) -> Option<&SessionComments> {
        self.by_server.get(server).and_then(|m| m.get(sid)).or_else(|| {
            self.by_server.iter().filter(|(k, _)| *k != server && same_peer(k, server)).find_map(|(_, m)| m.get(sid))
        })
    }

    #[inline(never)]
    pub(super) fn session_mut_matching_dyn(&mut self, server: &ServerKey, sid: &str, same_peer: &SamePeer<'_>) -> Option<&mut SessionComments> {
        let key = self.find_session_bucket_dyn(server, sid, same_peer)?;
        self.by_server.get_mut(&key)?.get_mut(sid)
    }

    #[inline(never)]
    pub(super) fn find_session_bucket_dyn(&self, server: &ServerKey, sid: &str, same_peer: &SamePeer<'_>) -> Option<ServerKey> {
        if self.by_server.get(server).is_some_and(|m| m.contains_key(sid)) {
            return Some(server.clone());
        }
        self.by_server.iter().find(|(k, m)| *k != server && same_peer(k, server) && m.contains_key(sid)).map(|(k, _)| k.clone())
    }

    #[inline(never)]
    pub(super) fn find_server_key_dyn(&self, server: &ServerKey, same_peer: &SamePeer<'_>) -> Option<ServerKey> {
        if let Some((k, _)) = self.by_server.get_key_value(server) { return Some(k.clone()); }
        self.by_server.keys().find(|k| same_peer(k, server)).cloned()
    }

    #[inline(never)]
    pub(super) fn any_draft_focused_matching_dyn(&self, server: &ServerKey, sid: &str, same_peer: &SamePeer<'_>) -> bool {
        self.session_matching_dyn(server, sid, same_peer).is_some_and(|s| {
            s.modes.values().flat_map(|m| m.values()).any(|mode| mode.draft().is_some_and(|d| d.text.focused))
        })
    }

    #[inline(never)]
    pub(super) fn version_matching_dyn(&self, server: &ServerKey, sid: &str, same_peer: &SamePeer<'_>) -> u64 {
        let mut h = DefaultHasher::new();
        if let Some(s) = self.session_matching_dyn(server, sid, same_peer) {
            #[cfg(target_arch = "wasm32")]
            if !s.list.is_empty() || !s.modes.is_empty() { self.ui_ready.hash(&mut h); }
            for c in &s.list { (&c.id, &c.file, c.selection, &c.comment).hash(&mut h); }
            let mut modes: Vec<_> = s.modes.iter().flat_map(|(surface, m)| m.iter().map(move |(p, mode)| (*surface as u8, p, mode))).collect();
            // `(surface, path)` pairs are unique (outer key, inner key), so the unstable sort is deterministic.
            modes.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            for (surface, path, mode) in modes { (surface, path).hash(&mut h); host::hash_mode(mode, &mut h); }
        }
        h.finish()
    }

    #[inline(never)]
    pub(super) fn plus_quiet_for_matching_dyn(&self, server: &ServerKey, sid: &str, surface: Surface, same_peer: &SamePeer<'_>) -> bool {
        self.plus_quiet.as_ref().is_some_and(|q| q.session == sid && q.surface == surface && same_peer(&q.server, server))
    }

    #[inline(never)]
    pub(super) fn plus_quiet_on_matching_dyn(&self, server: &ServerKey, sid: &str, surface: Surface, path: &str, same_peer: &SamePeer<'_>) -> bool {
        self.plus_quiet.as_ref().is_some_and(|q| q.session == sid && q.surface == surface && q.path == path && same_peer(&q.server, server))
    }

    #[inline(never)]
    pub(super) fn surface_version_matching_dyn(&self, server: &ServerKey, sid: &str, surface: Surface, same_peer: &SamePeer<'_>) -> u64 {
        let mut h = DefaultHasher::new();
        self.plus_quiet_for_matching_dyn(server, sid, surface, same_peer).hash(&mut h);
        if let Some(s) = self.session_matching_dyn(server, sid, same_peer) {
            #[cfg(target_arch = "wasm32")]
            if !s.list.is_empty() || s.modes.get(&surface).is_some_and(|m| !m.is_empty()) {
                self.ui_ready.hash(&mut h);
            }
            s.list.len().hash(&mut h);
            for c in &s.list { (&c.id, &c.file, c.selection, &c.comment).hash(&mut h); }
            if let Some(m) = s.modes.get(&surface) {
                m.len().hash(&mut h);
                match m.len() {
                    0 => {}
                    1 => if let Some((path, mode)) = m.iter().next() { path.hash(&mut h); host::hash_mode(mode, &mut h); },
                    _ => {
                        let mut modes: Vec<_> = m.iter().collect();
                        modes.sort_unstable_by(|a, b| a.0.cmp(b.0));
                        for (path, mode) in modes { path.hash(&mut h); host::hash_mode(mode, &mut h); }
                    }
                }
            }
        }
        h.finish()
    }

    #[inline(never)]
    pub(super) fn file_version_matching_dyn(&self, server: &ServerKey, sid: &str, surface: Surface, path: &str, same_peer: &SamePeer<'_>) -> u64 {
        static IDLE: Mode = Mode::Idle;
        let quiet = self.plus_quiet_on_matching_dyn(server, sid, surface, path, same_peer);
        let session = self.session_matching_dyn(server, sid, same_peer);
        let mode = session.map_or(&IDLE, |s| s.mode(surface, path));
        if !quiet && matches!(mode, Mode::Idle) && session.is_none_or(|s| s.on_file(path).next().is_none()) {
            return 0;
        }
        let mut h = DefaultHasher::new();
        quiet.hash(&mut h);
        #[cfg(target_arch = "wasm32")]
        self.ui_ready.hash(&mut h);
        if let Some(s) = session { for c in s.on_file(path) { (&c.id, c.selection, &c.comment).hash(&mut h); } }
        host::hash_mode(mode, &mut h);
        h.finish()
    }

    #[inline(never)]
    pub(super) fn mode_matching_dyn(&self, spot: &Spot, same_peer: &SamePeer<'_>) -> &Mode {
        static IDLE: Mode = Mode::Idle;
        self.session_matching_dyn(&spot.server, &spot.session, same_peer).map_or(&IDLE, |s| s.mode(spot.surface, &spot.path))
    }

    #[inline(never)]
    pub(super) fn has_prunable_session_dyn(&self, server: &ServerKey, sid: &str, same_peer: &SamePeer<'_>) -> bool {
        self.by_server.iter().any(|(srv, sessions)| {
            same_peer(srv, server)
                && (sessions.is_empty() || sessions.get(sid).is_some_and(|sc| sc.list.is_empty() || sc.has_transient()))
        }) || self.plus_quiet.as_ref().is_some_and(|q| q.session == sid && same_peer(&q.server, server))
            || self.mention_for.as_ref().is_some_and(|m| m.session == sid && same_peer(&m.server, server))
    }

    #[inline(never)]
    pub(super) fn has_prunable_sessions_dyn(&self, keep: &KeepSession<'_>) -> bool {
        self.by_server.iter().any(|(srv, sessions)| {
            sessions.is_empty() || sessions.iter().any(|(id, sc)| !keep(srv, id) && (sc.list.is_empty() || sc.has_transient()))
        }) || self.plus_quiet.as_ref().is_some_and(|q| !keep(&q.server, &q.session))
            || self.mention_for.as_ref().is_some_and(|m| !keep(&m.server, &m.session))
    }

    #[inline(never)]
    pub(super) fn forget_session_dyn(&mut self, server: &ServerKey, sid: &str, same_peer: &SamePeer<'_>) -> bool {
        let mut changed = false;
        let focus_seq = &mut self.focus_seq;
        self.by_server.retain(|srv, sessions| {
            if !same_peer(srv, server) { return true; }
            let mut inner = false;
            if let Some(sc) = sessions.get_mut(sid) {
                if sc.list.is_empty() {
                    sessions.remove(sid);
                    inner = true;
                } else if sc.clear_transient(focus_seq) {
                    inner = true;
                }
            }
            if inner { changed = true; shrink_map(sessions, 8); }
            if sessions.is_empty() { changed = true; false } else { true }
        });
        if self.plus_quiet.as_ref().is_some_and(|q| q.session == sid && same_peer(&q.server, server)) {
            self.plus_quiet = None;
            changed = true;
        }
        if self.mention_for.as_ref().is_some_and(|m| m.session == sid && same_peer(&m.server, server)) {
            self.mention_for = None;
            self.mention_fetch.cancel();
            changed = true;
        }
        if changed { self.bump_modes(); shrink_map(&mut self.by_server, 4); }
        changed
    }

    #[inline(never)]
    pub(super) fn retain_sessions_dyn(&mut self, keep: &KeepSession<'_>) -> bool {
        let mut changed = false;
        let prev_servers = self.by_server.len();
        let focus_seq = &mut self.focus_seq;
        self.by_server.retain(|srv, sessions| {
            let prev = sessions.len();
            let mut inner = false;
            sessions.retain(|id, sc| {
                if keep(srv, id) { return true; }
                if sc.list.is_empty() { return false; }
                if sc.clear_transient(focus_seq) {
                    inner = true;
                }
                true
            });
            if sessions.len() != prev || inner { changed = true; shrink_map(sessions, 8); }
            !sessions.is_empty()
        });
        changed |= self.by_server.len() != prev_servers;
        if self.plus_quiet.as_ref().is_some_and(|q| !keep(&q.server, &q.session)) {
            self.plus_quiet = None;
            changed = true;
        }
        if self.mention_for.as_ref().is_some_and(|m| !keep(&m.server, &m.session)) {
            self.mention_for = None;
            self.mention_fetch.cancel();
            changed = true;
        }
        if changed { self.bump_modes(); shrink_map(&mut self.by_server, 4); }
        changed
    }

    #[inline(never)]
    pub(super) fn has_server_mention_dyn(&self, server: &ServerKey, same_peer: &SamePeer<'_>) -> bool {
        self.mention_for.as_ref().is_some_and(|m| same_peer(&m.server, server))
    }

    #[inline(never)]
    pub(super) fn cancel_server_mention_dyn(&mut self, server: &ServerKey, same_peer: &SamePeer<'_>) {
        if self.mention_for.as_ref().is_some_and(|m| same_peer(&m.server, server)) {
            self.mention_for = None;
            self.mention_fetch.cancel();
        }
    }

    #[inline(never)]
    pub(super) fn active_card_for_dyn(&self, server: &ServerKey, same_peer: &SamePeer<'_>) -> Option<u64> {
        self.active_card.as_ref().and_then(|(srv, key)| same_peer(srv, server).then_some(*key))
    }

    #[inline(never)]
    pub(super) fn has_server_selection_dyn(&self, server: &ServerKey, same_peer: &SamePeer<'_>) -> bool {
        matches!(&self.selection, selection::State::Settling { offer, .. } | selection::State::Shown(offer) if same_peer(&offer.spot.server, server))
    }

    #[inline(never)]
    pub(super) fn has_server_state_dyn(&self, server: &ServerKey, same_peer: &SamePeer<'_>, record_forgotten: bool) -> bool {
        self.by_server.keys().any(|k| same_peer(k, server))
            || self.has_server_mention_dyn(server, same_peer)
            || self.active_card_for_dyn(server, same_peer).is_some()
            || self.plus_quiet.as_ref().is_some_and(|q| same_peer(&q.server, server))
            || self.has_server_selection_dyn(server, same_peer)
            || self.saved.has_legacy_for_server(server, same_peer)
            || (record_forgotten && self.saved.needs_forget_filter(server, same_peer))
    }

    #[inline(never)]
    pub(super) fn forget_server_dyn(
        &mut self,
        server: &ServerKey,
        same_peer: &SamePeer<'_>,
        normalize: &NormalizePeer<'_>,
        record_forgotten: bool,
    ) {
        let mut removed_dirty = Vec::new();
        let mut changed = false;
        let saved = &self.saved;
        self.by_server.retain(|k, sessions| {
            if !same_peer(k, server) { return true; }
            changed = true;
            for (sid, sc) in sessions.drain() {
                if !sc.list.is_empty() || saved.is_dirty(k, &sid, same_peer) {
                    removed_dirty.push((k.clone(), sid));
                }
            }
            false
        });
        for (k, sid) in removed_dirty {
            let norm = normalize(&k);
            self.saved.touch(&k, &sid);
            if norm != k { self.saved.touch(&norm, &sid); }
        }
        self.saved.touch_legacy_for_server(server, same_peer);
        if record_forgotten { self.saved.record_forgotten(server, same_peer); }
        self.cancel_server_mention_dyn(server, same_peer);
        if self.active_card_for_dyn(server, same_peer).is_some() { self.active_card = None; }
        if self.plus_quiet.as_ref().is_some_and(|q| same_peer(&q.server, server)) { self.plus_quiet = None; }
        if changed { self.bump_modes(); shrink_map(&mut self.by_server, 4); }
    }
}
