//! Native Rust `session.header` triggers for the bundled `context` usage ring (order 10) and
//! `details` button (order 20), waking their PsychoScript VMs on demand when clicked.
//!
//! Parity references:
//! - Context ring, compact menu trigger, and five `USAGE_SPACING` modes:
//!   `packages/gui-plugins/src/context/indicator.tsx` (formerly `plugins/context/indicator.js`).
//! - Session details button, project gate, and `details.toggle` shortcut tooltip:
//!   `packages/gui-plugins/src/details` (formerly `plugins/details/init.js`).

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{SessionInfo, Transcript};
use opencode_plugin_runtime::i18n::number as format_number;
use opencode_plugin_runtime::icons as plugin_icons;
use opencode_plugin_runtime::ui_nodes::ring_icons;
use opencode_plugin_spec::{NumberFormat, NumberNotation, NumberStyle, SlotName};
use opencode_ui::odometer::odometer_end;
use rune::{Align, El, Side, TextStyle, Tx, el, icon, row, text};

use crate::App;
use crate::palette::Pal;
use crate::plugin_host::{Life, Overlay, Tier, commands, dormant, requests, sources};
use crate::view::INSTANT;

use super::scoped;

/// Slot order of the bundled `context` usage ring trigger in `session.header`.
const CONTEXT_ORDER: i64 = 10;
/// Slot order of the bundled `details` button trigger in `session.header`.
const DETAILS_ORDER: i64 = 20;
/// Default shortcut bound by bundled `plugins/details/init.js` (`AddCommand("toggle")`).
const DETAILS_DEFAULT_BIND: &str = "mod+shift+y";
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

/// Whether the native header trigger should render for bundled (or `--plugin-dir` dev) plugin `id`.
///
/// Returns `false` when the plugin is disabled, unavailable (`--no-plugins` or unbooted storybook
/// stage), overridden by a non-dev user/override plugin (`Tier::Override | Tier::User`), errored
/// or untrusted, or when the plugin itself registered a live/recorded `session.header` JS slot.
fn native_enabled(s: &App, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&s.plugins);
    if plugins.is_disabled(id) {
        return false;
    }
    if let Some(p) = plugins.list.iter().find(|p| p.manifest.id == id) {
        let eligible_tier = matches!(p.tier, Tier::Bundled | Tier::Dev);
        let active_life = p.life.listed() || matches!(p.life, Life::Loading);
        return eligible_tier
            && active_life
            && !p
                .half
                .contribs
                .borrow()
                .slots
                .iter()
                .any(|sl| sl.spec.at == SlotName::SessionHeader);
    }
    plugins.plugin_available(id)
}

/// Reads localized message `key` for plugin `plugin_id` in `lang` (falling back to English, then
/// `fallback`), preferring the plugin's already-loaded in-memory `Catalogs` (avoiding repeated
/// directory reads in debug / `--plugin-dir` builds) before falling back to `sources::builtin_message`.
fn plugin_message(
    s: &App,
    plugin_id: &str,
    lang: &str,
    key: &str,
    fallback: &'static str,
) -> Cow<'static, str> {
    let plugins = rune::Tracked::untracked(&s.plugins);
    if let Some(p) = plugins.list.iter().find(|p| p.manifest.id == plugin_id) {
        let catalogs = p.half.catalogs.borrow();
        if let Some(msg) = catalogs.get(lang, key).or_else(|| catalogs.get("en", key)) {
            return msg;
        }
    }
    sources::builtin_message(plugin_id, lang, key)
        .map(Cow::Borrowed)
        .unwrap_or(Cow::Borrowed(fallback))
}

/// Zero-allocation, untracked-on-`s.plugins` memo version covering everything the native
/// `session.header` triggers depend on outside `header_info_hash` / `context_snapshot` / palette /
/// locale. Included in both `header_with_context()` and `session_body()`'s `header_page_inputs`
/// (when `with_header` is true) so popover close (scrim/Escape), shortcut edits, knob changes,
/// provider catalog updates, and plugin enable/disable refresh only `session-header` without
/// invalidating `timeline-area`, `timeline-fade`, or `composer-dock`.
pub(crate) fn version(s: &App) -> u64 {
    let plugins = rune::Tracked::untracked(&s.plugins);
    let context_on = native_enabled(s, "context");
    let details_on = native_enabled(s, "details");
    let spacing = rune::Tracked::untracked(&s.diag.knobs)
        .get(&session_view::knobs::USAGE_SPACING)
        .round() as u8;
    let cat_stamp = (
        rune::Tracked::id(&s.composer_ext.pickers.catalog),
        rune::Tracked::version(&s.composer_ext.pickers.catalog),
    );
    let mut h = std::hash::DefaultHasher::new();
    (
        context_on,
        details_on,
        plugins.overlay.popover_open("context", "usage"),
        plugins.overlay.popover_open("details", "main"),
        spacing,
        cat_stamp,
        crate::keymap::overrides::version(),
    )
        .hash(&mut h);
    if details_on {
        let mut found_bind = false;
        for (_, p) in plugins.listed() {
            let c = p.half.contribs.borrow();
            if let Some(cmd) = c.commands.iter().find(|c| c.key == "details.toggle") {
                cmd.spec.bind.as_deref().hash(&mut h);
                found_bind = true;
                break;
            }
        }
        found_bind.hash(&mut h);
    }
    h.finish()
}

/// Builds all `session.header` action triggers for `info`, interleaving native `context` (order
/// 10) and `details` (order 20) triggers with any third-party or overridden `session.header`
/// plugin slots in exact declared `order`.
pub(super) fn header_actions(
    s: &App,
    p: &Pal,
    info: &SessionInfo,
    t: Option<&Transcript>,
    compact: bool,
    scope: &str,
    precomputed: Option<ContextSnapshot>,
) -> Vec<El> {
    let ctx_el = native_enabled(s, "context")
        .then(|| context_button(s, p, info, t, compact, scope, precomputed))
        .flatten();
    let det_el = native_enabled(s, "details")
        .then(|| details_button(s, p, info, scope))
        .flatten();

    let plugin_els =
        crate::plugin_host::slot_with_orders(s, p, "session.header", &info.id, true, compact);
    if plugin_els.is_empty() {
        let mut out =
            Vec::with_capacity(usize::from(ctx_el.is_some()) + usize::from(det_el.is_some()));
        if let Some(el) = ctx_el {
            out.push(el);
        }
        if let Some(el) = det_el {
            out.push(el);
        }
        return out;
    }

    let mut ordered: Vec<(i64, El)> = Vec::with_capacity(plugin_els.len() + 2);
    if let Some(el) = ctx_el {
        ordered.push((CONTEXT_ORDER, el));
    }
    if let Some(el) = det_el {
        ordered.push((DETAILS_ORDER, el));
    }
    ordered.extend(plugin_els);
    ordered.sort_by_key(|(order, _)| *order);
    ordered.into_iter().map(|(_, el)| el).collect()
}

// ---------------------------------------------------------------------------------------------
// Native `context` usage ring trigger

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
    if !native_enabled(s, "context") {
        return ContextSnapshot { stamp: 0, usage: None, spacing: UsageSpacing::Dot, open: false };
    }
    let Some(info) = s.session_untracked(sid) else {
        return ContextSnapshot { stamp: 1, usage: None, spacing: UsageSpacing::Dot, open: false };
    };
    if info.id.is_empty() {
        return ContextSnapshot { stamp: 1, usage: None, spacing: UsageSpacing::Dot, open: false };
    }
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

#[inline]
pub(crate) fn with_colon_key<R>(a: &str, b: &str, f: impl FnOnce(&str) -> R) -> R {
    let len = a.len().saturating_add(1).saturating_add(b.len());
    if len <= 128 {
        let mut buf = [0u8; 128];
        buf[..a.len()].copy_from_slice(a.as_bytes());
        buf[a.len()] = b':';
        buf[a.len() + 1..len].copy_from_slice(b.as_bytes());
        if let Ok(key) = std::str::from_utf8(&buf[..len]) {
            return f(key);
        }
    }
    let mut owned = String::with_capacity(len);
    owned.push_str(a);
    owned.push(':');
    owned.push_str(b);
    f(&owned)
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
            let listed = catalog.models.find_key(key).is_some_and(|m| m.provider == prov && m.id == model_id);
            !listed || catalog.paid.contains(key)
        })
    } else {
        true
    };

    ContextUsage { total, percent, cost, show_cost }
}

fn context_button(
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

    let (usage, spacing, popover_open) = match precomputed {
        Some(snap) => (snap.usage?, snap.spacing, snap.open),
        None => {
            let snap = context_snapshot(s, sid, t);
            (snap.usage?, snap.spacing, snap.open)
        }
    };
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
        crate::plugin_host::epoch(),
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
            match spacing {
                UsageSpacing::Dot => {
                    btn = btn
                        .child(
                            el().w(6.0)
                                .center()
                                .child(
                                    text("\u{00b7}")
                                        .font(TextStyle::new(13.0, 440.0).lh(20.0).tracking(-0.04))
                                        .color(p.faint),
                                ),
                        )
                        .child(odometer_end(cost_key, cost_text, cost_val, metric_font, faint_digit));
                }
                UsageSpacing::Airy => {
                    btn = btn.child(
                        odometer_end(cost_key, cost_text, cost_val, metric_font, faint_digit).ml(10.0),
                    );
                }
                UsageSpacing::Wide => {
                    btn = btn.child(
                        odometer_end(cost_key, cost_text, cost_val, metric_font, faint_digit).ml(12.0),
                    );
                }
                UsageSpacing::Hairline => {
                    btn = btn
                        .child(el().w(1.0).h(12.0).mx(8.0).fill(p.border))
                        .child(odometer_end(cost_key, cost_text, cost_val, metric_font, faint_digit));
                }
                UsageSpacing::Pill => {
                    btn = btn.child(
                        row()
                            .h(18.0)
                            .px(6.0)
                            .ml(8.0)
                            .radius(5.0)
                            .fill(p.layer2)
                            .border(0.5, p.border_muted)
                            .center_y()
                            .child(odometer_end(cost_key, cost_text, cost_val, pill_font, faint_digit)),
                    );
                }
            }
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
    crate::plugin_host::bump();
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

// ---------------------------------------------------------------------------------------------
// Native `details` button trigger

fn details_button(s: &App, p: &Pal, info: &SessionInfo, scope: &str) -> Option<El> {
    // Match `Sessions.Get(sid)` and `ofProject(session)` (`plugins/details/init.js:160, 223`).
    let info = s.session_untracked(info.id.as_str())?;
    crate::plugin_host::services::session::session_project_id(s, info)?;

    let open = rune::Tracked::untracked(&s.plugins).overlay.popover_open("details", "main");
    let lang = opencode_i18n::locale().id();
    let title = plugin_message(s, "details", lang, "title", "Session details");
    let tooltip = plugin_message(s, "details", lang, "tooltip", "Session details");
    let tip = match details_keybind(s) {
        Some(keys) => format!("{tooltip}  {keys}"),
        None => tooltip.into_owned(),
    };

    let mut btn = row()
        .key(scoped(scope, "details-trigger"))
        .role("button")
        .label(title.as_ref())
        .help(tip)
        .size(28.0, 28.0)
        .center()
        .radius(6.0)
        .hover(p.hover)
        .press(p.pressed)
        .hover_motion(INSTANT, INSTANT)
        .on_press(|s: &mut App, tx: &mut Tx| {
            commands::run_command(s, "details.toggle", tx);
        })
        .child(
            icon(plugin_icons::resolve("details", "window-analytics"), 16.0)
                .color(if open { p.icon } else { p.icon_muted }),
        );
    if open {
        btn = btn.fill(p.pressed);
    }
    Some(btn)
}

/// Active display shortcut for `details.toggle` (matching `Commands.Keybind("details.toggle")`),
/// working even while `details` is dormant or still queued in deferred boot.
fn details_keybind(s: &App) -> Option<String> {
    const ID: &str = "details.toggle";
    if let Some(strokes) = crate::keymap::sequence::first(ID) {
        return Some(crate::keymap::sequence::label(&strokes));
    }
    if let Some(override_kb) = crate::keymap::overrides::command(ID) {
        return override_kb.chords().first().copied().map(crate::keymap::label);
    }
    let plugins = rune::Tracked::untracked(&s.plugins);
    let recorded = plugins.listed().find_map(|(_, p)| {
        p.half
            .contribs
            .borrow()
            .commands
            .iter()
            .find(|c| c.key == ID)
            .and_then(|c| c.spec.bind.as_deref())
            .and_then(|b| b.parse::<rune::Keybind>().ok())
            .and_then(|k| k.chords().first().copied())
    });
    let chord = recorded.or_else(|| {
        DETAILS_DEFAULT_BIND
            .parse::<rune::Keybind>()
            .ok()
            .and_then(|k| k.chords().first().copied())
    });
    chord.map(crate::keymap::label)
}
