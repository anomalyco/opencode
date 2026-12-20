//! Keep the file behind a removed mention with its draft's editor, never in serialized text history.

use std::sync::Weak;

use opencode_kernel::Slot;
use opencode_kit::client::PathAttachment;
use opencode_kit::model::Attachment;
use opencode_kit::prompt::{inline_attachment_key, path_attachment_key};
use rune::{InputCause, Mark};

use crate::App;

pub(crate) static REMOVALS: Slot<Vec<Removal>> = Slot::new();

pub(crate) enum File {
    Inline(Attachment),
    Path(PathAttachment),
}

pub(crate) struct Removal {
    draft: Weak<rune::edit::History>,
    index: usize,
    pub(crate) key: String,
    pub(crate) file: File,
    redo_depth: Option<usize>,
}

impl Removal {
    fn bytes(&self) -> usize {
        match &self.file {
            File::Inline(f) => f.bytes.len(),
            File::Path(_) => 0,
        }
    }

    fn restore(&mut self, queue: &mut super::AttachQueue, id: &mut String, depth: usize) {
        match &self.file {
            File::Inline(f) => {
                // Re-pasting the same image can give the same bytes a new inline key.
                if let Some(existing) = queue.files.iter().find(|a| a.bytes == f.bytes && a.media == f.media) {
                    *id = format!("attachment:{}", inline_attachment_key(existing));
                    return;
                }
                queue.files.insert(self.index.min(queue.files.len()), f.clone());
            }
            File::Path(p) => queue.paths.insert(self.index.min(queue.paths.len()), p.clone()),
        }
        self.redo_depth = Some(depth);
    }
}

pub(crate) fn remove(s: &mut App, index: usize, file: File) {
    let key = match &file {
        File::Inline(f) => inline_attachment_key(f),
        File::Path(p) => path_attachment_key(&p.path),
    };
    let edit = &mut *s.composer;
    let history = s.kernel.slots.get_mut(&REMOVALS);
    history.retain(|r| !edit.matches_history(&r.draft) || r.key != key);
    if crate::mentions::remove_attachment_pills(edit, &key) {
        history.push(Removal { draft: edit.weak_history(), index, key, file, redo_depth: None });
        // The queue and history share inline bytes. Bound what history alone can keep alive.
        let mut bytes = history.iter().map(Removal::bytes).sum::<usize>();
        while history.len() > 32 || bytes > 2 * super::MAX_BYTES {
            bytes -= history.remove(0).bytes();
        }
    }
    s.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
    s.suggest_edited();
}

pub(crate) fn trim(s: &mut App) {
    let edit = rune::Tracked::untracked(&s.composer);
    let expired = |r: &Removal| r.draft.strong_count() == 0 || (edit.matches_history(&r.draft) && !edit.has_history());
    if s.kernel.slots.untracked(&REMOVALS).iter().any(expired) {
        s.kernel.slots.get_mut(&REMOVALS).retain(|r| !expired(r));
    }
}

pub(crate) fn sync(s: &mut App, cause: InputCause) {
    let edit = &mut *s.composer;
    let queue = &mut s.composer_ext.attach;
    let history = s.kernel.slots.get_mut(&REMOVALS);
    let depth = edit.history_len().1;
    if cause == InputCause::Undo {
        // Typing after undo discards redo. A new branch starts again at depth one.
        history.retain(|r| !edit.matches_history(&r.draft) || r.redo_depth.is_none_or(|d| d < depth));
    } else if let Some(r) = history.iter_mut().find(|r| {
        edit.matches_history(&r.draft) && r.redo_depth == Some(depth + 1)
    }) {
        // Only redo of × detaches a file. Deleting a mention by hand leaves it attached.
        match &r.file {
            File::Inline(_) => queue.files.retain(|f| inline_attachment_key(f) != r.key),
            File::Path(p) => queue.paths.retain(|f| f.path != p.path),
        }
        r.redo_depth = None;
    }

    // Rune restores the marks. Resolve each missing file, or keep just its label if the
    // draft's text history outlived the file (eviction or restart).
    if edit.pills().any(|(_, id)| id.starts_with("attachment:")) {
        let mut marks = edit.marks().to_vec();
        marks.retain_mut(|m| {
            let Mark::Pill(id) = &mut m.mark else { return true };
            let Some(key) = id.strip_prefix("attachment:") else { return true };
            if queue.files.iter().any(|f| inline_attachment_key(f) == key)
                || queue.paths.iter().any(|p| path_attachment_key(&p.path) == key)
            {
                return true;
            }
            if cause != InputCause::Undo { return false; }
            let Some(r) = history.iter_mut().find(|r| edit.matches_history(&r.draft) && r.key == key) else {
                return false;
            };
            r.restore(queue, id, depth);
            true
        });
        edit.set_marks(marks);
    }
    s.kernel.slots.get_mut(&crate::mentions::MENTIONS).invalidate_cache();
}
