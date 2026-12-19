//! Retained reactive boundaries for global window edge plugin slots (`window.bottom`,
//! `window.left` and `window.right`).
//!
//! Both slots sit as top-level siblings of `window-body` / `window-main` in `view::shell` and
//! `settings_window::shell` — completely outside the cached page and sidebar `region_with` scopes
//! (avoiding `has_retained` propagation onto `session`, `timeline-fade`, or `sidebar`). During
//! isolated `Dep::Perf` updates (steady telemetry publishes), [`invalidate_perf_window_slots`]
//! routes the refresh through [`Tx::invalidate_region`] for mounted plugin edge slots and the
//! native `PerfPanel`'s [`RetainedRegion`], so Rune splices only the active edge strip
//! (`CommitKind::Retained`) without running root `view::app()`.

use std::borrow::Cow;
use std::cell::Cell;
use std::hash::{Hash, Hasher};

use opencode_kernel::Slot;
use opencode_plugin_spec::SlotName;
use rune::{Cx, El, RetainedRegion, Tx, col, row};
use rune_psychoscript::Data;

use super::slots::{active_context, find_slots, hash_f64_bits, hash_of, norm_opt_str, opt_str};
use super::surfaces::{hash_dep_scoped, render_opt_lazy};
use crate::App;
use crate::palette::Pal;
use crate::plugin_host::services::map;
use crate::plugin_host::{Plugin, Tier, cx, dormant, window_slots_epoch};
use crate::route::Route;

/// Explicit per-edge lifecycle state machine for `window.bottom`, `window.left` and `window.right`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EdgeState {
    /// No live plugin contributes to this edge, or the edge has not been evaluated yet.
    #[default]
    Unresolved,
    /// Last render returned no visible elements for this full `inputs` hash (including `dims`).
    Empty { inputs: u64 },
    /// Last render returned at least one visible element.
    Shown,
}

impl EdgeState {
    #[inline]
    fn is_shown(self) -> bool {
        matches!(self, Self::Shown)
    }

    #[inline]
    fn stays_empty(self, inputs_hash: u64) -> bool {
        matches!(self, Self::Empty { inputs } if inputs == inputs_hash)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeEvent {
    NoLive,
    Resolved { visible: bool, inputs: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeEffect {
    Unchanged,
    Changed,
}

fn step_edge(state: &mut EdgeState, event: EdgeEvent) -> EdgeEffect {
    let next = match event {
        EdgeEvent::NoLive => EdgeState::Unresolved,
        EdgeEvent::Resolved { visible: true, .. } => EdgeState::Shown,
        EdgeEvent::Resolved { visible: false, inputs } => EdgeState::Empty { inputs },
    };
    if *state == next {
        return EdgeEffect::Unchanged;
    }
    *state = next;
    EdgeEffect::Changed
}

#[inline]
fn apply_edge(cell: &Cell<EdgeState>, event: EdgeEvent) {
    let mut state = cell.get();
    if step_edge(&mut state, event) == EdgeEffect::Changed {
        cell.set(state);
    }
}

/// Per-window [`RetainedRegion`] owners and explicit [`EdgeState`] machines for `window.bottom`,
/// `window.left` and `window.right`, stored in [`opencode_kernel::StateSlots`] so `struct App`
/// gains zero fields.
#[derive(Default)]
pub(crate) struct WindowSlotRegions {
    bottom: RetainedRegion,
    left: RetainedRegion,
    right: RetainedRegion,
    bottom_state: Cell<EdgeState>,
    left_state: Cell<EdgeState>,
    right_state: Cell<EdgeState>,
}

impl WindowSlotRegions {
    fn edge(&self, at: SlotName) -> Option<(&RetainedRegion, &Cell<EdgeState>)> {
        match at {
            SlotName::WindowBottom => Some((&self.bottom, &self.bottom_state)),
            SlotName::WindowLeft => Some((&self.left, &self.left_state)),
            SlotName::WindowRight => Some((&self.right, &self.right_state)),
            _ => None,
        }
    }
}

/// Static slot handle registering per-window [`WindowSlotRegions`] in `kernel::build`.
pub(crate) static WINDOW_SLOT_REGIONS: Slot<WindowSlotRegions> = Slot::new();

/// Output of resolving a global window edge slot (`window.bottom`, `window.left` or `window.right`).
pub struct WindowSlotRender {
    pub elements: Vec<El>,
    /// True strictly when a plugin edge resolved to `Shown` or the native `PerfPanel` occupies
    /// this edge, keeping speculative empty host mounts from suppressing `wasm32` mobile bleed.
    pub visible: bool,
}

struct SlotScan {
    any_live: bool,
    any_visible: bool,
    needs_context: bool,
    vh: u64,
}

/// Bundled `debug` returns `null` before reading `props.sessionId` while hidden (`empty`), so
/// once its deps are recorded it does not need session-context hashing until shown again.
#[inline]
fn window_slot_hashes_context(pl: &Plugin, is_empty: bool, has_deps: bool) -> bool {
    !(pl.tier == Tier::Bundled && pl.manifest.id == "debug" && is_empty && has_deps)
}

fn window_slot_context<'a>(
    app: &'a App,
    session_id: Option<&'a str>,
) -> (Option<&'a str>, Option<Cow<'a, str>>, Option<&'a str>) {
    let (server, active_dir) = active_context(app);
    let sid = norm_opt_str(session_id);
    let on_active = !app.live()
        || matches!(
            &*app.route,
            Route::Session { server, .. }
                if crate::servers::runtime::same_peer_key(server, crate::servers::runtime::active(app))
        );
    let dir = sid
        .filter(|_| on_active)
        .and_then(|id| app.session_untracked(id))
        .map(|s| Cow::Borrowed(s.directory.as_str()))
        .filter(|d| !d.is_empty())
        .or(active_dir)
        .filter(|d| !d.is_empty());
    (norm_opt_str(Some(server)), dir, sid)
}

fn route_session_id(app: &App) -> Option<&str> {
    match &*app.route {
        Route::Session { id, .. } => Some(id.as_str()),
        _ => None,
    }
}

fn region_key_for(at: SlotName) -> &'static str {
    match at {
        SlotName::WindowTop => "region-window-top",
        SlotName::WindowBottom => "region-window-bottom",
        SlotName::WindowLeft => "region-window-left",
        SlotName::WindowRight => "region-window-right",
        _ => "region-window-slot",
    }
}

#[inline]
fn with_slot_key<R>(name: &str, id: &str, f: impl FnOnce(&str) -> R) -> R {
    const PREFIX: &str = "slot:";
    let len = PREFIX.len().saturating_add(name.len()).saturating_add(1).saturating_add(id.len());
    if len <= 128 {
        let mut buf = [0u8; 128];
        let mut pos = 0;
        buf[..PREFIX.len()].copy_from_slice(PREFIX.as_bytes());
        pos += PREFIX.len();
        buf[pos..pos + name.len()].copy_from_slice(name.as_bytes());
        pos += name.len();
        buf[pos] = b':';
        pos += 1;
        buf[pos..pos + id.len()].copy_from_slice(id.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buf[..len]) {
            return f(key);
        }
    }
    let mut owned = String::with_capacity(len);
    owned.push_str(PREFIX);
    owned.push_str(name);
    owned.push(':');
    owned.push_str(id);
    f(&owned)
}

fn scan_window_slot(app: &App, at: SlotName) -> SlotScan {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let name = at.as_str();
    let mut vh = std::hash::DefaultHasher::new();
    let (mut any_live, mut any_visible, mut needs_context) = (false, false, false);
    for (_, pl) in plugins.listed() {
        let c = pl.half.contribs.borrow();
        let mut matched = false;
        let adopted = pl.adopted_script().is_some();
        let reads = pl.half.reads.borrow();
        let empty = pl.half.empty.borrow();
        let failed = pl.half.failed.borrow();
        for s in c.slots.iter().filter(|s| s.spec.at == at) {
            matched = true;
            if adopted && s.f("render").is_some() {
                any_live = true;
                (
                    pl.half.id.as_ref(),
                    pl.half.surface_version(pl.script()),
                    s.spec.id.as_str(),
                    s.spec.order,
                )
                    .hash(&mut vh);
                with_slot_key(name, &s.spec.id, |surf| {
                    let deps = reads.get(surf);
                    deps.is_some().hash(&mut vh);
                    if let Some(deps) = deps {
                        for dep in deps {
                            hash_dep_scoped(app, plugins, dep, &mut vh);
                        }
                    }
                    let is_empty = empty.contains(surf);
                    if window_slot_hashes_context(pl, is_empty, deps.is_some()) {
                        needs_context = true;
                    }
                    if !is_empty && !failed.contains(surf) {
                        any_visible = true;
                    }
                });
            }
        }
        drop((failed, empty, reads, c));
        if matched && !pl.running() {
            dormant::want_now(app, &pl.manifest.id);
        }
    }
    if any_live {
        let tip_prefix = match at {
            SlotName::WindowTop => "slot:window.top:",
            SlotName::WindowBottom => "slot:window.bottom:",
            SlotName::WindowLeft => "slot:window.left:",
            SlotName::WindowRight => "slot:window.right:",
            _ => "slot:window.",
        };
        (
            window_slots_epoch(),
            opencode_i18n::locale().id(),
            *app.appearance_state.reduced_motion,
            super::tooltip::slot_version(app, tip_prefix),
        )
            .hash(&mut vh);
    }
    SlotScan { any_live, any_visible, needs_context, vh: vh.finish() }
}

fn norm_dims(dims: Option<[f32; 2]>) -> Option<(Option<u64>, Option<u64>)> {
    let norm = |v: f32| (v.is_finite() && v > 0.0).then(|| hash_f64_bits(f64::from(v)));
    dims.map(|[w, h]| (norm(w), norm(h)))
}

/// Full slot input hash including readability stamps (matching `shell/view/session.rs`) and
/// normalized viewport dimensions (`props.width` / `props.height`).
fn slot_inputs_hash(
    p: &Pal,
    ctx_refs: Option<(Option<&str>, Option<&str>, Option<&str>)>,
    dims_key: Option<(Option<u64>, Option<u64>)>,
    vh: u64,
) -> u64 {
    hash_of(&(
        (p.theme, p.generation, p.dark, p.readable, opencode_ui::readability::stamp()),
        opencode_i18n::locale().id(),
        ctx_refs,
        dims_key,
        vh,
    ))
}

fn render_window_slot_inner(
    app: &App,
    p: &Pal,
    at: SlotName,
    session_id: Option<&str>,
    dims: Option<[f32; 2]>,
    scan: &SlotScan,
) -> (El, u64, bool) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let name = at.as_str();
    let region_key = region_key_for(at);
    let dims_key = norm_dims(dims);
    let ctx = scan.needs_context.then(|| window_slot_context(app, session_id));
    let ctx_refs = ctx.as_ref().map(|(s, d, id)| (*s, d.as_deref(), *id));
    let inputs_hash = slot_inputs_hash(p, ctx_refs, dims_key, scan.vh);
    let mut any_visible = scan.any_visible;
    let built = rune::region_with(region_key, inputs_hash, || {
        let found = find_slots(app, name);
        let is_bottom = matches!(at, SlotName::WindowTop | SlotName::WindowBottom);
        let base_ph = hash_of(&(is_bottom, dims_key));
        let ctx_ph =
            ctx_refs.map(|(srv, dir_ref, sid)| hash_of(&(srv, dir_ref, sid, is_bottom, dims_key)));
        let mut all = found
            .into_iter()
            .enumerate()
            .filter_map(|(seq, (i, order, id, f))| {
                with_slot_key(name, &id, |key| {
                    let plugin = &plugins.list[i];
                    let hash_ctx = window_slot_hashes_context(
                        plugin,
                        plugin.half.empty.borrow().contains(key),
                        plugin.half.reads.borrow().contains_key(key),
                    );
                    let ph = if hash_ctx {
                        ctx_ph.unwrap_or_else(|| {
                            let (srv, dir, sid) = window_slot_context(app, session_id);
                            hash_of(&(srv, dir.as_deref(), sid, is_bottom, dims_key))
                        })
                    } else {
                        base_ph
                    };
                    let built = render_opt_lazy(app, p, i, key, &f?, ph, || {
                        let mut props = if let Some((srv, dir_ref, sid)) = ctx_refs {
                            map([
                                ("server", opt_str(srv)),
                                ("directory", opt_str(dir_ref)),
                                ("sessionId", opt_str(sid)),
                            ])
                        } else {
                            let (srv, dir, sid) = window_slot_context(app, session_id);
                            map([
                                ("server", opt_str(srv)),
                                ("directory", opt_str(dir.as_deref())),
                                ("sessionId", opt_str(sid)),
                            ])
                        };
                        if is_bottom && let Data::Map(m) = &mut props {
                            m.insert("active".into(), Data::Bool(true));
                            m.insert("compact".into(), Data::Bool(false));
                            m.insert("shown".into(), Data::Bool(true));
                        }
                        if let (Some([w, h]), Data::Map(m)) = (dims, &mut props) {
                            if w.is_finite() && w > 0.0 {
                                m.insert("width".into(), Data::Number(f64::from(w)));
                            }
                            if h.is_finite() && h > 0.0 {
                                m.insert("height".into(), Data::Number(f64::from(h)));
                            }
                        }
                        props
                    })?;
                    Some((order, seq, built))
                })
            })
            .collect::<Vec<_>>();
        if all.len() > 1 {
            all.sort_unstable_by_key(|(order, seq, _)| (*order, *seq));
        }
        any_visible = !all.is_empty();
        let box_el = if is_bottom { col().w_full() } else { row().h_full() };
        box_el.key(region_key).children(all.into_iter().map(|(_, _, el)| el))
    });
    (built, inputs_hash, any_visible)
}

/// Mounts a window-level edge slot (`window.bottom` or `window.right`) onto `host` as a
/// [`RetainedRegion`] whose builder runs inside `in_retained_region`, sharing a single scoped
/// `rune::region_with` entry across both full rebuilds and isolated `CommitKind::Retained` splices.
pub fn window_slot(
    app: &App,
    p: &Pal,
    at: SlotName,
    include_route_session: bool,
    dims: Option<[f32; 2]>,
    host: El,
) -> WindowSlotRender {
    let session_id = include_route_session.then(|| route_session_id(app)).flatten();
    let scan = scan_window_slot(app, at);
    let regions = app.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS);
    let edge = regions.and_then(|r| r.edge(at));
    if !scan.any_live {
        if let Some((_, state)) = edge {
            apply_edge(state, EdgeEvent::NoLive);
        }
        return WindowSlotRender { elements: Vec::new(), visible: false };
    }
    let Some((region, state)) = edge else {
        let (built, _, any_visible) =
            render_window_slot_inner(app, p, at, session_id, dims, &scan);
        return WindowSlotRender {
            elements: if any_visible { vec![host.child(built)] } else { Vec::new() },
            visible: any_visible,
        };
    };
    let dims_key = norm_dims(dims);
    let ctx = scan.needs_context.then(|| window_slot_context(app, session_id));
    let ctx_refs = ctx.as_ref().map(|(s, d, id)| (*s, d.as_deref(), *id));
    let inputs_hash = slot_inputs_hash(p, ctx_refs, dims_key, scan.vh);
    if !scan.any_visible && state.get().stays_empty(inputs_hash) {
        return WindowSlotRender { elements: Vec::new(), visible: false };
    }
    let visible = state.get().is_shown();
    let mounted = host.retained(region, move |s: &App, cx: &mut Cx<App>| {
        let p = &crate::view::WindowPalette::sync_retained(s, cx);
        let sid = include_route_session.then(|| route_session_id(s)).flatten();
        let scan = scan_window_slot(s, at);
        let region_key = region_key_for(at);
        if !scan.any_live {
            if let Some((_, state)) =
                s.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS).and_then(|r| r.edge(at))
            {
                apply_edge(state, EdgeEvent::NoLive);
            }
            let box_el = if matches!(at, SlotName::WindowTop | SlotName::WindowBottom) { col().w_full() } else { row().h_full() };
            return box_el.key(region_key);
        }
        let (built, inputs, any_visible) = render_window_slot_inner(s, p, at, sid, dims, &scan);
        if let Some((_, state)) =
            s.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS).and_then(|r| r.edge(at))
        {
            apply_edge(state, EdgeEvent::Resolved { visible: any_visible, inputs });
        }
        built
    });
    WindowSlotRender { elements: vec![mounted], visible }
}

/// Routes an isolated telemetry publish to the mounted `window.bottom` / `window.right` plugin
/// [`RetainedRegion`] handle(s) and/or the native `PerfPanel`'s [`RetainedRegion`], returning
/// `true` when every live `Dep::Perf` reader (and the active native panel) sits inside a currently
/// mounted edge region so the caller can skip root `view::app()` (`CommitKind::Retained`).
///
/// Returns `false` (triggering a normal full rebuild) whenever an auxiliary window is open, any
/// plugin surface outside `window.bottom` / `window.right` reads `Dep::Perf`, the native panel
/// pushed a root-overlay toast or is not yet mounted on its active edge, or nothing matched.
pub fn invalidate_perf_window_slots(app: &App, tx: &mut Tx) -> bool {
    if crate::plugin_host::aux_windows::has_open(app) {
        return false;
    }
    let native_edge = crate::shell::perf::active_edge(app);
    let native_region = match native_edge {
        Some(edge) => match crate::shell::perf::try_mounted_region(app, edge) {
            Some(region) => Some(region),
            None => return false,
        },
        None => {
            if crate::shell::perf::take_needs_root_rebuild(app) {
                return false;
            }
            None
        }
    };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (mut need_bottom, mut need_left, mut need_right) = (false, false, false);
    for (_, pl) in plugins.running() {
        let reads = pl.half.reads.borrow();
        for (surface, deps) in reads.iter() {
            if !deps.contains(&cx::Dep::Perf) {
                continue;
            }
            if surface.starts_with("slot:window.bottom:") {
                need_bottom = true;
            } else if surface.starts_with("slot:window.left:") {
                need_left = true;
            } else if surface.starts_with("slot:window.right:") {
                need_right = true;
            } else {
                return false;
            }
        }
    }
    if !need_bottom && !need_left && !need_right && native_region.is_none() {
        return false;
    }
    let regions = if need_bottom || need_left || need_right {
        let Some(r) = app.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS) else {
            return false;
        };
        if (need_bottom && !r.bottom.is_mounted())
            || (need_left && !r.left.is_mounted())
            || (need_right && !r.right.is_mounted())
        {
            return false;
        }
        Some(r)
    } else {
        None
    };
    if let Some(r) = regions {
        if need_bottom {
            tx.invalidate_region(r.bottom.token());
        }
        if need_left {
            tx.invalidate_region(r.left.token());
        }
        if need_right {
            tx.invalidate_region(r.right.token());
        }
    }
    if let Some(region) = native_region {
        tx.invalidate_region(region.token());
    }
    true
}
