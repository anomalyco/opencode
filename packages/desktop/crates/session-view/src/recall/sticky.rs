//! Sticky disclosure header tracking and contact smoothing for [`Marks`](super::Marks).
//!
//! Separated from `recall.rs` so sticky-header geometry, contact springs, and stack-buffered
//! `"{group}/trigger"` key lookups stay self-contained and allocation-free on warm builds and
//! scroll frames.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use rune::{El, Live};

use super::{Marks, NEXT_MARK_ID};

/// Bounded sticky-header mark cache per session (only open sticky disclosures insert).
const STICKY_KEPT: usize = 128;
const STICKY_MAX: usize = 2 * STICKY_KEPT;

/// Maximum vertical cap lift while rounding a sticky disclosure header into contact.
const GROUP_CAP_MAX: f32 = 64.0;

/// Drawn rects of a sticky disclosure header and its non-sticky in-flow anchor (at the header's
/// natural top), plus its `sticky_top` inset.
pub(super) struct StickyMark {
    id: u64,
    pub(super) contact: Option<Rc<GroupContact>>,
    anchor: Live<[f32; 4]>,
    header: Live<[f32; 4]>,
    inset: Cell<f32>,
    touched: u64,
}

/// Only the sticky trigger rounds the corner; its list rides the original fold.
pub(super) struct GroupContact {
    id: u64,
    rising: Cell<Option<f32>>,
    shift: Live<[f32; 2]>,
    cap: Live<f32>,
}

impl GroupContact {
    fn sample(&self, y: f32, top: f32) {
        let Some(prev) = self.rising.get() else {
            return;
        };
        // We see the previous presentation. Round the hard sticky
        // corner over two strides either side of contact.
        let stride = (prev - y).clamp(0.0, 40.0);
        let distance = (y - top - stride).abs();
        let radius = 2.0 * stride;
        let lift = if distance < radius {
            let d = radius - distance;
            (d * d / (4.0 * radius)).min(GROUP_CAP_MAX)
        } else {
            0.0
        };
        self.rising.set(Some(y));
        let _ = self.shift.snap([0.0, lift]);
        let _ = self.cap.snap(lift / GROUP_CAP_MAX);
    }
}

/// Formats `"{group}/trigger"` onto a 160-byte stack buffer, falling back cleanly to an owned
/// `String` only when `group.len() + 8 > 160` (zero truncation ever).
#[inline]
fn with_trigger_key<R>(group: &str, f: impl FnOnce(&str) -> R) -> R {
    const SUFFIX: &str = "/trigger";
    let mut buf = [0u8; 160];
    let len = group.len().saturating_add(SUFFIX.len());
    if let Some(dst) = buf.get_mut(..len) {
        dst[..group.len()].copy_from_slice(group.as_bytes());
        dst[group.len()..].copy_from_slice(SUFFIX.as_bytes());
        if let Ok(key) = std::str::from_utf8(dst) {
            return f(key);
        }
    }
    let mut owned = String::with_capacity(len);
    owned.push_str(group);
    owned.push_str(SUFFIX);
    f(&owned)
}

impl Marks {
    /// The height sticky header `header_key` drew last frame, once it has drawn.
    pub fn header_height(&self, header_key: &str) -> Option<f32> {
        let [_, _, _, h] = self.sticky.borrow().get(header_key)?.header.get();
        (h > 0.0).then_some(h)
    }

    /// Tracks a sticky disclosure header (`header_key`, e.g. `r-*/head`, `c-*/trigger`,
    /// `tail-*/lane`, `cm-*/bar`) together with a zero-height in-flow anchor at its natural top
    /// and its exact `sticky_top(inset)` value.
    fn with_sticky_mut<R>(
        &self,
        header_key: &str,
        inset: Option<f32>,
        f: impl FnOnce(&mut StickyMark) -> R,
    ) -> R {
        let at = self.touch();
        let mut map = self.sticky.borrow_mut();
        if let Some(mark) = map.get_mut(header_key) {
            if let Some(ins) = inset {
                mark.inset.set(ins);
            }
            mark.touched = at;
            return f(mark);
        }
        let mark = StickyMark {
            id: NEXT_MARK_ID.fetch_add(1, Ordering::Relaxed),
            contact: None,
            anchor: Live::new([0.0; 4]),
            header: Live::new([0.0; 4]),
            inset: Cell::new(inset.unwrap_or(0.0)),
            touched: at,
        };
        let entry = map.entry(header_key.to_owned()).or_insert(mark);
        let out = f(entry);
        if map.len() > STICKY_MAX {
            let mut whens: Vec<u64> = map.values().map(|m| m.touched).collect();
            let cut = whens.len() - STICKY_KEPT;
            let (_, oldest_kept, _) = whens.select_nth_unstable(cut);
            let oldest_kept = *oldest_kept;
            map.retain(|_, m| m.touched >= oldest_kept);
        }
        out
    }

    pub fn sticky_header(&self, header_key: &str, inset: f32, header: El) -> (El, El) {
        let (anchor_live, header_live) = self.with_sticky_mut(header_key, Some(inset), |m| {
            (m.anchor.clone(), m.header.clone())
        });
        (
            rune::el()
                .key("sticky-anchor")
                .w_full()
                .h(0.0)
                .drawn_rect_into(&anchor_live),
            header.drawn_rect_into(&header_live),
        )
    }

    pub(crate) fn start_group_contact(&self, group: &str) {
        with_trigger_key(group, |hk| {
            self.with_sticky_mut(hk, None, |m| {
                m.contact = Some(Rc::new(GroupContact {
                    id: NEXT_MARK_ID.fetch_add(1, Ordering::Relaxed),
                    rising: Cell::new(Some(f32::NEG_INFINITY)),
                    shift: Live::new([0.0; 2]),
                    cap: Live::new(0.0),
                }));
            });
        });
    }

    pub(crate) fn sample_group_trigger(&self, group: &str) {
        with_trigger_key(group, |hk| {
            let sticky = self.sticky.borrow();
            let Some(mark) = sticky.get(hk) else {
                return;
            };
            if let Some(c) = &mark.contact {
                c.sample(mark.anchor.get()[1], self.view.get()[1] + mark.inset.get());
            }
        });
    }

    pub(crate) fn hold_group_trigger(&self, group: &str) {
        with_trigger_key(group, |hk| {
            let sticky = self.sticky.borrow();
            let Some(mark) = sticky.get(hk) else {
                return;
            };
            let Some(c) = &mark.contact else {
                return;
            };
            let top = self.view.get()[1] + mark.inset.get();
            let dy = (mark.header.get()[1] - top).clamp(0.0, GROUP_CAP_MAX);
            c.rising.set(None);
            let _ = c.shift.snap([0.0, dy]);
            let _ = c.cap.snap(dy / GROUP_CAP_MAX);
        });
    }

    pub(crate) fn release_group_trigger(&self, group: &str) {
        with_trigger_key(group, |hk| {
            let sticky = self.sticky.borrow();
            let Some(mark) = sticky.get(hk) else {
                return;
            };
            let Some(c) = &mark.contact else {
                return;
            };
            c.rising.set(None);
            let _ = c.shift.set([0.0, 0.0]);
            let _ = c.cap.set(0.0);
        });
    }

    pub(crate) fn clear_group_contact(&self, group: &str) {
        with_trigger_key(group, |hk| {
            if let Some(mark) = self.sticky.borrow_mut().get_mut(hk) {
                mark.contact = None;
            }
        });
    }

    pub(crate) fn group_header_stamp(&self, group: &str, mounted: bool) -> (u64, u64) {
        if !mounted {
            return (0, 0);
        }
        with_trigger_key(group, |hk| {
            self.with_sticky_mut(hk, None, |m| (m.id, m.contact.as_ref().map_or(0, |c| c.id)))
        })
    }

    pub(crate) fn group_header(
        &self,
        key: &str,
        inset: f32,
        header: El,
        bg: rune::Color,
        spring: Option<rune::Spring>,
    ) -> (El, El) {
        let (anchor, header) = self.sticky_header(key, inset, header);
        let Some(c) = self
            .sticky
            .borrow()
            .get(key)
            .and_then(|m| m.contact.clone())
        else {
            return (anchor, header);
        };
        let cap = rune::el()
            .key("top-cap")
            .inert()
            .a11y_hidden()
            .pin(Some(0.0), Some(-GROUP_CAP_MAX), Some(0.0), None)
            .h(GROUP_CAP_MAX)
            .origin(0.5, 1.0)
            .fill(bg);
        let (cap, header) = match spring {
            Some(sp) => (
                cap.live_h_frac(c.cap.smooth(sp)),
                header.live_offset(c.shift.smooth(sp)),
            ),
            None => (cap.live_h_frac(&c.cap), header.live_offset(&c.shift)),
        };
        (anchor, header.child(cap))
    }

    /// Only a header pushed down from above its inset is stuck. An easing
    /// offset below the line alone doesn't warrant a scroll keep.
    pub fn is_header_stuck(&self, header_key: &str) -> bool {
        let [_, vy, _, vh] = self.view.get();
        if vh <= 0.0 {
            return false;
        }
        let sticky = self.sticky.borrow();
        let Some(mark) = sticky.get(header_key) else {
            return false;
        };
        let [_, ay, aw, _] = mark.anchor.get();
        let [_, hy, _, hh] = mark.header.get();
        if aw <= 0.0 || hh <= 0.0 {
            return false;
        }
        let clamp_top = vy + mark.inset.get();
        ay < clamp_top - 0.5 && hy - ay > 0.5
    }
}
