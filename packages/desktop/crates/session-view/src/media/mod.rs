//! Experimental media galleries for files named in assistant inline code
//! (`packages/session-ui/src/media/*`, `opencode#68464`): images and video in an aspect-aware
//! bento layout and audio as compact players, under each line or at the end of a reply, plus a
//! turn-level summary gallery above the footer and tool-result deduplication.

pub mod audio;
pub mod bento;
pub mod gallery;
pub mod knobs;
pub mod parse;
pub mod tools;
pub mod turn;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

pub use knobs::{Config, Dedupe, Placement, Strip};

/// Window-lifetime UI state for folded galleries and expanded `+N` overflow galleries.
#[derive(Default)]
pub struct UiState {
    folded: RefCell<HashSet<String>>,
    expanded: RefCell<HashSet<String>>,
    version: Cell<u64>,
}

impl UiState {
    pub fn version(&self) -> u64 {
        self.version.get()
    }

    pub fn is_folded(&self, key: &str) -> bool {
        self.folded.borrow().contains(key)
    }

    /// Toggles folded state for `key`; returns `true` if the gallery is now folded.
    pub fn toggle_fold(&self, key: &str) -> bool {
        let mut set = self.folded.borrow_mut();
        let now_folded = if set.remove(key) {
            false
        } else {
            set.insert(key.to_owned());
            true
        };
        drop(set);
        self.version.set(self.version.get().wrapping_add(1));
        now_folded
    }

    pub fn is_expanded(&self, key: &str) -> bool {
        self.expanded.borrow().contains(key)
    }

    pub fn expand(&self, key: &str) {
        if self.expanded.borrow_mut().insert(key.to_owned()) {
            self.version.set(self.version.get().wrapping_add(1));
        }
    }
}
