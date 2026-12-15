//! Bounded 20-step generic undo/redo stack shared by sidebar sections and manual tab groups,
//! routed through window-level ⌘Z / ⇧⌘Z (`crate::undo::key`).

/// Maximum snapshots kept on each of the undo and redo stacks.
pub(crate) const MAX_UNDO: usize = 20;

/// Document and full tab key/UID order captured immediately before a mutation.
#[derive(Clone, Debug)]
pub(crate) struct UndoSnapshot<D> {
    pub doc: D,
    pub order: Vec<String>,
    pub at: f64,
    pub created: bool,
    /// Optional undo toast id offered alongside this mutation (e.g. `sections::remove_section`),
    /// dismissed if ⌘Z runs before the toast expires.
    pub toast: Option<u64>,
}

#[derive(Debug)]
pub(crate) struct UndoHistory<D> {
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

    /// Drops the newest undo snapshot if `pred` marks it unchanged (e.g. a cancelled rename).
    pub fn pop_undo_if(&mut self, pred: impl FnOnce(&UndoSnapshot<D>) -> bool) {
        if self.undo.last().is_some_and(pred) {
            self.undo.pop();
        }
    }

    /// Drops the matching toast-backed entry when the toast's own Undo button already ran.
    pub fn forget_toast(&mut self, toast: u64) {
        if let Some(at) = self.undo.iter().rposition(|s| s.toast == Some(toast)) {
            self.undo.remove(at);
        }
    }

    pub fn for_each_mut(&mut self, mut f: impl FnMut(&mut UndoSnapshot<D>)) {
        for snap in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            f(snap);
        }
    }
}