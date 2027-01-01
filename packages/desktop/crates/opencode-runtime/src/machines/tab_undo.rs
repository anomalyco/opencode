//! Bounded 20-step generic undo/redo stack for side tab sections,
//! routed through the host's window-level ⌘Z / ⇧⌘Z handler.

/// Maximum snapshots kept on each of the undo and redo stacks.
pub const MAX_UNDO: usize = 20;

/// Document and full tab key/UID order captured immediately before a mutation.
#[derive(Clone, Debug)]
pub struct UndoSnapshot<D> {
    pub doc: D,
    pub order: Vec<String>,
    pub at: f64,
    pub created: bool,
    /// Optional undo toast id offered alongside this mutation (e.g. `sections::remove_section`),
    /// dismissed if ⌘Z runs before the toast expires.
    pub toast: Option<u64>,
}

#[derive(Debug)]
pub struct UndoHistory<D> {
    undo: Vec<UndoSnapshot<D>>,
    redo: Vec<UndoSnapshot<D>>,
}

impl<D> Default for UndoHistory<D> {
    fn default() -> Self {
        Self { undo: Vec::new(), redo: Vec::new() }
    }
}

impl<D> UndoHistory<D> {
    pub fn push(&mut self, snap: UndoSnapshot<D>) {
        self.redo.clear();
        self.undo.push(snap);
        let over = self.undo.len().saturating_sub(MAX_UNDO);
        self.undo.drain(..over);
    }

    pub fn clear_redo(&mut self) {
        self.redo.clear();
    }

    pub fn stack(&self, redo: bool) -> &[UndoSnapshot<D>] {
        if redo { &self.redo } else { &self.undo }
    }

    pub fn pop(&mut self, redo: bool) -> Option<UndoSnapshot<D>> {
        if redo { self.redo.pop() } else { self.undo.pop() }
    }

    /// Pushes `current` onto the opposite stack after a popped undo/redo snapshot is applied.
    pub fn record_opposite(&mut self, redo: bool, current: UndoSnapshot<D>) {
        let to = if redo { &mut self.undo } else { &mut self.redo };
        to.push(current);
        let over = to.len().saturating_sub(MAX_UNDO);
        to.drain(..over);
    }

    /// Drops the matching toast-backed entry when the toast's own Undo button already ran.
    pub fn forget_toast(&mut self, toast: u64) {
        if let Some(at) = self.undo.iter().rposition(|s| s.toast == Some(toast)) {
            self.undo.remove(at);
        }
    }

    /// Rekeys `from` to `to` across every saved snapshot's document and tab order.
    pub fn rekey(&mut self, from: &str, to: &str, mut rekey_doc: impl FnMut(&mut D)) {
        if from == to {
            return;
        }
        for snap in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            rekey_doc(&mut snap.doc);
            if snap.order.iter().any(|u| u == to) {
                snap.order.retain(|u| u != from);
            } else if let Some(u) = snap.order.iter_mut().find(|u| u.as_str() == from) {
                u.clear();
                u.push_str(to);
            }
        }
    }
}
