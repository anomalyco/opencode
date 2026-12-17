//! The polls that run before a change is written: landing the shown session's place, and
//! snapshotting its boot preview once the reader has dwelt on a turn.

use rune::Tx;

use super::land_place;
use super::value::arm_wake;
use crate::RestoreHost;

pub(super) fn poll_due(host: &mut dyn RestoreHost, now: f64, tx: &mut Tx) -> bool {
    let Some(id) = host
        .active_session_id()
        .filter(|id| host.place_due(id))
        .map(str::to_owned)
    else {
        return false;
    };
    // The place lands in the first commit whose transcript has its row; until then the
    // timeline holds its loading look and older pages are read on up to it, and a row
    // that never comes is given up (`session_view::returning`).
    if land_place(host, &id, tx) {
        return true;
    }
    if host.wait_place(&id, now) {
        let changed = host.read_toward_place(&id, tx);
        if host.place_due(&id) {
            tx.wake_at(now + 0.05);
        }
        return changed;
    }
    true
}

pub(super) fn poll_preview_due(host: &mut dyn RestoreHost, now: f64, tx: &mut Tx) {
    let cur = host.active_session_id();
    let wake = {
        let kept = host.kept_places();
        let mut slot = kept.preview_due.borrow_mut();
        match slot.as_ref() {
            None => return,
            Some((sess, _)) if cur != Some(sess.as_str()) => {
                *slot = None;
                return;
            }
            // Wait for any active scroll settle to finish before snapshotting the preview.
            Some(_) if !kept.candidate.get().is_idle() => return,
            Some((_, at)) if now + 1e-9 >= *at => {
                *slot = None;
                None
            }
            Some((_, at)) => Some(*at),
        }
    };
    match wake {
        None => {
            host.kept_places().wake_armed.set(None);
            crate::preview::preview_place(host);
        }
        Some(at) => arm_wake(&host.kept_places().wake_armed, tx, now, at),
    }
}
