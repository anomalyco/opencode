//! Resizable `ui.splitPane(props, { first, second })` host node (contract 1.15).
//!
//! Divider dragging is governed by an explicit `SplitDragState` state machine stored in a
//! registered `opencode_kernel::Slot`, with pointer drag and `Shift+Arrow` keyboard resize
//! clamped cleanly to `[minSize, maxSize]`.

// `deny` instead of `forbid`: `split` uses `#[rune::split]` which expands `#[allow(unsafe_code)]`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_ui::virtual_key::with_stack_key_parts;
use rune::{Color, Cursor, Drag, El, KeyEvent, Live, Phase, Tx, col, el, row};
use rune_kit::headless::split_drag::{
    self, DragDirection, SplitDragConfig, SplitDragEffect, SplitDragEffects, SplitDragEvent,
    SplitDragState, SplitKeyAxis, SplitKeyConfig, SplitKeyOutcome,
};
use rune_psychoscript::{Data, NodeArgs};
use rustc_hash::FxHashMap;

use super::surface::press_if_present;
use crate::App;
use crate::palette::{Pal, pal};
use crate::plugin_host::cx;

mod split;

const DEFAULT_SIZE: f32 = 240.0;
const DEFAULT_MIN_SIZE: f32 = 80.0;
const KEY_STEP: f32 = 16.0;
const HANDLE_THICKNESS: f32 = 6.0;
/// Coarse 32 pt bucket step for firing the JS `onResize` callback during active drags; endpoint
/// hits (`minSize`/`maxSize`) and `Phase::Up` always flush the exact final size.
const RESIZE_CALLBACK_BUCKET_PX: f32 = 32.0;
const MOVE_EPSILON: f32 = 0.25;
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

/// Owning plugin and namespaced key for the currently active divider drag.
#[derive(Clone, Debug)]
struct DragTarget {
    plugin: Rc<str>,
    key: String,
}

/// User-dragged/keyboard size paired with the controlled `size` prop bit pattern that was active
/// when the user moved the divider. If the plugin later passes a different controlled `size` prop,
/// the controlled prop takes precedence and sticks until the user drags again.
#[derive(Clone, Copy, Debug)]
struct StoredSize {
    size: f32,
    prop_bits: Option<u32>,
}

/// Per-divider `Live` handles for `ui.splitPane`: attached only while actively dragging so
/// settled split panes use static `El::w` / `El::h` with zero exterior layout-size hazards.
/// During an active drag, `size` drives `split-first`'s laid-out width or height in place via
/// `El::live_width` / `El::live_height` under `Tx::live_only()` (0 view rebuilds per drag pixel),
/// `rule_color` tints the rule on press, and JS `onResize` callbacks step on
/// `RESIZE_CALLBACK_BUCKET_PX` (32 pt) boundaries with an exact flush on `Phase::Up`.
#[derive(Clone)]
struct SplitLive {
    size: Live<f32>,
    rule_color: Live<Color>,
}

#[derive(Default)]
pub(crate) struct SplitPaneRuntime {
    /// Untracked `Copy` drag state machine stepped via `slots.untracked(&SPLIT_PANE)`.
    drag_state: Cell<SplitDragState>,
    drag_target: RefCell<Option<DragTarget>>,
    /// Whether the active drag wrote at least one mid-drag `sizes` commit (e.g. `onResize`).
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
    sizes: RefCell<FxHashMap<String, StoredSize>>,
    extents: RefCell<FxHashMap<String, f32>>,
    live: RefCell<FxHashMap<String, SplitLive>>,
}

impl SplitPaneRuntime {
    fn is_dragging_key(&self, key: &str) -> bool {
        self.drag_state.get().is_active()
            && self.drag_target.borrow().as_ref().is_some_and(|t| t.key == key)
    }

    fn step_drag(&self, event: SplitDragEvent, cfg: &SplitDragConfig) -> SplitDragEffects {
        let mut st = self.drag_state.get();
        let effects = split_drag::step(&mut st, event, cfg);
        self.drag_state.set(st);
        effects
    }

    fn upsert_size(&self, key: &str, entry: StoredSize) {
        let mut sizes = self.sizes.borrow_mut();
        if let Some(slot) = sizes.get_mut(key) {
            *slot = entry;
        } else {
            sizes.insert(key.to_owned(), entry);
        }
    }

    fn read_size(&self, full_key: &str, prop_size: Option<f32>) -> f32 {
        let prop_bits = prop_size.map(f32::to_bits);
        if let Some(stored) = self.sizes.borrow().get(full_key).copied()
            && (prop_bits.is_none() || stored.prop_bits == prop_bits)
        {
            return stored.size;
        }
        prop_size.unwrap_or(DEFAULT_SIZE)
    }

    fn live_size(&self, full_key: &str, prop_size: Option<f32>) -> f32 {
        let prop_bits = prop_size.map(f32::to_bits);
        let mut sizes = self.sizes.borrow_mut();
        if let Some(stored) = sizes.get(full_key).copied() {
            if prop_bits.is_none() || stored.prop_bits == prop_bits {
                return stored.size;
            }
            // Controlled prop diverged from the drag baseline: clear the stale drag override so
            // returning to the prior controlled `size` later honors the prop instead of snapping back.
            sizes.remove(full_key);
        }
        prop_size.unwrap_or(DEFAULT_SIZE)
    }

    fn live_for(&self, full_key: &str, init_size: f32, muted: Color) -> SplitLive {
        let mut map = self.live.borrow_mut();
        if let Some(existing) = map.get(full_key) {
            return existing.clone();
        }
        if map.len() >= MAX_SPLIT_LIVE {
            let target = self.drag_target.borrow();
            let active = target.as_ref().map(|t| t.key.as_str());
            map.retain(|k, _| active == Some(k.as_str()));
        }
        let lv = SplitLive {
            size: Live::new(init_size),
            rule_color: Live::new(muted),
        };
        map.insert(full_key.to_owned(), lv.clone());
        lv
    }

    fn reset_drag_meta(&self) {
        self.drag_committed.set(false);
        self.drag_cb_committed.set(false);
        self.drag_start_prop.set(None);
        self.drag_last_emitted.set(None);
    }

    fn clear_drag(&self) {
        self.reset_drag_meta();
        self.drag_state.set(SplitDragState::Idle);
        *self.drag_target.borrow_mut() = None;
    }

    fn snap_size(&self, captured: Option<&SplitLive>, key: &str, value: f32) {
        if let Some(lv) = captured {
            lv.size.snap(value);
        } else if let Some(lv) = self.live.borrow().get(key) {
            lv.size.snap(value);
        }
    }

    fn snap_rule(&self, captured: Option<&SplitLive>, key: &str, color: Color) {
        if let Some(lv) = captured {
            lv.rule_color.snap(color);
        } else if let Some(lv) = self.live.borrow().get(key) {
            lv.rule_color.snap(color);
        }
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
    crate::plugin_host::runtime::engine::ready(app).map_or(0, |e| (e.split_pane_dep_version)(app, full_key))
}

pub(in crate::plugin_host) fn dep_version_impl(app: &App, full_key: &str) -> u64 {
    split::dep_version(app, full_key)
}

fn dep_version_inner(app: &App, full_key: &str) -> u64 {
    let rt = app.kernel.slots.untracked(&SPLIT_PANE);
    let mut h = DefaultHasher::new();
    rt.is_dragging_key(full_key).hash(&mut h);
    rt.sizes.borrow().get(full_key).map(|s| (s.size.to_bits(), s.prop_bits)).hash(&mut h);
    rt.sync_gen.get().hash(&mut h);
    h.finish()
}

/// Cleans up split-pane state owned by `plugin` on stop or hot-reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    split::clear_plugin(app, plugin);
}

fn clear_plugin_impl(app: &mut App, plugin: &str) {
    let prefix = format!("{plugin}:");
    let rt = app.kernel.slots.untracked(&SPLIT_PANE);
    let is_dragging_plugin = rt.drag_target.borrow().as_ref().is_some_and(|t| t.plugin.as_ref() == plugin);
    if is_dragging_plugin {
        rt.clear_drag();
    }
    rt.extents.borrow_mut().retain(|k, _| !k.starts_with(&prefix));
    rt.sizes.borrow_mut().retain(|k, _| !k.starts_with(&prefix));
    rt.live.borrow_mut().retain(|k, _| !k.starts_with(&prefix));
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
    split::node(a)
}

fn node_impl(a: &mut NodeArgs) -> Result<El, String> {
    let dir = match a.string("dir") {
        Some("vertical") => SplitDir::Vertical,
        Some("horizontal") | None => SplitDir::Horizontal,
        Some(other) => return Err(format!("ui.splitPane dir must be horizontal or vertical, got {other:?}")),
    };
    let min_size = finite_f32(a, "minSize").unwrap_or(DEFAULT_MIN_SIZE).max(24.0);
    let max_prop = finite_f32(a, "maxSize");
    let prop_size = finite_f32(a, "size");
    let prop_bits = prop_size.map(f32::to_bits);
    let on_resize = press_if_present(a, "onResize");
    let user_key = a.string("key").map(str::to_owned).unwrap_or_else(next_unkeyed_suffix);
    let plugin: Rc<str> = cx::rendering().unwrap_or_else(|| Rc::from("plugin"));
    let surface = super::tooltip::current_surface();
    let full_key = [&*plugin, ":", surface.as_str(), ":", user_key.as_str()].concat();

    let mut children = std::mem::take(&mut a.children).into_iter();
    let first = children.next().unwrap_or_else(el);
    let second = children.next().unwrap_or_else(el);

    cx::read(cx::Dep::SplitPane(full_key.clone()));

    let p: Pal = *pal(a.dark());
    let muted_color = p.border_muted;
    let focus_color = p.v2.border_focus;

    let (current_size, dragging, live) = cx::with_app(|app| {
        let rt = app.kernel.slots.untracked(&SPLIT_PANE);
        let (min_s, max_s) = effective_bounds(app, &full_key, min_size, max_prop);
        let active_drag = rt.is_dragging_key(&full_key).then(|| rt.drag_state.get().current_value()).flatten();
        if let Some(current) = active_drag {
            let laid = current.clamp(min_s, max_s);
            let lv = rt.live_for(&full_key, laid, muted_color);
            lv.size.snap(laid);
            lv.rule_color.snap(focus_color);
            (laid, true, Some(lv))
        } else {
            let clamped = rt.live_size(&full_key, prop_size).clamp(min_s, max_s);
            (clamped, false, None)
        }
    })
    .unwrap_or((prop_size.unwrap_or(DEFAULT_SIZE).max(min_size), false, None));

    // Keep static fill at `muted_color` when `live_fill` is attached so debug `live_only`
    // self-checks never see a static color diff while dragging; `lv.rule_color` owns the live tint.
    let rule_color = if live.is_none() && dragging { focus_color } else { muted_color };

    let first_pane = match (dir, &live) {
        (SplitDir::Horizontal, Some(lv)) => col().key("split-first").w(current_size).live_width(&lv.size).h_full().min_w(0.0).min_h(0.0).paint_contained_self().child(first),
        (SplitDir::Horizontal, None) => col().key("split-first").w(current_size).h_full().min_w(0.0).min_h(0.0).paint_contained_self().child(first),
        (SplitDir::Vertical, Some(lv)) => col().key("split-first").h(current_size).live_height(&lv.size).w_full().min_w(0.0).min_h(0.0).paint_contained_self().child(first),
        (SplitDir::Vertical, None) => col().key("split-first").h(current_size).w_full().min_w(0.0).min_h(0.0).paint_contained_self().child(first),
    };
    let second_pane = col().key("split-second").grow(1.0).shrink().min_w(0.0).min_h(0.0).paint_contained_self().child(second);

    let drag_key = full_key.clone();
    let drag_plugin = plugin.clone();
    let drag_cb = on_resize.clone();
    let drag_live = live.clone();
    let key_key = full_key.clone();
    let key_cb = on_resize;
    let key_live = live.clone();

    let mut rule = match dir {
        SplitDir::Horizontal => el().w(1.0).h_full().fill(rule_color),
        SplitDir::Vertical => el().h(1.0).w_full().fill(rule_color),
    };
    if let Some(lv) = &live {
        rule = rule.live_fill(&lv.rule_color);
    }

    let mut divider = match dir {
        SplitDir::Horizontal => {
            with_stack_key_parts(&[user_key.as_str(), "-divider"], |k| row().key(k))
                .w(HANDLE_THICKNESS)
                .h_full()
                .center()
                .child(rule)
        }
        SplitDir::Vertical => {
            with_stack_key_parts(&[user_key.as_str(), "-divider"], |k| col().key(k))
                .h(HANDLE_THICKNESS)
                .w_full()
                .center()
                .child(rule)
        }
    };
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
                    let start = rt.live_size(&drag_key, prop_size).clamp(min_s, max_s);
                    rt.reset_drag_meta();
                    rt.drag_start_prop.set(prop_bits);
                    let _ = rt.step_drag(SplitDragEvent::press(0.0, start, min_s, max_s), &SplitDragConfig::points());
                    let active = rt.drag_state.get().is_active();
                    *rt.drag_target.borrow_mut() = active
                        .then(|| DragTarget { plugin: drag_plugin.clone(), key: drag_key.clone() });
                    if active {
                        // Prefer the mounted `SplitLive` handle captured at render time so >128 map
                        // eviction never orphans a still-mounted divider. One instant commit binds
                        // `live_width`/`live_height` + `live_fill` for the drag while every
                        // `Phase::Move` pixel stays `Tx::live_only()`.
                        let lv = drag_live.clone().unwrap_or_else(|| rt.live_for(&drag_key, start, muted_color));
                        lv.size.snap(start);
                        lv.rule_color.snap(focus_color);
                        tx.instant();
                    } else {
                        tx.live_only();
                    }
                }
                Phase::Move => {
                    if !rt.is_dragging_key(&drag_key) {
                        return tx.live_only();
                    }
                    let (position, direction) = match dir {
                        SplitDir::Horizontal => (d.dx, DragDirection::from_reversed(d.direction() == rune::Direction::Rtl)),
                        SplitDir::Vertical => (d.dy, DragDirection::Forward),
                    };
                    let cfg = SplitDragConfig::points()
                        .direction(direction)
                        .epsilon(MOVE_EPSILON)
                        .bucket_step(drag_cb.is_some().then_some(RESIZE_CALLBACK_BUCKET_PX));
                    let effects = rt.step_drag(SplitDragEvent::Moved { position }, &cfg);
                    if let Some(size) = effects.live() {
                        rt.snap_size(drag_live.as_ref(), &drag_key, size);
                        if effects.bucket_or_bound_crossed && let Some(cb) = &drag_cb {
                            rt.drag_committed.set(true);
                            rt.drag_cb_committed.set(true);
                            rt.drag_last_emitted.set(Some(size));
                            rt.upsert_size(&drag_key, StoredSize { size, prop_bits });
                            tx.instant();
                            cb.run(app, tx, vec![("size", Data::Number(f64::from(size)))]);
                        } else {
                            tx.live_only();
                        }
                    } else {
                        tx.live_only();
                    }
                }
                Phase::Up => {
                    rt.snap_rule(drag_live.as_ref(), &drag_key, muted_color);
                    if !rt.is_dragging_key(&drag_key) {
                        rt.clear_drag();
                        return tx.live_only();
                    }
                    let prev_state = rt.drag_state.get();
                    let had_commit = rt.drag_committed.get();
                    let had_cb_commit = rt.drag_cb_committed.get();
                    let last_emitted = rt.drag_last_emitted.get();
                    let prop_changed = rt.external_prop_changed(prop_size, prop_bits);
                    rt.reset_drag_meta();
                    *rt.drag_target.borrow_mut() = None;
                    let cfg = SplitDragConfig::points().epsilon(MOVE_EPSILON);
                    let event = if d.cancelled() { SplitDragEvent::Cancel } else { SplitDragEvent::Release };
                    match rt.step_drag(event, &cfg).effect {
                        Some(SplitDragEffect::Cancel { restore, changed }) => {
                            if prop_changed {
                                rt.snap_size(drag_live.as_ref(), &drag_key, restore);
                                rt.sizes.borrow_mut().remove(&drag_key);
                                rt.sync_gen.set(rt.sync_gen.get().wrapping_add(1));
                                tx.instant();
                            } else if changed {
                                rt.snap_size(drag_live.as_ref(), &drag_key, restore);
                                if had_commit {
                                    rt.upsert_size(&drag_key, StoredSize { size: restore, prop_bits });
                                    tx.instant();
                                    if had_cb_commit && let Some(cb) = &drag_cb {
                                        cb.run(app, tx, vec![("size", Data::Number(f64::from(restore)))]);
                                    }
                                } else {
                                    tx.instant();
                                }
                            } else {
                                tx.instant();
                            }
                        }
                        Some(SplitDragEffect::Commit { value, changed }) => {
                            let (min_s, max_s) = effective_bounds(app, &drag_key, min_size, max_prop);
                            let released = value.clamp(min_s, max_s);
                            let start = prev_state.initial_value().unwrap_or(released);
                            let moved = changed || (released - start).abs() > MOVE_EPSILON;
                            let need_cb = (moved || had_cb_commit)
                                && last_emitted.is_none_or(|e| {
                                    (released - e).abs() > MOVE_EPSILON
                                        || (released != e && (released == min_s || released == max_s))
                                });
                            if moved || had_commit {
                                rt.snap_size(drag_live.as_ref(), &drag_key, released);
                                rt.upsert_size(&drag_key, StoredSize { size: released, prop_bits });
                                tx.instant();
                                if need_cb && let Some(cb) = &drag_cb {
                                    cb.run(app, tx, vec![("size", Data::Number(f64::from(released)))]);
                                }
                            } else if need_cb && let Some(cb) = &drag_cb {
                                rt.snap_size(drag_live.as_ref(), &drag_key, released);
                                tx.instant();
                                cb.run(app, tx, vec![("size", Data::Number(f64::from(released)))]);
                            } else if prop_changed {
                                rt.sizes.borrow_mut().remove(&drag_key);
                                rt.sync_gen.set(rt.sync_gen.get().wrapping_add(1));
                                tx.instant();
                            } else {
                                rt.snap_size(drag_live.as_ref(), &drag_key, start);
                                tx.instant();
                            }
                        }
                        _ => tx.instant(),
                    }
                }
            }
        })
        .on_key(move |app: &mut App, ev: &KeyEvent, tx: &mut Tx| {
            let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
            let (axis, direction) = match dir {
                SplitDir::Horizontal => (SplitKeyAxis::Horizontal, DragDirection::from_reversed(rtl)),
                SplitDir::Vertical => (SplitKeyAxis::Vertical, DragDirection::Forward),
            };
            let (min_s, max_s) = effective_bounds(app, &key_key, min_size, max_prop);
            let rt = app.kernel.slots.untracked(&SPLIT_PANE);
            let cur = rt.read_size(&key_key, prop_size).clamp(min_s, max_s);
            let key_cfg = SplitKeyConfig::shift_only(axis, direction, KEY_STEP, min_s, max_s).epsilon(0.01);
            let SplitKeyOutcome::Set { value: next, changed } = split_drag::step_key(cur, ev, &key_cfg) else {
                return false;
            };
            if !changed {
                tx.live_only();
                return true;
            }
            rt.snap_size(key_live.as_ref(), &key_key, next);
            rt.upsert_size(&key_key, StoredSize { size: next, prop_bits });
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
