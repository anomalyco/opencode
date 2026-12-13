//! Keyboard scoping for the open `.runecap` viewer drawer.

use rune::rewind::capture::viewer::{CaptureViewer, ViewerEvent};
use rune::{Key, KeyEvent, Tx};

use super::machine::CaptureDrawerState;
use super::{CAPTURE_VIEWER, OVERLAY_ID, close, sync_playback_wake};
use crate::App;

/// Scopes keyboard shortcuts and focus to the open `.runecap` viewer drawer so shell and composer
/// shortcuts cannot fire behind the modal.
pub(crate) fn key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s
        .kernel
        .slots
        .untracked(&CAPTURE_VIEWER)
        .state
        .is_modal_visible()
    {
        return false;
    }
    if s.kernel
        .overlays
        .top()
        .is_some_and(|top| top.id != OVERLAY_ID)
    {
        return false;
    }

    if ev.key == Key::Escape && !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.shift) {
        let has_selection = s
            .kernel
            .slots
            .untracked(&CAPTURE_VIEWER)
            .state
            .active_viewer()
            .and_then(CaptureViewer::loaded)
            .is_some_and(|loaded| loaded.selected_element.is_some());
        if has_selection {
            let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
            if let CaptureDrawerState::Open(open) = &mut slot.state {
                let _ = open.viewer.dispatch(ViewerEvent::ClearSelection, Some(tx));
                return true;
            }
        }
        close(s, tx);
        return true;
    }

    // Let focused modal and inner CaptureViewer buttons activate on Enter and let Tab traverse
    // modal buttons when there are no overlapping stage boxes to cycle.
    let focused_drawer_control = tx
        .focused()
        .is_some_and(|k| k.starts_with("diag-viewer-") || k.starts_with("runecap-"));
    if ev.key == Key::Enter && focused_drawer_control {
        return false;
    }
    if ev.key == Key::Tab {
        let has_overlap = s
            .kernel
            .slots
            .untracked(&CAPTURE_VIEWER)
            .state
            .active_viewer()
            .and_then(CaptureViewer::loaded)
            .is_some_and(|loaded| loaded.overlap_candidates.len() > 1);
        if !has_overlap {
            return false;
        }
    }

    if !(ev.mods.cmd || ev.mods.ctrl) {
        let is_open = matches!(
            s.kernel.slots.untracked(&CAPTURE_VIEWER).state,
            CaptureDrawerState::Open(_)
        );
        if is_open {
            let slot = s.kernel.slots.get_mut(&CAPTURE_VIEWER);
            if let CaptureDrawerState::Open(open) = &mut slot.state
                && open.viewer.key(ev, tx)
            {
                sync_playback_wake(&open.viewer, tx);
                return true;
            }
        }
    }

    // Consume remaining keys while the modal drawer is topmost so shell/composer shortcuts and
    // type-to-compose cannot act behind the viewer.
    true
}
