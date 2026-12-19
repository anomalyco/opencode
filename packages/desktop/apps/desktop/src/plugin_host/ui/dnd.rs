//! Reusable drag-and-drop host nodes (`ui.dragItem`, `ui.dropZone`, contract 1.15) backed by an
//! explicit `DragState` state machine in a registered `opencode_kernel::Slot` and a `PLUGIN_TOP`
//! drop-indicator / live-offset ghost overlay.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rune::{Drag, El, Key, KeyEvent, Live, Phase, Tx, col};
use rune_psychoscript::{Data, NodeArgs, Press};
use rustc_hash::FxHashMap;

use crate::App;
use crate::plugin_host::cx;

mod ghost;
mod machine;

pub(in crate::plugin_host) use ghost::overlay as overlay_impl;

pub(crate) fn overlay(app: &App, p: &crate::palette::Pal) -> Vec<rune::El> {
    crate::plugin_host::runtime::engine::ready(app).map_or_else(Vec::new, |e| (e.dnd_overlay)(app, p))
}
use machine::{DragDropEffect, DragEffect, DragEvent, DragOverEffect, DragState, DropPlacement, OverZone, step};

const GHOST_OFFSET_X: f32 = 12.0;
const GHOST_OFFSET_Y: f32 = 10.0;

/// Kernel slot holding this window's plugin drag-and-drop runtime state.
pub(crate) static DRAG: opencode_kernel::Slot<DragRuntime> = opencode_kernel::Slot::new();

struct ZoneEntry {
    plugin: Rc<str>,
    surface: String,
    group: String,
    disabled: bool,
    /// Drawn window-point rect populated via `El::drawn_rect_into` so `Feedback::Quiet` and
    /// `live_width`/`live_height` panel slides never strand hit-testing on a stale `on_layout_tx`.
    drawn: Live<[f32; 4]>,
    /// Weak handle tied to the element's unmount closure so evicted surfaces/zones drop out of
    /// hit-testing without waiting for another render of that surface.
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
    // Zone keys are host-built `{plugin}:{surface}:{key}` strings: trusted internal keys, Fx hashed.
    zones: RefCell<FxHashMap<String, ZoneEntry>>,
}

impl Default for DragRuntime {
    fn default() -> Self {
        Self {
            state: RefCell::new(DragState::Idle),
            visual_gen: 0,
            ghost_offset: Live::new([0.0, 0.0]),
            active_end: RefCell::new(None),
            zones: RefCell::new(FxHashMap::default()),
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
            if entry.disabled || entry.alive.upgrade().is_none() || entry.plugin.as_ref() != plugin || entry.group != group {
                continue;
            }
            let rect @ [rx, ry, rw, rh] = entry.drawn.get();
            if rw <= 0.0 || rh <= 0.0 || px < rx || px > rx + rw || py < ry || py > ry + rh {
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
                best = Some((area, OverZone { zone_key: zone_key.clone(), rect, placement, local: [px - rx, py - ry] }));
            }
        }
        best.map(|(_, hit)| hit)
    }
}

/// The `pick`ed callback of drop zone `zone_key`, if it is still registered.
fn zone_callback(app: &App, zone_key: &str, pick: impl FnOnce(&ZoneEntry) -> Option<Press>) -> Option<Press> {
    app.kernel.slots.untracked(&DRAG).zones.borrow().get(zone_key).and_then(pick)
}

fn point(name: &'static str, v: f32) -> (&'static str, Data) {
    (name, Data::Number(f64::from(v)))
}

fn run_effects(app: &mut App, effects: Vec<DragEffect>, on_start: Option<&Press>, on_end: Option<&Press>, tx: &mut Tx) {
    for effect in effects {
        match effect {
            DragEffect::Start { group, data, pointer } => {
                if let Some(cb) = on_start {
                    let args = vec![("group", Data::String(group)), ("data", Data::String(data)), point("x", pointer[0]), point("y", pointer[1])];
                    cb.run(app, tx, args);
                }
            }
            DragEffect::Over(over) => {
                let DragOverEffect { zone_key, group, data, placement, local } = *over;
                if let Some(cb) = zone_callback(app, &zone_key, |z| z.on_drag_over.clone()) {
                    let placement = ("placement", Data::String(placement.as_str().to_owned()));
                    let args = vec![("data", Data::String(data)), ("group", Data::String(group)), placement, point("x", local[0]), point("y", local[1])];
                    cb.run(app, tx, args);
                }
            }
            DragEffect::Drop(drop) => {
                let DragDropEffect { zone_key, group, data, placement } = *drop;
                if let Some(cb) = zone_callback(app, &zone_key, |z| z.on_drop.clone()) {
                    let placement = ("placement", Data::String(placement.as_str().to_owned()));
                    cb.run(app, tx, vec![("data", Data::String(data)), ("group", Data::String(group)), placement]);
                }
            }
            DragEffect::End { group, data, cancelled } => {
                let fallback = app.kernel.slots.untracked(&DRAG).active_end.borrow_mut().take();
                if let Some(cb) = on_end.or(fallback.as_ref()) {
                    cb.run(app, tx, vec![("group", Data::String(group)), ("data", Data::String(data)), ("cancelled", Data::Bool(cancelled))]);
                }
            }
        }
    }
}

/// Bumps the overlay's visual generation so the drop indicator and ghost redraw.
fn bump_visual(app: &mut App) {
    let rt = app.kernel.slots.get_mut(&DRAG);
    rt.visual_gen = rt.visual_gen.wrapping_add(1);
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
                let (plugin, group, data, label) = (plugin.clone(), group.clone(), data.clone(), label.clone());
                (step(&mut rt.state.borrow_mut(), DragEvent::Press { plugin, group, data, label, pointer }), false)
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
            bump_visual(app);
        }
        if visual_changed || !effects.is_empty() {
            tx.instant();
        } else {
            tx.live_only();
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
            let fkey = [&*plugin, ":", surf.as_str(), ":", ukey.as_str()].concat();
            keys.push(fkey.clone());
            (surf.clone(), ukey, fkey)
        }
        None => {
            let ukey = raw_key.unwrap_or_else(|| "drop-zone".to_owned());
            let fkey = [&*plugin, "::", ukey.as_str()].concat();
            (String::new(), ukey, fkey)
        }
    });

    let live_token = Rc::new(());
    let drawn = cx::with_app(|app| {
        let rt = app.kernel.slots.untracked(&DRAG);
        let mut zones = rt.zones.borrow_mut();
        zones.retain(|k, z| k == &full_key || z.alive.upgrade().is_some());
        let prev_rect = zones.get(&full_key).map_or([0.0; 4], |z| z.drawn.get());
        let drawn = Live::new(prev_rect);
        let entry = ZoneEntry { plugin, surface, group, disabled, drawn: drawn.clone(), alive: Rc::downgrade(&live_token), on_drag_over, on_drop };
        zones.insert(full_key, entry);
        drawn
    });

    let mut out = col().key(user_key).children(std::mem::take(&mut a.children));
    if let Some(drawn) = drawn {
        let unmount_drawn = drawn.clone();
        out = out.drawn_rect_into(&drawn).on_unmount(move |_: &mut App, tx: &mut Tx| {
            let _alive = &live_token;
            unmount_drawn.store_quiet([0.0; 4]);
            tx.live_only();
        });
    }
    Ok(out)
}

/// Cancels an active or armed plugin drag on Escape and releases pointer capture.
pub(crate) fn on_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::plugin_host::runtime::engine::ready(app).is_some_and(|e| (e.dnd_on_key)(app, ev, tx))
}

pub(in crate::plugin_host) fn on_key_impl(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Escape {
        return false;
    }
    let (was_dragging, effects) = {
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
        (dragging, eff)
    };
    tx.cancel_pointer();
    if was_dragging {
        bump_visual(app);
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
            drop(step(&mut state, DragEvent::ClearPlugin(Rc::from(plugin))));
            dragging
        } else {
            false
        }
    };
    if was_dragging {
        bump_visual(app);
    }
}
