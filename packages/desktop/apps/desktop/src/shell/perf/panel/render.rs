//! Renders the docked performance panel and caches its per-window inputs.

use std::cell::RefCell;
use std::rc::Rc;

use rune::{Cx, El, col, el, row};
use rune_perf_monitor::ui::{
    BOTTOM_TAPE_HEIGHT, PerfAttribution, PerfLayout, PerfPanel, ProcessStatus, RIGHT_TAPE_WIDTH,
    bottom_full_height, right_full_width,
};

use super::super::{WindowPerf, process};
use super::{PANEL_TITLE, PERF, PanelMode, SlotEdge, handle_action, perf_theme, residency};
use crate::App;
use crate::palette::Pal;

struct CloseHintCache {
    overrides_ver: u64,
    locale_id: &'static str,
    default_spec: &'static str,
    hint: Rc<str>,
}

thread_local! {
    static CLOSE_HINT_CACHE: RefCell<Option<CloseHintCache>> = const { RefCell::new(None) };
}

fn cached_allocator(
    slot: &WindowPerf,
    proc_rev: u64,
    is_frozen: bool,
) -> Option<process::AllocatorStats> {
    match slot.mode {
        PanelMode::Seeded => None,
        PanelMode::Closed | PanelMode::Open => {
            if is_frozen {
                return slot.frozen_allocator;
            }
            if let Some((cached_rev, stats)) = slot.cached_allocator.get()
                && cached_rev == proc_rev
            {
                return stats;
            }
            let (feed_rev, stats) = process::latest_allocator_with_rev();
            slot.cached_allocator.set(Some((feed_rev, stats)));
            stats
        }
    }
}

/// Resolves the exact outer docked dimension of the visible native [`PerfPanel`] on `edge`
/// (height including the `8 pt` bottom inset for [`SlotEdge::Bottom`]; width including the `8 pt`
/// trailing inset for [`SlotEdge::Right`]) so its `RetainedRegion` host container carries definite
/// outer bounds for Rune's isolated subtree Taffy solve.
pub fn outer_extent(
    app: &App,
    edge: SlotEdge,
    dims: Option<[f32; 2]>,
    zoom_sz: Option<[f32; 2]>,
    cx: &Cx<App>,
) -> Option<f32> {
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
    let [vw, vh] = dims.or(zoom_sz).unwrap_or_else(|| {
        let (w, h) = cx.window_size();
        [w, h]
    });
    let vw = if vw.is_finite() && vw > 0.0 { vw } else { 1280.0 };
    let vh = if vh.is_finite() && vh > 0.0 { vh } else { 760.0 };
    let extent = match layout.effective_for_viewport(vw, vh) {
        PerfLayout::BottomTape => BOTTOM_TAPE_HEIGHT + 8.0,
        PerfLayout::BottomFull => bottom_full_height(Some(vh)) + 8.0,
        PerfLayout::RightTape => RIGHT_TAPE_WIDTH + 8.0,
        PerfLayout::RightFull => right_full_width(vw.max(240.0)) + 8.0,
    };
    Some(extent)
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
        let p = &crate::view::WindowPalette::sync_retained(s, cx);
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

    let effective = layout.effective_for_viewport(vw, vh);
    let card_w = (vw - 16.0).max(240.0);
    let snap = slot.state.snapshot();
    let (win_rev, proc_rev, heap_live, mem_supported) =
        snap.as_ref().map_or((0, 0, None, !cfg!(target_arch = "wasm32")), |s| {
            (
                s.window.revision,
                s.process.revision,
                s.process.latest().and_then(|m| m.heap_live_bytes),
                s.process.status != ProcessStatus::Unsupported,
            )
        });
    let pub_rev = slot.state.pub_rev();
    let is_frozen = slot.state.is_frozen();
    // Expanded Budget Waterfall decks (`BottomFull` / `RightFull`) and wide `BottomTape`
    // (`card_w >= 980 pt` when process metrics are supported, matching upstream `layout_tape.rs`)
    // render `attribution.gauges` (`GPU` / `CPU atlas`). `RightTape`, narrow `BottomTape`, and
    // unsupported-memory `BottomTape` (`wasm32`) omit gauges, so skip residency refresh and
    // exclude gauge churn from `region_with` inputs when hidden.
    let show_gauges = match effective {
        PerfLayout::BottomFull | PerfLayout::RightFull => true,
        PerfLayout::BottomTape => mem_supported && card_w >= 980.0,
        PerfLayout::RightTape => false,
    };
    let gauges = show_gauges.then(|| {
        let cached_res = (slot.mode != PanelMode::Seeded)
            .then(|| {
                slot.cached_residency.borrow_mut().refresh(
                    pub_rev,
                    proc_rev,
                    app,
                    slot.frozen_residency.as_deref(),
                    is_frozen,
                )
            })
            .flatten();
        residency::memory_gauges(cached_allocator(slot, proc_rev, is_frozen), heap_live, cached_res)
    });
    let gauges_slice = gauges.as_ref().map_or(&[][..], residency::MemoryGauges::as_slice);
    let gauges_dig = gauges.as_ref().map_or(0, residency::MemoryGauges::digest);

    let rtl = opencode_i18n::direction() == opencode_i18n::Direction::Rtl;
    let locale_id = opencode_i18n::locale().id();
    let close_hint = close_shortcut_hint(app, locale_id);
    let close_hint_str: &str = &close_hint;
    let export_busy = slot.export_gate.is_saving();
    let stage_mode = slot.state.stage_mode();
    let display_hz = slot
        .state
        .display_hz()
        .filter(|hz| hz.is_finite() && *hz > 0.0)
        .map(|hz| hz.round().clamp(1.0, 1_000.0) as u32);
    let renderer_is_cpu = cx.renderer_kind().is_cpu();
    let inputs = (
        layout,
        stage_mode,
        (pub_rev, win_rev, proc_rev),
        (export_busy, display_hz, renderer_is_cpu),
        (p.theme, p.generation, p.dark),
        (rtl, locale_id),
        (vw.to_bits(), vh.to_bits()),
        gauges_dig,
        close_hint_str,
    );
    rune::region_with(region_key, inputs, || {
        let theme = perf_theme(p);
        // Leave `spans` empty so `PerfPanel` uses the mode-matched `Avg` / `Spike` host spans
        // published atomically inside `PerfPanelState` on `pub_rev` (zero duplicate cloning or
        // snapshot-frame skew).
        let attr = PerfAttribution { spans: &[], gauges: gauges_slice };
        let card = PerfPanel::new(&slot.state)
            .title(PANEL_TITLE)
            .theme(theme)
            .attribution(attr)
            .export_enabled(true)
            .export_busy(export_busy)
            .viewport(vw, vh)
            .auto_compact(true)
            .close_shortcut_hint(close_hint_str)
            .view(cx, handle_action);
        // Omit inner `.key(...)`: `rune::region_with` keys the returned root with `region_key`.
        match edge {
            SlotEdge::Bottom => col().w_full().px(8.0).pb(8.0).shrink_by(0.0).child(card),
            // Logical trailing inset auto-mirrors under `Direction::Rtl`.
            SlotEdge::Right => row().h_full().pr(8.0).pb(8.0).shrink_by(0.0).child(card),
        }
    })
}

fn close_shortcut_hint(app: &App, locale_id: &'static str) -> Rc<str> {
    let overrides_ver = crate::keymap::overrides::version();
    let default_spec = app
        .kernel
        .commands
        .get("perf.toggle")
        .and_then(|c| c.keybind)
        .unwrap_or("");
    CLOSE_HINT_CACHE.with_borrow_mut(|slot| {
        if let Some(cached) = slot.as_ref()
            && cached.overrides_ver == overrides_ver
            && cached.locale_id == locale_id
            && cached.default_spec == default_spec
        {
            return Rc::clone(&cached.hint);
        }
        let hint = format_close_shortcut_hint(app);
        *slot = Some(CloseHintCache {
            overrides_ver,
            locale_id,
            default_spec,
            hint: Rc::clone(&hint),
        });
        hint
    })
}

fn format_close_shortcut_hint(app: &App) -> Rc<str> {
    if let Some(kb) = crate::keymap::overrides::bindings("perf.toggle") {
        let text = kb
            .first()
            .map_or_else(String::new, |s| crate::keymap::sequence::label(s.chords()));
        return if text.is_empty() { Rc::from("") } else { Rc::from(text) };
    }
    if let Some(chord) = app.kernel.commands.get("perf.toggle").and_then(|c| c.chord()) {
        let text = crate::keymap::label(chord);
        if !text.is_empty() {
            return Rc::from(text);
        }
    }
    Rc::from("Ctrl/Cmd+Shift+F3")
}
