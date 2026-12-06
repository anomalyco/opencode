//! Main-session focus owns its shortcuts immediately, including between queued input events.

use opencode_kernel::KernelBuilder;

use crate::App;
use super::{SIDE, SideFocusEvent};

/// Mirrors `packages/app/src/runtime/plugin/closed-tabs.ts` createSideFocus: a focus or
/// pointer event in the main session forgets the last side-panel target.
pub(crate) fn blur_side_focus(s: &mut App) -> bool {
    let mut changed = false;
    if s.kernel.slots.untracked(&SIDE).focus.is_focused() {
        s.kernel.slots.get_mut(&SIDE).focus.blur();
        changed = true;
    }
    if s.kernel.slots.untracked(&crate::files::FILES).filter.focused {
        s.kernel.slots.get_mut(&crate::files::FILES).filter.focused = false;
        changed = true;
    }
    changed
}

pub(crate) fn sync_main_focus(s: &mut App) -> bool {
    // Region opens relinquish composer focus before focus_when_shown lands. Tx::focused
    // can still name the old prompt then; trust the model, not that stale event snapshot.
    // Timeline focus is handled by its on_focus_change callback in view/session.rs.
    if s.composer.focused || s.find_focused() {
        return blur_side_focus(s);
    }
    false
}

pub(super) fn register(builder: &mut KernelBuilder<App>) {
    // A shortcut from the composer that moved the keyboard into the side region (its command
    // may run a frame later) leaves the selected tab's label muted (`FocusMode::Quiet`).
    // Known: `egg.poll` (in `INGEST_LOCAL`) and `notifications.poll` can focus the composer;
    // precaution: `speech.poll` adjusts focus before composer focus sync.
    builder
        .schedule(crate::tick::stage::INGEST_DISPATCH, "panels.sync_composer", |s, _, _| {
            let mut changed = sync_main_focus(s);
            let composing = s.composer.focused;
            let side = s.kernel.slots.get(&SIDE);
            let in_terminal = !composing
                && side.focus.is_armed()
                && side.focus.is_focused()
                && s.terminal_focus().is_some();
            let sync = SideFocusEvent::SyncComposer { composing, in_terminal };
            // Written only when it changes: a write to the side state rebuilds every region reading it.
            if s.kernel.slots.get(&SIDE).focus.would_change(sync) {
                changed |= s.kernel.slots.get_mut(&SIDE).focus.sync_composer(composing, in_terminal);
            }
            changed
        })
        .after("speech.poll");
}
