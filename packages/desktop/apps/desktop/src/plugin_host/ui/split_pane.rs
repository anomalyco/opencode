//! Resizable `ui.splitPane(props, { first, second })` host node (contract 1.15).
//!
//! Divider dragging is governed by an explicit `SplitDragState` state machine stored in a
//! registered `opencode_kernel::Slot`, with pointer drag and `Shift+Arrow` keyboard resize
//! clamped cleanly to `[minSize, maxSize]`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{Color, Cursor, Drag, El, Key, KeyEvent, Live, Phase, Tx, col, el, row};
use rune_psychoscript::{Data, NodeArgs};

use crate::App;
use crate::palette::{Pal, pal};
use crate::plugin_host::cx;

const DEFAULT_SIZE: f32 = 240.0;
const DEFAULT_MIN_SIZE: f32 = 80.0;
const KEY_STEP: f32 = 16.0;
const HANDLE_THICKNESS: f32 = 6.0;
/// Continuous 1 pt layout step while dragging a `ui.splitPane` divider so Taffy flex resizes
/// panes and reflows text softly on every pixel (sub-pixel moves `< 1 pt` stay GPU `live_offset`).
const LAYOUT_STEP_PX: f32 = 1.0;
/// Coarse 32 pt bucket step for firing the JS `onResize` callback during active drags; endpoint
/// hits (`minSize`/`maxSize`) and `Phase::Up` always flush the exact final size.
const RESIZE_CALLBACK_BUCKET_PX: f32 = 32.0;
/// Upper bound on cached per-divider `SplitLive` handles (never evicts the actively dragged key).
const MAX_SPLIT_LIVE: usize = 128;

/// Kernel slot holding this window's plugin `ui.splitPane` runtime state.
pub(crate) static SPLIT_PANE: opencode_kernel::Slot<SplitPaneRuntime> = opencode_kernel::Slot::new();

thread_local! {
    /// Per-render sequence counter for unkeyed `ui.splitPane` calls within one surface.
    static RENDER_SEQ: RefCell<Option<u32>> = const { RefCell::new(None) };
}

/// Resets the unkeyed `ui.splitPane` render counter for a surface render.
pub(crate) struct SplitSurfaceGuard {
    prev: Option<Option<u32>>,
}

impl Drop for SplitSurfaceGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.prev.take() {
            RENDER_SEQ.with(|s| *s.borrow_mut() = prev);
        }
    }
}

pub(crate) fn begin_surface_render() -> SplitSurfaceGuard {
    let prev = RENDER_SEQ.with(|s| s.borrow_mut().replace(0));
    SplitSurfaceGuard { prev: Some(prev) }
}

fn next_unkeyed_suffix() -> String {
    RENDER_SEQ.with(|s| match &mut *s.borrow_mut() {
        Some(n) => {
            let cur = *n;
            *n = cur.wrapping_add(1);
            format!("split-pane-{cur}")
        }
        None => "split-pane".to_owned(),
    })
}

/// Orientation of a split pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SplitDir {
    Horizontal,
    Vertical,
}

/// Explicit state machine for dragging a `ui.splitPane` divider.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SplitDragState {
    #[default]
    Idle,
    Dragging {
        plugin: Rc<str>,
        key: String,
        dir: SplitDir,
        start_size: f32,
        min_size: f32,
        max_size: f32,
        current: f32,
    },
}

impl SplitDragState {
    fn plugin(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Dragging { plugin, .. } => Some(plugin.as_ref()),
        }
    }

    fn dragging_key(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Dragging { key, .. } => Some(key.as_str()),
        }
    }

    fn preview_size(&self, delta: f32) -> Option<f32> {
        let Self::Dragging { start_size, min_size, max_size, .. } = self else {
            return None;
        };
        let next = (*start_size + delta).clamp(*min_size, *max_size);
        next.is_finite().then_some(next)
    }

    fn hit_bound(&self, next: f32, prev: f32) -> bool {
        let Self::Dragging { min_size, max_size, .. } = self else {
            return false;
        };
        (next <= *min_size && prev > *min_size) || (next >= *max_size && prev < *max_size)
    }

    fn should_commit_layout(&self, next: f32) -> bool {
        let Self::Dragging { current, .. } = self else {
            return false;
        };
        if (next - *current).abs() < 0.25 {
            return false;
        }
        self.hit_bound(next, *current) || (next - *current).abs() >= LAYOUT_STEP_PX
    }

    fn should_emit_callback(&self, next: f32, last_emitted: Option<f32>) -> bool {
        let Self::Dragging { start_size, .. } = self else {
            return false;
        };
        let baseline = last_emitted.unwrap_or(*start_size);
        if (next - baseline).abs() < 0.25 {
            return false;
        }
        self.hit_bound(next, baseline)
            || (next / RESIZE_CALLBACK_BUCKET_PX).floor() != (baseline / RESIZE_CALLBACK_BUCKET_PX).floor()
    }
}

/// Input events for [`step`].
pub enum SplitDragEvent {
    Down {
        plugin: Rc<str>,
        key: String,
        dir: SplitDir,
        start_size: f32,
        min_size: f32,
        max_size: f32,
    },
    Move {
        delta: f32,
    },
    Up {
        cancelled: bool,
    },
    ClearPlugin(Rc<str>),
}

/// Effects returned by [`step`].
#[derive(Clone, Debug, PartialEq)]
pub enum SplitDragEffect {
    None,
    Resize { key: String, size: f32 },
    Restore { key: String, size: f32 },
}

/// Pure transition function for [`SplitDragState`].
pub fn step(state: &mut SplitDragState, event: SplitDragEvent) -> SplitDragEffect {
    match event {
        SplitDragEvent::Down { plugin, key, dir, start_size, min_size, max_size } => {
            let clamped = start_size.clamp(min_size, max_size.max(min_size));
            *state = SplitDragState::Dragging {
                plugin,
                key,
                dir,
                start_size: clamped,
                min_size,
                max_size: max_size.max(min_size),
                current: clamped,
            };
            SplitDragEffect::None
        }
        SplitDragEvent::Move { delta } => {
            let SplitDragState::Dragging { key, start_size, min_size, max_size, current, .. } = state else {
                return SplitDragEffect::None;
            };
            let next = (*start_size + delta).clamp(*min_size, *max_size);
            if (next - *current).abs() < 0.25 {
                return SplitDragEffect::None;
            }
            *current = next;
            SplitDragEffect::Resize { key: key.clone(), size: next }
        }
        SplitDragEvent::Up { cancelled } => {
            let prev = std::mem::take(state);
            match prev {
                SplitDragState::Dragging { key, start_size, .. } if cancelled => {
                    SplitDragEffect::Restore { key, size: start_size }
                }
                _ => SplitDragEffect::None,
            }
        }
        SplitDragEvent::ClearPlugin(id) => {
            if state.plugin() == Some(id.as_ref()) {
                *state = SplitDragState::Idle;
            }
            SplitDragEffect::None
        }
    }
}

/// User-dragged/keyboard size paired with the controlled `size` prop bit pattern that was active
/// when the user moved the divider. If the plugin later passes a different controlled `size` prop,
/// the controlled prop takes precedence and sticks until the user drags again.
#[derive(Clone, Copy, Debug)]
struct StoredSize {
    size: f32,
    prop_bits: Option<u32>,
}

/// GPU-latched live handles for one `ui.splitPane` divider: `rule_color` and sub-pixel
/// (`< LAYOUT_STEP_PX`) `offset` updates stay `live_only()` with zero view rebuild, while
/// `dep_version` updates Taffy layout every `LAYOUT_STEP_PX` (1 pt) and `onResize` is throttled
/// to `RESIZE_CALLBACK_BUCKET_PX` (32 pt) with an exact flush on `Phase::Up`.
#[derive(Clone)]
struct SplitLive {
    offset: Live<[f32; 2]>,
    rule_color: Live<Color>,
}

fn vis_offset(dir: SplitDir, rtl: bool, delta_size: f32) -> [f32; 2] {
    match dir {
        SplitDir::Horizontal => [if rtl { -delta_size } else { delta_size }, 0.0],
        SplitDir::Vertical => [0.0, delta_size],
    }
}

#[derive(Default)]
pub(crate) struct SplitPaneRuntime {
    pub drag: RefCell<SplitDragState>,
    drag_rtl: Cell<bool>,
    /// Last laid-out first-pane size for the active drag so `live.offset` tracks `pending_size`
    /// relative to the committed bucket width.
    drag_laid: Cell<f32>,
    /// Sub-pixel pointer target deferred until the next `LAYOUT_STEP_PX` move or `Phase::Up`.
    pending_size: Cell<Option<f32>>,
    /// Whether the active drag committed at least one layout size update.
    drag_committed: Cell<bool>,
    /// Whether the active drag emitted at least one JS `onResize` callback.
    drag_cb_committed: Cell<bool>,
    /// Controlled `size` prop bit pattern captured on `Phase::Down`.
    drag_start_prop: Cell<Option<u32>>,
    /// Last size emitted to `onResize` during the active drag (filters rounded controlled echoes).
    drag_last_emitted: Cell<Option<f32>>,
    /// Bumped only when a drag ends after an external mid-drag controlled `size` change so
    /// `dep_version` invalidates the cached surface even when `sizes` had no entry.
    sync_gen: Cell<u64>,
    sizes: RefCell<HashMap<String, StoredSize>>,
    extents: RefCell<HashMap<String, f32>>,
    live: RefCell<HashMap<String, SplitLive>>,
}

impl SplitPaneRuntime {
    fn live_size(&self, full_key: &str, prop_size: Option<f32>, is_drag: bool) -> f32 {
        let prop_bits = prop_size.map(f32::to_bits);
        let mut sizes = self.sizes.borrow_mut();
        if let Some(stored) = sizes.get(full_key).copied() {
            if is_drag || prop_bits.is_none() || stored.prop_bits == prop_bits {
                return stored.size;
            }
            // Controlled prop diverged from the drag baseline: clear the stale drag override so
            // returning to the prior controlled `size` later honors the prop instead of snapping back.
            sizes.remove(full_key);
        }
        prop_size.unwrap_or(DEFAULT_SIZE)
    }

    fn live_for(&self, full_key: &str, muted: Color) -> SplitLive {
        let mut map = self.live.borrow_mut();
        if let Some(existing) = map.get(full_key) {
            return existing.clone();
        }
        if map.len() >= MAX_SPLIT_LIVE {
            let active = self.drag.borrow().dragging_key().map(str::to_owned);
            map.retain(|k, _| active.as_deref() == Some(k.as_str()));
        }
        let lv = SplitLive {
            offset: Live::new([0.0, 0.0]),
            rule_color: Live::new(muted),
        };
        map.insert(full_key.to_owned(), lv.clone());
        lv
    }

    fn reset_drag_meta(&self) {
        self.pending_size.set(None);
        self.drag_committed.set(false);
        self.drag_cb_committed.set(false);
        self.drag_start_prop.set(None);
        self.drag_last_emitted.set(None);
    }

    fn external_prop_changed(&self, prop_size: Option<f32>, prop_bits: Option<u32>) -> bool {
        if prop_bits == self.drag_start_prop.get() {
            return false;
        }
        match (prop_size, self.drag_last_emitted.get()) {
            (Some(p), Some(emitted)) => (p - emitted).abs() >= 1.0,
            _ => true,
        }
    }
}

/// Dependency version for `Dep::SplitPane(full_key)`. Untracked on the global `SPLIT_PANE` slot:
/// every enclosing `region_with` hashes its scoped plugin surfaces' deps in its input tuple, so
/// committing one divider only invalidates the surface that owns `full_key`.
pub(crate) fn dep_version(app: &App, full_key: &str) -> u64 {
    let rt = app.kernel.slots.untracked(&SPLIT_PANE);
    let mut h = DefaultHasher::new();
    rt.sizes.borrow().get(full_key).map(|s| (s.size.to_bits(), s.prop_bits)).hash(&mut h);
    rt.sync_gen.get().hash(&mut h);
    h.finish()
}

/// Cleans up split-pane state owned by `plugin` on stop or hot-reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    let prefix = format!("{plugin}:");
    let rt = app.kernel.slots.untracked(&SPLIT_PANE);
    let is_dragging_plugin = rt.drag.borrow().plugin() == Some(plugin);
    if is_dragging_plugin {
        rt.reset_drag_meta();
        let _ = step(&mut rt.drag.borrow_mut(), SplitDragEvent::ClearPlugin(Rc::from(plugin)));
    }
    rt.extents.borrow_mut().retain(|k, _| !k.starts_with(&prefix));
    rt.sizes.borrow_mut().retain(|k, _| !k.starts_with(&prefix));
    let mut live = rt.live.borrow_mut();
    for (k, lv) in live.iter() {
        if k.starts_with(&prefix) {
            lv.offset.snap([0.0, 0.0]);
        }
    }
    live.retain(|k, _| !k.starts_with(&prefix));
}

fn effective_bounds(app: &App, full_key: &str, min_size: f32, max_prop: Option<f32>) -> (f32, f32) {
    let min_s = min_size.max(24.0);
    let extent = app.kernel.slots.untracked(&SPLIT_PANE).extents.borrow().get(full_key).copied();
    let avail_max = extent.map(|e| (e - min_s - HANDLE_THICKNESS).max(min_s));
    let max_s = match (max_prop, avail_max) {
        (Some(m), Some(a)) => m.min(a).max(min_s),
        (Some(m), None) => m.max(min_s),
        (None, Some(a)) => a,
        (None, None) => 4096.0_f32.max(min_s),
    };
    (min_s, max_s)
}

fn finite_f32(a: &NodeArgs, name: &str) -> Option<f32> {
    a.number(name).filter(|n| n.is_finite()).map(|n| n as f32).filter(|v| v.is_finite())
}

/// `ui.splitPane({ key, dir?, size?, minSize?, maxSize?, onResize? }, { first, second })`.
pub(crate) fn node(a: &mut NodeArgs) -> Result<El, String> {
    let dir = match a.string("dir") {
        Some("vertical") => SplitDir::Vertical,
        Some("horizontal") | None => SplitDir::Horizontal,
        Some(other) => return Err(format!("ui.splitPane dir must be horizontal or vertical, got {other:?}")),
    };
    let min_size = finite_f32(a, "minSize").unwrap_or(DEFAULT_MIN_SIZE).max(24.0);
    let max_prop = finite_f32(a, "maxSize");
    let prop_size = finite_f32(a, "size");
    let prop_bits = prop_size.map(f32::to_bits);
    let on_resize = a.press_later("onResize");
    let user_key = a.string("key").map(str::to_owned).unwrap_or_else(next_unkeyed_suffix);
    let plugin: Rc<str> = cx::rendering().unwrap_or_else(|| Rc::from("plugin"));
    let surface = super::tooltip::current_surface();
    let full_key = format!("{plugin}:{surface}:{user_key}");

    let first = if a.children.is_empty() { el() } else { a.children.remove(0) };
    let second = if a.children.is_empty() { el() } else { a.children.remove(0) };

    cx::read(cx::Dep::SplitPane(full_key.clone()));

    let p: Pal = *pal(a.dark());
    let muted_color = p.border_muted;
    let focus_color = p.v2.border_focus;

    let (current_size, dragging, live) = cx::with_app(|app| {
        let rt = app.kernel.slots.untracked(&SPLIT_PANE);
        let (min_s, max_s) = effective_bounds(app, &full_key, min_size, max_prop);
        let active_drag = match &*rt.drag.borrow() {
            SplitDragState::Dragging { key, current, dir: d_dir, .. } if key == &full_key => {
                Some((*current, *d_dir))
            }
            _ => None,
        };
        let lv = rt.live_for(&full_key, muted_color);
        if let Some((current, d_dir)) = active_drag {
            let laid = current.clamp(min_s, max_s);
            rt.drag_laid.set(laid);
            let live_target = rt.pending_size.get().unwrap_or(current).clamp(min_s, max_s);
            lv.rule_color.snap(focus_color);
            lv.offset.snap(vis_offset(d_dir, rt.drag_rtl.get(), live_target - laid));
            (laid, true, Some(lv))
        } else {
            lv.rule_color.snap(muted_color);
            lv.offset.snap([0.0, 0.0]);
            let raw = rt.live_size(&full_key, prop_size, false);
            (raw.clamp(min_s, max_s), false, Some(lv))
        }
    })
    .unwrap_or((prop_size.unwrap_or(DEFAULT_SIZE).max(min_size), false, None));

    // Keep static fill at `muted_color` when `live_fill` is attached so debug `live_only`
    // self-checks never see a static color diff while dragging; `lv.rule_color` owns the live tint.
    let rule_color = if live.is_none() && dragging { focus_color } else { muted_color };

    let first_pane = match dir {
        SplitDir::Horizontal => col().key("split-first").w(current_size).h_full().min_w(0.0).min_h(0.0).paint_contained_self().child(first),
        SplitDir::Vertical => col().key("split-first").h(current_size).w_full().min_w(0.0).min_h(0.0).paint_contained_self().child(first),
    };
    let second_pane = col().key("split-second").grow(1.0).shrink().min_w(0.0).min_h(0.0).paint_contained_self().child(second);

    let drag_key = full_key.clone();
    let drag_plugin = plugin.clone();
    let drag_cb = on_resize.clone();
    let key_key = full_key.clone();
    let key_cb = on_resize;

    let mut rule = match dir {
        SplitDir::Horizontal => el().w(1.0).h_full().fill(rule_color),
        SplitDir::Vertical => el().h(1.0).w_full().fill(rule_color),
    };
    if let Some(lv) = &live {
        rule = rule.live_fill(&lv.rule_color);
    }

    let mut divider = match dir {
        SplitDir::Horizontal => row()
            .key(format!("{user_key}-divider"))
            .w(HANDLE_THICKNESS)
            .h_full()
            .center()
            .child(rule),
        SplitDir::Vertical => col()
            .key(format!("{user_key}-divider"))
            .h(HANDLE_THICKNESS)
            .w_full()
            .center()
            .child(rule),
    };
    if let Some(lv) = &live {
        divider = divider.live_offset(&lv.offset);
    }

    divider = divider
        .paint_order(1)
        .role("separator")
        .focusable(true)
        .cursor(if dir == SplitDir::Horizontal { Cursor::ResizeColumn } else { Cursor::ResizeRow })
        .on_drag(move |app: &mut App, d: &mut Drag, tx: &mut Tx| {
            let rt = app.kernel.slots.untracked(&SPLIT_PANE);
            match d.phase {
                Phase::Down => {
                    let (min_s, max_s) = effective_bounds(app, &drag_key, min_size, max_prop);
                    let start = rt.live_size(&drag_key, prop_size, false).clamp(min_s, max_s);
                    rt.reset_drag_meta();
                    rt.drag_rtl.set(d.direction() == rune::Direction::Rtl);
                    rt.drag_laid.set(start);
                    rt.drag_start_prop.set(prop_bits);
                    let _ = step(
                        &mut rt.drag.borrow_mut(),
                        SplitDragEvent::Down {
                            plugin: drag_plugin.clone(),
                            key: drag_key.clone(),
                            dir,
                            start_size: start,
                            min_size: min_s,
                            max_size: max_s,
                        },
                    );
                    let lv = rt.live_for(&drag_key, muted_color);
                    lv.rule_color.snap(focus_color);
                    lv.offset.snap([0.0, 0.0]);
                    tx.live_only();
                }
                Phase::Move => {
                    let rtl = d.direction() == rune::Direction::Rtl;
                    let delta = match dir {
                        SplitDir::Horizontal => if rtl { -d.dx } else { d.dx },
                        SplitDir::Vertical => d.dy,
                    };
                    rt.drag_rtl.set(rtl);
                    let (effect, emit_cb, sub_offset) = {
                        let mut drag = rt.drag.borrow_mut();
                        if drag.dragging_key() != Some(drag_key.as_str()) {
                            return tx.live_only();
                        }
                        let Some(next) = drag.preview_size(delta) else {
                            return tx.live_only();
                        };
                        if drag.should_commit_layout(next) {
                            let emit = drag_cb.is_some() && drag.should_emit_callback(next, rt.drag_last_emitted.get());
                            (step(&mut drag, SplitDragEvent::Move { delta }), emit, None)
                        } else {
                            let laid = rt.drag_laid.get();
                            let pending = ((next - laid).abs() >= 0.25).then_some(next);
                            rt.pending_size.set(pending);
                            let off = pending.map_or([0.0, 0.0], |p| vis_offset(dir, rtl, p - laid));
                            (SplitDragEffect::None, false, Some(off))
                        }
                    };
                    if let SplitDragEffect::Resize { key, size } = effect {
                        rt.pending_size.set(None);
                        rt.drag_laid.set(size);
                        rt.drag_committed.set(true);
                        if let Some(lv) = rt.live.borrow().get(&drag_key) {
                            lv.offset.snap([0.0, 0.0]);
                        }
                        rt.sizes.borrow_mut().insert(key, StoredSize { size, prop_bits });
                        tx.instant();
                        if emit_cb && let Some(cb) = &drag_cb {
                            rt.drag_cb_committed.set(true);
                            rt.drag_last_emitted.set(Some(size));
                            cb.run(app, tx, vec![("size", Data::Number(f64::from(size)))]);
                        }
                    } else {
                        if let Some(off) = sub_offset
                            && let Some(lv) = rt.live.borrow().get(&drag_key)
                        {
                            lv.offset.snap(off);
                        }
                        tx.live_only();
                    }
                }
                Phase::Up => {
                    let start_if_key = match &*rt.drag.borrow() {
                        SplitDragState::Dragging { key, start_size, .. } if key == &drag_key => Some(*start_size),
                        _ => None,
                    };
                    let was_key = start_if_key.is_some();
                    let pending = rt.pending_size.take();
                    let had_commit = rt.drag_committed.get();
                    let had_cb_commit = rt.drag_cb_committed.get();
                    let last_emitted = rt.drag_last_emitted.get();
                    let prop_changed = was_key && rt.external_prop_changed(prop_size, prop_bits);
                    rt.reset_drag_meta();
                    let effect = step(&mut rt.drag.borrow_mut(), SplitDragEvent::Up { cancelled: d.cancelled() });
                    if let Some(lv) = rt.live.borrow().get(&drag_key) {
                        lv.offset.snap([0.0, 0.0]);
                        lv.rule_color.snap(muted_color);
                    }
                    match effect {
                        SplitDragEffect::Restore { key, size } => {
                            if prop_changed {
                                rt.sizes.borrow_mut().remove(&key);
                                rt.sync_gen.set(rt.sync_gen.get().wrapping_add(1));
                                tx.instant();
                            } else if had_commit {
                                rt.sizes.borrow_mut().insert(key, StoredSize { size, prop_bits });
                                tx.instant();
                                if had_cb_commit && let Some(cb) = &drag_cb {
                                    cb.run(app, tx, vec![("size", Data::Number(f64::from(size)))]);
                                }
                            } else {
                                tx.live_only();
                            }
                        }
                        SplitDragEffect::None => {
                            let final_size = pending
                                .filter(|&s| was_key && (s - rt.drag_laid.get()).abs() >= 0.25);
                            let released = final_size.unwrap_or_else(|| rt.drag_laid.get());
                            let moved = start_if_key.is_some_and(|st| (released - st).abs() >= 0.25);
                            let need_cb = was_key
                                && (moved || had_cb_commit)
                                && last_emitted.is_none_or(|e| (released - e).abs() >= 0.25);
                            if let Some(size) = final_size {
                                rt.sizes.borrow_mut().insert(drag_key.clone(), StoredSize { size, prop_bits });
                                tx.instant();
                                if need_cb && let Some(cb) = &drag_cb {
                                    cb.run(app, tx, vec![("size", Data::Number(f64::from(size)))]);
                                }
                            } else if need_cb && let Some(cb) = &drag_cb {
                                tx.instant();
                                cb.run(app, tx, vec![("size", Data::Number(f64::from(released)))]);
                            } else if prop_changed {
                                rt.sizes.borrow_mut().remove(&drag_key);
                                rt.sync_gen.set(rt.sync_gen.get().wrapping_add(1));
                                tx.instant();
                            } else {
                                tx.live_only();
                            }
                        }
                        SplitDragEffect::Resize { .. } => tx.live_only(),
                    }
                }
            }
        })
        .on_key(move |app: &mut App, ev: &KeyEvent, tx: &mut Tx| {
            if !ev.mods.shift || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
                return false;
            }
            let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
            let step_delta = match (dir, &ev.key) {
                (SplitDir::Horizontal, Key::Left) => if rtl { KEY_STEP } else { -KEY_STEP },
                (SplitDir::Horizontal, Key::Right) => if rtl { -KEY_STEP } else { KEY_STEP },
                (SplitDir::Vertical, Key::Up) => -KEY_STEP,
                (SplitDir::Vertical, Key::Down) => KEY_STEP,
                _ => return false,
            };
            let (min_s, max_s) = effective_bounds(app, &key_key, min_size, max_prop);
            let rt = app.kernel.slots.untracked(&SPLIT_PANE);
            let cur = rt.live_size(&key_key, prop_size, false).clamp(min_s, max_s);
            let next = (cur + step_delta).clamp(min_s, max_s);
            if (next - cur).abs() < 0.01 {
                tx.live_only();
                return true;
            }
            rt.sizes.borrow_mut().insert(key_key.clone(), StoredSize { size: next, prop_bits });
            tx.instant();
            if let Some(cb) = &key_cb {
                cb.run(app, tx, vec![("size", Data::Number(f64::from(next)))]);
            }
            true
        });

    let layout_key = full_key;
    let container = match dir {
        SplitDir::Horizontal => row(),
        SplitDir::Vertical => col(),
    };
    Ok(container
        .key(user_key)
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .on_layout_tx(move |app: &mut App, [_, _, w, h], tx: &mut Tx| {
            let ext = match dir {
                SplitDir::Horizontal => w,
                SplitDir::Vertical => h,
            };
            if ext > 0.0 {
                app.kernel.slots.untracked(&SPLIT_PANE).extents.borrow_mut().insert(layout_key.clone(), ext);
            }
            tx.live_only();
        })
        .child(first_pane)
        .child(divider)
        .child(second_pane))
}
