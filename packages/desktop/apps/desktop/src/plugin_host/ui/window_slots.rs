//! Retained reactive boundaries for global window edge plugin slots (`window.bottom` and
//! `window.right`).
//!
//! Both slots sit as top-level siblings of `window-body` / `window-main` in `view::shell` and
//! `settings_window::shell` — completely outside the cached page and sidebar `region_with` scopes
//! (avoiding `has_retained` propagation onto `session`, `timeline-fade`, or `sidebar`). During
//! isolated `Dep::Perf` updates (steady telemetry publishes or `perf`-only async SVG decodes),
//! [`invalidate_perf_window_slots`] routes the refresh through [`Tx::invalidate_region`] so Rune
//! splices only the active edge strip (`CommitKind::Retained`) without running root `view::app()`,
//! automatically falling back to a full rebuild if outer dimensions change or a plugin renders an
//! unsupported subtree (`scroll`, `text_input`, `portal`, `above`, `modal`).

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
use crate::plugin_host::{Plugin, Tier, cx, dormant, epoch};
use crate::route::Route;

/// Explicit per-edge lifecycle state machine for `window.bottom` and `window.right`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum EdgeState {
    /// No live plugin contributes to this edge, or the edge has not been evaluated yet.
    #[default]
    Unresolved,
    /// Last render returned no visible elements for this full `inputs` hash (including `dims`).
    Empty { inputs: u64 },
    /// Last render returned at least one visible element (`perf`: bundled `perf` rendered).
    Shown { perf: bool },
}

impl EdgeState {
    #[inline]
    fn is_shown(self) -> bool {
        matches!(self, Self::Shown { .. })
    }

    #[inline]
    fn perf(self) -> bool {
        matches!(self, Self::Shown { perf: true })
    }

    #[inline]
    fn stays_empty(self, inputs_hash: u64) -> bool {
        matches!(self, Self::Empty { inputs } if inputs == inputs_hash)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeEvent {
    NoLive,
    Resolved { visible: bool, perf: bool, inputs: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeEffect {
    Unchanged,
    Changed,
}

fn step_edge(state: &mut EdgeState, event: EdgeEvent) -> EdgeEffect {
    let next = match event {
        EdgeEvent::NoLive => EdgeState::Unresolved,
        EdgeEvent::Resolved { visible: true, perf, .. } => EdgeState::Shown { perf },
        EdgeEvent::Resolved { visible: false, inputs, .. } => EdgeState::Empty { inputs },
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

/// Tracks which mounted edge builders still need to expand in the current full rebuild so
/// `shell::perf::note_slot_display` flushes once both edges report, preventing a transient
/// `SlotDisplay::Hidden` dip when switching `perf` between `window.right` and `window.bottom`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PendingEdges {
    #[default]
    None,
    Bottom,
    Right,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingEvent {
    BeginFrame { bottom_mounted: bool, right_mounted: bool },
    Expanded(SlotName),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingEffect {
    Defer,
    FlushDisplay,
}

fn step_pending(state: &mut PendingEdges, event: PendingEvent) -> PendingEffect {
    *state = match (*state, event) {
        (_, PendingEvent::BeginFrame { bottom_mounted: true, right_mounted: true }) => {
            PendingEdges::Both
        }
        (_, PendingEvent::BeginFrame { bottom_mounted: true, right_mounted: false }) => {
            PendingEdges::Bottom
        }
        (_, PendingEvent::BeginFrame { bottom_mounted: false, right_mounted: true }) => {
            PendingEdges::Right
        }
        (_, PendingEvent::BeginFrame { bottom_mounted: false, right_mounted: false }) => {
            PendingEdges::None
        }
        (PendingEdges::Both, PendingEvent::Expanded(SlotName::WindowBottom)) => PendingEdges::Right,
        (PendingEdges::Both, PendingEvent::Expanded(SlotName::WindowRight)) => PendingEdges::Bottom,
        (PendingEdges::Bottom, PendingEvent::Expanded(SlotName::WindowBottom))
        | (PendingEdges::Right, PendingEvent::Expanded(SlotName::WindowRight))
        | (PendingEdges::None, PendingEvent::Expanded(_)) => PendingEdges::None,
        (other, PendingEvent::Expanded(_)) => other,
    };
    if *state == PendingEdges::None {
        PendingEffect::FlushDisplay
    } else {
        PendingEffect::Defer
    }
}

/// Per-window [`RetainedRegion`] owners and explicit [`EdgeState`] machines for `window.bottom`
/// and `window.right`, stored in [`opencode_kernel::StateSlots`] so `struct App` gains zero fields.
#[derive(Default)]
pub(crate) struct WindowSlotRegions {
    bottom: RetainedRegion,
    right: RetainedRegion,
    bottom_state: Cell<EdgeState>,
    right_state: Cell<EdgeState>,
    pending: Cell<PendingEdges>,
    viewport: Cell<Option<[f32; 2]>>,
}

impl WindowSlotRegions {
    fn edge(&self, at: SlotName) -> Option<(&RetainedRegion, &Cell<EdgeState>)> {
        match at {
            SlotName::WindowBottom => Some((&self.bottom, &self.bottom_state)),
            SlotName::WindowRight => Some((&self.right, &self.right_state)),
            _ => None,
        }
    }
}

/// Static slot handle registering per-window [`WindowSlotRegions`] in `kernel::build`.
pub(crate) static WINDOW_SLOT_REGIONS: Slot<WindowSlotRegions> = Slot::new();

/// Output of resolving a global window edge slot (`window.bottom` or `window.right`).
pub struct WindowSlotRender {
    pub elements: Vec<El>,
    /// True strictly when the edge's resolved [`EdgeState`] is `Shown`, keeping speculative empty
    /// host mounts from suppressing `wasm32` mobile safe-area bleed.
    pub visible: bool,
}

struct SlotScan {
    any_live: bool,
    any_visible: bool,
    perf_visible: bool,
    needs_context: bool,
    vh: u64,
}

/// Bundled `perf` renders window-global telemetry using only `props.width` / `props.height`;
/// skipping `(server, directory, sessionId)` keeps tab switches from rebuilding `plugin:perf`.
#[inline]
fn window_slot_needs_context(pl: &Plugin) -> bool {
    !(pl.tier == Tier::Bundled && pl.manifest.id == "perf")
}

/// Bundled `debug` returns `null` before reading `props.sessionId` while hidden (`empty`), so
/// once its deps are recorded it does not need session-context hashing until shown again.
#[inline]
fn window_slot_hashes_context(pl: &Plugin, is_empty: bool, has_deps: bool) -> bool {
    window_slot_needs_context(pl)
        && !(pl.tier == Tier::Bundled && pl.manifest.id == "debug" && is_empty && has_deps)
}

fn window_slot_context<'a>(
    app: &'a App,
    session_id: Option<&'a str>,
) -> (Option<&'a str>, Option<Cow<'a, str>>, Option<&'a str>) {
    let (server, active_dir) = active_context(app);
    let sid = norm_opt_str(session_id);
    let dir = sid
        .and_then(|id| app.session(id).map(|s| Cow::Borrowed(s.directory.as_str())))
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
        SlotName::WindowBottom => "region-window-bottom",
        SlotName::WindowRight => "region-window-right",
        _ => "region-window-slot",
    }
}

fn scan_window_slot(app: &App, at: SlotName) -> SlotScan {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let name = at.as_str();
    let mut vh = std::hash::DefaultHasher::new();
    let (mut any_live, mut any_visible, mut perf_visible, mut needs_context) =
        (false, false, false, false);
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
                let surf = format!("slot:{name}:{}", s.spec.id);
                let deps = reads.get(&surf);
                deps.is_some().hash(&mut vh);
                if let Some(deps) = deps {
                    for dep in deps {
                        hash_dep_scoped(app, plugins, dep, &mut vh);
                    }
                }
                let is_empty = empty.contains(&surf);
                if window_slot_hashes_context(pl, is_empty, deps.is_some()) {
                    needs_context = true;
                }
                if !is_empty && !failed.contains(&surf) {
                    any_visible = true;
                    if pl.tier == Tier::Bundled && pl.manifest.id == "perf" {
                        perf_visible = true;
                    }
                }
            }
        }
        drop((failed, empty, reads, c));
        if matched && !pl.running() {
            dormant::want_now(app, &pl.manifest.id);
        }
    }
    if any_live {
        let tip_prefix = match at {
            SlotName::WindowBottom => "slot:window.bottom:",
            SlotName::WindowRight => "slot:window.right:",
            _ => "slot:window.",
        };
        (
            epoch(),
            *app.appearance_state.reduced_motion,
            super::tooltip::slot_version(app, tip_prefix),
        )
            .hash(&mut vh);
    }
    SlotScan { any_live, any_visible, perf_visible, needs_context, vh: vh.finish() }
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
) -> (El, u64, bool, bool) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let name = at.as_str();
    let region_key = region_key_for(at);
    let dims_key = norm_dims(dims);
    let ctx = scan.needs_context.then(|| window_slot_context(app, session_id));
    let ctx_refs = ctx.as_ref().map(|(s, d, id)| (*s, d.as_deref(), *id));
    let inputs_hash = slot_inputs_hash(p, ctx_refs, dims_key, scan.vh);
    let (mut any_visible, mut perf_visible) = (scan.any_visible, scan.perf_visible);
    let built = rune::region_with(region_key, inputs_hash, || {
        let found = find_slots(app, name);
        let is_bottom = at == SlotName::WindowBottom;
        let base_ph = hash_of(&(is_bottom, dims_key));
        let ctx_ph =
            ctx_refs.map(|(srv, dir_ref, sid)| hash_of(&(srv, dir_ref, sid, is_bottom, dims_key)));
        let mut perf_hit = false;
        let mut all = found
            .into_iter()
            .filter_map(|(i, order, id, f)| {
                let key = format!("slot:{name}:{id}");
                let plugin = &plugins.list[i];
                let slot_ctx = window_slot_needs_context(plugin);
                let hash_ctx = window_slot_hashes_context(
                    plugin,
                    plugin.half.empty.borrow().contains(&key),
                    plugin.half.reads.borrow().contains_key(&key),
                );
                let ph = if hash_ctx {
                    ctx_ph.unwrap_or_else(|| {
                        let (srv, dir, sid) = window_slot_context(app, session_id);
                        hash_of(&(srv, dir.as_deref(), sid, is_bottom, dims_key))
                    })
                } else {
                    base_ph
                };
                let built = render_opt_lazy(app, p, i, &key, &f?, ph, || {
                    let mut props = if !slot_ctx {
                        map([
                            ("server", Data::Nil),
                            ("directory", Data::Nil),
                            ("sessionId", Data::Nil),
                        ])
                    } else if let Some((srv, dir_ref, sid)) = ctx_refs {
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
                if plugin.tier == Tier::Bundled && plugin.manifest.id == "perf" {
                    perf_hit = true;
                }
                Some((order, built))
            })
            .collect::<Vec<_>>();
        if all.len() > 1 {
            all.sort_by_key(|(order, _)| *order);
        }
        any_visible = !all.is_empty();
        perf_visible = perf_hit;
        let box_el = if is_bottom { col().w_full() } else { row().h_full() };
        box_el.key(region_key).children(all.into_iter().map(|(_, el)| el))
    });
    (built, inputs_hash, any_visible, perf_visible)
}

fn sync_perf_slot_display(app: &App) {
    let Some(regions) = app.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS) else {
        return;
    };
    let display = match (regions.bottom_state.get().perf(), regions.right_state.get().perf()) {
        (true, _) => crate::shell::perf::SlotDisplay::Bottom,
        (false, true) => crate::shell::perf::SlotDisplay::Right,
        (false, false) => crate::shell::perf::SlotDisplay::Hidden,
    };
    crate::shell::perf::note_slot_display(app, display, regions.viewport.get());
}

fn note_edge_expanded(app: &App, at: SlotName) {
    let Some(regions) = app.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS) else {
        return;
    };
    let mut pending = regions.pending.get();
    let effect = step_pending(&mut pending, PendingEvent::Expanded(at));
    regions.pending.set(pending);
    if effect == PendingEffect::FlushDisplay {
        sync_perf_slot_display(app);
    }
}

/// Records the latest window viewport and arms deferred display publishing for the edges mounted
/// on this full rebuild, flushing `SlotDisplay::Hidden` immediately when neither edge is mounted.
pub(crate) fn finish_window_slots(
    app: &App,
    viewport: Option<[f32; 2]>,
    bottom_mounted: bool,
    right_mounted: bool,
) {
    let Some(regions) = app.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS) else {
        crate::shell::perf::note_slot_display(
            app,
            crate::shell::perf::SlotDisplay::Hidden,
            viewport,
        );
        return;
    };
    regions.viewport.set(viewport);
    if !bottom_mounted && regions.bottom_state.get().is_shown() {
        apply_edge(&regions.bottom_state, EdgeEvent::NoLive);
    }
    if !right_mounted && regions.right_state.get().is_shown() {
        apply_edge(&regions.right_state, EdgeEvent::NoLive);
    }
    let mut pending = regions.pending.get();
    let effect =
        step_pending(&mut pending, PendingEvent::BeginFrame { bottom_mounted, right_mounted });
    regions.pending.set(pending);
    if effect == PendingEffect::FlushDisplay {
        sync_perf_slot_display(app);
    }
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
        let (built, _, any_visible, _) =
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
        let p = crate::view::sync_window_palette(s, cx);
        let sid = include_route_session.then(|| route_session_id(s)).flatten();
        let scan = scan_window_slot(s, at);
        let region_key = region_key_for(at);
        if !scan.any_live {
            if let Some((_, state)) =
                s.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS).and_then(|r| r.edge(at))
            {
                apply_edge(state, EdgeEvent::NoLive);
            }
            note_edge_expanded(s, at);
            let box_el = if at == SlotName::WindowBottom { col().w_full() } else { row().h_full() };
            return box_el.key(region_key);
        }
        let (built, inputs, any_visible, perf_visible) =
            render_window_slot_inner(s, p, at, sid, dims, &scan);
        if let Some((_, state)) =
            s.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS).and_then(|r| r.edge(at))
        {
            apply_edge(state, EdgeEvent::Resolved { visible: any_visible, perf: perf_visible, inputs });
        }
        note_edge_expanded(s, at);
        built
    });
    WindowSlotRender { elements: vec![mounted], visible }
}

/// Routes an isolated `Dep::Perf` refresh (telemetry publish or `perf`-only SVG decode) to the
/// mounted `window.bottom` / `window.right` [`RetainedRegion`] handle(s), returning `true` when
/// every live `Dep::Perf` reader sits inside a currently mounted edge slot so the caller can skip
/// a full root `view::app()` rebuild (`CommitKind::Retained`).
///
/// Returns `false` (triggering a normal full rebuild) whenever an auxiliary window is open, any
/// surface outside `window.bottom` / `window.right` reads `Dep::Perf`, no slot has recorded
/// `Dep::Perf` yet, or a targeted edge region is not currently mounted.
pub fn invalidate_perf_window_slots(app: &App, tx: &mut Tx) -> bool {
    if crate::plugin_host::aux_windows::has_open(app) {
        return false;
    }
    let Some(regions) = app.kernel.slots.try_untracked(&WINDOW_SLOT_REGIONS) else {
        return false;
    };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let (mut need_bottom, mut need_right) = (false, false);
    for (_, pl) in plugins.running() {
        let reads = pl.half.reads.borrow();
        for (surface, deps) in reads.iter() {
            if !deps.contains(&cx::Dep::Perf) {
                continue;
            }
            if surface.starts_with("slot:window.bottom:") {
                need_bottom = true;
            } else if surface.starts_with("slot:window.right:") {
                need_right = true;
            } else {
                return false;
            }
        }
    }
    if !need_bottom && !need_right {
        return false;
    }
    if (need_bottom && !regions.bottom.is_mounted()) || (need_right && !regions.right.is_mounted())
    {
        return false;
    }
    if need_bottom {
        tx.invalidate_region(regions.bottom.token());
    }
    if need_right {
        tx.invalidate_region(regions.right.token());
    }
    true
}
