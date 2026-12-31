//! Rich `ui.tooltip(props, { trigger, content })` host node and its `PLUGIN_TOP` overlay.
//!
//! Visibility is governed by one explicit state machine ([`TooltipState`], [`TooltipEvent`],
//! [`step`]) stored in a registered kernel [`Slot`](opencode_kernel::Slot) (zero fields on
//! `struct App`). The floating tooltip card renders at `PLUGIN_TOP` (escaping scrollports and
//! ancestor clips), handles `virtual_rows` build ordering via a one-shot follow-up redraw, and
//! recovers from overlay memo misses by rebuilding only the owning surface.

// `deny` instead of `forbid`: `split` uses `#[rune::split]` which expands `#[allow(unsafe_code)]`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_ui::virtual_key::with_prefixed_key;
use rune::{Align, El, Side, Spring, Tracked, Transition, Tx, col, el};
use rune_psychoscript::NodeArgs;
use rustc_hash::{FxHashMap, FxHashSet};
use session_view::palette::Elevate as _;

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::cx;

mod split;

/// Kernel slot holding this window's rich plugin tooltip runtime state.
pub(crate) static TOOLTIP: opencode_kernel::Slot<TooltipRuntime> = opencode_kernel::Slot::new();

/// How the currently open rich tooltip was triggered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TooltipSource {
    #[default]
    Hover,
    Forced,
}

/// Explicit visibility state machine for rich plugin tooltips.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum TooltipState {
    #[default]
    Closed,
    /// Open and awaiting a fresh `PendingTooltip` deposit from its owning surface.
    Opening {
        plugin: Rc<str>,
        surface: String,
        key: String,
        source: TooltipSource,
        generation: u64,
    },
    /// Drawn and cached in `rune::memo::memo_with_hash` under `generation`.
    Shown {
        plugin: Rc<str>,
        surface: String,
        key: String,
        source: TooltipSource,
        generation: u64,
    },
}

impl TooltipState {
    fn key(&self) -> Option<&str> {
        match self {
            Self::Closed => None,
            Self::Opening { key, .. } | Self::Shown { key, .. } => Some(key.as_str()),
        }
    }

    fn surface(&self) -> Option<&str> {
        match self {
            Self::Closed => None,
            Self::Opening { surface, .. } | Self::Shown { surface, .. } => Some(surface.as_str()),
        }
    }

    fn plugin(&self) -> Option<&str> {
        match self {
            Self::Closed => None,
            Self::Opening { plugin, .. } | Self::Shown { plugin, .. } => Some(plugin.as_ref()),
        }
    }

    fn generation(&self) -> u64 {
        match self {
            Self::Closed => 0,
            Self::Opening { generation, .. } | Self::Shown { generation, .. } => *generation,
        }
    }
}

/// Target metadata for opening a rich plugin tooltip.
pub struct TooltipTarget {
    pub plugin: Rc<str>,
    pub surface: String,
    pub key: String,
}

/// Input events for [`step`].
pub enum TooltipEvent {
    HoverEnter(Box<TooltipTarget>),
    HoverLeave(String),
    ForceOpen(Box<TooltipTarget>),
    ForceClose(String),
    Drawn { key: String },
    MemoMissed { key: String },
    ClearPlugin(Rc<str>),
    ClearForced,
    Dismiss,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<TooltipEvent>() <= 32);

fn next_gen(prev: u64) -> u64 {
    prev.wrapping_add(1).max(1)
}

/// Transitions [`TooltipState`]; returns `true` when the state changed.
pub fn step(state: &mut TooltipState, event: TooltipEvent) -> bool {
    let prev = state.clone();
    let next = next_gen(state.generation());
    match (&*state, event) {
        (_, TooltipEvent::HoverEnter(target)) => {
            if state.key() != Some(target.key.as_str()) {
                let TooltipTarget { plugin, surface, key } = *target;
                *state = TooltipState::Opening { plugin, surface, key, source: TooltipSource::Hover, generation: next };
            }
        }
        (TooltipState::Opening { key, source: TooltipSource::Hover, .. } | TooltipState::Shown { key, source: TooltipSource::Hover, .. }, TooltipEvent::HoverLeave(left))
            if *key == left =>
        {
            *state = TooltipState::Closed;
        }
        (_, TooltipEvent::ForceOpen(target)) => {
            if state.key() != Some(target.key.as_str()) {
                let TooltipTarget { plugin, surface, key } = *target;
                *state = TooltipState::Opening { plugin, surface, key, source: TooltipSource::Forced, generation: next };
            }
        }
        (TooltipState::Opening { key, source: TooltipSource::Forced, .. } | TooltipState::Shown { key, source: TooltipSource::Forced, .. }, TooltipEvent::ForceClose(closed))
            if *key == closed =>
        {
            *state = TooltipState::Closed;
        }
        (TooltipState::Opening { plugin, surface, key, source, generation }, TooltipEvent::Drawn { key: drawn })
            if *key == drawn =>
        {
            *state = TooltipState::Shown {
                plugin: plugin.clone(),
                surface: surface.clone(),
                key: key.clone(),
                source: *source,
                generation: *generation,
            };
        }
        (TooltipState::Shown { plugin, surface, key, source, .. }, TooltipEvent::MemoMissed { key: missed })
            if *key == missed =>
        {
            *state = TooltipState::Opening {
                plugin: plugin.clone(),
                surface: surface.clone(),
                key: key.clone(),
                source: *source,
                generation: next,
            };
        }
        (_, TooltipEvent::ClearPlugin(id)) if state.plugin() == Some(id.as_ref()) => {
            *state = TooltipState::Closed;
        }
        (TooltipState::Opening { source: TooltipSource::Forced, .. } | TooltipState::Shown { source: TooltipSource::Forced, .. }, TooltipEvent::ClearForced) => {
            *state = TooltipState::Closed;
        }
        (_, TooltipEvent::Dismiss) => {
            *state = TooltipState::Closed;
        }
        _ => {}
    }
    *state != prev
}

struct PendingTooltip {
    anchor: String,
    side: Side,
    align: Align,
    gap: f32,
    content: El,
}

#[derive(Default)]
pub(crate) struct TooltipRuntime {
    state: TooltipState,
    // Anchor keys are host-built (`plugin-tip-{plugin}-...`): trusted internal keys, Fx hashed.
    pending: RefCell<FxHashMap<String, PendingTooltip>>,
    deferred: RefCell<Vec<TooltipEvent>>,
    dismissed_forced: RefCell<FxHashSet<String>>,
    redraw_for_pending: Cell<bool>,
    deposit_seq: Cell<u64>,
    last_route_ver: Cell<u64>,
}

const MAX_SPARE_SURFACES: usize = 4;
const MAX_SPARE_SURFACE_BYTES: usize = 256;

/// Bounded reusable TLS stack of `(surface_key, anchor_seq)` frames for nested plugin renders.
/// Active entries live in `stack[..depth]`; pooled spares in `stack[depth..]` are capped at
/// [`MAX_SPARE_SURFACES`] entries and [`MAX_SPARE_SURFACE_BYTES`] bytes each (`<= 1 KiB` text).
struct SurfaceStack {
    stack: Vec<(String, u32)>,
    depth: usize,
}

impl SurfaceStack {
    const fn new() -> Self {
        Self { stack: Vec::new(), depth: 0 }
    }

    fn current(&self) -> Option<&(String, u32)> {
        self.depth.checked_sub(1).and_then(|i| self.stack.get(i))
    }

    fn current_mut(&mut self) -> Option<&mut (String, u32)> {
        self.depth.checked_sub(1).and_then(|i| self.stack.get_mut(i))
    }

    fn push(&mut self, surface: &str) {
        if let Some((slot, seq)) = self.stack.get_mut(self.depth) {
            slot.clear();
            slot.push_str(surface);
            *seq = 0;
        } else {
            self.stack.push((surface.to_owned(), 0));
        }
        self.depth += 1;
    }

    fn pop(&mut self) {
        let Some(prev) = self.depth.checked_sub(1) else {
            return;
        };
        self.depth = prev;
        if let Some((slot, seq)) = self.stack.get_mut(prev) {
            slot.clear();
            if slot.capacity() > MAX_SPARE_SURFACE_BYTES {
                slot.shrink_to(MAX_SPARE_SURFACE_BYTES);
            }
            *seq = 0;
        }
        let max_len = prev.saturating_add(MAX_SPARE_SURFACES);
        if self.stack.len() > max_len {
            self.stack.truncate(max_len);
            if self.stack.capacity() > max_len.saturating_mul(2) {
                self.stack.shrink_to(max_len);
            }
        }
    }
}

thread_local! {
    static SURFACE_CTX: RefCell<SurfaceStack> = const { RefCell::new(SurfaceStack::new()) };
}

/// Borrows the currently rendering plugin surface key, or `""` outside a render, without cloning.
pub(crate) fn with_current_surface<R>(f: impl FnOnce(&str) -> R) -> R {
    SURFACE_CTX.with_borrow(|ctx| f(ctx.current().map_or("", |(s, _)| s.as_str())))
}

/// Returns the currently rendering plugin surface key, or an empty string outside a render.
pub(crate) fn current_surface() -> String {
    with_current_surface(str::to_owned)
}

/// Scopes deterministic anchor keys for `ui.tooltip` calls within one surface render.
pub(crate) fn with_surface<R>(surface: &str, f: impl FnOnce() -> R) -> R {
    struct SurfaceGuard;
    impl Drop for SurfaceGuard {
        fn drop(&mut self) {
            SURFACE_CTX.with_borrow_mut(SurfaceStack::pop);
        }
    }
    SURFACE_CTX.with_borrow_mut(|ctx| ctx.push(surface));
    let _guard = SurfaceGuard;
    f()
}

fn current_surface_and_anchor(plugin: &str, user_key: Option<&str>) -> (String, String) {
    SURFACE_CTX.with_borrow_mut(|ctx| match ctx.current_mut() {
        Some((surface, seq)) => {
            let suffix = match user_key {
                Some(k) => k.to_owned(),
                None => {
                    let n = *seq;
                    *seq = n.wrapping_add(1);
                    n.to_string()
                }
            };
            let anchor = ["plugin-tip-", plugin, "-", surface.as_str(), "-", suffix.as_str()].concat();
            (surface.clone(), anchor)
        }
        None => {
            let suffix = user_key.unwrap_or("0");
            (String::new(), ["plugin-tip-", plugin, "-", suffix].concat())
        }
    })
}

fn parse_side(s: Option<&str>) -> Side {
    match s {
        Some("top") => Side::Top,
        Some("left") => Side::Left,
        Some("right") => Side::Right,
        _ => Side::Bottom,
    }
}

fn parse_align(s: Option<&str>) -> Align {
    match s {
        Some("start") => Align::Start,
        Some("end") => Align::End,
        _ => Align::Center,
    }
}

/// `ui.tooltip(props, { trigger, content })`: renders `trigger` and shows rich `UiNode`
/// `content` anchored to it in the `PLUGIN_TOP` overlay while hovered or while `open` is true.
pub(crate) fn node(a: &mut NodeArgs) -> Result<El, String> {
    split::node(a)
}

fn node_impl(a: &mut NodeArgs) -> Result<El, String> {
    // Read both primary and alias props unconditionally so unread aliases never leak to Rune's built-in `help` pass.
    let side_prop = a.string("side");
    let help_side = a.string("helpSide");
    let side = parse_side(side_prop.or(help_side));
    let align = parse_align(a.string("align"));
    let gap = a.number("gap").map_or(6.0, |n| n as f32);
    let open_prop = a.flag("open");
    let help_open = a.flag("helpOpen");
    let force_open = open_prop || help_open;
    let disabled = a.flag("disabled");
    let user_key = a.string("key").map(str::to_owned);

    let mut children = std::mem::take(&mut a.children).into_iter();
    let Some(trigger) = children.next() else {
        return Ok(el());
    };
    let Some(content) = children.next() else {
        return Ok(match user_key {
            Some(k) => trigger.key(k),
            None => trigger,
        });
    };

    let plugin: Rc<str> = cx::rendering().unwrap_or_else(|| Rc::from("plugin"));
    let (surface, anchor_key) = current_surface_and_anchor(&plugin, user_key.as_deref());
    cx::read(cx::Dep::Tooltip(anchor_key.clone()));

    cx::with_app(|app| {
        let rt = app.kernel.slots.untracked(&TOOLTIP);
        if disabled {
            rt.dismissed_forced.borrow_mut().remove(&anchor_key);
            if rt.state.key() == Some(anchor_key.as_str()) {
                rt.deferred.borrow_mut().push(TooltipEvent::Dismiss);
                rt.redraw_for_pending.set(true);
            }
            rt.pending.borrow_mut().remove(&anchor_key);
            return;
        }
        let active = rt.state.key() == Some(anchor_key.as_str());
        if force_open {
            if rt.dismissed_forced.borrow().contains(&anchor_key) {
                rt.pending.borrow_mut().remove(&anchor_key);
                return;
            }
            if !active {
                rt.deferred.borrow_mut().push(TooltipEvent::ForceOpen(Box::new(TooltipTarget {
                    plugin: plugin.clone(),
                    surface: surface.clone(),
                    key: anchor_key.clone(),
                })));
            }
            rt.deposit_seq.set(rt.deposit_seq.get().wrapping_add(1));
            rt.pending.borrow_mut().insert(anchor_key.clone(), PendingTooltip {
                anchor: anchor_key.clone(),
                side,
                align,
                gap,
                content,
            });
            rt.redraw_for_pending.set(true);
            return;
        }
        rt.dismissed_forced.borrow_mut().remove(&anchor_key);
        if matches!(&rt.state, TooltipState::Opening { key, source: TooltipSource::Forced, .. } | TooltipState::Shown { key, source: TooltipSource::Forced, .. } if *key == anchor_key) {
            rt.deferred.borrow_mut().push(TooltipEvent::ForceClose(anchor_key.clone()));
            rt.pending.borrow_mut().remove(&anchor_key);
            rt.redraw_for_pending.set(true);
            return;
        }
        if active {
            rt.deposit_seq.set(rt.deposit_seq.get().wrapping_add(1));
            rt.pending.borrow_mut().insert(anchor_key.clone(), PendingTooltip {
                anchor: anchor_key.clone(),
                side,
                align,
                gap,
                content,
            });
            // If `overlay()` already ran earlier in this frame (e.g. inside `virtual_rows`),
            // `poll()` requests one follow-up frame so the deposited tooltip paints immediately.
            rt.redraw_for_pending.set(true);
        }
    });

    let mut inner = el().key(anchor_key.clone()).child(trigger);
    if !disabled {
        let tip_plugin = plugin.clone();
        let tip_surface = surface;
        let tip_key = anchor_key.clone();
        inner = inner.on_hover_change(move |app: &mut App, inside: bool, tx: &mut Tx| {
            let cur = &app.kernel.slots.untracked(&TOOLTIP).state;
            let would_change = if inside {
                cur.key() != Some(tip_key.as_str())
            } else {
                matches!(cur, TooltipState::Opening { key, source: TooltipSource::Hover, .. } | TooltipState::Shown { key, source: TooltipSource::Hover, .. } if *key == tip_key)
            };
            if !would_change {
                return tx.live_only();
            }
            let ev = if inside {
                TooltipEvent::HoverEnter(Box::new(TooltipTarget {
                    plugin: tip_plugin.clone(),
                    surface: tip_surface.clone(),
                    key: tip_key.clone(),
                }))
            } else {
                TooltipEvent::HoverLeave(tip_key.clone())
            };
            let rt = app.kernel.slots.get_mut(&TOOLTIP);
            if step(&mut rt.state, ev) {
                if !inside {
                    rt.pending.borrow_mut().remove(&tip_key);
                }
                tx.instant();
            } else {
                tx.live_only();
            }
        });
    }
    Ok(match user_key {
        Some(k) => el().key(k).child(inner),
        None => inner,
    })
}

fn forced_key(state: &TooltipState) -> Option<String> {
    match state {
        TooltipState::Opening { key, source: TooltipSource::Forced, .. }
        | TooltipState::Shown { key, source: TooltipSource::Forced, .. } => Some(key.clone()),
        _ => None,
    }
}

/// Hides any open rich plugin tooltip on Escape without consuming the key for layers below.
pub(crate) fn on_key(app: &mut App, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    crate::plugin_host::runtime::engine::ready(app).is_some_and(|e| (e.tooltip_on_key)(app, ev, tx))
}

pub(in crate::plugin_host) fn on_key_impl(app: &mut App, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    split::on_key(app, ev, tx)
}

fn on_key_body(app: &mut App, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != rune::Key::Escape || matches!(app.kernel.slots.untracked(&TOOLTIP).state, TooltipState::Closed) {
        return false;
    }
    let rt = app.kernel.slots.get_mut(&TOOLTIP);
    let dismissed_key = forced_key(&rt.state);
    if step(&mut rt.state, TooltipEvent::Dismiss) {
        if let Some(key) = dismissed_key {
            rt.dismissed_forced.borrow_mut().insert(key);
        }
        rt.pending.borrow_mut().clear();
        tx.instant();
    }
    false
}

/// Clears any tooltip owned by plugin `id` when that plugin stops or swaps VMs.
pub(crate) fn clear_plugin(app: &mut App, id: &str) {
    split::clear_plugin(app, id);
}

fn clear_plugin_impl(app: &mut App, id: &str) {
    if !app.kernel.slots.untracked(&TOOLTIP).dismissed_forced.borrow().is_empty() {
        let prefix = format!("plugin-tip-{id}-");
        app.kernel
            .slots
            .untracked(&TOOLTIP)
            .dismissed_forced
            .borrow_mut()
            .retain(|k| !k.starts_with(&prefix));
    }
    let matches_plugin = app.kernel.slots.untracked(&TOOLTIP).state.plugin() == Some(id);
    if !matches_plugin {
        return;
    }
    let rt = app.kernel.slots.get_mut(&TOOLTIP);
    step(&mut rt.state, TooltipEvent::ClearPlugin(Rc::from(id)));
    rt.pending.borrow_mut().clear();
}

/// Applies deferred render-time transitions (`ForceOpen`, `ForceClose`, `Drawn`, `MemoMissed`),
/// auto-clears stale `Forced` tooltips on route change, and schedules a follow-up frame when
/// a `virtual_rows` row deposited tooltip content after `overlay()` ran.
pub(crate) fn poll(app: &mut App, tx: &mut Tx) -> bool {
    crate::plugin_host::runtime::engine::ready(app).is_some_and(|e| (e.tooltip_poll)(app, tx))
}

pub(in crate::plugin_host) fn poll_impl(app: &mut App, tx: &mut Tx) -> bool {
    split::poll(app, tx)
}

fn poll_body(app: &mut App, tx: &mut Tx) -> bool {
    let route_ver = Tracked::version(&app.route);
    let (has_deferred, needs_redraw, route_changed) = {
        let rt = app.kernel.slots.untracked(&TOOLTIP);
        let prev_route = rt.last_route_ver.replace(route_ver);
        let route_changed = prev_route != 0 && prev_route != route_ver
            && matches!(rt.state, TooltipState::Opening { source: TooltipSource::Forced, .. } | TooltipState::Shown { source: TooltipSource::Forced, .. });
        (!rt.deferred.borrow().is_empty(), rt.redraw_for_pending.replace(false), route_changed)
    };
    if !has_deferred && !needs_redraw && !route_changed {
        return false;
    }
    let mut changed = false;
    let mut visual_changed = needs_redraw;
    if has_deferred || route_changed {
        let rt = app.kernel.slots.get_mut(&TOOLTIP);
        let events = std::mem::take(&mut *rt.deferred.borrow_mut());
        for ev in events {
            let is_drawn = matches!(ev, TooltipEvent::Drawn { .. });
            if step(&mut rt.state, ev) {
                changed = true;
                if !is_drawn {
                    visual_changed = true;
                }
            }
        }
        if route_changed {
            let dismissed_key = forced_key(&rt.state);
            if step(&mut rt.state, TooltipEvent::ClearForced) {
                if let Some(key) = dismissed_key {
                    rt.dismissed_forced.borrow_mut().insert(key);
                }
                rt.pending.borrow_mut().clear();
                changed = true;
                visual_changed = true;
            }
        }
    }
    if visual_changed {
        // Deferred tooltip content must not snap the rest of this frame.
        tx.animated();
        return true;
    }
    let _ = changed;
    false
}

/// Memo dependency version for one rich tooltip `anchor_key`: `generation` while open, `0` while
/// closed. Reads `TOOLTIP` untracked (matching [`slot_version_any`]) so hovering across tooltips
/// does not subscribe unrelated enclosing `region_with` scopes to the global `TOOLTIP` slot.
/// Callers inside `region_with` must pass `slot_version_any` (or `hash_dep_scoped`) in region inputs.
pub(crate) fn dep_version(app: &App, key: &str) -> u64 {
    split::dep_version(app, key)
}

fn dep_version_impl(app: &App, key: &str) -> u64 {
    let rt = app.kernel.slots.untracked(&TOOLTIP);
    if rt.state.key() == Some(key) { rt.state.generation() } else { 0 }
}

/// Scoped tooltip version for one slot family prefix (e.g. `"slot:sidebar.section:"` or
/// `"slot:session.message.footer:"`). Returns `0` whenever no tooltip in that slot is active,
/// avoiding global region invalidation across unrelated chrome.
pub(crate) fn slot_version(app: &App, surface_prefix: &str) -> u64 {
    slot_version_any(app, &[surface_prefix])
}

/// Scoped tooltip version across any matching surface prefix, reading `TOOLTIP` untracked so
/// unrelated `region_with` callers do not take a blanket `Tracked` dependency on every tooltip.
pub(crate) fn slot_version_any(app: &App, prefixes: &[&str]) -> u64 {
    split::slot_version_any(app, prefixes)
}

fn slot_version_any_impl(app: &App, prefixes: &[&str]) -> u64 {
    let rt = app.kernel.slots.untracked(&TOOLTIP);
    if rt.state.surface().is_some_and(|s| prefixes.iter().any(|p| s.starts_with(p))) {
        rt.state.generation()
    } else {
        0
    }
}

/// Renders the active rich plugin tooltip card in the `PLUGIN_TOP` overlay layer.
pub(crate) fn overlay(app: &App, p: &Pal) -> Vec<El> {
    crate::plugin_host::runtime::engine::ready(app).map_or_else(Vec::new, |e| (e.tooltip_overlay)(app, p))
}

pub(in crate::plugin_host) fn overlay_impl(app: &App, p: &Pal) -> Vec<El> {
    split::overlay(app, p)
}

fn overlay_body(app: &App, p: &Pal) -> Vec<El> {
    let rt = app.kernel.slots.get(&TOOLTIP);
    let Some(desired_key) = rt.state.key() else {
        if rt.deferred.borrow().is_empty() {
            rt.pending.borrow_mut().clear();
        }
        return Vec::new();
    };
    let hash_ver = |seq: u64| {
        let mut h = std::hash::DefaultHasher::new();
        (desired_key, rt.state.generation(), seq, p.theme, p.generation, p.dark).hash(&mut h);
        h.finish()
    };
    if let Some(pending) = rt.pending.borrow_mut().remove(desired_key) {
        // Consumed in the same frame it was deposited: no follow-up redraw needed.
        rt.redraw_for_pending.set(false);
        if matches!(rt.state, TooltipState::Opening { .. }) {
            rt.deferred.borrow_mut().push(TooltipEvent::Drawn { key: desired_key.to_owned() });
        }
        let ver = hash_ver(rt.deposit_seq.get());
        let card = with_prefixed_key("plugin-tooltip-overlay-", desired_key, |k| {
            rune::memo::memo_with_hash(k, ver, move || build_card(p, pending))
        });
        return vec![card];
    }
    if matches!(rt.state, TooltipState::Shown { .. }) {
        let ver = hash_ver(rt.deposit_seq.get());
        let missed = Cell::new(false);
        let card = with_prefixed_key("plugin-tooltip-overlay-", desired_key, |k| {
            rune::memo::memo_with_hash(k, ver, || {
                missed.set(true);
                el()
            })
        });
        if missed.get() {
            // Overlay memo missed (e.g. zoom/scale/locale changed without a fresh deposit).
            // Transition back to `Opening` so ONLY the owning surface rebuilds and re-deposits.
            rt.deferred.borrow_mut().push(TooltipEvent::MemoMissed { key: desired_key.to_owned() });
            rt.redraw_for_pending.set(true);
            return Vec::new();
        }
        return vec![card];
    }
    Vec::new()
}

fn build_card(p: &Pal, tip: PendingTooltip) -> El {
    let (px, py) = opencode_ui::tooltip::COMPACT_PADDING;
    with_prefixed_key("plugin-tooltip-", &tip.anchor, |k| col().key(k))
        .role("tooltip")
        .px(px + 2.0)
        .py(py + 2.0)
        .radius(6.0)
        .fill(p.layer1)
        .elevate(p.floating)
        .transition(Transition::none())
        .motion(Spring::NONE)
        .instant_changes()
        .inert()
        .anchored_fit(tip.anchor, tip.side, tip.align, tip.gap)
        .anchored_round()
        .child(tip.content)
}
