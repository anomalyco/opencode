//! Live Plugin DevTools / Inspector modal opened from Settings › Extensions › Plugins.
//!
//! State lives in an explicit state machine ([`InspectorState`]) inside an
//! `opencode_kernel::Slot` registered by `PluginHostFeature` so `struct App` gains zero fields.
//! Renders through `opencode_ui::widgets::sized_modal` with `DialogSize::Large`.

// `deny` instead of `forbid`: `split` uses `#[rune::split]` which expands `#[allow(unsafe_code)]`.
#![deny(unsafe_code)]

mod split;

use std::fmt::Write as _;

use opencode_i18n::t;
use opencode_ui::dialog::{DialogSize, TITLE};
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::{Elevate as _, Pal, kit};
use opencode_ui::style::UI_SMALL;
use opencode_ui::virtual_key::{with_prefixed_key, with_u64_key};
use opencode_ui::widgets::{BODY, DIALOG_CLOSE, Fit, button, dialog_window, sized_modal, status_dot};
use rune::{Cx, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, icon, row, rule, spacer, text};
use rune_kit::{ButtonVariant, TextInput};
use rune_psychoscript::LogLevel;

use crate::App;
use crate::plugin_host::{
    Life, LiveVm, Plugin, boot_builtin, bump, console, dormant, ensure_plugin_running,
    reload_plugin, requests, runtime::engine,
};
use crate::view::UI_MED;

pub const OVERLAY_ID: &str = "plugin.inspector";
const REPL_INPUT_KEY: &str = "plugin-inspector-repl-input";
const CLOSE_BTN_KEY: &str = "plugin-inspector-close";

const VERSION: TextStyle = UI_SMALL.mono();
const BADGE_TXT: TextStyle = TextStyle::new(11.0, 530.0).lh(14.0);
const METRIC_LABEL: TextStyle = TextStyle::new(11.0, 440.0).lh(14.0);
const METRIC_VAL: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0).mono().features("'tnum' 1");
const MONO: TextStyle = UI_SMALL.mono().lh(18.0);
const MONO_SMALL: TextStyle = TextStyle::new(11.0, 530.0).lh(16.0).mono().features("'tnum' 1");
const SECTION_TITLE: TextStyle = TextStyle::new(12.0, 530.0).lh(16.0);

pub(crate) static PLUGIN_INSPECTOR: opencode_kernel::Slot<InspectorSlot> = opencode_kernel::Slot::new();

/// Whether a scene requested automatic VM logs and REPL expressions once plugins finish booting.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SceneEval {
    #[default]
    Idle,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Pending { vm_logs: Vec<String>, repl: Vec<String> },
}

/// Active inspector session state; only exists while the modal is open.
pub struct InspectorSession {
    pub plugin_id: String,
    pub repl_input: Box<TextEdit>,
    pub scene_eval: SceneEval,
    pub last_console_version: u64,
}

/// Explicit state machine for the Plugin Inspector modal.
#[derive(Default)]
pub enum InspectorState {
    #[default]
    Closed,
    Open(InspectorSession),
}

#[derive(Default)]
pub struct InspectorSlot {
    pub state: InspectorState,
}

pub enum InspectorEvent {
    Open {
        plugin_id: String,
        return_focus: Option<String>,
        focus_repl: bool,
        console_version: u64,
        scene_eval: SceneEval,
    },
    Retarget(String),
    Close,
    SubmitRepl,
    ClearLogs,
    PollConsole(u64),
    TakeSceneEval,
}

pub struct SceneEvalRun {
    pub plugin_id: String,
    pub vm_logs: Vec<String>,
    pub repl: Vec<String>,
}

pub enum InspectorEffect {
    OverlayOpened { return_focus: Option<String>, focus_repl: bool },
    OverlayClosed,
    Eval { plugin_id: String, source: String },
    ClearPluginLogs { plugin_id: String },
    ConsoleChanged,
    RunSceneEvals(Box<SceneEvalRun>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<InspectorEffect>() <= 56);

/// Pure transition function for [`InspectorState`].
pub fn step(state: &mut InspectorState, event: InspectorEvent) -> Vec<InspectorEffect> {
    let mut effects = Vec::new();
    match event {
        InspectorEvent::Open { plugin_id, return_focus, focus_repl, console_version, scene_eval } => {
            let mut repl_input = TextEdit::default();
            repl_input.focused = focus_repl;
            let already_open = matches!(state, InspectorState::Open(_));
            *state = InspectorState::Open(InspectorSession {
                plugin_id,
                repl_input: Box::new(repl_input),
                scene_eval,
                last_console_version: console_version,
            });
            if !already_open {
                effects.push(InspectorEffect::OverlayOpened { return_focus, focus_repl });
            }
        }
        InspectorEvent::Retarget(plugin_id) => {
            if let InspectorState::Open(session) = state {
                session.plugin_id = plugin_id;
            }
        }
        InspectorEvent::Close => {
            if matches!(std::mem::take(state), InspectorState::Open(_)) {
                effects.push(InspectorEffect::OverlayClosed);
            }
        }
        InspectorEvent::SubmitRepl => {
            if let InspectorState::Open(session) = state {
                let source = session.repl_input.text.trim().to_owned();
                if !source.is_empty() {
                    let mut next = TextEdit::default();
                    next.focused = true;
                    *session.repl_input = next;
                    effects.push(InspectorEffect::Eval { plugin_id: session.plugin_id.clone(), source });
                }
            }
        }
        InspectorEvent::ClearLogs => {
            if let InspectorState::Open(session) = state {
                effects.push(InspectorEffect::ClearPluginLogs { plugin_id: session.plugin_id.clone() });
            }
        }
        InspectorEvent::PollConsole(version) => {
            if let InspectorState::Open(session) = state && session.last_console_version != version {
                session.last_console_version = version;
                effects.push(InspectorEffect::ConsoleChanged);
            }
        }
        InspectorEvent::TakeSceneEval => {
            if let InspectorState::Open(session) = state
                && let SceneEval::Pending { vm_logs, repl } = std::mem::take(&mut session.scene_eval)
            {
                effects.push(InspectorEffect::RunSceneEvals(Box::new(SceneEvalRun {
                    plugin_id: session.plugin_id.clone(),
                    vm_logs,
                    repl,
                })));
            }
        }
    }
    effects
}

#[inline]
fn is_open_untracked(app: &App) -> bool {
    matches!(app.kernel.slots.try_untracked(&PLUGIN_INSPECTOR).map(|s| &s.state), Some(InspectorState::Open(_)))
}

fn dispatch(app: &mut App, event: InspectorEvent, tx: Option<&mut Tx>) {
    let effects = step(&mut app.kernel.slots.get_mut(&PLUGIN_INSPECTOR).state, event);
    run_effects(app, effects, tx);
}

/// Opens the Plugin Inspector modal for `plugin_id`, deferring overlay registration until the
/// lazy `psychoscript` and `plugin_inspector` chunks finish loading.
pub fn open(app: &mut App, plugin_id: String, tx: &mut Tx) {
    requests::close_popover(app, tx);
    if engine::ensure_ready(app, Some(tx)).is_none() {
        engine::defer_inspector_open(app, plugin_id, tx);
        return;
    }
    open_after_engine_ready(app, plugin_id, tx);
}

/// Opens the Plugin Inspector once `psychoscript` is ready, loading `plugin_inspector` lazily on
/// split `wasm32` before registering the overlay.
pub(in crate::plugin_host) fn open_after_engine_ready(app: &mut App, plugin_id: String, tx: &mut Tx) {
    split::open(app, plugin_id, tx);
}

fn open_impl(app: &mut App, plugin_id: String, tx: &mut Tx) {
    let return_focus = tx.focused().map(str::to_owned);
    let focus_repl = app.plugins.find(&plugin_id).is_some_and(|i| can_eval(&app.plugins.list[i]));
    dispatch(
        app,
        InspectorEvent::Open { plugin_id, return_focus, focus_repl, console_version: console::version(), scene_eval: SceneEval::Idle },
        Some(tx),
    );
}

/// Closes an open inspector overlay in `main.wasm` without requiring the engine or inspector chunk,
/// and clears any deferred `plugin_inspector` open.
pub(in crate::plugin_host) fn dismiss_unloaded(app: &mut App, tx: &mut Tx) {
    let cancelled = split::cancel_pending(app);
    if !is_open_untracked(app) {
        if cancelled { tx.instant(); }
        return;
    }
    let _ = step(&mut app.kernel.slots.get_mut(&PLUGIN_INSPECTOR).state, InspectorEvent::Close);
    for fx in app.kernel.step_overlay(opencode_kernel::OverlayEvent::Close(OVERLAY_ID)) {
        if let opencode_kernel::OverlayEffect::Dismissed { restore_focus: Some(focus), .. } = fx {
            tx.return_focus(focus, tx.focus_visible());
        }
    }
    bump();
    tx.instant();
}

/// Dismisses the Plugin Inspector modal (Escape, backdrop click, or Close button) or cancels a
/// deferred open while the engine or inspector chunk is still downloading.
pub fn dismiss(app: &mut App, tx: &mut Tx) {
    if engine::cancel_pending_inspector(app) { tx.instant(); }
    dismiss_unloaded(app, tx);
}

/// Wires the split-chunk waker and runs once after `plugin_host::setup` finishes so
/// `--scene plugin-inspector` evaluates live in the booted plugin VM.
pub fn on_setup(app: &mut App, waker: rune::Waker) {
    split::setup_waker(app, waker);
    if is_open_untracked(app) && engine::ensure_ready(app, None).is_some() {
        split::on_setup(app);
    }
}

fn on_setup_impl(app: &mut App) {
    dispatch(app, InspectorEvent::TakeSceneEval, None);
}

/// Live redraw poll (active only while the Inspector is open or downloading) so async plugin logs
/// such as `setTimeout(() => console.log(...))` repaint immediately.
pub fn poll(app: &mut App, now: f64, tx: &mut Tx) -> bool {
    engine::ready(app).is_some() && split::poll(app, now, tx)
}

fn poll_impl(app: &mut App, _now: f64, tx: &mut Tx) -> bool {
    let Some(InspectorState::Open(session)) = app.kernel.slots.try_untracked(&PLUGIN_INSPECTOR).map(|s| &s.state) else { return false };
    let ver = console::version();
    if session.last_console_version == ver { return false; }
    dispatch(app, InspectorEvent::PollConsole(ver), Some(tx));
    true
}

fn submit_repl(app: &mut App, tx: &mut Tx) {
    let Some(InspectorState::Open(session)) = app.kernel.slots.try_untracked(&PLUGIN_INSPECTOR).map(|s| &s.state) else { return };
    let plugin_id = session.plugin_id.clone();
    let Some(idx) = app.plugins.find(&plugin_id) else { return };
    if matches!(app.plugins.list[idx].life, Life::Dormant) {
        let _ = dormant::wake(app, &plugin_id, dormant::Why::Use);
    }
    if app.plugins.find(&plugin_id).is_some_and(|i| app.plugins.list[i].running()) {
        dispatch(app, InspectorEvent::SubmitRepl, Some(tx));
    }
}

fn sync_console_version(app: &mut App) {
    let ver = console::version();
    if app.kernel.slots.try_untracked(&PLUGIN_INSPECTOR).is_some_and(|i| {
        matches!(&i.state, InspectorState::Open(s) if s.last_console_version != ver)
    }) {
        let _ = step(&mut app.kernel.slots.get_mut(&PLUGIN_INSPECTOR).state, InspectorEvent::PollConsole(ver));
    }
}

fn run_effects(app: &mut App, effects: Vec<InspectorEffect>, mut tx: Option<&mut Tx>) {
    let changed = !effects.is_empty();
    for effect in effects {
        match effect {
            InspectorEffect::OverlayOpened { return_focus, focus_repl } => {
                app.composer.focused = false;
                crate::plugin_host::blur_fields(app);
                opencode_kernel::AppOverlays::on_overlay_opened(app, OVERLAY_ID, return_focus);
                if focus_repl && let Some(t) = tx.as_deref_mut() {
                    t.focus(REPL_INPUT_KEY, t.focus_visible());
                }
            }
            InspectorEffect::OverlayClosed => {
                for fx in app.kernel.step_overlay(opencode_kernel::OverlayEvent::Close(OVERLAY_ID)) {
                    if let opencode_kernel::OverlayEffect::Dismissed { restore_focus: Some(focus), .. } = fx
                        && let Some(t) = tx.as_deref_mut()
                    {
                        t.return_focus(focus, t.focus_visible());
                    }
                }
            }
            InspectorEffect::Eval { plugin_id, source } => {
                eval_into_console(app, &plugin_id, &source, tx.as_deref_mut());
                sync_console_version(app);
            }
            InspectorEffect::ClearPluginLogs { plugin_id } => {
                console::clear_for(&plugin_id);
                sync_console_version(app);
            }
            InspectorEffect::ConsoleChanged => {}
            InspectorEffect::RunSceneEvals(run) => {
                let SceneEvalRun { plugin_id, vm_logs, repl } = *run;
                if !ensure_plugin_running(app, &plugin_id) {
                    boot_builtin(app, &plugin_id);
                }
                let target = resolve_scene_plugin(app, &plugin_id);
                let _ = step(&mut app.kernel.slots.get_mut(&PLUGIN_INSPECTOR).state, InspectorEvent::Retarget(target.clone()));
                let _ = dormant::wake(app, &target, dormant::Why::Use);
                for source in vm_logs { let _ = console::eval(app, &target, &source); }
                for source in repl { eval_into_console(app, &target, &source, tx.as_deref_mut()); }
                sync_console_version(app);
            }
        }
    }
    if changed {
        bump();
        if let Some(t) = tx { t.instant(); }
    }
}

fn resolve_scene_plugin(app: &App, wanted: &str) -> String {
    if app.plugins.find(wanted).is_some() {
        return wanted.to_owned();
    }
    app.plugins
        .running()
        .next()
        .or_else(|| app.plugins.list.first().map(|p| (0, p)))
        .map_or_else(|| wanted.to_owned(), |(_, p)| p.manifest.id.clone())
}

fn eval_into_console(app: &mut App, plugin_id: &str, source: &str, tx: Option<&mut Tx>) {
    console::push(plugin_id, LogLevel::Info, &format!("> {source}"));
    let ver_before = console::version();
    match console::eval(app, plugin_id, source) {
        Ok(value) => console::push(plugin_id, LogLevel::Info, &value),
        Err(err) => {
            // `eval_fn_with` already logs runtime exceptions via `on_log`; push directly only when
            // compile/missing-VM errors didn't log the same line.
            let already_logged = console::version() != ver_before
                && console::lines_for(plugin_id).last().is_some_and(|l| l.level == LogLevel::Error && l.message == err);
            if !already_logged {
                console::push(plugin_id, LogLevel::Error, &err);
            }
        }
    }
    if let Some(t) = tx { requests::carry_out(app, t); } else { app.plugins.asked.set(true); }
}

/// Key handler registered with `OverlayDispatcher` (Escape closes; REPL Enter goes via `on_submit`).
pub fn key(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_open_untracked(app) {
        if ev.key == Key::Escape && (engine::cancel_pending_inspector(app) | split::cancel_pending(app)) {
            tx.instant();
            return true;
        }
        return false;
    }
    if engine::ready(app).is_some() {
        return split::key(app, ev, tx);
    }
    if ev.key == Key::Escape && !app.kernel.overlays.top().is_some_and(|top| top.id != OVERLAY_ID) {
        dismiss_unloaded(app, tx);
        return true;
    }
    false
}

fn key_impl(app: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !is_open_untracked(app) || app.kernel.overlays.top().is_some_and(|top| top.id != OVERLAY_ID) {
        return false;
    }
    if ev.key == Key::Escape {
        dismiss(app, tx);
        return true;
    }
    false
}

/// Renders the Plugin Inspector modal using `DialogSize::Large`.
pub fn view(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    if engine::ready(s).is_none() || !is_open_untracked(s) {
        return Vec::new();
    }
    split::view(s, p, cx)
}

fn view_impl(s: &App, p: &Pal, cx: &Cx<App>) -> Vec<El> {
    let Some(InspectorState::Open(session)) = s.kernel.slots.try_get(&PLUGIN_INSPECTOR).map(|slot| &slot.state) else {
        return Vec::new();
    };
    let card = match s.plugins.list.iter().find(|lp| lp.manifest.id == session.plugin_id) {
        Some(lp) => inspector_card(p, lp, session),
        None => missing_card(p, &session.plugin_id),
    };
    sized_modal("plugin-inspector", p, DialogSize::Large, Fit::Fixed, dialog_window(cx, s.effective_zoom()), card)
}

fn dialog_shell(p: &Pal, label: String, inner: El) -> El {
    col()
        .key("plugin-inspector-card")
        .role("dialog")
        .label(label)
        .w_full()
        .h_full()
        .radius(12.0)
        .fill(p.layer1)
        .elevate(p.overlay)
        .modal_tx(true, |s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .child(inner)
}

fn header_row(p: &Pal, left: Vec<El>, extra_right: Option<El>) -> El {
    row()
        .key("plugin-inspector-header")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .children(left)
        .child(spacer())
        .children(extra_right)
        .child(close_button(p))
}

fn inspector_card(p: &Pal, lp: &Plugin, session: &InspectorSession) -> El {
    let lines = console::lines_for(&lp.manifest.id);
    let last_error = last_error_text(lp);
    let inner = col()
        .key("plugin-inspector-inner")
        .w_full()
        .h_full()
        .clip_rounded(12.0)
        .child(header(p, lp))
        .child(rule(0.5, p.border))
        .child(metrics_strip(p, lp))
        .child(rule(0.5, p.border))
        .children(last_error.as_deref().map(|err| error_banner(p, err)))
        .child(logs_pane(p, &lp.manifest.id, &lines, last_error.is_some()))
        .child(rule(0.5, p.border))
        .child(repl_bar(p, lp, session));
    dialog_shell(p, format!("{} — {}", t!("rune.plugins.inspector.title"), lp.manifest.name), inner)
}

fn missing_card(p: &Pal, plugin_id: &str) -> El {
    let head = header_row(
        p,
        vec![rune::el::text_fmt(format_args!("{} ({plugin_id})", t!("rune.plugins.inspector.title"))).font(TITLE).color(p.text)],
        None,
    );
    let body = col()
        .w_full()
        .grow(1.0)
        .center()
        .padding(24.0)
        .child(text(t!("rune.plugins.inspector.missing")).font(BODY).color(p.muted));
    let inner = col().w_full().h_full().clip_rounded(12.0).child(head).child(rule(0.5, p.border)).child(body);
    dialog_shell(p, t!("rune.plugins.inspector.title").to_owned(), inner)
}

fn header(p: &Pal, lp: &Plugin) -> El {
    let k = &kit(p);
    let id = lp.manifest.id.clone();
    let (status_key, status_label, status_color) = status_meta(p, &lp.life);
    let status_pill = row()
        .key("plugin-inspector-status")
        .h(20.0).pl(3.0).pr(7.0).gap(2.0).center_y().radius(4.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border))
        .child(status_dot(p, status_key))
        .child(text(status_label).font(BADGE_TXT).color(status_color));
    let can_reload = matches!(lp.life, Life::Running(_) | Life::Errored { .. } | Life::Dormant);
    let reload_btn = can_reload.then(|| {
        button(t!("rune.plugins.reload").to_owned(), ButtonVariant::Ghost)
            .on_press(move |app: &mut App, tx: &mut Tx| {
                tx.instant();
                if app.plugins.find(&id).is_some_and(|i| matches!(app.plugins.list[i].life, Life::Dormant)) {
                    app.plugins.clear_model_badges(&id, None);
                }
                if dormant::wake(app, &id, dormant::Why::Use) {
                    return;
                }
                if let Some(i) = app.plugins.find(&id) {
                    reload_plugin(app, i);
                }
            })
            .build(k)
            .key("plugin-inspector-reload")
    });
    header_row(
        p,
        vec![
            text(lp.manifest.name.clone()).font(TITLE).color(p.text),
            rune::el::text_fmt(format_args!("v{}", lp.manifest.version)).font(VERSION).color(p.muted),
            status_pill,
        ],
        reload_btn,
    )
}

fn close_button(p: &Pal) -> El {
    let close_label = t!("rune.plugins.inspector.close");
    el().key(CLOSE_BTN_KEY)
        .role("button")
        .label_static(close_label)
        .help(close_label)
        .help_keys([t!("common.key.esc")])
        .size(28.0, 28.0).radius(6.0).center()
        .focus_default(p)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(|s: &mut App, tx: &mut Tx| dismiss(s, tx))
        .child(icon(&DIALOG_CLOSE, 16.0).color(p.icon_muted))
}

fn status_meta(p: &Pal, life: &Life) -> (&'static str, &'static str, rune::Color) {
    match life {
        Life::Running(_) => ("active", t!("rune.plugins.inspector.status.on"), p.success),
        Life::Reloading(_) => ("needs_auth", t!("rune.plugins.inspector.status.reloading"), p.warning),
        Life::Errored { .. } | Life::Refused(_) => ("failed", t!("rune.plugins.inspector.status.error"), p.danger),
        Life::Dormant => ("disabled", t!("rune.plugins.inspector.status.dormant"), p.muted),
        Life::Loading | Life::Discovered => ("needs_auth", t!("rune.plugins.inspector.status.loading"), p.muted),
        Life::AwaitingTrust => ("needs_auth", t!("rune.plugins.inspector.status.trust"), p.warning),
        Life::Disabled => ("disabled", t!("rune.plugins.inspector.status.off"), p.muted),
    }
}

fn metrics_strip(p: &Pal, lp: &Plugin) -> El {
    let (win_bytes, app_bytes) = lp.memory_bytes_split();
    let heap_text = format_heap_split(win_bytes, app_bytes, win_bytes + app_bytes);
    let m = lp.script().map(LiveVm::metrics).unwrap_or_default();
    let vm_ms = format!("{:.2} ms", m.vm_time.as_secs_f64() * 1e3);
    let items = [
        ("heap", t!("rune.plugins.inspector.metrics.heap"), heap_text, if app_bytes > 0 { 1.9 } else { 1.1 }),
        ("vm-time", t!("rune.plugins.inspector.metrics.vmTime"), vm_ms, 1.0),
        ("renders", t!("rune.plugins.inspector.metrics.renders"), m.renders.to_string(), 0.85),
        ("vm-calls", t!("rune.plugins.inspector.metrics.vmCalls"), m.vm_calls.to_string(), 0.9),
        ("reloads", t!("rune.plugins.inspector.metrics.reloads"), m.reloads.to_string(), 0.85),
        ("contract", t!("rune.plugins.inspector.metrics.contract"), lp.manifest.contract.clone(), 0.9),
    ];
    let cards = row()
        .key("plugin-inspector-metrics-row")
        .w_full().gap(8.0)
        .children(items.into_iter().map(|(id, label, val, grow)| metric_cell(p, id, label, val, grow)));
    let source_row = row()
        .key("plugin-inspector-source-row")
        .w_full().gap(6.0).center_y()
        .child(rune::el::text_fmt(format_args!("{}:", t!("rune.plugins.inspector.metrics.path"))).font(METRIC_LABEL).color(p.faint))
        .child(text(lp.origin.describe()).font(MONO_SMALL).color(p.muted).truncate().shrink().min_w(0.0));
    col().key("plugin-inspector-metrics").w_full().px(16.0).py(10.0).gap(8.0).fill(p.bg_base).child(cards).child(source_row)
}

fn metric_cell(p: &Pal, id: &str, label: &'static str, value: String, grow: f32) -> El {
    with_prefixed_key("plugin-inspector-metric-", id, |k| col().key(k))
        .grow(grow).min_w(0.0).px(8.0).py(6.0).gap(2.0).radius(6.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(text(label).font(METRIC_LABEL).color(p.faint).truncate())
        .child(text(value).font(METRIC_VAL).color(p.text).truncate())
}

fn kb_num(bytes: usize) -> u64 {
    if bytes == 0 { 0 } else { ((bytes as f64 / 1024.0).round() as u64).max(1) }
}

fn format_kb(bytes: usize) -> String {
    if bytes == 0 { return "0 KB".to_owned(); }
    let kb = kb_num(bytes);
    if kb >= 1024 { format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0)) } else { format!("{kb} KB") }
}

fn format_heap_split(win_bytes: usize, app_bytes: usize, total_bytes: usize) -> String {
    if app_bytes == 0 {
        return format_kb(total_bytes);
    }
    if kb_num(total_bytes) >= 1024 {
        format!("{} ({} w + {} a)", format_kb(total_bytes), format_kb(win_bytes), format_kb(app_bytes))
    } else {
        format!("{} ({}w + {}a)", format_kb(total_bytes), kb_num(win_bytes), kb_num(app_bytes))
    }
}

fn last_error_text(lp: &Plugin) -> Option<String> {
    lp.life.why().map(str::to_owned).or_else(|| lp.script().and_then(LiveVm::error).map(|e| e.message.clone()))
}

fn error_banner(p: &Pal, err: &str) -> El {
    let content = col()
        .w_full().px(16.0).py(8.0).gap(4.0)
        .child(text(t!("rune.plugins.inspector.error.title")).font(SECTION_TITLE).color(p.danger))
        .child(text(err.to_owned()).font(MONO).color(p.text).wrap().w_full());
    // A long stack trace stays in the banner instead of crushing the logs and REPL below it.
    let body = session_view::scroller::scroller("plugin-inspector-error-scroll")
        .build::<App>(p, col().w_full().max_h(160.0).fill(p.layer2), content);
    col().key("plugin-inspector-error-banner").w_full().child(body).child(rule(0.5, p.danger))
}

fn logs_pane(p: &Pal, plugin_id: &str, lines: &[console::Line], has_error: bool) -> El {
    let k = &kit(p);
    let copy_id = plugin_id.to_owned();
    let copy_btn = button(t!("rune.plugins.inspector.logs.copy").to_owned(), ButtonVariant::Ghost)
        .disabled(lines.is_empty() && !has_error)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            let cur_lines = console::lines_for(&copy_id);
            let cur_err = s.plugins.list.iter().find(|lp| lp.manifest.id == copy_id).and_then(last_error_text);
            let payload = format_logs_for_copy(&cur_lines, cur_err.as_deref());
            if !payload.is_empty() { tx.copy(payload); }
        })
        .build(k)
        .key("plugin-inspector-copy-logs");
    let clear_btn = button(t!("rune.plugins.inspector.logs.clear").to_owned(), ButtonVariant::Ghost)
        .disabled(lines.is_empty())
        .on_press(|s: &mut App, tx: &mut Tx| dispatch(s, InspectorEvent::ClearLogs, Some(tx)))
        .build(k)
        .key("plugin-inspector-clear-logs");
    let count_pill = row()
        .key("plugin-inspector-logs-count")
        .h(18.0).px(5.0).center().radius(4.0)
        .fill(p.layer2)
        .box_shadow(Pal::ring_in(p.border_muted))
        .child(text(lines.len().to_string()).font(MONO_SMALL).color(p.muted));
    let bar = row()
        .key("plugin-inspector-logs-bar")
        .w_full().px(16.0).py(6.0).gap(8.0).center_y()
        .child(text(t!("rune.plugins.inspector.logs.title")).font(SECTION_TITLE).color(p.muted))
        .child(count_pill)
        .child(spacer())
        .child(copy_btn)
        .child(clear_btn);
    let content = if lines.is_empty() {
        col().key("plugin-inspector-logs-empty").w_full().padding(24.0).center()
            .child(text(t!("rune.plugins.inspector.logs.empty")).font(BODY).color(p.faint).wrap())
    } else {
        col().key("plugin-inspector-logs-list").w_full().px(12.0).py(8.0).gap(4.0)
            .children(lines.iter().enumerate().map(|(idx, line)| log_row(p, idx, line)))
    };
    let scroll = session_view::scroller::scroller("plugin-inspector-logs-scroll")
        .stick_bottom()
        .build::<App>(p, col().w_full().grow(1.0).min_h(0.0), content);
    col().key("plugin-inspector-logs-pane").w_full().grow(1.0).min_h(0.0).child(bar).child(rule(0.5, p.border_muted)).child(scroll)
}

fn log_row(p: &Pal, idx: usize, line: &console::Line) -> El {
    let is_prompt = line.level == LogLevel::Info && line.message.starts_with("> ");
    let (tag, tag_color, border_color) = match line.level {
        LogLevel::Error => ("ERR", p.danger, p.danger),
        LogLevel::Warn => ("WARN", p.warning, p.border),
        LogLevel::Info if is_prompt => ("EVAL", p.interactive, p.border_muted),
        LogLevel::Info => ("LOG", p.faint, p.border_muted),
    };
    let mut meta = row().w_full().gap(8.0).center_y().child(text(tag).font(MONO_SMALL).color(tag_color));
    if let Some((file, ln)) = &line.at {
        meta = meta.child(rune::el::text_fmt(format_args!("{file}:{ln}")).font(MONO_SMALL).color(p.interactive));
    }
    if line.count > 1 {
        meta = meta.child(rune::el::text_fmt(format_args!("×{}", line.count)).font(MONO_SMALL).color(p.faint));
    }
    let body_color = if is_prompt { p.interactive } else if line.level == LogLevel::Error { p.danger } else { p.text };
    with_u64_key("plugin-inspector-log-", idx as u64, |k| col().key(k))
        .w_full().px(10.0).py(6.0).gap(2.0).radius(6.0)
        .fill(p.bg_base)
        .box_shadow(Pal::ring_in(border_color))
        .child(meta)
        .child(text(line.message.clone()).font(MONO).color(body_color).wrap().w_full())
}

fn format_logs_for_copy(lines: &[console::Line], last_error: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(err) = last_error {
        write!(out, "[LAST ERROR]\n{err}\n").ok();
    }
    for line in lines {
        let lvl = match line.level {
            LogLevel::Info => "INFO",
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERROR",
        };
        write!(out, "[{lvl}").ok();
        if line.count > 1 {
            write!(out, " x{}", line.count).ok();
        }
        writeln!(out, "] {}", line.message).ok();
    }
    out
}

fn can_eval(lp: &Plugin) -> bool {
    lp.running() || matches!(lp.life, Life::Dormant)
}

fn repl_bar(p: &Pal, lp: &Plugin, session: &InspectorSession) -> El {
    let k = &kit(p);
    let can_eval = can_eval(lp);
    let placeholder = if can_eval { t!("rune.plugins.inspector.repl.placeholder") } else { t!("rune.plugins.inspector.repl.notRunning") };
    let mut field = TextInput::new(&session.repl_input)
        .width(None)
        .disabled(!can_eval)
        .placeholder(placeholder.to_owned())
        .label(t!("rune.plugins.inspector.repl.placeholder").to_owned())
        .text_style(MONO)
        .selection_style(p.field_selection)
        .on_edit_opt(|s: &mut App| {
            if !is_open_untracked(s) { return None; }
            match &mut s.kernel.slots.get_mut(&PLUGIN_INSPECTOR).state {
                InspectorState::Open(sess) => Some(sess.repl_input.as_mut()),
                InspectorState::Closed => None,
            }
        })
        .on_key(|s: &mut App, ev, tx| key(s, ev, tx))
        .on_submit(|s: &mut App, tx: &mut Tx| submit_repl(s, tx))
        .build(k)
        .key(REPL_INPUT_KEY);
    if can_eval {
        field = field.autofocus();
    }
    let run_btn = button(t!("rune.plugins.inspector.repl.run").to_owned(), ButtonVariant::Contrast)
        .disabled(!can_eval || session.repl_input.text.trim().is_empty())
        .on_press(|s: &mut App, tx: &mut Tx| submit_repl(s, tx))
        .build(k)
        .key("plugin-inspector-repl-run");
    row()
        .key("plugin-inspector-repl")
        .w_full().px(16.0).py(10.0).gap(8.0).center_y()
        .fill(p.layer1)
        .child(text(">").font(UI_MED).color(p.interactive))
        .child(el().grow(1.0).min_w(0.0).child(field))
        .child(run_btn)
}

// `--scene plugin-inspector`: opens Settings › Extensions › Plugins with the Plugin Inspector modal
// live on the `browser` plugin, real console output, and a live evaluated REPL expression.
#[cfg(not(target_arch = "wasm32"))]
rune_register::register!(crate::scenes::SCENE_LIST: crate::scenes::Scene = [
    ("plugin-inspector", |s| {
        crate::open_scene(s);
        s.finish_stream();
        s.open_settings_at(crate::settings::pages::Page::Extensions);
        s.kernel.slots.get_mut(&crate::settings::SETTINGS_PAGES).tab = crate::settings::pages::ExtensionsTab::Plugins;
        let vm_logs = vec![
            r#"console.log("Browser plugin VM ready")"#.to_owned(),
            r#"console.warn("Live heap & console stream active")"#.to_owned(),
        ];
        let repl = vec![r#"({ plugin: "browser", contract: require("@opencode/plugin").contract, sum: 21 * 2 })"#.to_owned()];
        dispatch(
            s,
            InspectorEvent::Open {
                plugin_id: "browser".to_owned(),
                return_focus: None,
                focus_repl: true,
                console_version: console::version(),
                scene_eval: SceneEval::Pending { vm_logs, repl },
            },
            None,
        );
    }),
]);
