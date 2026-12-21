//! Reusable drag-and-drop host nodes (`ui.dragItem`, `ui.dropZone`, contract 1.15) backed by an
//! explicit `DragState` state machine in a registered `opencode_kernel::Slot` and a `PLUGIN_TOP`
//! drop-indicator / live-offset ghost overlay.

// `deny` instead of `forbid`: `split` uses `#[rune::split]` which expands `#[allow(unsafe_code)]`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use rune::{Drag, DragPayload, El, Key, KeyEvent, Live, Phase, Pick, Picked, Tx, col};
use rune_psychoscript::{Data, NodeArgs, Press};
use rustc_hash::FxHashMap;

use crate::App;
use crate::plugin_host::cx;

mod ghost;
mod machine;
mod split;

pub(in crate::plugin_host) fn overlay_impl(app: &App, p: &crate::palette::Pal) -> Vec<rune::El> { split::overlay(app, p) }

pub(crate) fn overlay(app: &App, p: &crate::palette::Pal) -> Vec<rune::El> {
    crate::plugin_host::runtime::engine::ready(app).map_or_else(Vec::new, |e| (e.dnd_overlay)(app, p))
}
use machine::{DragDropEffect, DragEffect, DragEvent, DragOverEffect, DragState, DropPlacement, OverZone, step};

const GHOST_OFFSET_X: f32 = 12.0;
const GHOST_OFFSET_Y: f32 = 10.0;
/// Bounded scratch caps for the active-render `RENDERING_ZONES` stack (reused, not a cache).
const MAX_POOLED_ZONE_FRAMES: usize = 4;
const MAX_POOLED_SURFACE_CAP: usize = 256;
const MAX_POOLED_KEYS_CAP: usize = 64;
const PRUNE_SET_THRESHOLD: usize = 8;

#[derive(Clone)]
struct DragItem { plugin: Rc<str>, group: String, data: String, label: Option<String>, on_start: Option<Press>, on_end: Option<Press> }

#[derive(Clone, Copy)]
struct DragInput { phase: Phase, pointer: [f32; 2], cancelled: bool }

/// Marker attached via `El::data` to enabled `ui.dropZone` nodes so native Rune picking resolves
/// only live, ancestor-clipped, non-inert, modal-allowed drop zones in paint order.
struct DropZoneTag(Arc<str>);

/// Registers a `ui.dropZone` in Rune's `drop_hits` list without accepting OS file drops or typed
/// in-app `DragPayload` drags (ordinary pointer hits are unaffected and ancestor drop targets
/// remain reachable; note `top_drop_or_hit` still lets it occlude an overlapping sibling drop
/// target painted behind it).
fn reject_app_payload(_: &App, _: &DragPayload) -> bool {
    false
}

fn is_ancestor_or_self(ancestor: &str, descendant: &str) -> bool {
    ancestor == descendant
        || descendant.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('/'))
}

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

struct RenderZoneFrame { surface: String, seq: u32, keys: Vec<String> }
struct RenderZoneStack { frames: Vec<RenderZoneFrame>, depth: usize }

impl RenderZoneStack {
    const fn new() -> Self { Self { frames: Vec::new(), depth: 0 } }

    fn push(&mut self, surface: &str) -> usize {
        let idx = self.depth;
        if let Some(f) = self.frames.get_mut(idx) {
            f.surface.clear(); f.surface.push_str(surface); f.seq = 0; f.keys.clear();
        } else {
            self.frames.push(RenderZoneFrame { surface: surface.to_owned(), seq: 0, keys: Vec::new() });
        }
        self.depth = idx + 1;
        self.depth
    }
    fn active_mut(&mut self) -> Option<&mut RenderZoneFrame> { self.frames.get_mut(self.depth.checked_sub(1)?) }
    fn pop_to(&mut self, target: usize) {
        while self.depth > target {
            self.depth -= 1;
            if let Some(f) = self.frames.get_mut(self.depth) {
                f.seq = 0; f.surface.clear(); f.keys.clear();
                if f.surface.capacity() > MAX_POOLED_SURFACE_CAP { f.surface.shrink_to(MAX_POOLED_SURFACE_CAP); }
                if f.keys.capacity() > MAX_POOLED_KEYS_CAP { f.keys.shrink_to(MAX_POOLED_KEYS_CAP); }
            }
        }
        let keep = self.depth.saturating_add(MAX_POOLED_ZONE_FRAMES);
        if self.frames.len() > keep {
            self.frames.truncate(keep);
            if self.frames.capacity() > keep.saturating_mul(2) { self.frames.shrink_to(keep); }
        }
    }
}

thread_local! {
    static RENDERING_ZONES: RefCell<RenderZoneStack> = const { RefCell::new(RenderZoneStack::new()) };
}

fn prune_surface_zones(app: &App, plugin: &Rc<str>, surface: &str, kept: &[String]) {
    let Some(rt) = app.kernel.slots.try_untracked(&DRAG) else { return };
    if rt.zones.borrow().is_empty() { return; }
    let mut zones = rt.zones.borrow_mut();
    if kept.len() > PRUNE_SET_THRESHOLD && zones.len() > PRUNE_SET_THRESHOLD {
        // Drop-zone keys include plugin-supplied strings; keep default SipHash `HashSet`.
        let kept_set: HashSet<&str> = kept.iter().map(String::as_str).collect();
        zones.retain(|k, z| !(z.plugin == *plugin && z.surface == surface && !kept_set.contains(k.as_str())));
    } else {
        zones.retain(|k, z| !(z.plugin == *plugin && z.surface == surface && !kept.iter().any(|x| x == k)));
    }
}

/// RAII guard tracking which `ui.dropZone` keys rendered during one plugin surface render,
/// pruning unmounted zones from that surface once the render executes.
pub(crate) struct DndSurfaceGuard { depth: usize }

impl DndSurfaceGuard {
    pub(crate) fn finish(mut self, app: &App, plugin: &Rc<str>, surface: &str, executed: bool) {
        let Some(idx) = std::mem::take(&mut self.depth).checked_sub(1) else { return };
        let mut kept = RENDERING_ZONES.with_borrow_mut(|stack| {
            let take = executed && stack.depth > idx;
            let keys = take.then(|| stack.frames.get_mut(idx)).flatten().map_or_else(Vec::new, |f| std::mem::take(&mut f.keys));
            stack.pop_to(idx);
            keys
        });
        if !executed { return; }
        prune_surface_zones(app, plugin, surface, &kept);
        if kept.capacity() > 0 {
            kept.clear();
            if kept.capacity() > MAX_POOLED_KEYS_CAP { kept.shrink_to(MAX_POOLED_KEYS_CAP); }
            RENDERING_ZONES.with_borrow_mut(|stack| {
                if stack.depth <= idx && let Some(spare) = stack.frames.get_mut(idx) && spare.keys.capacity() == 0 {
                    spare.keys = kept;
                }
            });
        }
    }
}

impl Drop for DndSurfaceGuard {
    fn drop(&mut self) {
        if let Some(idx) = std::mem::take(&mut self.depth).checked_sub(1) { RENDERING_ZONES.with_borrow_mut(|s| s.pop_to(idx)); }
    }
}

/// Begins tracking `ui.dropZone` keys drawn during a plugin surface render.
pub(crate) fn begin_surface_render(surface: &str) -> DndSurfaceGuard {
    DndSurfaceGuard { depth: RENDERING_ZONES.with_borrow_mut(|stack| stack.push(surface)) }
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
    /// Resolves the innermost `ui.dropZone` matching `(plugin, group)` along `top`'s ancestor
    /// chain from Rune's native `drop_hits` stack (already filtered by ancestor clipping, `inert`,
    /// `hidden`, `opacity`, exiting state, and active modal scope).
    fn pick_zone(&self, top: &str, drops: &[Picked], plugin: &str, group: &str, pointer: [f32; 2]) -> Option<OverZone> {
        let zones = self.zones.borrow();
        let [px, py] = pointer;
        for item in drops {
            if !is_ancestor_or_self(item.path(), top) {
                continue;
            }
            let Some(tag) = item.data::<DropZoneTag>() else { continue };
            let zone_key = tag.0.as_ref();
            let Some(entry) = zones.get(zone_key) else { continue };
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
            return Some(OverZone { zone_key: zone_key.to_owned(), rect, placement, local: [px - rx, py - ry] });
        }
        None
    }
}

/// The `pick`ed callback of drop zone `zone_key`, if it is still registered, live, and enabled.
fn zone_callback(app: &App, zone_key: &str, pick: impl FnOnce(&ZoneEntry) -> Option<Press>) -> Option<Press> {
    app.kernel
        .slots
        .try_untracked(&DRAG)?
        .zones
        .borrow()
        .get(zone_key)
        .filter(|z| !z.disabled && z.alive.upgrade().is_some())
        .and_then(pick)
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
                let fallback = app.kernel.slots.try_untracked(&DRAG).and_then(|rt| rt.active_end.borrow_mut().take());
                if let Some(cb) = on_end.or(fallback.as_ref()) {
                    cb.run(app, tx, vec![("group", Data::String(group)), ("data", Data::String(data)), ("cancelled", Data::Bool(cancelled))]);
                }
            }
        }
    }
}

/// Bumps the overlay's visual generation so the drop indicator and ghost redraw.
fn bump_visual(app: &mut App) { if let Some(rt) = app.kernel.slots.try_get_mut(&DRAG) { rt.visual_gen = rt.visual_gen.wrapping_add(1); } }

fn finish_step(app: &mut App, effects: Vec<DragEffect>, visual_changed: bool, on_start: Option<&Press>, on_end: Option<&Press>, tx: &mut Tx) {
    if visual_changed {
        bump_visual(app);
    }
    if visual_changed || !effects.is_empty() {
        tx.instant();
    } else {
        tx.live_only();
    }
    if !effects.is_empty() {
        run_effects(app, effects, on_start, on_end, tx);
    }
}

fn apply_move(app: &mut App, pointer: [f32; 2], hit: Option<OverZone>, on_start: Option<&Press>, on_end: Option<&Press>, tx: &mut Tx) {
    let (effects, visual_changed) = {
        let Some(rt) = app.kernel.slots.try_untracked(&DRAG) else { tx.live_only(); return };
        let mut state = rt.state.borrow_mut();
        let before = state.visual_key().map(|(k, p)| (k.map(str::to_owned), p));
        let eff = step(&mut state, DragEvent::Move { pointer, hit });
        let after = state.visual_key().map(|(k, p)| (k.map(str::to_owned), p));
        if state.is_dragging() {
            rt.ghost_offset.set([pointer[0] + GHOST_OFFSET_X, pointer[1] + GHOST_OFFSET_Y]);
        }
        (eff, before != after)
    };
    finish_step(app, effects, visual_changed, on_start, on_end, tx);
}

fn apply_release(app: &mut App, cancelled: bool, hit: Option<OverZone>, on_end: Option<&Press>, tx: &mut Tx) {
    let (effects, visual_changed) = {
        let Some(rt) = app.kernel.slots.try_untracked(&DRAG) else { tx.live_only(); return };
        let mut state = rt.state.borrow_mut();
        let was_dragging = state.is_dragging();
        let eff = step(&mut state, DragEvent::Release { cancelled, hit });
        if !was_dragging {
            *rt.active_end.borrow_mut() = None;
        }
        (eff, was_dragging)
    };
    finish_step(app, effects, visual_changed, None, on_end, tx);
}

/// Queries Rune's topmost interactive/drop-target hit and drop-target stack at `pointer` in FIFO
/// order right after this handler (before the frame's commit), matching `drop_hit_chain` so
/// interactive/drop-target sibling overlays, modals, `inert`, and ancestor clips are respected
/// (passive non-interactive layers remain pointer-pass-through per `Pick::interactive`).
fn pick_drop_zone(
    tx: &mut Tx,
    pointer: [f32; 2],
    plugin: Rc<str>,
    group: String,
    finish: impl FnOnce(&mut App, Option<OverZone>, &mut Tx) + 'static,
) {
    tx.live_only();
    let top_path: Rc<Cell<Option<String>>> = Rc::new(Cell::new(None));
    let top_slot = Rc::clone(&top_path);
    tx.element_at_with(
        pointer[0],
        pointer[1],
        Pick::new().interactive(true).drop_targets(true),
        move |_: &mut App, top: Option<Picked>, tx: &mut Tx| {
            if let Some(top) = top
                && top.data::<DropZoneTag>().is_some()
            {
                top_slot.set(Some(top.path().to_owned()));
            }
            tx.live_only();
        },
    );
    tx.elements_at_with(
        pointer[0],
        pointer[1],
        Pick::new().drop_targets(true),
        move |app: &mut App, drops: Vec<Picked>, tx: &mut Tx| {
            let hit = top_path.take().and_then(|top| {
                app.kernel.slots.try_untracked(&DRAG)?.pick_zone(&top, &drops, &plugin, &group, pointer)
            });
            finish(app, hit, tx);
        },
    );
}

fn handle_drag_impl(app: &mut App, item: &DragItem, input: DragInput, tx: &mut Tx) {
    let pointer = input.pointer;
    match input.phase {
        Phase::Down => {
            let effects = {
                let rt = app.kernel.slots.get_or_default_untracked(&DRAG);
                *rt.active_end.borrow_mut() = item.on_end.clone();
                let (plugin, group, data, label) = (item.plugin.clone(), item.group.clone(), item.data.clone(), item.label.clone());
                step(&mut rt.state.borrow_mut(), DragEvent::Press { plugin, group, data, label, pointer })
            };
            finish_step(app, effects, false, item.on_start.as_ref(), item.on_end.as_ref(), tx);
        }
        Phase::Move => {
            let (wants_hit, has_zones) = app.kernel.slots.try_untracked(&DRAG)
                .map_or((false, false), |rt| (rt.state.borrow().wants_hit_test(pointer), !rt.zones.borrow().is_empty()));
            if !wants_hit { tx.live_only(); } else if !has_zones {
                apply_move(app, pointer, None, item.on_start.as_ref(), item.on_end.as_ref(), tx);
            } else {
                let (on_start, on_end) = (item.on_start.clone(), item.on_end.clone());
                pick_drop_zone(tx, pointer, item.plugin.clone(), item.group.clone(), move |app, hit, tx| {
                    apply_move(app, pointer, hit, on_start.as_ref(), on_end.as_ref(), tx);
                });
            }
        }
        Phase::Up => {
            let revalidate = !input.cancelled && app.kernel.slots.try_untracked(&DRAG)
                .is_some_and(|rt| rt.state.borrow().is_dragging() && !rt.zones.borrow().is_empty());
            if !revalidate { apply_release(app, input.cancelled, None, item.on_end.as_ref(), tx); } else {
                let on_end = item.on_end.clone();
                pick_drop_zone(tx, pointer, item.plugin.clone(), item.group.clone(), move |app, hit, tx| {
                    apply_release(app, false, hit, on_end.as_ref(), tx);
                });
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
    let item = DragItem { plugin, group, data, label, on_start, on_end };
    out = out.on_drag(move |app: &mut App, d: &mut Drag, tx: &mut Tx| {
        let cancelled = matches!(d.phase, Phase::Up) && d.cancelled();
        split::on_drag(app, &item, DragInput { phase: d.phase, pointer: d.window_point(), cancelled }, tx);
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
    let (surface, user_key, full_key) = RENDERING_ZONES.with_borrow_mut(|stack| match stack.active_mut() {
        Some(frame) => {
            let ukey = raw_key.unwrap_or_else(|| {
                let n = frame.seq;
                frame.seq = n.wrapping_add(1);
                format!("drop-zone-{n}")
            });
            let fkey = [&*plugin, ":", frame.surface.as_str(), ":", ukey.as_str()].concat();
            frame.keys.push(fkey.clone());
            (frame.surface.clone(), ukey, fkey)
        }
        None => {
            let ukey = raw_key.unwrap_or_else(|| "drop-zone".to_owned());
            let fkey = [&*plugin, "::", ukey.as_str()].concat();
            (String::new(), ukey, fkey)
        }
    });

    let live_token = Rc::new(());
    let interactive = !disabled && !group.is_empty();
    let reg = cx::with_app(|app| {
        // `DRAG` is seeded by `PluginHostFeature::register`; return `None` if absent (`&App` only).
        let rt = app.kernel.slots.try_untracked(&DRAG)?;
        let mut zones = rt.zones.borrow_mut();
        zones.retain(|k, z| k == &full_key || z.alive.upgrade().is_some());
        let prev_rect = zones.get(&full_key).map_or([0.0; 4], |z| z.drawn.get());
        let drawn = Live::new(prev_rect);
        let tag = interactive.then(|| Arc::<str>::from(full_key.as_str()));
        let entry = ZoneEntry { plugin, surface, group, disabled, drawn: drawn.clone(), alive: Rc::downgrade(&live_token), on_drag_over, on_drop };
        zones.insert(full_key, entry);
        Some((drawn, tag))
    }).flatten();

    let mut out = col().key(user_key).children(std::mem::take(&mut a.children));
    if let Some((drawn, tag)) = reg {
        let unmount_drawn = drawn.clone();
        out = out.drawn_rect_into(&drawn).on_unmount(move |_: &mut App, tx: &mut Tx| {
            let _alive = &live_token;
            unmount_drawn.store_quiet([0.0; 4]);
            tx.live_only();
        });
        if let Some(tag) = tag {
            out = out.data(DropZoneTag(tag)).accepts_payload::<App>(reject_app_payload);
        }
    }
    Ok(out)
}

/// Cancels an active or armed plugin drag on Escape and releases pointer capture.
pub(crate) fn on_key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::plugin_host::runtime::engine::ready(app).is_some_and(|e| (e.dnd_on_key)(app, ev, tx))
}

pub(in crate::plugin_host) fn on_key_impl(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool { ev.key == Key::Escape && split::on_key(app, tx) }

fn on_key_drag_impl(app: &mut App, tx: &mut Tx) -> bool {
    let (was_dragging, effects) = {
        let Some(rt) = app.kernel.slots.try_untracked(&DRAG) else { return false };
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
    if let Some(rt) = app.kernel.slots.try_untracked(&DRAG) {
        let has_zones = !rt.zones.borrow().is_empty();
        if has_zones { rt.zones.borrow_mut().retain(|_, z| z.plugin.as_ref() != plugin); }
    }
    split::clear_plugin(app, plugin);
}

fn clear_plugin_drag_impl(app: &mut App, plugin: &str) {
    let was_dragging = {
        let Some(rt) = app.kernel.slots.try_untracked(&DRAG) else { return };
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
