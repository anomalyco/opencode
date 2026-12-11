//! Full 4-intent vertical drag state machine for grouped side tabs
//! (`packages/app/src/shell/titlebar/tab-group-drag-machine.ts`, #64407):
//! - `MoveGroup`: drag a group header to move the entire group.
//! - `PlaceTab`: drag a tab within a group, across manual groups, or outdent to ungroup.
//! - `JoinGroup`: drop a tab onto a manual group header to join it (expanding if collapsed).
//! - `CombineTabs`: dwell 220 ms over another ungrouped tab to create a new manual group.

mod hit;

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use crate::model::{Color, Doc, ManualGroup, Mode, canonical_order, next_manual_color, next_manual_number, prune_empty};

/// `TAB_COMBINE_DWELL_MS` (`tab-group-drag-machine.ts:12`): 220 ms dwell arms combining two tabs.
pub const COMBINE_DWELL_SECS: f64 = 0.22;

fn slop(touch: bool) -> f32 {
    if touch { 8.0 } else { 4.0 }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Group { key: String, manual_id: Option<String>, tabs: Vec<String>, top: f32, bottom: f32 },
    Tab { key: String, top: f32, bottom: f32 },
}

impl Block {
    pub(super) fn top(&self) -> f32 {
        match self {
            Block::Group { top, .. } | Block::Tab { top, .. } => *top,
        }
    }

    pub(super) fn bottom(&self) -> f32 {
        match self {
            Block::Group { bottom, .. } | Block::Tab { bottom, .. } => *bottom,
        }
    }

    pub(super) fn is_group(&self, key: &str) -> bool {
        matches!(self, Block::Group { key: k, .. } if k == key)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StripRow {
    Header {
        group_key: String,
        manual_id: Option<String>,
        color: Color,
        collapsed: bool,
        first_tab: Option<String>,
        last_tab: Option<String>,
        top: f32,
        bottom: f32,
    },
    Tab {
        tab_key: String,
        group_key: Option<String>,
        manual_id: Option<String>,
        color: Option<Color>,
        is_last: bool,
        top: f32,
        bottom: f32,
    },
}

impl StripRow {
    pub(super) fn top(&self) -> f32 {
        match self {
            StripRow::Header { top, .. } | StripRow::Tab { top, .. } => *top,
        }
    }

    pub(super) fn bottom(&self) -> f32 {
        match self {
            StripRow::Header { bottom, .. } | StripRow::Tab { bottom, .. } => *bottom,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    pub list_left: f32,
    pub list_top: f32,
    pub list_width: f32,
    pub rtl: bool,
    pub freeform: bool,
    pub next_color: Option<Color>,
    pub blocks: Vec<Block>,
    pub rows: Vec<StripRow>,
}

impl Geometry {
    /// True when pointer `x` enters the outer 12 pt inline-start gutter (right edge in RTL).
    pub(super) fn is_outdent(&self, x: f32) -> bool {
        if self.rtl && self.list_width > 0.0 {
            x > self.list_left + self.list_width - 12.0
        } else {
            x < self.list_left + 12.0
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Group { group_key: String },
    Tab { tab_key: String, group_key: Option<String>, manual_id: Option<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneShift {
    In,
    Out,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Indicator {
    Line { y: f32, visual_y: f32, indented: bool, group_key: Option<String>, color: Option<Color> },
    CombineTab { tab_key: String, color: Color, source_before: bool },
    JoinGroup { group_key: String, color: Color },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    MoveGroup { group_key: String, before_block: usize },
    PlaceTab { tab_key: String, target_manual_id: Option<String>, anchor_tab: Option<String>, before: bool },
    JoinGroup { tab_key: String, group_key: String, manual_id: String, prepend: bool },
    CombineTabs { source_tab: String, target_tab: String, source_before: bool },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shifts {
    pub tab_shift_y: HashMap<String, f32>,
    pub group_shift_y: HashMap<String, f32>,
    pub header_shift_y: HashMap<String, f32>,
    pub lane_shift: Option<LaneShift>,
}

/// Explicit combine-tabs dwell state machine (`Idle -> Dwelling -> Armed`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Combine {
    #[default]
    None,
    /// Hovering over ungrouped tab `target`; arms `CombineTabs` once the clock reaches `due`.
    Dwelling { target: String, due: f64 },
    /// Dwell elapsed over ungrouped tab `target`; stays locked until the pointer leaves its band.
    Armed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    pub source: Source,
    pub geometry: Geometry,
    /// `"list"` top at `Event::Down` (view points), so pre-slop and mid-drag scrolls shift `offset_y`.
    pub press_top: f32,
    pub x: f32,
    pub content_y: f32,
    pub offset_y: f32,
    pub combine: Combine,
    pub indicator: Option<Indicator>,
    pub intent: Option<Intent>,
    pub shifts: Shifts,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Pending {
        source: Source,
        touch: bool,
        press_top: Option<f32>,
        /// Tab UID already selected on `Phase::Down`, so releasing without dragging swallows
        /// only that press gesture's trailing `Press`.
        selected_on_down: Option<String>,
    },
    /// Boxed to keep `State` compact (`clippy::large_enum_variant`).
    Dragging(Box<Active>),
    /// Trailing click suppression right after a drag ends (`suppress-click`).
    Dropped,
    /// Trailing click suppression after `Phase::Down` already selected tab `uid` and released
    /// without starting a drag.
    SelectedOnDown { uid: String },
}

pub enum Event {
    Down {
        source: Source,
        touch: bool,
        list_top: Option<f32>,
        selected_on_down: Option<String>,
    },
    /// Records that `Phase::Down` already selected tab `uid` when drag reordering is disabled
    /// (e.g. active filter), so the trailing `Press` on `uid` is still swallowed.
    SelectedOnDown { uid: String },
    Move { x: f32, y: f32, dx: f32, dy: f32, list_top: Option<f32>, geometry: Option<Geometry>, now: f64 },
    Tick { now: f64 },
    Up,
    Cancel,
    Press(Option<String>),
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    None,
    Redraw { wake_after: Option<Duration> },
    Click,
    SwallowClick,
    Commit { blocks: Vec<Block>, intent: Intent },
}

impl State {
    pub fn active(&self) -> bool {
        matches!(self, State::Dragging(_))
    }

    /// Whether a pointer move past the drag slop needs fresh list geometry
    /// (`selectNeedsDragMeasurement`, `tab-group-drag-machine.ts`).
    pub fn needs_geometry(&self, dx: f32, dy: f32) -> bool {
        matches!(self, State::Pending { touch, .. } if dx.hypot(dy) >= slop(*touch))
    }

    pub fn dragging_group(&self, key: &str) -> Option<f32> {
        match self {
            State::Dragging(a) => match &a.source {
                Source::Group { group_key } if group_key == key => Some(a.offset_y),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn dragging_tab(&self, key: &str) -> Option<(f32, Option<LaneShift>)> {
        match self {
            State::Dragging(a) => match &a.source {
                Source::Tab { tab_key, .. } if tab_key == key => Some((a.offset_y, a.shifts.lane_shift)),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn group_shift(&self, key: &str) -> f32 {
        match self {
            State::Dragging(a) => a.shifts.group_shift_y.get(key).copied().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    pub fn header_shift(&self, key: &str) -> f32 {
        match self {
            State::Dragging(a) => a.shifts.header_shift_y.get(key).copied().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    pub fn tab_shift(&self, key: &str) -> f32 {
        match self {
            State::Dragging(a) => a.shifts.tab_shift_y.get(key).copied().unwrap_or(0.0),
            _ => 0.0,
        }
    }

    pub fn indicator(&self) -> Option<&Indicator> {
        match self {
            State::Dragging(a) => a.indicator.as_ref(),
            _ => None,
        }
    }

    pub fn join_group_key(&self) -> Option<&str> {
        match self.indicator() {
            Some(Indicator::JoinGroup { group_key, .. }) => Some(group_key.as_str()),
            _ => None,
        }
    }

    pub fn combine_tab(&self, tab_key: &str) -> Option<(Color, bool)> {
        match self.indicator() {
            Some(Indicator::CombineTab { tab_key: k, color, source_before }) if k == tab_key => Some((*color, *source_before)),
            _ => None,
        }
    }

    pub fn dwell_due(&self) -> Option<f64> {
        match self {
            State::Dragging(a) => match a.combine {
                Combine::Dwelling { due, .. } => Some(due),
                Combine::None | Combine::Armed(_) => None,
            },
            _ => None,
        }
    }
}

pub fn step(state: &mut State, event: Event) -> Effect {
    match (std::mem::take(state), event) {
        (
            State::Idle | State::Dropped | State::Pending { .. } | State::SelectedOnDown { .. },
            Event::Down { source, touch, list_top, selected_on_down },
        ) => {
            *state = State::Pending { source, touch, press_top: list_top, selected_on_down };
            Effect::None
        }
        (
            State::Idle | State::Dropped | State::Pending { .. } | State::SelectedOnDown { .. },
            Event::SelectedOnDown { uid },
        ) => {
            *state = State::SelectedOnDown { uid };
            Effect::None
        }
        (State::Pending { source, touch, press_top, selected_on_down }, Event::Move { x, y, dx, dy, geometry, now, .. }) => {
            if dx.hypot(dy) < slop(touch) {
                *state = State::Pending { source, touch, press_top, selected_on_down };
                return Effect::None;
            }
            let Some(geometry) = geometry else {
                *state = State::Pending { source, touch, press_top, selected_on_down };
                return Effect::None;
            };
            let top = geometry.list_top;
            let press_top = press_top.unwrap_or(top);
            let eff_dy = dy + (press_top - top);
            let content_y = y - top;
            let (next, wake) = start_or_update(source, geometry, press_top, x, content_y, eff_dy, Combine::None, now);
            *state = next;
            Effect::Redraw { wake_after: wake }
        }
        (State::Dragging(active), Event::Move { x, y, dy, list_top, now, .. }) => {
            let Active { source, geometry, press_top, combine, .. } = *active;
            let top = list_top.unwrap_or(geometry.list_top);
            let eff_dy = dy + (press_top - top);
            let content_y = y - top;
            let prev_combine = match combine {
                Combine::Armed(key) if combine_locked(&key, &geometry, x, content_y) => Combine::Armed(key),
                Combine::Armed(_) => Combine::None,
                other => other,
            };
            let (next, wake) = start_or_update(source, geometry, press_top, x, content_y, eff_dy, prev_combine, now);
            *state = next;
            Effect::Redraw { wake_after: wake }
        }
        (State::Dragging(mut active), Event::Tick { now }) => match std::mem::take(&mut active.combine) {
            Combine::Dwelling { target, due } if now < due => {
                let rem = Duration::from_secs_f64((due - now).max(0.005));
                active.combine = Combine::Dwelling { target, due };
                *state = State::Dragging(active);
                Effect::Redraw { wake_after: Some(rem) }
            }
            Combine::Dwelling { target, .. } => {
                let hit = hit::hit_test(&active.source, &active.geometry, active.x, active.content_y, Some(target.as_str()));
                active.combine = Combine::Armed(target);
                active.indicator = hit.indicator;
                active.intent = hit.intent;
                active.shifts = hit.shifts;
                *state = State::Dragging(active);
                Effect::Redraw { wake_after: None }
            }
            other => {
                active.combine = other;
                *state = State::Dragging(active);
                Effect::None
            }
        },
        (State::Dragging(active), Event::Up) => {
            *state = State::Dropped;
            match active.intent {
                Some(intent) => Effect::Commit { blocks: active.geometry.blocks, intent },
                None => Effect::Redraw { wake_after: None },
            }
        }
        (State::Dragging(_), Event::Cancel) => Effect::Redraw { wake_after: None },
        (State::Pending { selected_on_down: Some(uid), .. }, Event::Up) => {
            *state = State::SelectedOnDown { uid };
            Effect::None
        }
        (State::SelectedOnDown { uid }, Event::Up) => {
            *state = State::SelectedOnDown { uid };
            Effect::None
        }
        (State::SelectedOnDown { .. }, Event::Cancel) => Effect::None,
        (
            State::SelectedOnDown { uid: prev } | State::Pending { selected_on_down: Some(prev), .. },
            Event::Press(Some(cur)),
        ) if prev == cur => Effect::SwallowClick,
        (State::SelectedOnDown { .. }, Event::Press(_)) => Effect::Click,
        (State::Idle | State::Pending { .. }, Event::Press(_)) => Effect::Click,
        (State::Dropped, Event::Press(_)) => Effect::SwallowClick,
        (State::Pending { .. }, Event::Up | Event::Cancel) => Effect::None,
        (s, _) => {
            *state = s;
            Effect::None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_or_update(
    source: Source,
    geometry: Geometry,
    press_top: f32,
    x: f32,
    content_y: f32,
    eff_dy: f32,
    prev_combine: Combine,
    now: f64,
) -> (State, Option<Duration>) {
    let offset_y = clamped_offset(&source, &geometry, eff_dy);
    let armed_key = match &prev_combine {
        Combine::Armed(key) => Some(key.as_str()),
        Combine::None | Combine::Dwelling { .. } => None,
    };
    let hit = hit::hit_test(&source, &geometry, x, content_y, armed_key);
    let (combine, wake) = match (prev_combine, hit.dwell_candidate) {
        (Combine::Armed(key), _) => (Combine::Armed(key), None),
        (Combine::Dwelling { target, due }, Some(cand)) if cand == target => {
            let wake = (due > now).then(|| Duration::from_secs_f64((due - now).max(0.005)));
            (Combine::Dwelling { target, due }, wake)
        }
        (_, Some(cand)) => (
            Combine::Dwelling { target: cand, due: now + COMBINE_DWELL_SECS },
            Some(Duration::from_secs_f64(COMBINE_DWELL_SECS)),
        ),
        (_, None) => (Combine::None, None),
    };
    let next = State::Dragging(Box::new(Active {
        source,
        geometry,
        press_top,
        x,
        content_y,
        offset_y,
        combine,
        indicator: hit.indicator,
        intent: hit.intent,
        shifts: hit.shifts,
    }));
    (next, wake)
}

fn combine_locked(armed_key: &str, geometry: &Geometry, x: f32, content_y: f32) -> bool {
    if !geometry.freeform || geometry.is_outdent(x) {
        return false;
    }
    geometry.rows.iter().any(|r| match r {
        StripRow::Tab { tab_key, manual_id: None, top, bottom, .. } if tab_key == armed_key => {
            content_y >= *top - 16.0 && content_y <= *bottom + 16.0
        }
        _ => false,
    })
}

fn clamped_offset(source: &Source, geometry: &Geometry, dy: f32) -> f32 {
    match source {
        Source::Group { group_key } => {
            let Some(block) = geometry.blocks.iter().find(|b| b.is_group(group_key)) else { return dy };
            let first = geometry.blocks.first().map_or(0.0, Block::top);
            let last = geometry.blocks.last().map_or(0.0, Block::bottom);
            dy.clamp(first - block.top() - 4.0, (last - block.bottom() + 14.0).max(0.0)).round()
        }
        Source::Tab { tab_key, .. } => {
            let Some(row) = geometry.rows.iter().find(|r| matches!(r, StripRow::Tab { tab_key: k, .. } if k == tab_key)) else {
                return dy;
            };
            let first = geometry.rows.first().map_or(0.0, StripRow::top);
            let last = geometry.rows.last().map_or(0.0, StripRow::bottom);
            dy.clamp(first - row.top() - 6.0, (last - row.bottom() + 26.0).max(0.0)).round()
        }
    }
}

pub struct Commit {
    pub tabs: Vec<String>,
    pub mode: Mode,
    pub group_order: Vec<String>,
    pub collapsed: BTreeMap<String, bool>,
    pub manual_groups: Vec<ManualGroup>,
    pub manual_assignments: BTreeMap<String, String>,
}

/// Applies any of the 4 drag intents cleanly (`applyVerticalDragCommit`).
pub fn commit(
    all: &[String],
    doc: &Doc,
    blocks: &[Block],
    intent: &Intent,
    new_id: &dyn Fn() -> String,
    format_name: &dyn Fn(usize) -> String,
) -> Commit {
    let mut out = Commit {
        tabs: all.to_vec(),
        mode: doc.mode,
        group_order: doc.group_order.clone(),
        collapsed: doc.collapsed.clone(),
        manual_groups: doc.manual_groups.clone(),
        manual_assignments: doc.manual_assignments.clone(),
    };
    match intent {
        Intent::MoveGroup { group_key, before_block } => {
            let Some(from) = blocks.iter().position(|b| b.is_group(group_key)) else { return out };
            let to = if *before_block > from { before_block - 1 } else { *before_block };
            let mut moved = blocks.to_vec();
            let block = moved.remove(from);
            moved.insert(to.min(moved.len()), block);
            // Borrow each block's keys as a slice: no temporary `Vec` per block.
            let ordered: Vec<String> = moved
                .iter()
                .flat_map(|b| match b {
                    Block::Group { tabs, .. } => tabs.as_slice(),
                    Block::Tab { key, .. } => std::slice::from_ref(key),
                })
                .cloned()
                .collect();
            let rest: Vec<String> = all.iter().filter(|k| !ordered.contains(k)).cloned().collect();
            out.tabs = ordered.into_iter().chain(rest).collect();
            out.group_order = moved
                .iter()
                .filter_map(|b| match b {
                    Block::Group { key, .. } => Some(key.clone()),
                    Block::Tab { .. } => None,
                })
                .collect();
            if out.manual_groups.len() > 1 {
                let rank: rustc_hash::FxHashMap<&str, usize> = out
                    .group_order
                    .iter()
                    .filter_map(|k| k.strip_prefix("manual:"))
                    .enumerate()
                    .map(|(i, id)| (id, i))
                    .collect();
                out.manual_groups.sort_by_key(|g| rank.get(g.id.as_str()).copied().unwrap_or(999));
            }
        }
        Intent::CombineTabs { source_tab, target_tab, source_before } => {
            out.mode = Mode::None;
            let id = new_id();
            let color = next_manual_color(&out.manual_groups);
            let name = format_name(next_manual_number(&out.manual_groups, format_name));
            out.manual_groups.push(ManualGroup { id: id.clone(), name, color });
            out.manual_assignments.insert(target_tab.clone(), id.clone());
            out.manual_assignments.insert(source_tab.clone(), id);
            out.tabs = place_relative(&out.tabs, source_tab, target_tab, *source_before);
            out.manual_groups = prune_empty(&out.manual_groups, &out.manual_assignments);
            out.tabs = canonical_order(&out.tabs, &out.manual_assignments);
        }
        Intent::JoinGroup { tab_key, manual_id, prepend, .. } => {
            out.mode = Mode::None;
            out.manual_assignments.insert(tab_key.clone(), manual_id.clone());
            out.collapsed.insert(format!("manual:{manual_id}"), false);
            let members: Vec<&String> = out
                .tabs
                .iter()
                .filter(|k| *k != tab_key && out.manual_assignments.get(*k).map(String::as_str) == Some(manual_id.as_str()))
                .collect();
            if let Some(anchor) = if *prepend { members.first() } else { members.last() } {
                out.tabs = place_relative(&out.tabs, tab_key, anchor, *prepend);
            }
            out.manual_groups = prune_empty(&out.manual_groups, &out.manual_assignments);
            out.tabs = canonical_order(&out.tabs, &out.manual_assignments);
        }
        Intent::PlaceTab { tab_key, target_manual_id, anchor_tab, before } => {
            if out.mode == Mode::None || !out.manual_groups.is_empty() || target_manual_id.is_some() {
                match target_manual_id {
                    Some(mid) => {
                        out.mode = Mode::None;
                        out.manual_assignments.insert(tab_key.clone(), mid.clone());
                    }
                    None => {
                        out.manual_assignments.remove(tab_key);
                    }
                }
                out.manual_groups = prune_empty(&out.manual_groups, &out.manual_assignments);
            }
            if let Some(anchor) = anchor_tab {
                out.tabs = place_relative(&out.tabs, tab_key, anchor, *before);
            }
            if out.mode == Mode::None && !out.manual_groups.is_empty() {
                out.tabs = canonical_order(&out.tabs, &out.manual_assignments);
            }
        }
    }
    out
}

fn place_relative(keys: &[String], moved: &str, anchor: &str, before: bool) -> Vec<String> {
    if moved == anchor {
        return keys.to_vec();
    }
    let mut out: Vec<String> = keys.iter().filter(|k| k.as_str() != moved).cloned().collect();
    let Some(idx) = out.iter().position(|k| k == anchor) else {
        return keys.to_vec();
    };
    let at = if before { idx } else { idx + 1 };
    out.insert(at.min(out.len()), moved.to_owned());
    out
}
