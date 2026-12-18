//! Per-surface active drag tracking (1:1 down/up pairing across blocking modals and unmounts, plus
//! move deduplication) and secondary-release stamping so `on_secondary_press_local` skips clicks
//! already forwarded through `on_drag` while keeping Menu/Shift+F10, reposts, and chorded clicks.

use std::cell::RefCell;

use rune::{Drag, PointerEvent, Tx};

use crate::client::BrowserHost;
use crate::protocol::PointerBtn;

use super::HOVER_CAP;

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
pub(super) struct DragTrack {
    pub(super) active: Option<PointerBtn>,
    pub(super) last_secondary_up: Option<SecondaryUpStamp>,
}

thread_local! {
    static DRAG_TRACKS: RefCell<Vec<((usize, u64), DragTrack)>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn with_drag_track<R>(
    host: &BrowserHost,
    tab_id: u64,
    f: impl FnOnce(&mut DragTrack) -> R,
) -> R {
    let key = (host.viewport_host_key(), tab_id);
    DRAG_TRACKS.with_borrow_mut(|entries| {
        if let Some(i) = entries.iter().position(|(k, _)| *k == key) {
            let out = f(&mut entries[i].1);
            if entries[i].1.active.is_none() && entries[i].1.last_secondary_up.is_none() {
                entries.swap_remove(i);
            }
            return out;
        }
        let mut st = DragTrack::default();
        let out = f(&mut st);
        if st.active.is_some() || st.last_secondary_up.is_some() {
            if entries.len() >= HOVER_CAP {
                entries.remove(0);
            }
            entries.push((key, st));
        }
        out
    })
}

pub(super) fn consume_secondary_up(
    host: &BrowserHost,
    tab_id: u64,
    stamp: SecondaryUpStamp,
) -> bool {
    with_drag_track(host, tab_id, |st| {
        let matched = st.last_secondary_up.take_if(|u| *u == stamp).is_some();
        if !matched && st.last_secondary_up.is_some_and(|u| u.frame_id != stamp.frame_id) {
            st.last_secondary_up = None;
        }
        matched
    })
}