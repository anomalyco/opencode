//! Native [`PerfPanel`] shell rendering, action dispatch, theme mapping, and layout persistence.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_storage::Lookup;
use rune::{Cx, El, Shape, Tx, col, el, row};
use rune_perf_monitor::ui::{
    ChartOpts, LiveRing, PerfAction, PerfAttribution, PerfChartKind, PerfLayout, PerfPanel,
    PerfPanelState, PerfSpanEntry, PerfTheme, build_live_shape, format_summary_text,
};

use super::residency;
use super::{PERF, PanelMode, SlotEdge, apply_control, export, hide_panel};
use crate::App;
use crate::palette::Pal;

/// Lazily allocated live bar ring backing third-party `ui.perfChart` callers through upstream
/// [`build_live_shape`]. Remains `None` (zero bytes, zero per-frame work) unless a plugin mounts
/// a live bar chart.
pub(crate) struct PluginLiveChart {
    pub(crate) drawn_gen: Rc<Cell<u64>>,
    ring: RefCell<LiveRing>,
    ceil_ms: Cell<f32>,
    last_seq: Cell<u64>,
    budget_ms: f32,
}

impl PluginLiveChart {
    pub(super) fn new(state: &PerfPanelState, drawn_seq: u64, budget_ms: f32) -> Self {
        let live = Self {
            drawn_gen: Rc::new(Cell::new(0)),
            ring: RefCell::new(LiveRing::new()),
            ceil_ms: Cell::new(state.ceil_ms()),
            last_seq: Cell::new(u64::MAX),
            budget_ms,
        };
        live.sync(state, drawn_seq, true);
        live
    }

    pub(super) fn sync(&self, state: &PerfPanelState, drawn_seq: u64, force: bool) {
        if !force && self.last_seq.get() == drawn_seq {
            return;
        }
        let Ok(mut ring) = self.ring.try_borrow_mut() else {
            return;
        };
        ring.clear();
        for bar in state.live_ring_bars() {
            ring.push(bar);
        }
        self.ceil_ms.set(state.ceil_ms());
        self.last_seq.set(drawn_seq);
        self.drawn_gen.set(self.drawn_gen.get().wrapping_add(1));
    }

    /// Paints a live chart into Rune's recycled [`Shape`] buffer using upstream `build_live_shape`.
    pub(crate) fn build_shape(
        &self,
        kind: PerfChartKind,
        theme: &PerfTheme,
        size: [f32; 2],
        scale: f32,
        opts: &ChartOpts,
        shape: Shape,
    ) -> Shape {
        let Ok(ring) = self.ring.try_borrow() else {
            return shape;
        };
        build_live_shape(
            kind,
            &ring,
            self.budget_ms,
            self.ceil_ms.get(),
            theme,
            size,
            scale,
            opts,
            shape,
        )
    }
}

const PANEL_TITLE: &str = "OpenCode Performance";
const PREF_NS: &str = "opencode.global.dat";
const PREF_KEY: &str = "perf.panel";

/// Maps OpenCode's active [`Pal`] onto [`PerfTheme`], preserving upstream's achromatic 9-stop
/// stage ramp, WCAG AA amber (`#9a6b1a` light / `#e0b868` dark), and strict vermilion breach
/// restraint while blending chrome with custom themes.
pub fn perf_theme(p: &Pal) -> PerfTheme {
    let mut t = PerfTheme::for_dark(p.dark);
    t.bg_base = p.bg_base;
    t.surface_1 = p.layer1;
    t.surface_hover = p.hover;
    t.surface_press = p.pressed;
    t.border_base = p.border;
    t.border_weak = p.border_muted;
    t.text_chrome = p.text;
    t.text_muted = p.muted;
    t.text_faint = p.faint;
    t.icon_weak = p.icon_muted;
    t.focus_ring = p.ring;
    t
}

/// Per-window live host sub-span snapshot cached strictly once per `pub_rev` so rapid encoded
/// frames between 1 Hz scalar publishes never bust the panel's `rune::region_with` memo cache.
#[derive(Default)]
pub(super) struct SpanCache {
    pub_rev: u64,
    populated: bool,
    spans: Vec<PerfSpanEntry<'static>>,
    digest: u64,
}

impl SpanCache {
    pub(super) fn clear(&mut self) {
        self.populated = false;
        self.spans.clear();
        self.digest = 0;
    }

    fn refresh(&mut self, pub_rev: u64, state: &rune_perf_monitor::ui::PerfPanelState) {
        if !self.populated || self.pub_rev != pub_rev {
            self.spans = state.recent_host_spans();
            self.digest = spans_digest(&self.spans);
            self.pub_rev = pub_rev;
            self.populated = true;
        }
    }
}

/// Mounts the native [`PerfPanel`] for `edge` inside its dedicated `RetainedRegion` on `host`,
/// returning `None` immediately when closed, on a fixture stage, or docked to the opposite edge.
pub fn render_edge(
    app: &App,
    edge: SlotEdge,
    dims: Option<[f32; 2]>,
    zoom_sz: Option<[f32; 2]>,
    host: El,
) -> Option<El> {
    if app.fixture_run.stage.is_some() {
        return None;
    }
    let slot = app.kernel.slots.try_untracked(&PERF)?;
    if !slot.state.is_visible() {
        return None;
    }
    let layout = slot.state.layout();
    let matches_edge = match edge {
        SlotEdge::Bottom => layout.is_bottom(),
        SlotEdge::Right => layout.is_right(),
    };
    if !matches_edge {
        return None;
    }
    let region = match edge {
        SlotEdge::Bottom => &slot.bottom_region,
        SlotEdge::Right => &slot.right_region,
    };
    Some(host.retained(region, move |s: &App, cx: &mut Cx<App>| {
        let p = &crate::view::sync_window_palette(s, cx);
        render_edge_inner(s, p, cx, edge, dims, zoom_sz)
    }))
}

fn render_edge_inner(
    app: &App,
    p: &Pal,
    cx: &Cx<App>,
    edge: SlotEdge,
    dims: Option<[f32; 2]>,
    zoom_sz: Option<[f32; 2]>,
) -> El {
    let region_key = match edge {
        SlotEdge::Bottom => "region-native-perf-bottom",
        SlotEdge::Right => "region-native-perf-right",
    };
    let Some(slot) = (app.fixture_run.stage.is_none())
        .then(|| app.kernel.slots.try_untracked(&PERF))
        .flatten()
        .filter(|s| s.state.is_visible())
    else {
        return el().key(region_key).size(0.0, 0.0);
    };
    let layout = slot.state.layout();
    let matches_edge = match edge {
        SlotEdge::Bottom => layout.is_bottom(),
        SlotEdge::Right => layout.is_right(),
    };
    if !matches_edge {
        return el().key(region_key).size(0.0, 0.0);
    }
    if let Some([zw, zh]) = zoom_sz
        && zw.is_finite()
        && zh.is_finite()
        && zw > 0.0
        && zh > 0.0
    {
        slot.viewport.set([zw.round() as u32, zh.round() as u32]);
    }
    let [vw, vh] = dims.or(zoom_sz).unwrap_or_else(|| {
        let (w, h) = cx.window_size();
        [w, h]
    });
    let vw = if vw.is_finite() && vw > 0.0 { vw } else { 1280.0 };
    let vh = if vh.is_finite() && vh > 0.0 { vh } else { 760.0 };

    let snap = slot.state.snapshot();
    let (win_rev, proc_rev, heap_live) = snap.as_ref().map_or((0, 0, None), |s| {
        (s.window.revision, s.process.revision, s.process.latest().and_then(|m| m.heap_live_bytes))
    });
    let pub_rev = slot.state.pub_rev();
    let cached_res = (slot.mode != PanelMode::Seeded)
        .then(|| {
            slot.cached_residency.borrow_mut().refresh(
                pub_rev,
                app,
                slot.frozen_residency,
                slot.state.is_frozen(),
            )
        })
        .flatten();
    let gauges = residency::memory_gauges(slot.current_allocator(), heap_live, cached_res);
    // Show cached host sub-spans strictly in expanded `RightFull`:
    // - `BottomTape` / `RightTape` (incl. auto-collapsed) never display host spans.
    // - Upstream `layout_full.rs:132` hides `BottomFull`'s 3-column `Cache` footer whenever
    //   `!ctx.attribution.spans.is_empty()`, so `BottomFull` passes `&[]` to keep `Cache` visible.
    // - `RightFull` (`layout_full.rs:304`) keeps its `Cache` footer alongside up to 4 spans.
    // - `CopySummary` still exports full live `recent_host_spans()` regardless of active layout.
    let show_live_spans = slot.mode != PanelMode::Seeded
        && layout == PerfLayout::RightFull
        && !layout.is_forced_compact(vw, vh);
    if show_live_spans {
        slot.cached_spans.borrow_mut().refresh(pub_rev, &slot.state);
    }
    let cached_ref = show_live_spans.then(|| slot.cached_spans.borrow());
    let spans_slice: &[PerfSpanEntry<'static>] =
        cached_ref.as_deref().map_or(&[], |c| c.spans.as_slice());
    let span_dig = cached_ref.as_deref().map_or(0, |c| c.digest);

    let close_hint = close_shortcut_hint(app);
    let export_busy = slot.export_gate.is_saving();
    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let inputs = (
        layout,
        slot.state.stage_mode(),
        (pub_rev, win_rev, proc_rev),
        export_busy,
        (p.theme, p.generation, p.dark),
        rtl,
        (vw.to_bits(), vh.to_bits()),
        (gauges.digest(), span_dig),
        close_hint.as_ref(),
    );
    let theme = perf_theme(p);
    rune::region_with(region_key, inputs, || {
        let attr = PerfAttribution { spans: spans_slice, gauges: gauges.as_slice() };
        let card = PerfPanel::new(&slot.state)
            .title(PANEL_TITLE)
            .theme(theme)
            .attribution(attr)
            .export_enabled(true)
            .export_busy(export_busy)
            .viewport(vw, vh)
            .auto_compact(true)
            .close_shortcut_hint(close_hint.as_ref())
            .view(cx, handle_action);
        // Omit inner `.key(...)`: `rune::region_with` keys the returned root with `region_key`.
        match edge {
            SlotEdge::Bottom => col().w_full().px(8.0).pb(8.0).shrink_by(0.0).child(card),
            // Logical trailing inset auto-mirrors under `Direction::Rtl`.
            SlotEdge::Right => row().h_full().pr(8.0).pb(8.0).shrink_by(0.0).child(card),
        }
    })
}

fn handle_action(app: &mut App, action: PerfAction, tx: &mut Tx) {
    match action {
        PerfAction::SetLayout(layout) => {
            let seeded = {
                let slot = app.kernel.slots.get_or_default(&PERF);
                slot.state.set_layout(layout);
                slot.mode == PanelMode::Seeded
            };
            if !seeded && !crate::headless() {
                save_layout(layout);
            }
            tx.instant();
        }
        PerfAction::SetStageMode(mode) => {
            app.kernel.slots.get_or_default(&PERF).state.set_stage_mode(mode);
            tx.instant();
        }
        PerfAction::Control(cmd) => {
            apply_control(app, cmd, tx);
            tx.instant();
        }
        PerfAction::Close => hide_panel(app, tx),
        PerfAction::CopySummary => {
            let copied = app.kernel.slots.try_untracked(&PERF).and_then(|slot| {
                let snap = slot.state.snapshot()?;
                let heap_live = snap.process.latest().and_then(|m| m.heap_live_bytes);
                let res = (slot.mode != PanelMode::Seeded)
                    .then(|| residency::export_snapshot(app, slot.frozen_residency, slot.state.is_frozen()))
                    .flatten();
                let gauges = residency::memory_gauges(slot.current_allocator(), heap_live, res);
                let spans = slot.state.recent_host_spans();
                let attr = PerfAttribution { spans: &spans, gauges: gauges.as_slice() };
                let mut text = format_summary_text(Some(PANEL_TITLE), &snap, attr);
                residency::append_summary(&mut text, res);
                Some(text)
            });
            if let Some(text) = copied {
                tx.copy(text);
                crate::status_toast::say(app, "Performance snapshot copied", "");
                tx.instant();
            }
        }
        PerfAction::ExportTrace => export::start_native_export(app, tx),
    }
}

fn spans_digest(spans: &[PerfSpanEntry<'_>]) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    spans.len().hash(&mut h);
    for sp in spans {
        let pct_bits = sp.share_pct.map(|v| if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() });
        (sp.name, sp.stage, sp.duration_us, pct_bits).hash(&mut h);
    }
    h.finish()
}

fn close_shortcut_hint(app: &App) -> Cow<'static, str> {
    if let Some(kb) = crate::keymap::overrides::bindings("perf.toggle") {
        let text = kb.first().map_or_else(String::new, |s| crate::keymap::sequence::label(s.chords()));
        return if text.is_empty() { Cow::Borrowed("") } else { Cow::Owned(text) };
    }
    if let Some(chord) = app.kernel.commands.get("perf.toggle").and_then(|c| c.chord()) {
        let text = crate::keymap::label(chord);
        if !text.is_empty() {
            return Cow::Owned(text);
        }
    }
    Cow::Borrowed("Ctrl/Cmd+Shift+F3")
}

fn normalize_edge_right(raw: &str) -> Option<bool> {
    match raw {
        "right" | "side" | "split" => Some(true),
        "bottom" => Some(false),
        _ => None,
    }
}

fn layout_from_parts(right: bool, compact: bool) -> PerfLayout {
    match (right, compact) {
        (false, true) => PerfLayout::BottomTape,
        (false, false) => PerfLayout::BottomFull,
        (true, true) => PerfLayout::RightTape,
        (true, false) => PerfLayout::RightFull,
    }
}

fn read_legacy_plugin_json(key: &str) -> Option<serde_json::Value> {
    let ns = opencode_storage::plugin_namespace("perf");
    let raw = match crate::storage::plugin_value(&ns, key) {
        Lookup::Pending => crate::storage::boot_packet()
            .map_or(Lookup::Pending, |boot| boot.plugin_value(&ns, key)),
        ready => ready,
    };
    match raw {
        Lookup::Ready(Some(text)) => serde_json::from_str(&text).ok(),
        Lookup::Pending | Lookup::Ready(None) => None,
    }
}

/// Loads saved edge/density preferences, performing a one-way migration from the retired
/// `plugins/perf` store (`edge`, `lastPane`, `compact`) when no native preference exists yet.
pub(super) fn load_saved_layout() -> PerfLayout {
    if let Some(val) = crate::storage::json(PREF_NS, PREF_KEY) {
        let right = val
            .get("edge")
            .and_then(serde_json::Value::as_str)
            .and_then(normalize_edge_right)
            .unwrap_or(false);
        let compact = val.get("compact").and_then(serde_json::Value::as_bool).unwrap_or(true);
        return layout_from_parts(right, compact);
    }
    let legacy_edge = read_legacy_plugin_json("edge")
        .and_then(|v| v.as_str().and_then(normalize_edge_right))
        .or_else(|| {
            read_legacy_plugin_json("lastPane")
                .and_then(|v| v.as_str().and_then(normalize_edge_right))
        });
    let legacy_compact = read_legacy_plugin_json("compact").and_then(|v| v.as_bool());
    let layout = layout_from_parts(legacy_edge.unwrap_or(false), legacy_compact.unwrap_or(true));
    if (legacy_edge.is_some() || legacy_compact.is_some()) && !crate::headless() {
        save_layout(layout);
    }
    layout
}

fn save_layout(layout: PerfLayout) {
    let edge = if layout.is_right() { "right" } else { "bottom" };
    crate::storage::set_json(
        PREF_NS,
        PREF_KEY,
        &serde_json::json!({ "edge": edge, "compact": layout.is_compact() }),
    );
}
