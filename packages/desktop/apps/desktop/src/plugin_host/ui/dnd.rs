//! Reusable drag-and-drop host nodes (`ui.dragItem`, `ui.dropZone`, contract 1.15) backed by an
//! explicit `DragState` state machine in a registered `opencode_kernel::Slot` and a `PLUGIN_TOP`
//! drop-indicator / live-offset ghost overlay.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use rune::{Drag, El, Icon, Key, KeyEvent, Live, Phase, TextStyle, Tx, col, el, icon as rune_icon, row, text};
use rune_psychoscript::{Data, NodeArgs, Press};
use session_view::palette::Elevate as _;

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::cx;

/// Minimum pointer travel (logical points) before `Armed` transitions to `Dragging`.
const DRAG_THRESHOLD: f32 = 4.0;
const GHOST_OFFSET_X: f32 = 12.0;
const GHOST_OFFSET_Y: f32 = 10.0;

static DRAG_GRIP_ICON: Icon = Icon {
    name: "plugin-drag-grip",
    view: 16.0,
    body: r#"<circle cx="6" cy="4.5" r="1.1" fill="currentColor"/><circle cx="10" cy="4.5" r="1.1" fill="currentColor"/><circle cx="6" cy="8" r="1.1" fill="currentColor"/><circle cx="10" cy="8" r="1.1" fill="currentColor"/><circle cx="6" cy="11.5" r="1.1" fill="currentColor"/><circle cx="10" cy="11.5" r="1.1" fill="currentColor"/>"#,
};

/// Kernel slot holding this window's plugin drag-and-drop runtime state.
pub(crate) static DRAG: opencode_kernel::Slot<DragRuntime> = opencode_kernel::Slot::new();

/// Drop placement relative to the hovered `ui.dropZone`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DropPlacement {
    Before,
    Inside,
    After,
}

impl DropPlacement {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Before => "before",
            Self::Inside => "inside",
            Self::After => "after",
        }
    }
}

/// Active drop zone hit under the pointer during a drag.
#[derive(Clone, Debug, PartialEq)]
pub struct OverZone {
    pub zone_key: String,
    pub rect: [f32; 4],
    pub placement: DropPlacement,
    pub local: [f32; 2],
}

/// Boxed payload for [`DragState::Armed`].
#[derive(Clone, Debug, PartialEq)]
pub struct ArmedDrag {
    pub plugin: Rc<str>,
    pub group: String,
    pub data: String,
    pub label: Option<String>,
    pub origin: [f32; 2],
}

/// Boxed payload for [`DragState::Dragging`].
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveDrag {
    pub plugin: Rc<str>,
    pub group: String,
    pub data: String,
    pub label: Option<String>,
    pub over_zone: Option<OverZone>,
}

/// Explicit drag-and-drop state machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum DragState {
    #[default]
    Idle,
    /// Pointer pressed on a `ui.dragItem`; becomes `Dragging` once moved past `DRAG_THRESHOLD`.
    Armed(Box<ArmedDrag>),
    /// Active drag in progress.
    Dragging(Box<ActiveDrag>),
}

impl DragState {
    fn plugin(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Armed(a) => Some(a.plugin.as_ref()),
            Self::Dragging(d) => Some(d.plugin.as_ref()),
        }
    }

    pub fn is_dragging(&self) -> bool {
        matches!(self, Self::Dragging(_))
    }

    fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    fn visual_key(&self) -> Option<(Option<&str>, Option<DropPlacement>)> {
        match self {
            Self::Dragging(d) => Some((
                d.over_zone.as_ref().map(|z| z.zone_key.as_str()),
                d.over_zone.as_ref().map(|z| z.placement),
            )),
            Self::Idle | Self::Armed(_) => None,
        }
    }
}

/// Input events for [`step`].
pub enum DragEvent {
    Press {
        plugin: Rc<str>,
        group: String,
        data: String,
        label: Option<String>,
        pointer: [f32; 2],
    },
    Move {
        pointer: [f32; 2],
        hit: Option<OverZone>,
    },
    Release {
        cancelled: bool,
    },
    Cancel,
    ClearPlugin(Rc<str>),
}

/// Boxed payload for [`DragEffect::Over`].
pub struct DragOverEffect {
    pub zone_key: String,
    pub group: String,
    pub data: String,
    pub placement: DropPlacement,
    pub local: [f32; 2],
}

/// Boxed payload for [`DragEffect::Drop`].
pub struct DragDropEffect {
    pub zone_key: String,
    pub group: String,
    pub data: String,
    pub placement: DropPlacement,
}

/// Effects returned by [`step`] for the caller to run.
pub enum DragEffect {
    Start {
        group: String,
        data: String,
        pointer: [f32; 2],
    },
    Over(Box<DragOverEffect>),
    Drop(Box<DragDropEffect>),
    End {
        group: String,
        data: String,
        cancelled: bool,
    },
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<DragState>() <= 16);
    assert!(std::mem::size_of::<DragEffect>() <= 64);
};

/// Pure transition function for [`DragState`].
pub fn step(state: &mut DragState, event: DragEvent) -> Vec<DragEffect> {
    let mut effects = Vec::new();
    match event {
        DragEvent::Press { plugin, group, data, label, pointer } => {
            *state = DragState::Armed(Box::new(ArmedDrag { plugin, group, data, label, origin: pointer }));
        }
        DragEvent::Move { pointer, hit } => match state {
            DragState::Armed(armed) => {
                let dx = pointer[0] - armed.origin[0];
                let dy = pointer[1] - armed.origin[1];
                if dx * dx + dy * dy >= DRAG_THRESHOLD * DRAG_THRESHOLD {
                    let DragState::Armed(armed) = std::mem::take(state) else { unreachable!() };
                    let ArmedDrag { plugin, group, data, label, .. } = *armed;
                    effects.push(DragEffect::Start { group: group.clone(), data: data.clone(), pointer });
                    if let Some(ref z) = hit {
                        effects.push(DragEffect::Over(Box::new(DragOverEffect {
                            zone_key: z.zone_key.clone(),
                            group: group.clone(),
                            data: data.clone(),
                            placement: z.placement,
                            local: z.local,
                        })));
                    }
                    *state = DragState::Dragging(Box::new(ActiveDrag { plugin, group, data, label, over_zone: hit }));
                }
            }
            DragState::Dragging(drag) => {
                let changed_target = match (&drag.over_zone, &hit) {
                    (Some(a), Some(b)) => a.zone_key != b.zone_key || a.placement != b.placement,
                    (None, Some(_)) => true,
                    _ => false,
                };
                drag.over_zone = hit.clone();
                if changed_target && let Some(z) = hit {
                    effects.push(DragEffect::Over(Box::new(DragOverEffect {
                        zone_key: z.zone_key,
                        group: drag.group.clone(),
                        data: drag.data.clone(),
                        placement: z.placement,
                        local: z.local,
                    })));
                }
            }
            DragState::Idle => {}
        },
        DragEvent::Release { cancelled } => {
            let prev = std::mem::take(state);
            if let DragState::Dragging(drag) = prev {
                let ActiveDrag { group, data, over_zone, .. } = *drag;
                if !cancelled && let Some(z) = over_zone {
                    effects.push(DragEffect::Drop(Box::new(DragDropEffect {
                        zone_key: z.zone_key,
                        group: group.clone(),
                        data: data.clone(),
                        placement: z.placement,
                    })));
                }
                effects.push(DragEffect::End { group, data, cancelled });
            }
        }
        DragEvent::Cancel => {
            let prev = std::mem::take(state);
            if let DragState::Dragging(drag) = prev {
                let ActiveDrag { group, data, .. } = *drag;
                effects.push(DragEffect::End { group, data, cancelled: true });
            }
        }
        DragEvent::ClearPlugin(id) => {
            if state.plugin() == Some(id.as_ref()) {
                *state = DragState::Idle;
            }
        }
    }
    effects
}

struct ZoneEntry {
    plugin: Rc<str>,
    surface: String,
    group: String,
    disabled: bool,
    rect: Option<[f32; 4]>,
    /// Weak handle tied to the mounted `El`'s layout closure so unmounted surfaces/zones drop out
    /// of hit-testing immediately without waiting for another render of that surface.
    alive: Weak<()>,
    on_drag_over: Option<Press>,
    on_drop: Option<Press>,
}

thread_local! {
    static RENDERING_ZONES: RefCell<Option<(String, u32, Vec<String>)>> = const { RefCell::new(None) };
}

/// RAII guard tracking which `ui.dropZone` keys rendered during one plugin surface render,
/// pruning unmounted zones from that surface once the render executes.
pub(crate) struct DndSurfaceGuard {
    prev: Option<Option<(String, u32, Vec<String>)>>,
}

impl DndSurfaceGuard {
    pub(crate) fn finish(mut self, app: &App, plugin: &Rc<str>, surface: &str, executed: bool) {
        let prev = self.prev.take().flatten();
        let seen = RENDERING_ZONES.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), prev));
        if !executed {
            return;
        }
        let kept = seen.map(|(_, _, keys)| keys).unwrap_or_default();
        app.kernel.slots.untracked(&DRAG).zones.borrow_mut().retain(|k, z| {
            !(z.plugin == *plugin && z.surface == surface && !kept.iter().any(|x| x == k))
        });
    }
}

impl Drop for DndSurfaceGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            RENDERING_ZONES.with(|slot| *slot.borrow_mut() = prev);
        }
    }
}

/// Begins tracking `ui.dropZone` keys drawn during a plugin surface render.
pub(crate) fn begin_surface_render(surface: &str) -> DndSurfaceGuard {
    let prev = RENDERING_ZONES.with(|slot| slot.borrow_mut().replace((surface.to_owned(), 0, Vec::new())));
    DndSurfaceGuard { prev: Some(prev) }
}

pub(crate) struct DragRuntime {
    /// Explicit state machine kept inside `RefCell` so `Armed` and same-zone `Move` updates
    /// never dirty the tracked slot; `visual_gen` bumps only on overlay-visible transitions.
    state: RefCell<DragState>,
    visual_gen: u64,
    ghost_offset: Live<[f32; 2]>,
    active_end: RefCell<Option<Press>>,
    zones: RefCell<HashMap<String, ZoneEntry>>,
}

impl Default for DragRuntime {
    fn default() -> Self {
        Self {
            state: RefCell::new(DragState::Idle),
            visual_gen: 0,
            ghost_offset: Live::new([0.0, 0.0]),
            active_end: RefCell::new(None),
            zones: RefCell::new(HashMap::new()),
        }
    }
}

impl DragRuntime {
    /// Hit-tests only drop zones belonging to the same `plugin` and `group`.
    fn hit_test(&self, plugin: &str, group: &str, pointer: [f32; 2]) -> Option<OverZone> {
        let zones = self.zones.borrow();
        let [px, py] = pointer;
        let mut best: Option<(f32, OverZone)> = None;
        for (zone_key, entry) in zones.iter() {
            if entry.disabled
                || entry.alive.upgrade().is_none()
                || entry.plugin.as_ref() != plugin
                || entry.group != group
            {
                continue;
            }
            let Some(rect) = entry.rect else { continue };
            let [rx, ry, rw, rh] = rect;
            if rw <= 0.0 || rh <= 0.0 {
                continue;
            }
            if px < rx || px > rx + rw || py < ry || py > ry + rh {
                continue;
            }
            let rel_y = (py - ry) / rh;
            let placement = if rel_y < 0.25 {
                DropPlacement::Before
            } else if rel_y > 0.75 {
                DropPlacement::After
            } else {
                DropPlacement::Inside
            };
            let area = rw * rh;
            if best.as_ref().is_none_or(|(best_area, _)| area < *best_area) {
                best = Some((
                    area,
                    OverZone {
                        zone_key: zone_key.clone(),
                        rect,
                        placement,
                        local: [px - rx, py - ry],
                    },
                ));
            }
        }
        best.map(|(_, hit)| hit)
    }
}

fn run_effects(
    app: &mut App,
    effects: Vec<DragEffect>,
    on_start: Option<&Press>,
    on_end: Option<&Press>,
    tx: &mut Tx,
) {
    for effect in effects {
        match effect {
            DragEffect::Start { group, data, pointer } => {
                if let Some(cb) = on_start {
                    cb.run(
                        app,
                        tx,
                        vec![
                            ("group", Data::String(group)),
                            ("data", Data::String(data)),
                            ("x", Data::Number(f64::from(pointer[0]))),
                            ("y", Data::Number(f64::from(pointer[1]))),
                        ],
                    );
                }
            }
            DragEffect::Over(over) => {
                let DragOverEffect { zone_key, group, data, placement, local } = *over;
                let cb = app
                    .kernel
                    .slots
                    .untracked(&DRAG)
                    .zones
                    .borrow()
                    .get(&zone_key)
                    .and_then(|z| z.on_drag_over.clone());
                if let Some(cb) = cb {
                    cb.run(
                        app,
                        tx,
                        vec![
                            ("data", Data::String(data)),
                            ("group", Data::String(group)),
                            ("placement", Data::String(placement.as_str().to_owned())),
                            ("x", Data::Number(f64::from(local[0]))),
                            ("y", Data::Number(f64::from(local[1]))),
                        ],
                    );
                }
            }
            DragEffect::Drop(drop) => {
                let DragDropEffect { zone_key, group, data, placement } = *drop;
                let cb = app
                    .kernel
                    .slots
                    .untracked(&DRAG)
                    .zones
                    .borrow()
                    .get(&zone_key)
                    .and_then(|z| z.on_drop.clone());
                if let Some(cb) = cb {
                    cb.run(
                        app,
                        tx,
                        vec![
                            ("data", Data::String(data)),
                            ("group", Data::String(group)),
                            ("placement", Data::String(placement.as_str().to_owned())),
                        ],
                    );
                }
            }
            DragEffect::End { group, data, cancelled } => {
                let fallback = app.kernel.slots.untracked(&DRAG).active_end.borrow_mut().take();
                if let Some(cb) = on_end.or(fallback.as_ref()) {
                    cb.run(
                        app,
                        tx,
                        vec![
                            ("group", Data::String(group)),
                            ("data", Data::String(data)),
                            ("cancelled", Data::Bool(cancelled)),
                        ],
                    );
                }
            }
        }
    }
}

/// `ui.dragItem({ key, group, data, label?, disabled?, onDragStart?, onDragEnd? }, children)`.
pub(crate) fn drag_item(a: &mut NodeArgs) -> Result<El, String> {
    let group = a.string("group").unwrap_or_default().to_owned();
    let data = a.string("data").unwrap_or_default().to_owned();
    let label = a.string("label").filter(|s| !s.is_empty()).map(str::to_owned);
    let user_key = a.string("key").map(str::to_owned);
    let disabled = a.flag("disabled");
    let on_start = a.press_later("onDragStart");
    let on_end = a.press_later("onDragEnd");
    let plugin: Rc<str> = cx::rendering().unwrap_or_else(|| Rc::from("plugin"));

    let mut out = col().children(std::mem::take(&mut a.children));
    if let Some(k) = user_key {
        out = out.key(k);
    }
    if disabled || group.is_empty() {
        return Ok(out);
    }
    out = out.on_drag(move |app: &mut App, d: &mut Drag, tx: &mut Tx| {
        let pointer = d.window_point();
        let (effects, visual_changed) = match d.phase {
            Phase::Down => {
                let rt = app.kernel.slots.untracked(&DRAG);
                *rt.active_end.borrow_mut() = on_end.clone();
                let eff = step(
                    &mut rt.state.borrow_mut(),
                    DragEvent::Press {
                        plugin: plugin.clone(),
                        group: group.clone(),
                        data: data.clone(),
                        label: label.clone(),
                        pointer,
                    },
                );
                (eff, false)
            }
            Phase::Move => {
                let rt = app.kernel.slots.untracked(&DRAG);
                let hit = rt.hit_test(&plugin, &group, pointer);
                let mut state = rt.state.borrow_mut();
                let before = state.visual_key().map(|(k, p)| (k.map(str::to_owned), p));
                let eff = step(&mut state, DragEvent::Move { pointer, hit });
                let after = state.visual_key().map(|(k, p)| (k.map(str::to_owned), p));
                if state.is_dragging() {
                    rt.ghost_offset.set([pointer[0] + GHOST_OFFSET_X, pointer[1] + GHOST_OFFSET_Y]);
                }
                (eff, before != after)
            }
            Phase::Up => {
                let rt = app.kernel.slots.untracked(&DRAG);
                let mut state = rt.state.borrow_mut();
                let was_dragging = state.is_dragging();
                let eff = step(&mut state, DragEvent::Release { cancelled: d.cancelled() });
                if !was_dragging {
                    *rt.active_end.borrow_mut() = None;
                }
                (eff, was_dragging)
            }
        };
        if visual_changed {
            let rt = app.kernel.slots.get_mut(&DRAG);
            rt.visual_gen = rt.visual_gen.wrapping_add(1);
            tx.instant();
        } else if effects.is_empty() {
            tx.live_only();
        } else {
            tx.instant();
        }
        if !effects.is_empty() {
            run_effects(app, effects, on_start.as_ref(), on_end.as_ref(), tx);
        }
    });
    Ok(out)
}

/// `ui.dropZone({ key, group, disabled?, onDragOver?, onDrop? }, children)`.
pub(crate) fn drop_zone(a: &mut NodeArgs) -> Result<El, String> {
    let group = a.string("group").unwrap_or_default().to_owned();
    let disabled = a.flag("disabled");
    let on_drag_over = a.press_later("onDragOver");
    let on_drop = a.press_later("onDrop");
    let plugin: Rc<str> = cx::rendering().unwrap_or_else(|| Rc::from("plugin"));
    let raw_key = a.string("key").map(str::to_owned);
    let (surface, user_key, full_key) = RENDERING_ZONES.with(|slot| match &mut *slot.borrow_mut() {
        Some((surf, seq, keys)) => {
            let ukey = raw_key.unwrap_or_else(|| {
                let n = *seq;
                *seq = n.wrapping_add(1);
                format!("drop-zone-{n}")
            });
            let fkey = format!("{plugin}:{surf}:{ukey}");
            keys.push(fkey.clone());
            (surf.clone(), ukey, fkey)
        }
        None => {
            let ukey = raw_key.unwrap_or_else(|| "drop-zone".to_owned());
            let fkey = format!("{plugin}::{ukey}");
            (String::new(), ukey, fkey)
        }
    });

    let live_token = Rc::new(());
    cx::with_app(|app| {
        let rt = app.kernel.slots.untracked(&DRAG);
        let mut zones = rt.zones.borrow_mut();
        zones.retain(|k, z| k == &full_key || z.alive.upgrade().is_some());
        let prev_rect = zones.get(&full_key).and_then(|z| z.rect);
        zones.insert(
            full_key.clone(),
            ZoneEntry {
                plugin: plugin.clone(),
                surface,
                group: group.clone(),
                disabled,
                rect: prev_rect,
                alive: Rc::downgrade(&live_token),
                on_drag_over,
                on_drop,
            },
        );
    });

    let layout_key = full_key;
    let out = col()
        .key(user_key)
        .children(std::mem::take(&mut a.children))
        .on_layout_tx(move |app: &mut App, rect, tx: &mut Tx| {
            let _alive = &live_token;
            if let Some(entry) = app.kernel.slots.untracked(&DRAG).zones.borrow_mut().get_mut(&layout_key) {
                entry.rect = Some(rect);
            }
            tx.live_only();
        });
    Ok(out)
}

/// Cancels an active or armed plugin drag on Escape and releases pointer capture.
pub(crate) fn on_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape {
        return false;
    }
    let (was_active, was_dragging, effects) = {
        let rt = app.kernel.slots.untracked(&DRAG);
        let mut state = rt.state.borrow_mut();
        if state.is_idle() {
            return false;
        }
        let dragging = state.is_dragging();
        let eff = step(&mut state, DragEvent::Cancel);
        if !dragging {
            *rt.active_end.borrow_mut() = None;
        }
        (true, dragging, eff)
    };
    if !was_active {
        return false;
    }
    tx.cancel_pointer();
    if was_dragging {
        let rt = app.kernel.slots.get_mut(&DRAG);
        rt.visual_gen = rt.visual_gen.wrapping_add(1);
        tx.instant();
    }
    if !effects.is_empty() {
        run_effects(app, effects, None, None, tx);
    }
    was_dragging
}

/// Cleans up drag state and drop zones owned by `plugin` on stop or hot-reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    let was_dragging = {
        let rt = app.kernel.slots.untracked(&DRAG);
        rt.zones.borrow_mut().retain(|_, z| z.plugin.as_ref() != plugin);
        let mut state = rt.state.borrow_mut();
        if state.plugin() == Some(plugin) {
            let dragging = state.is_dragging();
            *rt.active_end.borrow_mut() = None;
            let _ = step(&mut state, DragEvent::ClearPlugin(Rc::from(plugin)));
            dragging
        } else {
            false
        }
    };
    if was_dragging {
        let rt = app.kernel.slots.get_mut(&DRAG);
        rt.visual_gen = rt.visual_gen.wrapping_add(1);
    }
}

/// Renders the drop-zone placement indicator and subtle live-offset drag ghost in `PLUGIN_TOP`.
pub(crate) fn overlay(app: &App, p: &Pal) -> Vec<El> {
    let rt = app.kernel.slots.get(&DRAG);
    let state = rt.state.borrow();
    let DragState::Dragging(drag) = &*state else {
        return Vec::new();
    };
    let ActiveDrag { label, over_zone, .. } = drag.as_ref();
    let mut out = Vec::new();
    if let Some(z) = over_zone {
        let [rx, ry, rw, rh] = z.rect;
        let indicator = match z.placement {
            DropPlacement::Before => el()
                .key("plugin-dnd-indicator")
                .absolute(rx, (ry - 1.0).max(0.0))
                .size(rw.max(4.0), 2.0)
                .radius(1.0)
                .fill(p.bg_accent)
                .inert()
                .unmirrored()
                .a11y_hidden(),
            DropPlacement::After => el()
                .key("plugin-dnd-indicator")
                .absolute(rx, (ry + rh - 1.0).max(0.0))
                .size(rw.max(4.0), 2.0)
                .radius(1.0)
                .fill(p.bg_accent)
                .inert()
                .unmirrored()
                .a11y_hidden(),
            DropPlacement::Inside => el()
                .key("plugin-dnd-indicator")
                .absolute(rx, ry)
                .size(rw.max(4.0), rh.max(4.0))
                .radius(6.0)
                .fill(p.selection)
                .border(1.5, p.bg_accent)
                .inert()
                .unmirrored()
                .a11y_hidden(),
        };
        out.push(indicator);
    }

    let mut ghost = row()
        .key("plugin-dnd-ghost")
        .absolute(0.0, 0.0)
        .paint_contained_self()
        .live_offset(&rt.ghost_offset)
        .h(26.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .fill(p.layer1.alpha(0.94))
        .elevate(p.floating)
        .inert()
        .unmirrored()
        .a11y_hidden()
        .child(rune_icon(&DRAG_GRIP_ICON, 14.0).color(p.icon_muted));
    if let Some(raw_label) = label {
        let shown: String = if raw_label.chars().count() > 28 {
            let mut s: String = raw_label.chars().take(27).collect();
            s.push('\u{2026}');
            s
        } else {
            raw_label.clone()
        };
        ghost = ghost.child(text(shown).font(TextStyle::new(12.0, 500.0).lh(16.0)).color(p.text).single_line());
    }
    out.push(ghost);
    out
}
