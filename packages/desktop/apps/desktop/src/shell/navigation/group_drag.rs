//! Dragging a session into a manual group, or out of one, from the Sessions sidebar.
//!
//! A session row lifts after a 4 pt press (8 pt on touch). Manual group headers and the
//! other section headers report their rects while laid out; the lifted row's centre picks
//! the zone under it. Dropping on a group header assigns the session to that group in the
//! shared manual groups store (`groups.rs`); dropping on another section header — or on a
//! row that is not in a group — takes it out. Escape or a lost gesture puts it back, and
//! the click a drag ends with doesn't open the session.

use std::cell::RefCell;
use std::time::Duration;

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{Drag, El, Phase, Tx};
use rustc_hash::FxHashMap;

use super::model::{Section, SectionHeading, StatusBucket};
use super::view_model::SessionRow;
use crate::App;
use crate::tabs::pins::{self, PinRef};

const MOUSE_SLOP: f32 = 4.0;
const TOUCH_SLOP: f32 = 8.0;

pub(crate) static GROUP_DRAG: Slot<GroupDrag> = Slot::new();
pub(crate) static GROUP_LIVE: Slot<GroupLive> = Slot::new();
/// A pinned row being dragged by `pin_drag.rs` over a manual group, shared so the group can
/// paint the same highlight as a regular row drag.
pub(crate) static EXTERNAL_HOVER: Slot<Option<Zone>> = Slot::new();

/// Where a dropped session can land. A manual group's header assigns it to that group; any
/// other section header, or an ungrouped row, takes it out of its group.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Zone {
    Group(String),
    Ungroup(String),
    /// The Pinned block at the top of the Sessions list: dropping there pins the session.
    Pin,
    /// The Archived section header: dropping there archives the session.
    Archive,
}

/// Rects reported by the last layout, read when a drag lifts (no redraw on report).
#[derive(Default)]
pub(crate) struct GroupLive {
    zones: RefCell<FxHashMap<Zone, [f32; 4]>>,
    rows: RefCell<FxHashMap<String, [f32; 4]>>,
    /// Laid-out rows that are not in a group, by uid: dropping onto one takes the session out.
    ungrouped: RefCell<FxHashMap<String, [f32; 4]>>,
    /// Laid-out rows that are in a manual group, by uid: dropping onto one assigns to that group.
    group_rows: RefCell<FxHashMap<String, (String, [f32; 4])>>,
    /// The Pinned block's rect (title + rows): dropping on it pins the session.
    pinned: RefCell<Option<[f32; 4]>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum GroupDrag {
    #[default]
    Idle,
    /// Row `uid` is down and the pointer hasn't gone past the slop.
    Pressed { uid: String, key: String, current: Option<String>, touch: bool, rect: Option<[f32; 4]> },
    /// Row `uid` follows the pointer: `dy` from where it started, over `target`.
    Lifted { uid: String, key: String, current: Option<String>, rect: [f32; 4], dy: f32, target: Option<Zone> },
    /// Let go after a drag: the press the release sends to row `uid` doesn't open it.
    Dropped { uid: String },
}

pub(crate) enum Event<'a> {
    Down { uid: &'a str, key: &'a str, current: Option<&'a str>, touch: bool, rect: Option<[f32; 4]> },
    Move { dx: f32, dy: f32, target: Option<Zone> },
    Up { cancelled: bool },
    Press { uid: &'a str },
    Flush,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Effect {
    None,
    Redraw,
    Assign { key: String, group: Option<String> },
    Pin { key: String },
    Archive { key: String },
    Swallow,
}

impl GroupDrag {
    pub fn lifted(&self, uid: &str) -> bool {
        matches!(self, Self::Lifted { uid: u, .. } if u == uid)
    }

    pub fn offset(&self, uid: &str) -> f32 {
        match self {
            Self::Lifted { uid: u, dy, .. } if u == uid => *dy,
            _ => 0.0,
        }
    }

    pub fn step(&mut self, event: Event<'_>) -> Effect {
        match (std::mem::take(self), event) {
            (_, Event::Down { uid, key, current, touch, rect }) => {
                *self = Self::Pressed {
                    uid: uid.to_owned(),
                    key: key.to_owned(),
                    current: current.map(str::to_owned),
                    touch,
                    rect,
                };
                Effect::None
            }
            (Self::Pressed { uid, key, current, touch, rect }, Event::Move { dx, dy, target }) => {
                let slop = if touch { TOUCH_SLOP } else { MOUSE_SLOP };
                let Some(rect) = rect.filter(|_| dx.is_finite() && dy.is_finite() && dx.hypot(dy) >= slop) else {
                    *self = Self::Pressed { uid, key, current, touch, rect };
                    return Effect::None;
                };
                *self = Self::Lifted { uid, key, current, rect, dy: if dy.is_finite() { dy } else { 0.0 }, target };
                Effect::Redraw
            }
            (Self::Lifted { uid, key, current, rect, target: _, .. }, Event::Move { dy, target: next, .. }) => {
                *self = Self::Lifted { uid, key, current, rect, dy: if dy.is_finite() { dy } else { 0.0 }, target: next };
                Effect::Redraw
            }
            (Self::Lifted { uid, key, current, target, .. }, Event::Up { cancelled }) => {
                if cancelled {
                    *self = Self::Idle;
                    return Effect::Redraw;
                }
                *self = Self::Dropped { uid };
                match target {
                    Some(Zone::Group(gid)) if current.as_deref() != Some(gid.as_str()) => {
                        Effect::Assign { key, group: Some(gid) }
                    }
                    Some(Zone::Ungroup(_)) if current.is_some() => Effect::Assign { key, group: None },
                    Some(Zone::Pin) => Effect::Pin { key },
                    Some(Zone::Archive) => Effect::Archive { key },
                    _ => Effect::Redraw,
                }
            }
            (Self::Pressed { .. }, Event::Up { .. }) => {
                *self = Self::Idle;
                Effect::None
            }
            (state @ Self::Dropped { .. }, Event::Press { uid }) => {
                let swallow = matches!(&state, Self::Dropped { uid: dropped } if dropped == uid);
                *self = state;
                if swallow { Effect::Swallow } else { Effect::None }
            }
            (state, _) => {
                *self = state;
                Effect::None
            }
        }
    }
}

/// Whether session row `sr` can be dragged into or out of a group: new navigation is on and
/// at least one manual group exists. Only root, non-archived, unpinned rows (pinned rows keep
/// their reorder drag).
pub(crate) fn eligible(s: &App, sr: &SessionRow) -> bool {
    sr.depth == 0
        && !sr.archived
        && !sr.pinned
        && !super::state(s).groups.doc.groups.is_empty()
}

/// Records a section header's rect under its drop zone.
pub(crate) fn note_rect(s: &App, zone: &Zone, rect: [f32; 4]) {
    if !rect.iter().all(|v| v.is_finite()) || matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Lifted { .. }) {
        return;
    }
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    let mut zones = live.zones.borrow_mut();
    if zones.get(zone) != Some(&rect) {
        zones.insert(zone.clone(), rect);
    }
}

/// Records a draggable session row's rect, and whether it currently sits outside every group.
/// `take_out` is false for rows in the Running tray: hovering them is not "take it out of the group".
pub(crate) fn note_row_rect(s: &App, uid: &str, key: &str, rect: [f32; 4], take_out: bool) {
    if !rect.iter().all(|v| v.is_finite()) || matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Lifted { .. }) {
        return;
    }
    let group = super::state(s).groups.doc.group_of(key).map(|g| g.id.clone());
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    {
        let mut rows = live.rows.borrow_mut();
        if rows.get(uid) != Some(&rect) {
            rows.insert(uid.to_owned(), rect);
        }
    }
    let mut group_rows = live.group_rows.borrow_mut();
    let mut ungrouped = live.ungrouped.borrow_mut();
    if let Some(gid) = group {
        ungrouped.remove(uid);
        if group_rows.get(uid).is_none_or(|(_, r)| *r != rect) {
            group_rows.insert(uid.to_owned(), (gid, rect));
        }
    } else {
        group_rows.remove(uid);
        if take_out && ungrouped.get(uid) != Some(&rect) {
            ungrouped.insert(uid.to_owned(), rect);
        } else if !take_out {
            ungrouped.remove(uid);
        }
    }
}

/// Wraps a rendered section header: reports its rect as a drop zone and highlights it while
/// the lifted row is over it.
pub(crate) fn header(el: El, s: &App, sec: &Section, p: &Pal) -> El {
    let Some(zone) = zone_for(sec) else { return el };
    let hit = zone_hot(s, &zone);
    let zone_uid = zone.clone();
    let el = el.on_layout_tx(move |s: &mut App, rect: [f32; 4], tx: &mut Tx| {
        tx.live_only();
        note_rect(s, &zone_uid, rect);
    });
    if hit {
        el.fill(p.accent.alpha(if p.dark { 0.22 } else { 0.14 }))
            .box_shadow(Pal::ring_in(p.accent.alpha(0.65)))
            .radius(6.0)
    } else {
        el
    }
}

fn zone_for(sec: &Section) -> Option<Zone> {
    match &sec.heading {
        Some(SectionHeading::Group(g)) => Some(Zone::Group(g.id.clone())),
        // Running (the status bucket and the Working shelf) is not a "take it out" target:
        // dropping a grouped session there must do nothing.
        Some(SectionHeading::Status(StatusBucket::Running) | SectionHeading::Running) => None,
        // Dropping on the Archived header archives the session (like Pinned pins it).
        Some(SectionHeading::Archived) => Some(Zone::Archive),
        Some(_) => Some(Zone::Ungroup(sec.id.clone())),
        None => None,
    }
}

/// The zone a lifted row centred at `rect`'s centre plus `dy` is over, if it is a valid drop.
fn probe(s: &App, rect: Option<[f32; 4]>, dy: f32, current: Option<&str>) -> Option<Zone> {
    let rect = rect?;
    if !dy.is_finite() || !rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let (px, py) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0 + dy);
    let inside = |r: &[f32; 4]| px >= r[0] && px <= r[0] + r[2] && py >= r[1] && py <= r[1] + r[3];
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    if let Some(r) = *live.pinned.borrow()
        && inside(&r)
    {
        return Some(Zone::Pin);
    }
    let groups = live.zones.borrow();
    let mut best: Option<(f32, Zone)> = None;
    for (zone, r) in groups.iter() {
        if !inside(r) {
            continue;
        }
        let valid = match zone {
            Zone::Group(gid) => current != Some(gid.as_str()),
            Zone::Ungroup(_) => current.is_some(),
            Zone::Archive => true,
            Zone::Pin => false,
        };
        if valid {
            let area = r[2] * r[3];
            if best.as_ref().is_none_or(|(a, _)| area < *a) {
                best = Some((area, zone.clone()));
            }
        }
    }
    if let Some((_, zone)) = best {
        return Some(zone);
    }
    drop(groups);
    // Hovering any row inside a manual group drops into that group, not just its header.
    for (gid, r) in live.group_rows.borrow().values() {
        if inside(r) && current != Some(gid.as_str()) {
            return Some(Zone::Group(gid.clone()));
        }
    }
    if current.is_some() && live.ungrouped.borrow().iter().any(|(_, r)| inside(r)) {
        return Some(Zone::Ungroup("row".to_owned()));
    }
    None
}

fn current_target(s: &App) -> Option<String> {
    if let GroupDrag::Lifted { target: Some(Zone::Group(gid)), .. } = s.kernel.slots.get(&GROUP_DRAG) {
        return Some(gid.clone());
    }
    if let Some(Zone::Group(gid)) = s.kernel.slots.get(&EXTERNAL_HOVER) {
        return Some(gid.clone());
    }
    None
}

/// Whether `zone` is highlighted as a drop target, by this module's drag or a pinned-row drag.
pub(crate) fn zone_hot(s: &App, zone: &Zone) -> bool {
    match zone {
        Zone::Group(gid) => current_target(s).as_deref() == Some(gid.as_str()),
        _ => matches!(s.kernel.slots.get(&GROUP_DRAG), GroupDrag::Lifted { target: Some(t), .. } if t == zone),
    }
}

/// Whether session `key` belongs to the manual group currently highlighted as the drop target.
pub(crate) fn row_target(s: &App, key: &str) -> bool {
    let Some(gid) = current_target(s) else { return false };
    super::state(s).groups.doc.group_of(key).is_some_and(|g| g.id == gid)
}

/// The manual group a pinned row centred at `rect`'s centre plus `dy` is over, so a pinned row
/// can be dragged out of the Pinned block and into a group.
pub(crate) fn group_at_point(s: &App, rect: [f32; 4], dy: f32) -> Option<String> {
    if !dy.is_finite() || !rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let (px, py) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0 + dy);
    let inside = |r: &[f32; 4]| px >= r[0] && px <= r[0] + r[2] && py >= r[1] && py <= r[1] + r[3];
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    let groups = live.zones.borrow();
    let mut best: Option<(f32, String)> = None;
    for (zone, r) in groups.iter() {
        if !inside(r) {
            continue;
        }
        if let Zone::Group(gid) = zone {
            let area = r[2] * r[3];
            if best.as_ref().is_none_or(|(a, _)| area < *a) {
                best = Some((area, gid.clone()));
            }
        }
    }
    drop(groups);
    if let Some((_, gid)) = best {
        return Some(gid);
    }
    for (gid, r) in live.group_rows.borrow().values() {
        if inside(r) {
            return Some(gid.clone());
        }
    }
    None
}

/// Records the Pinned block's rect as the pin drop zone.
pub(crate) fn note_pinned_rect(s: &App, rect: [f32; 4]) {
    if !rect.iter().all(|v| v.is_finite()) {
        return;
    }
    let live = s.kernel.slots.untracked(&GROUP_LIVE);
    let mut pinned = live.pinned.borrow_mut();
    if *pinned != Some(rect) {
        *pinned = Some(rect);
    }
}

/// A hash of the drag state, mixed into the Sessions list's virtual-row version so a header
/// re-renders (and paints its drop highlight) as the lifted row enters, leaves or changes target.
pub(crate) fn stamp(s: &App) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    match s.kernel.slots.untracked(&GROUP_DRAG) {
        GroupDrag::Idle => 0u8.hash(&mut h),
        GroupDrag::Pressed { uid, .. } => {
            1u8.hash(&mut h);
            uid.hash(&mut h);
        }
        GroupDrag::Lifted { uid, dy, target, .. } => {
            2u8.hash(&mut h);
            uid.hash(&mut h);
            dy.to_bits().hash(&mut h);
            match target {
                Some(zone) => {
                    1u8.hash(&mut h);
                    match zone {
                        Zone::Group(id) => {
                            0u8.hash(&mut h);
                            id.hash(&mut h);
                        }
                        Zone::Ungroup(id) => {
                            1u8.hash(&mut h);
                            id.hash(&mut h);
                        }
                        Zone::Pin => 2u8.hash(&mut h),
                        Zone::Archive => 3u8.hash(&mut h),
                    }
                }
                None => 0u8.hash(&mut h),
            }
        }
        GroupDrag::Dropped { uid } => {
            3u8.hash(&mut h);
            uid.hash(&mut h);
        }
    }
    if let Some(zone) = s.kernel.slots.untracked(&EXTERNAL_HOVER) {
        match zone {
            Zone::Group(id) => {
                2u8.hash(&mut h);
                id.hash(&mut h);
            }
            _ => 0u8.hash(&mut h),
        }
    }
    h.finish()
}

/// Swallows the press that ends a drag on row `uid`.
pub(crate) fn take_press(s: &mut App, uid: &str) -> bool {
    if !matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Dropped { .. }) {
        return false;
    }
    s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Press { uid }) == Effect::Swallow
}

/// Clears `Dropped` on the next tick when no trailing press consumed it.
pub(crate) fn poll(s: &mut App) -> bool {
    if !matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Dropped { .. }) {
        return false;
    }
    s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Flush);
    true
}

/// A session row's `on_drag`.
pub(crate) fn on_drag(s: &mut App, uid: &str, key: &str, d: &mut Drag, tx: &mut Tx) {
    if tx.button() != rune::PointerButton::Primary {
        return;
    }
    let effect = match d.phase {
        Phase::Down => {
            let mods = tx.mods();
            if mods.cmd || mods.shift {
                *s.kernel.slots.get_mut(&GROUP_DRAG) = GroupDrag::Idle;
                return;
            }
            let touch = session_view::style::touch_controls();
            let rect = s.kernel.slots.untracked(&GROUP_LIVE).rows.borrow().get(uid).copied();
            let current = super::state(s).groups.doc.group_of(key).map(|g| g.id.clone());
            s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Down {
                uid,
                key,
                current: current.as_deref(),
                touch,
                rect,
            })
        }
        Phase::Move => {
            let state = s.kernel.slots.untracked(&GROUP_DRAG).clone();
            let (rect, current) = match &state {
                GroupDrag::Pressed { rect, current, .. } => (*rect, current.clone()),
                GroupDrag::Lifted { rect, current, .. } => (Some(*rect), current.clone()),
                _ => return,
            };
            let target = probe(s, rect, d.dy, current.as_deref());
            s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Move { dx: d.dx, dy: d.dy, target })
        }
        Phase::Up => s.kernel.slots.get_mut(&GROUP_DRAG).step(Event::Up { cancelled: d.cancelled() }),
    };
    match effect {
        Effect::Redraw => tx.animated(),
        Effect::Assign { key, group } => {
            super::groups::drop_assign(s, &key, group.as_deref(), tx);
            tx.animated();
        }
        Effect::Pin { key } => {
            if let Some((srv, sid)) = key.split_once('\0') {
                pins::update(s, |d| d.pin(PinRef::new(ServerKey::new(srv), sid.to_owned())));
                super::groups::update(s, |d| d.assign_group(&key, None));
                tx.animated();
            }
        }
        Effect::Archive { key } => {
            if let Some((srv, sid)) = key.split_once('\0') {
                super::groups::update(s, |d| d.assign_group(&key, None));
                crate::servers::runtime::with_server(s, &ServerKey::new(srv), |s| s.archive_session(sid, tx));
                tx.animated();
            }
        }
        Effect::None | Effect::Swallow => {}
    }
    if matches!(s.kernel.slots.untracked(&GROUP_DRAG), GroupDrag::Dropped { .. }) {
        tx.wake_after(Duration::ZERO);
    }
}
