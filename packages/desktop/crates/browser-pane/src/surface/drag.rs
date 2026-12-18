//! Per-mounted-surface active drag tracking keyed by `(host_key, DragSlot)` and secondary-release
//! stamping.
//!
//! Keying by mounted surface slot rather than `tab_id` alone ensures:
//! - In-place tab replacement on the same mounted surface releases the previous tab's active button
//!   at its last forwarded coordinates/modifiers before switching.
//! - Unmounting a sibling surface displaying the same `tab_id` never releases another surface's
//!   active drag.
//! - `on_pointer_move_local` skips duplicate moves only on the surface currently holding a drag.
//! - `on_secondary_press_local` skips clicks already delivered by `on_drag` on that same surface
//!   while preserving `Menu`/`Shift+F10` (`press_clicks() == 0`) and Windows `DismissRepost`.
//!
//! Note: pinned Rune keeps a single `pointer.press` capture and rejects starting a secondary or
//! middle drag while another button is held (and ignores primary press/release while another button
//! is held), so only one active drag exists per mounted surface; chorded left+right clicks that
//! release inside the surface still arrive through `on_secondary_press_local` as a balanced pair.

use std::cell::RefCell;

use rune::{Drag, PointerEvent, Tx};

use crate::client::BrowserHost;
use crate::protocol::PointerBtn;

use super::HOVER_CAP;

/// Originating mounted surface slot within a [`BrowserHost`], independent of its current `tab_id`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragSlot {
    Tab(u64),
    Popup(u64),
}

impl DragSlot {
    fn is_popup(self) -> bool {
        matches!(self, Self::Popup(_))
    }
}

type DragKey = (usize, DragSlot);

#[derive(Clone, Copy)]
pub(crate) struct ActiveDrag {
    pub(crate) tab_id: u64,
    pub(crate) button: PointerBtn,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) mods: u8,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SecondaryUpStamp {
    frame_id: u64,
    clock_bits: u64,
    x_bits: u32,
    y_bits: u32,
    touch: bool,
}

impl SecondaryUpStamp {
    pub(super) fn from_drag(d: &Drag, tx: &Tx) -> Self {
        Self {
            frame_id: tx.frame_id(),
            clock_bits: tx.clock().to_bits(),
            x_bits: d.window[0].to_bits(),
            y_bits: d.window[1].to_bits(),
            touch: d.touch,
        }
    }

    pub(super) fn from_pointer(p: &PointerEvent, tx: &Tx) -> Self {
        Self {
            frame_id: tx.frame_id(),
            clock_bits: tx.clock().to_bits(),
            x_bits: p.window_x.to_bits(),
            y_bits: p.window_y.to_bits(),
            touch: p.touch(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct DragTrack {
    active: Option<ActiveDrag>,
    last_secondary_up: Option<(u64, SecondaryUpStamp)>,
    suppress_secondary_up: bool,
}

impl DragTrack {
    fn is_empty(self) -> bool {
        self.active.is_none() && self.last_secondary_up.is_none() && !self.suppress_secondary_up
    }
}

thread_local! {
    static DRAG_TRACKS: RefCell<Vec<(DragKey, DragTrack)>> = const { RefCell::new(Vec::new()) };
}

fn with_track<R>(key: DragKey, f: impl FnOnce(&mut DragTrack) -> R) -> R {
    DRAG_TRACKS.with_borrow_mut(|entries| {
        if let Some(i) = entries.iter().position(|(k, _)| *k == key) {
            let out = f(&mut entries[i].1);
            if entries[i].1.is_empty() {
                entries.swap_remove(i);
            }
            return out;
        }
        let mut st = DragTrack::default();
        let out = f(&mut st);
        if !st.is_empty() {
            if entries.len() >= HOVER_CAP {
                let evict = entries.iter().position(|(_, e)| e.active.is_none()).unwrap_or(0);
                entries.remove(evict);
            }
            entries.push((key, st));
        }
        out
    })
}

pub(super) fn is_dragging(host: &BrowserHost, slot: DragSlot, tab_id: u64) -> bool {
    let key = (host.viewport_host_key(), slot);
    DRAG_TRACKS.with_borrow(|entries| {
        entries.iter().find(|(k, _)| *k == key).is_some_and(|(_, st)| st.active.is_some_and(|a| a.tab_id == tab_id))
    })
}

pub(super) fn begin(host: &BrowserHost, slot: DragSlot, next: ActiveDrag) -> Option<ActiveDrag> {
    with_track((host.viewport_host_key(), slot), |st| {
        st.last_secondary_up = None;
        st.suppress_secondary_up = false;
        st.active.replace(next)
    })
}

pub(super) fn move_to(host: &BrowserHost, slot: DragSlot, tab_id: u64, x: f32, y: f32, mods: u8) -> bool {
    let key = (host.viewport_host_key(), slot);
    DRAG_TRACKS.with_borrow_mut(|entries| {
        let Some((_, st)) = entries.iter_mut().find(|(k, _)| *k == key) else {
            return false;
        };
        let Some(act) = st.active.as_mut().filter(|a| a.tab_id == tab_id) else {
            return false;
        };
        (act.x, act.y, act.mods) = (x, y, mods);
        true
    })
}

pub(super) fn finish(
    host: &BrowserHost,
    slot: DragSlot,
    tab_id: u64,
    button: PointerBtn,
    stamp: Option<SecondaryUpStamp>,
) -> Option<ActiveDrag> {
    let host_key = host.viewport_host_key();
    let mut retargeted_secondary = false;
    let mut held = with_track((host_key, slot), |st| {
        let held = st.active.take();
        retargeted_secondary =
            held.is_none() && button == PointerBtn::Secondary && std::mem::take(&mut st.suppress_secondary_up);
        if retargeted_secondary || held.is_some_and(|a| a.button == PointerBtn::Secondary) {
            st.last_secondary_up = stamp.map(|s| (tab_id, s));
        }
        held
    });
    // Defense-in-depth if an unkeyed empty-item surface (e.g. `ui.browserSurface` without `key`)
    // shifted its render ordinal mid-drag behind a newly shown sibling displaying the same tab.
    // Safe because each `BrowserHost` belongs to one window and Rune holds one `pointer.press`.
    if held.is_none() && !retargeted_secondary {
        held = DRAG_TRACKS.with_borrow_mut(|entries| {
            let i = entries.iter().position(|((hk, s), st)| {
                *hk == host_key
                    && s.is_popup() == slot.is_popup()
                    && st.active.is_some_and(|a| a.tab_id == tab_id && a.button == button)
            })?;
            let act = entries[i].1.active.take();
            if entries[i].1.is_empty() {
                entries.swap_remove(i);
            }
            act
        });
        if held.is_some_and(|a| a.button == PointerBtn::Secondary) && stamp.is_some() {
            with_track((host_key, slot), |st| st.last_secondary_up = stamp.map(|s| (tab_id, s)));
        }
    }
    held
}

/// Releases any active drag whose `tab_id` differs from the newly rendered `tab_id` on `slot`.
pub(super) fn retarget(host: &BrowserHost, slot: DragSlot, tab_id: u64) -> Option<ActiveDrag> {
    let key = (host.viewport_host_key(), slot);
    let stale = DRAG_TRACKS.with_borrow(|entries| {
        entries.iter().find(|(k, _)| *k == key).is_some_and(|(_, st)| {
            st.active.is_some_and(|a| a.tab_id != tab_id)
                || st.last_secondary_up.is_some_and(|(tid, _)| tid != tab_id)
        })
    });
    if !stale {
        return None;
    }
    with_track(key, |st| {
        if st.last_secondary_up.is_some_and(|(tid, _)| tid != tab_id) {
            st.last_secondary_up = None;
        }
        let held = st.active.take_if(|a| a.tab_id != tab_id)?;
        if held.button == PointerBtn::Secondary {
            st.suppress_secondary_up = true;
        }
        Some(held)
    })
}

/// Drops `slot`'s tracked state and returns any active drag owned by that slot.
pub(super) fn release(host: &BrowserHost, slot: DragSlot) -> Option<ActiveDrag> {
    let key = (host.viewport_host_key(), slot);
    DRAG_TRACKS.with_borrow_mut(|entries| {
        let i = entries.iter().position(|(k, _)| *k == key)?;
        entries.swap_remove(i).1.active
    })
}

pub(super) fn consume_secondary_up(host: &BrowserHost, slot: DragSlot, tab_id: u64, stamp: SecondaryUpStamp) -> bool {
    let key = (host.viewport_host_key(), slot);
    let has_stamp = DRAG_TRACKS.with_borrow(|entries| {
        entries.iter().find(|(k, _)| *k == key).is_some_and(|(_, st)| st.last_secondary_up.is_some())
    });
    if !has_stamp {
        return false;
    }
    with_track(key, |st| {
        let matched = st.last_secondary_up.take_if(|(tid, u)| *tid == tab_id && *u == stamp).is_some();
        if !matched && st.last_secondary_up.is_some_and(|(_, u)| u.frame_id != stamp.frame_id) {
            st.last_secondary_up = None;
        }
        matched
    })
}
