//! Writes made before stage B was in hand: reads see them, and the storage takes them in order
//! once it is adopted.

use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
use opencode_storage::WindowFrame;
use opencode_storage::{BootPacket, Storage};

pub(super) type QueuedPreview = (String, String, Option<(i64, Arc<[u8]>)>);
pub(super) type StorageTask = Box<dyn FnOnce(&Storage) + Send>;

/// Writes made before stage B was in hand, newest last; reads see them.
#[derive(Default)]
pub(super) struct Queued {
    pub(super) state: Vec<(String, String, Option<Arc<str>>)>,
    pub(super) docs: Vec<(String, Option<String>, u64)>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) frames: Vec<(String, WindowFrame)>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) forgotten: Vec<String>,
    pub(super) previews: Vec<QueuedPreview>,
    /// Work that needs the storage itself (the outbox's reads and Tier 0 rows), in order.
    pub(super) later: Vec<StorageTask>,
}

impl Queued {
    pub(super) fn state(&self, name: &str, key: &str) -> Option<Option<Arc<str>>> {
        self.state.iter().rev().find(|(n, k, _)| n == name && k == key).map(|(_, _, v)| v.clone())
    }

    pub(super) fn current_state(&self, boot: &BootPacket, name: &str, key: &str) -> Option<Arc<str>> {
        self.state(name, key).unwrap_or_else(|| boot.state(name, key).map(Arc::from))
    }

    pub(super) fn doc(&self, key: &str) -> Option<Option<String>> {
        self.docs.iter().rev().find(|(k, ..)| k == key).map(|(_, v, _)| v.clone())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn frame(&self, boot: &BootPacket, id: &str) -> Option<WindowFrame> {
        self.frames.iter().rev().find(|(i, _)| i == id).map(|(_, f)| *f).or_else(|| boot.frame(id))
    }

    /// Applies all boot-queued state/doc/frame/preview rows into `s` (only touches `Storage::cache`,
    /// never re-enters `storage.rs`) so they land atomically before `PHASE` publishes `Ready`/`Early`.
    pub(super) fn apply_rows(&mut self, s: &Storage) {
        for (name, key, value) in std::mem::take(&mut self.state) {
            match value { Some(v) => { s.state().set(&name, &key, v); } None => { s.state().delete(&name, &key); } }
        }
        for (key, value, rev) in std::mem::take(&mut self.docs) { s.documents().set_rev(&key, value, rev); }
        #[cfg(not(target_arch = "wasm32"))]
        for (id, frame) in std::mem::take(&mut self.frames) { s.windows().set_frame(&id, frame); }
        #[cfg(not(target_arch = "wasm32"))]
        for id in std::mem::take(&mut self.forgotten) { s.windows().forget(&id); }
        for (server, session, value) in std::mem::take(&mut self.previews) { s.previews().set(&server, &session, value); }
    }

    /// Runs deferred `with_storage` tasks once `PHASE` has been released.
    pub(super) fn apply_later(self, s: &Storage) {
        for f in self.later { f(s); }
    }
}
