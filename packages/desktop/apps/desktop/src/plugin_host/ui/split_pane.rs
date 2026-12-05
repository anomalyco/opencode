//! Resizable `ui.splitPane(props, { first, second })` host node (contract 1.15).
//!
//! Divider dragging is governed by an explicit `SplitDragState` state machine stored in a
//! registered `opencode_kernel::Slot`, with pointer drag and `Shift+Arrow` keyboard resize
//! clamped cleanly to `[minSize, maxSize]`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use rune::{Cursor, Drag, El, Key, KeyEvent, Phase, Tx, col, el, row};
use rune_psychoscript::{Data, NodeArgs};

use crate::App;
use crate::palette::{Pal, pal};
use crate::plugin_host::cx;

const DEFAULT_SIZE: f32 = 240.0;
const DEFAULT_MIN_SIZE: f32 = 80.0;
const KEY_STEP: f32 = 16.0;
const HANDLE_THICKNESS: f32 = 6.0;
/// Live bucket step while dragging an uncontrolled `ui.splitPane` (no `onResize` callback).
/// Cuts enclosing JS surface re-renders while endpoint hits and `Phase::Up` commit exact pixels.
const UNCONTROLLED_DRAG_STEP: f32 = 4.0;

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

    fn next_size(&self, delta: f32) -> Option<f32> {
        let Self::Dragging { start_size, min_size, max_size, current, .. } = self else {
            return None;
        };
        let next = (*start_size + delta).clamp(*min_size, *max_size);
        (next.is_finite() && (next - *current).abs() >= 0.25).then_some(next)
    }

    fn should_commit_uncontrolled(&self, next: f32) -> bool {
        let Self::Dragging { min_size, max_size, current, .. } = self else {
            return false;
        };
        let hit_bound = (next <= *min_size && *current > *min_size)
            || (next >= *max_size && *current < *max_size);
        hit_bound || (next / UNCONTROLLED_DRAG_STEP).floor() != (*current / UNCONTROLLED_DRAG_STEP).floor()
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

#[derive(Default)]
pub(crate) struct SplitPaneRuntime {
    pub drag: SplitDragState,
    sizes: RefCell<HashMap<String, StoredSize>>,
    extents: RefCell<HashMap<String, f32>>,
    /// Exact dragged size deferred within `UNCONTROLLED_DRAG_STEP` until `Phase::Up`.
    pending_size: Cell<Option<f32>>,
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
}

/// Dependency version for `Dep::SplitPane(full_key)`. Uses tracked slot access so uncontrolled
/// resizes invalidate enclosing `rune::region_with` scopes (panels, sidebar, home).
pub(crate) fn dep_version(app: &App, full_key: &str) -> u64 {
    let rt = app.kernel.slots.get(&SPLIT_PANE);
    let mut h = DefaultHasher::new();
    rt.sizes.borrow().get(full_key).map(|s| (s.size.to_bits(), s.prop_bits)).hash(&mut h);
    (rt.drag.dragging_key() == Some(full_key)).hash(&mut h);
    h.finish()
}

/// Cleans up split-pane state owned by `plugin` on stop or hot-reload.
pub(crate) fn clear_plugin(app: &mut App, plugin: &str) {
    let prefix = format!("{plugin}:");
    let has_any = {
        let rt = app.kernel.slots.untracked(&SPLIT_PANE);
        rt.drag.plugin() == Some(plugin) || rt.sizes.borrow().keys().any(|k| k.starts_with(&prefix))
    };
    app.kernel
        .slots
        .untracked(&SPLIT_PANE)
        .extents
        .borrow_mut()
        .retain(|k, _| !k.starts_with(&prefix));
    if has_any {
        let rt = app.kernel.slots.get_mut(&SPLIT_PANE);
        if rt.drag.plugin() == Some(plugin) {
            rt.pending_size.set(None);
        }
        let _ = step(&mut rt.drag, SplitDragEvent::ClearPlugin(Rc::from(plugin)));
        rt.sizes.borrow_mut().retain(|k, _| !k.starts_with(&prefix));
    }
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

    let (current_size, dragging) = cx::with_app(|app| {
        let rt = app.kernel.slots.get(&SPLIT_PANE);
        let is_drag = rt.drag.dragging_key() == Some(full_key.as_str());
        let (min_s, max_s) = effective_bounds(app, &full_key, min_size, max_prop);
        let raw = rt.live_size(&full_key, prop_size, is_drag);
        (raw.clamp(min_s, max_s), is_drag)
    })
    .unwrap_or((prop_size.unwrap_or(DEFAULT_SIZE).max(min_size), false));

    let p: Pal = *pal(a.dark());
    let rule_color = if dragging { p.v2.border_focus } else { p.border_muted };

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

    let mut divider = match dir {
        SplitDir::Horizontal => row()
            .key(format!("{user_key}-divider"))
            .w(HANDLE_THICKNESS)
            .h_full()
            .center()
            .child(el().w(1.0).h_full().fill(rule_color)),
        SplitDir::Vertical => col()
            .key(format!("{user_key}-divider"))
            .h(HANDLE_THICKNESS)
            .w_full()
            .center()
            .child(el().h(1.0).w_full().fill(rule_color)),
    };

    divider = divider
        .role("separator")
        .focusable(true)
        .cursor(if dir == SplitDir::Horizontal { Cursor::ResizeColumn } else { Cursor::ResizeRow })
        .on_drag(move |app: &mut App, d: &mut Drag, tx: &mut Tx| {
            let (min_s, max_s) = effective_bounds(app, &drag_key, min_size, max_prop);
            let event = match d.phase {
                Phase::Down => {
                    let rt_u = app.kernel.slots.untracked(&SPLIT_PANE);
                    rt_u.pending_size.set(None);
                    let start = rt_u.live_size(&drag_key, prop_size, false).clamp(min_s, max_s);
                    SplitDragEvent::Down {
                        plugin: drag_plugin.clone(),
                        key: drag_key.clone(),
                        dir,
                        start_size: start,
                        min_size: min_s,
                        max_size: max_s,
                    }
                }
                Phase::Move => {
                    let delta = match dir {
                        SplitDir::Horizontal => {
                            if d.direction() == rune::Direction::Rtl { -d.dx } else { d.dx }
                        }
                        SplitDir::Vertical => d.dy,
                    };
                    let rt_u = app.kernel.slots.untracked(&SPLIT_PANE);
                    let Some(next) = rt_u.drag.next_size(delta) else {
                        rt_u.pending_size.set(None);
                        return tx.live_only();
                    };
                    if drag_cb.is_none() && !rt_u.drag.should_commit_uncontrolled(next) {
                        rt_u.pending_size.set(Some(next));
                        return tx.live_only();
                    }
                    rt_u.pending_size.set(None);
                    SplitDragEvent::Move { delta }
                }
                Phase::Up => SplitDragEvent::Up { cancelled: d.cancelled() },
            };
            let rt = app.kernel.slots.get_mut(&SPLIT_PANE);
            let pending_up = if matches!(d.phase, Phase::Up) {
                let pending = rt.pending_size.take();
                if !d.cancelled() {
                    pending.and_then(|size| rt.drag.dragging_key().map(|k| (k.to_owned(), size)))
                } else {
                    None
                }
            } else {
                None
            };
            let effect = step(&mut rt.drag, event);
            match effect {
                SplitDragEffect::Resize { key, size } | SplitDragEffect::Restore { key, size } => {
                    rt.sizes.borrow_mut().insert(key, StoredSize { size, prop_bits });
                    tx.instant();
                    if let Some(cb) = &drag_cb {
                        cb.run(app, tx, vec![("size", Data::Number(f64::from(size)))]);
                    }
                }
                SplitDragEffect::None => {
                    if let Some((key, size)) = pending_up {
                        rt.sizes.borrow_mut().insert(key, StoredSize { size, prop_bits });
                        tx.instant();
                    } else if matches!(d.phase, Phase::Down | Phase::Up) {
                        tx.instant();
                    } else {
                        tx.live_only();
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
            let cur = app
                .kernel
                .slots
                .untracked(&SPLIT_PANE)
                .live_size(&key_key, prop_size, false)
                .clamp(min_s, max_s);
            let next = (cur + step_delta).clamp(min_s, max_s);
            app.kernel.slots.get_mut(&SPLIT_PANE).sizes.borrow_mut().insert(key_key.clone(), StoredSize { size: next, prop_bits });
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
