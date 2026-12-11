//! Native context usage snapshot, ring, and panel and popover triggers.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{SessionInfo, Transcript};
use opencode_plugin_runtime::i18n::number as format_number;
use opencode_plugin_runtime::ui_nodes::ring_icons;
use opencode_plugin_spec::{NumberFormat, NumberNotation, NumberStyle};
use opencode_ui::odometer::odometer_end;
use rune::{Align, El, Side, TextStyle, Tx, el, icon, row, text};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Overlay, dormant, requests};
use crate::view::INSTANT;

use super::{native_enabled, plugin_message, scoped, with_colon_key};

/// Ring icon dimensions for `ProgressCircle` in `compact` appearance (`ui_nodes.rs:694-700`).
const RING_VIEW: f32 = 14.0;
const RING_STROKE: f32 = 1.5;
const RING_SIZE: f32 = 16.0;

/// ⌘⇧K › Composer chrome › Ring and cost (`session_view::knobs::USAGE_SPACING`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum UsageSpacing {
    Dot,
    Airy,
    Hairline,
    Wide,
    Pill,
}

impl UsageSpacing {
    fn from_knob(raw: u8) -> Self {
        match raw {
            1 => Self::Airy,
            2 => Self::Hairline,
            3 => Self::Wide,
            4 => Self::Pill,
            _ => Self::Dot,
        }
    }
}

/// Usage metrics displayed in the header context ring (`indicator.tsx`).
#[derive(Clone, Copy)]
struct ContextUsage {
    total: u64,
    percent: Option<u32>,
    cost: f64,
    show_cost: bool,
}

/// Single-pass per-frame snapshot of the native `context` usage ring's stamp and metrics,
/// shared between `session_body`, `header_with_context`, and `context_button` so `context_usage`
/// runs once per frame rather than three times.
#[derive(Clone, Copy)]
pub(crate) struct ContextSnapshot {
    pub(crate) stamp: u64,
    usage: Option<ContextUsage>,
    spacing: UsageSpacing,
    open: bool,
}

/// Computes [`ContextSnapshot`] without subscribing to raw `Tracked<Vec<SessionInfo>>`.
/// Unrelated background `session.usage.updated` ticks leave `stamp` invariant.
pub(crate) fn context_snapshot(s: &App, sid: &str, t: Option<&Transcript>) -> ContextSnapshot {
    let empty =
        |stamp| ContextSnapshot { stamp, usage: None, spacing: UsageSpacing::Dot, open: false };
    if !native_enabled(s, "context") {
        return empty(0);
    }
    let Some(info) = s.session_untracked(sid).filter(|info| !info.id.is_empty()) else {
        return empty(1);
    };
    let usage = context_usage(s, info, t);
    let raw_spacing = rune::Tracked::untracked(&s.diag.knobs)
        .get(&session_view::knobs::USAGE_SPACING)
        .round() as u8;
    let spacing = UsageSpacing::from_knob(raw_spacing);
    let open = rune::Tracked::untracked(&s.plugins).overlay.popover_open("context", "usage");
    let mut h = std::hash::DefaultHasher::new();
    (
        2u8,
        info.id.as_str(),
        usage.total,
        usage.percent,
        usage.cost.to_bits(),
        usage.show_cost,
        raw_spacing,
        open,
    )
        .hash(&mut h);
    ContextSnapshot { stamp: h.finish(), usage: Some(usage), spacing, open }
}

fn context_usage(s: &App, info: &SessionInfo, t: Option<&Transcript>) -> ContextUsage {
    let transcript = t.or_else(|| rune::Tracked::untracked(&s.transcripts).get(info.id.as_str()));
    let last = crate::plugin_host::services::session::last_usage_for(s, info, transcript);
    let total = last.map_or(0u64, |(_, k)| {
        k.input
            .saturating_add(k.output)
            .saturating_add(k.reasoning)
            .saturating_add(k.cache_read)
            .saturating_add(k.cache_write)
    });
    let usage_model = last.and_then(|(a, _)| a.model.as_ref());
    let usage_provider_id = usage_model.map(|m| m.provider.as_str()).filter(|v| !v.is_empty());
    let usage_model_id = usage_model.map(|m| m.id.as_str()).filter(|v| !v.is_empty());

    // Read catalog untracked; `plugins::version(s)` and `context_snapshot` carry `cat_stamp` / derived metrics.
    let catalog = s.composer_ext.pickers.catalog_untracked();
    let percent = match (last, usage_provider_id, usage_model_id) {
        (Some(_), Some(prov), Some(model)) => {
            with_colon_key(prov, model, |key| catalog.limits.get(key).copied())
                .filter(|&limit| limit > 0)
                .map(|limit| {
                    ((total as f64 / limit as f64) * 100.0).round().clamp(0.0, 100.0) as u32
                })
        }
        _ => None,
    };

    // Spend anywhere in the family shows the cost, even on a free model; an unknown model too,
    // except OpenCode Go at zero spend (`indicator.tsx`).
    let session_model = info.model.as_deref().filter(|m| !m.id.is_empty());
    let (provider, model) = match session_model {
        Some(m) => (Some(m.provider.as_str()), Some(m.id.as_str())),
        None => (usage_provider_id, usage_model_id),
    };
    let cost = s.session_cost_untracked(&info.id);
    let show_cost = if cost > 0.0 {
        true
    } else if provider == Some("opencode-go") {
        false
    } else if let Some(model_id) = model.filter(|m| !m.is_empty()) {
        let prov = provider.unwrap_or("");
        with_colon_key(prov, model_id, |key| {
            let listed = catalog.models.find_key(key).is_some_and(|m| m.provider() == prov && m.id() == model_id);
            !listed || catalog.paid.contains(key)
        })
    } else {
        true
    };

    ContextUsage { total, percent, cost, show_cost }
}

pub(super) fn context_button(
    s: &App,
    p: &Pal,
    info: &SessionInfo,
    t: Option<&Transcript>,
    compact: bool,
    scope: &str,
    precomputed: Option<ContextSnapshot>,
) -> Option<El> {
    // Match `Sessions.Get(sid)`: hidden for offline tab-saved placeholder sessions not in `s.sessions`.
    let info = s.session_untracked(info.id.as_str())?;
    let sid = info.id.as_str();
    if sid.is_empty() {
        return None;
    }

    let snap = precomputed.unwrap_or_else(|| context_snapshot(s, sid, t));
    let (usage, spacing, popover_open) = (snap.usage?, snap.spacing, snap.open);
    let lang = opencode_i18n::locale().id();
    let open = compact && popover_open;
    let region_key = scoped(scope, "session-header-context");
    let inputs = (
        (p.theme, p.generation, p.dark, p.forced),
        lang,
        sid,
        compact,
        open,
        spacing as u8,
        usage.total,
        usage.percent,
        usage.cost.to_bits(),
        usage.show_cost,
        crate::plugin_host::scope_epoch(crate::plugin_host::SurfaceScope::Header),
        rune::Tracked::untracked(&s.plugins).half("context").map(|h| h.epoch.get()),
    );
    Some(rune::region_with(region_key.clone(), inputs, || {
        let circle = compact_progress_circle(p, usage.percent.unwrap_or(0));
        let btn_key = scoped(scope, "context-usage");

        if compact {
            let label = plugin_message(s, "context", lang, "usage.view", "View context usage");
            let anchor_key = btn_key.clone();
            let mut btn = row()
                .key(btn_key)
                .role("button")
                .h(28.0)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(p.hover)
                .press(p.pressed)
                .hover_motion(INSTANT, INSTANT)
                .label(label.as_ref())
                .help(label.as_ref())
                .on_press(move |s: &mut App, tx: &mut Tx| toggle_context_popover(s, &anchor_key, tx))
                .child(circle);
            if open {
                btn = btn.fill(p.pressed);
            }
            return row().key(region_key).center_y().child(btn);
        }

        let label = plugin_message(s, "context", lang, "usage.toggle", "Toggle session context");
        let tokens_text = format_number(
            usage.total as f64,
            &NumberFormat { notation: Some(NumberNotation::Compact), ..Default::default() },
        );
        let cost_text = format_number(
            usage.cost,
            &NumberFormat { style: Some(NumberStyle::Currency), ..Default::default() },
        );
        // Count sits in a `button-v2`, which sets figures at one width (`button.css:21`).
        let metric_font = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04).features("\"tnum\"");
        let pill_font = TextStyle::new(12.0, 440.0).lh(16.0).tracking(-0.02).features("\"tnum\"");
        // Light-mode `faint` drops to ~3.1:1 on white; lift metric digits to `muted` (`ui_nodes.rs:311`).
        let faint_digit = if !p.dark { p.muted } else { p.faint };
        let tuned = spacing != UsageSpacing::Dot;

        let mut btn = row()
            .key(btn_key)
            .role("button")
            .h(28.0)
            .px(6.0)
            // Tuned spacings set each gap themselves; `wide` breathes 6 past the button.
            .gap(if tuned { 0.0 } else { 8.0 })
            .mr(if spacing == UsageSpacing::Wide { 6.0 } else { 0.0 })
            .center_y()
            .radius(6.0)
            .hover(p.hover)
            .press(p.pressed)
            .hover_motion(INSTANT, INSTANT)
            .label(label.as_ref())
            .help(label.as_ref())
            .on_press(toggle_context_panel)
            .child(circle);

        // Tuned spacings set the count in `text-muted`, 5 after the ring (6 when wide).
        let tokens_el = odometer_end(
            scoped(scope, &format!("header-ctx-{sid}")),
            tokens_text,
            usage.total as f64,
            metric_font,
            if tuned { p.muted } else { faint_digit },
        );
        let tokens_el = match spacing {
            UsageSpacing::Dot => tokens_el,
            UsageSpacing::Wide => tokens_el.ml(6.0),
            UsageSpacing::Airy | UsageSpacing::Hairline | UsageSpacing::Pill => tokens_el.ml(5.0),
        };
        btn = btn.child(tokens_el);

        if usage.show_cost {
            let cost_val = (usage.cost * 100.0).round();
            let cost_key = scoped(scope, &format!("header-cost-{sid}"));
            let font = if spacing == UsageSpacing::Pill { pill_font } else { metric_font };
            let cost = odometer_end(cost_key, cost_text, cost_val, font, faint_digit);
            btn = match spacing {
                UsageSpacing::Dot => {
                    let dot_font = TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04);
                    let dot = text("\u{00b7}").font(dot_font).color(p.faint);
                    btn.child(el().w(6.0).center().child(dot)).child(cost)
                }
                UsageSpacing::Airy => btn.child(cost.ml(10.0)),
                UsageSpacing::Wide => btn.child(cost.ml(12.0)),
                UsageSpacing::Hairline => {
                    btn.child(el().w(1.0).h(12.0).mx(8.0).fill(p.border)).child(cost)
                }
                UsageSpacing::Pill => {
                    let pill = row().h(18.0).px(6.0).ml(8.0).radius(5.0).fill(p.layer2);
                    btn.child(pill.border(0.5, p.border_muted).center_y().child(cost))
                }
            };
        }

        row().key(region_key).center_y().child(btn)
    }))
}

/// Toggles the `context:main` side panel (waking and validating `context` before opening so a
/// failed or deferred wake never opens an empty tab, and resolving `panel_root` for subagents).
fn toggle_context_panel(app: &mut App, tx: &mut Tx) {
    let Some(session) = app.active_session_id().map(str::to_owned) else { return };
    let root = app.panel_root(&session).to_owned();
    let key = "context:main";
    let covered_by_new_tab = app
        .kernel
        .slots
        .get(&crate::panels::SIDE)
        .sessions
        .get(&root)
        .is_some_and(|st| {
            let pane = crate::panels::tabs::session_tab_pane(&st.tab_state.tabs, key);
            crate::panels::state::shown_new_tab(app, &root, pane, Some(key)).is_some()
        });
    if app.tab_state(&session, key) == 3 && !covered_by_new_tab {
        app.close_side_tab(key, tx);
    } else {
        if !crate::plugin_host::ensure_plugin_running(app, "context")
            || crate::panels::find_panel(app, "context").is_none()
        {
            return;
        }
        app.show_pane_tab(tx, |app| {
            crate::panels::open_side_tab_for_session(app, &session, key, None, false, false);
        });
    }
}

/// Toggles the compact `context` `"usage"` popover, waking the `context` VM synchronously on open.
fn toggle_context_popover(app: &mut App, anchor: &str, tx: &mut Tx) {
    if app.plugins.overlay.popover_open("context", "usage") {
        requests::close_popover(app, tx);
        return;
    }
    if !crate::plugin_host::ensure_plugin_running(app, "context") {
        return;
    }
    dormant::note_in_use(app, "context");
    tx.instant();
    let back = tx.focused().map(str::to_owned);
    tx.focus("plugin-popover-context.usage".to_owned(), tx.focus_visible());
    app.plugins.overlay = Overlay::Popover {
        plugin: Rc::from("context"),
        id: "usage".to_owned(),
        anchor: anchor.to_owned(),
        side: Side::Bottom,
        align: Align::End,
        gap: 4.0,
        data: rune_psychoscript::Data::Nil,
        flyout: Box::default(),
        back,
    };
    crate::popover::motion::opening(&app.diag.knobs, tx);
    crate::plugin_host::bump_scope(crate::plugin_host::SurfaceScope::Header);
}

/// Compact 16 px `ProgressCircle` (`view: 14`, `stroke: 1.5`, `pal.q.layer4` track + `pal.icon`
/// arc), sharing `opencode_plugin_runtime::ui_nodes::ring_icons`'s ephemeral icon cache.
fn compact_progress_circle(p: &Pal, percent: u32) -> El {
    let (track, arc) = ring_icons(RING_VIEW, RING_STROKE, percent.min(100));
    let place = |e: El| e.pin(Some(0.0), Some(0.0), None, None);
    let mut out = el().size(RING_SIZE, RING_SIZE);
    if let Some(track) = track {
        out = out.child(place(icon(track, RING_SIZE).color(p.q.layer4)));
    }
    if let Some(arc) = arc {
        out = out.child(place(icon(arc, RING_SIZE).color(p.icon)));
    }
    out
}
