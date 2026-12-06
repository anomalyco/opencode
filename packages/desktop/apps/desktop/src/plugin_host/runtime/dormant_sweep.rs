//! Periodic active-window dormancy sweep and busy/visibility guards for bundled plugins.
//!
//! Runs both from `App::on_rest` ([`sleep_unused`], sleeping all non-busy bundled plugins on Home)
//! and once per [`ACTIVE_SWEEP_SECS`] inside `lifecycle::poll` ([`poll_active_sleep`], putting at
//! most one unused, non-busy, cold bundled plugin VM to sleep after [`COLD_AFTER_SECS`], with zero
//! idle wake timers so `App::on_rest` remains undisturbed).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use opencode_plugin_runtime::dormant::{Entry, Record};
use rune::Tx;

use super::dormant::{doze, is_new_tab_slot, launcher_needs, shows_launchers};
use super::plugin::Contribs;
use crate::App;
use crate::plugin_host::{Life, LifeEvent, Overlay, Tier, drive};

/// Active-window dormancy check cadence (seconds). Piggybacks on existing polls with zero idle wakes.
const ACTIVE_SWEEP_SECS: f64 = 60.0;
/// Grace window (seconds) a running bundled plugin stays completely unused before sleeping.
const COLD_AFTER_SECS: f64 = 120.0;
/// Re-waking within this window after active sleep doubles that plugin's cooldown to prevent ping-pong.
const PING_PONG_SECS: f64 = 15.0;
/// Upper bound (seconds) on active-sleep backoff cooldown.
const MAX_COOLDOWN_SECS: f64 = 960.0;

/// Explicit cadence state machine for periodic active-window dormancy checks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum SweepPhase {
    #[default]
    Idle,
    Armed { armed_at: f64, due: f64 },
}

enum SweepEvent {
    Poll(f64),
    Reset,
}

enum SweepEffect {
    None,
    Check,
}

fn step_sweep(state: &mut SweepPhase, event: SweepEvent) -> SweepEffect {
    match (*state, event) {
        (SweepPhase::Idle, SweepEvent::Poll(now)) => {
            *state = SweepPhase::Armed { armed_at: now, due: now + ACTIVE_SWEEP_SECS };
            SweepEffect::None
        }
        // Clock moved backwards (e.g. story reset): re-arm cleanly instead of stalling.
        (SweepPhase::Armed { armed_at, .. }, SweepEvent::Poll(now)) if now < armed_at => {
            *state = SweepPhase::Armed { armed_at: now, due: now + ACTIVE_SWEEP_SECS };
            SweepEffect::None
        }
        (SweepPhase::Armed { due, .. }, SweepEvent::Poll(now)) if now + 1e-6 >= due => {
            *state = SweepPhase::Armed { armed_at: now, due: now + ACTIVE_SWEEP_SECS };
            SweepEffect::Check
        }
        (SweepPhase::Armed { .. }, SweepEvent::Poll(_)) => SweepEffect::None,
        (_, SweepEvent::Reset) => {
            *state = SweepPhase::Idle;
            SweepEffect::None
        }
    }
}

/// Explicit per-plugin idle warmth state machine for active-window dormancy.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Warmth {
    Warm { since: f64, cooldown: f64 },
    Slept { at: f64, cooldown: f64 },
}

enum WarmthEvent {
    Started(f64),
    InUse(f64),
    IdleCheck(f64),
    Slept(f64),
}

enum WarmthEffect {
    Keep,
    Eligible(f64),
}

fn step_warmth(state: Option<Warmth>, event: WarmthEvent) -> (Warmth, WarmthEffect) {
    let prev_cd = match state {
        Some(Warmth::Warm { cooldown, .. } | Warmth::Slept { cooldown, .. }) => cooldown,
        None => COLD_AFTER_SECS,
    };
    match (state, event) {
        (Some(Warmth::Slept { at, cooldown }), WarmthEvent::Started(now))
            if now >= at && now - at < PING_PONG_SECS =>
        {
            (Warmth::Warm { since: now, cooldown: (cooldown * 2.0).min(MAX_COOLDOWN_SECS) }, WarmthEffect::Keep)
        }
        (_, WarmthEvent::Started(now)) => {
            (Warmth::Warm { since: now, cooldown: COLD_AFTER_SECS }, WarmthEffect::Keep)
        }
        (Some(Warmth::Warm { cooldown, .. }), WarmthEvent::InUse(now)) => {
            (Warmth::Warm { since: now, cooldown }, WarmthEffect::Keep)
        }
        (_, WarmthEvent::InUse(now)) => {
            (Warmth::Warm { since: now, cooldown: COLD_AFTER_SECS }, WarmthEffect::Keep)
        }
        (Some(Warmth::Warm { since, cooldown }), WarmthEvent::IdleCheck(now)) if now >= since => {
            let eff = if now - since + 1e-6 >= cooldown {
                WarmthEffect::Eligible(since)
            } else {
                WarmthEffect::Keep
            };
            (Warmth::Warm { since, cooldown }, eff)
        }
        (_, WarmthEvent::IdleCheck(now)) => {
            (Warmth::Warm { since: now, cooldown: COLD_AFTER_SECS }, WarmthEffect::Keep)
        }
        (_, WarmthEvent::Slept(now)) => {
            (Warmth::Slept { at: now, cooldown: prev_cd }, WarmthEffect::Keep)
        }
    }
}

/// Interior-mutable sweep cadence and per-plugin warmth table embedded in [`super::dormant::Dormant`]
/// so periodic reads and observations never dirty `Tracked<PluginHost>`.
#[derive(Default)]
pub(super) struct ActiveSleep {
    sweep: Cell<SweepPhase>,
    warmth: RefCell<BTreeMap<String, Warmth>>,
}

impl ActiveSleep {
    pub(super) fn note_started(&self, id: &str, now: f64) {
        let mut map = self.warmth.borrow_mut();
        let (next, _) = step_warmth(map.get(id).copied(), WarmthEvent::Started(now));
        map.insert(id.to_owned(), next);
    }

    pub(super) fn note_in_use(&self, id: &str, now: f64) {
        let mut map = self.warmth.borrow_mut();
        let (next, _) = step_warmth(map.get(id).copied(), WarmthEvent::InUse(now));
        map.insert(id.to_owned(), next);
    }

    pub(super) fn note_slept(&self, id: &str, now: f64) {
        let mut map = self.warmth.borrow_mut();
        let (next, _) = step_warmth(map.get(id).copied(), WarmthEvent::Slept(now));
        map.insert(id.to_owned(), next);
    }

    pub(super) fn forget(&self, id: &str) {
        self.warmth.borrow_mut().remove(id);
    }

    fn reset_sweep(&self) {
        let mut phase = self.sweep.get();
        let _ = step_sweep(&mut phase, SweepEvent::Reset);
        self.sweep.set(phase);
    }
}

/// Marks plugin `id` as actively used right now (e.g. command, action, or MCP tool dispatch)
/// without dirtying `Tracked<PluginHost>`.
pub fn note_in_use(app: &App, id: &str) {
    let now = *rune::Tracked::untracked(&app.clock);
    rune::Tracked::untracked(&app.plugins).dormant.active.note_in_use(id, now);
}

fn sleep_one(app: &mut App, i: usize, id: &str, record: Record, now: f64, reason: &str) {
    drive(app, i, LifeEvent::Sleep);
    super::app_half::stop(id);
    doze(app, i, record, false);
    rune::Tracked::untracked(&app.plugins).dormant.active.note_slept(id, now);
    eprintln!("plugins: {id} sleeps again ({reason})");
}

/// A window at rest showing no session (`App::rest`): sleeps every non-busy, non-background
/// bundled plugin using its recorded contributions so commands, keys, and menus stay listed.
/// Skips whenever any other live window exists (main, popped-out Settings, or torn) because all
/// windows share `app_half`.
pub fn sleep_unused(app: &mut App) {
    rune::Tracked::untracked(&app.plugins).dormant.active.reset_sweep();
    if app.any_other_live_window() || app.settings_open() {
        return;
    }
    let now = *app.clock;
    let running: Vec<(usize, String)> = app.plugins.list.iter().enumerate()
        .filter(|(_, p)| p.tier == Tier::Bundled && matches!(p.life, Life::Running(_)) && !super::boot::background(&p.manifest.id))
        .map(|(i, p)| (i, p.manifest.id.clone()))
        .collect();
    for (i, id) in running {
        if busy(app, i, &id) {
            continue;
        }
        let p = &app.plugins.list[i];
        let Some(hash) = super::sources::files_hash(&id, &p.origin, p.tier) else { continue };
        let Some(record) = app.plugins.dormant.record(&id, &hash) else { continue };
        sleep_one(app, i, &id, record, now, "nothing shows it");
    }
}

/// Runs at the end of `lifecycle::poll` (after server event delivery and `requests::carry_out`):
/// at most once per [`ACTIVE_SWEEP_SECS`] with zero idle wakes, puts at most one unused, non-busy,
/// cold (`>= COLD_AFTER_SECS`) bundled plugin VM back to sleep.
pub(crate) fn poll_active_sleep(app: &mut App, tx: &Tx) -> bool {
    if tx.input_waiting() || crate::launch::trace::held().is_some() {
        return false;
    }
    let now = *app.clock;
    let plugins = rune::Tracked::untracked(&app.plugins);
    let mut phase = plugins.dormant.active.sweep.get();
    let effect = step_sweep(&mut phase, SweepEvent::Poll(now));
    plugins.dormant.active.sweep.set(phase);
    if !matches!(effect, SweepEffect::Check)
        || crate::headless()
        || app.any_other_live_window()
        || app.settings_open()
        || !plugins.boot.later().is_empty()
        || !plugins.events.borrow().is_empty()
    {
        return false;
    }
    let mut warmth = plugins.dormant.active.warmth.borrow_mut();
    warmth.retain(|id, _| plugins.list.iter().any(|p| p.manifest.id == *id));
    let mut coldest: Option<(usize, String, f64)> = None;
    for (i, p) in plugins.list.iter().enumerate() {
        if p.tier != Tier::Bundled || !matches!(p.life, Life::Running(_)) || super::boot::background(&p.manifest.id) {
            continue;
        }
        let id = p.manifest.id.as_str();
        let Some(hash) = super::sources::files_hash(id, &p.origin, p.tier) else { continue };
        let Some(record) = plugins.dormant.kept(id, &hash) else { continue };
        let ev = if busy(app, i, id) || shown_in_window(app, i, id, record) {
            WarmthEvent::InUse(now)
        } else {
            WarmthEvent::IdleCheck(now)
        };
        let (next, eff) = step_warmth(warmth.get(id).copied(), ev);
        warmth.insert(id.to_owned(), next);
        if let WarmthEffect::Eligible(since) = eff
            && coldest.as_ref().is_none_or(|(_, _, best)| since < *best)
        {
            coldest = Some((i, id.to_owned(), since));
        }
    }
    drop(warmth);
    let Some((i, id, _)) = coldest else { return false };
    let p = &app.plugins.list[i];
    let Some(hash) = super::sources::files_hash(&id, &p.origin, p.tier) else { return false };
    let Some(record) = app.plugins.dormant.record(&id, &hash) else { return false };
    sleep_one(app, i, &id, record, now, "cold while active");
    #[cfg(not(target_arch = "wasm32"))]
    crate::purge_free_pages_soft();
    true
}

fn slot_at(e: &Entry) -> Option<&str> {
    e.spec.get("at").and_then(serde_json::Value::as_str)
}

fn has_non_empty(record: &Record, kind: &str) -> bool {
    record.window.get(kind).is_some_and(|es| !es.is_empty())
}

fn has_mobile_panel(record: &Record) -> bool {
    record
        .window
        .get("panels")
        .is_some_and(|es| es.iter().any(|e| e.spec.get("mobile").is_some_and(|v| !v.is_null())))
}

fn has_native_browser_tabs(app: &App, id: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        id == crate::surfaces::browser::PLUGIN
            && !rune::Tracked::untracked(&app.workspace_panes.browser).host.tabs().is_empty()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, id);
        false
    }
}

/// Whether plugin `id` is shown on or backing the active route right now.
fn shown_in_window(app: &App, i: usize, id: &str, record: &Record) -> bool {
    if !rune::Tracked::untracked(&app.plugins).list[i].half.contribs.borrow().titlebar_items.is_empty() {
        return true;
    }
    if id == "debug"
        && (super::first_screen::debug_bar_shown() || crate::plugin_host::services::diag::memory_log_active())
    {
        return true;
    }
    let more_owner = app
        .layout
        .narrow
        .more
        .drawn_view()
        .and_then(crate::panels::tabs::split_panel_key)
        .map(|(owner, _)| owner);
    if more_owner == Some(id) {
        return true;
    }
    let slots = record.window.get("slots").map(Vec::as_slice).unwrap_or(&[]);
    let own_slot = id != "perf" && id != "debug";
    if own_slot
        && slots.iter().any(|e| {
            matches!(
                slot_at(e),
                Some("window.bottom" | "window.right" | "window.overlay" | "sidebar.section" | "sidebar.header")
            )
        })
    {
        return true;
    }
    match rune::Tracked::untracked(&app.route) {
        crate::Route::Home | crate::Route::Automations => slots.iter().any(|e| slot_at(e) == Some("home.main")),
        crate::Route::Draft(_) => slots.iter().any(|e| slot_at(e) == Some("new-session.composer.after")),
        crate::Route::Session { id: session, .. } => {
            if (own_slot && slots.iter().any(|e| !is_new_tab_slot(e)))
                || has_non_empty(record, "composer_pills")
                || has_non_empty(record, "code_blocks")
                || has_non_empty(record, "code_block_actions")
                || (shows_launchers(app, session) && launcher_needs(record))
            {
                return true;
            }
            let mut has_file = more_owner == Some("file");
            if app.narrow() {
                if has_mobile_panel(record) {
                    return true;
                }
                if let Some((owner, _)) = crate::panels::tabs::split_panel_key(app.narrow_view()) {
                    if owner == id {
                        return true;
                    }
                    has_file |= owner == "file";
                }
            }
            // Match `dormant::for_session`: protect every plugin in `tabs.all` even when collapsed
            // so `features/panels/src/keys.rs` never prunes collapsed `transient: true` tabs.
            let side_state = app.kernel.slots.untracked(&crate::panels::SIDE);
            if let Some(side) = side_state.sessions.get(app.panel_root(session)) {
                for key in &side.tab_state.tabs.all {
                    if let Some((owner, _)) = crate::panels::tabs::split_panel_key(key) {
                        if owner == id {
                            return true;
                        }
                        has_file |= owner == "file";
                    }
                }
            }
            // `plugins/file` consumes `Contracts.Use("review.changes")` provided by `plugins/review`
            // for git status badges (`M`/`A`/`D`), alongside `file_viewers` (e.g. `microsoft-office`).
            has_file && (id == "review" || has_non_empty(record, "file_viewers"))
        }
    }
}

/// Whether plugin `i` is doing something a stop would end.
fn busy(app: &App, i: usize, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let half = &plugins.list[i].half;
    let overlay = matches!(
        &plugins.overlay,
        Overlay::Popover { plugin, .. } | Overlay::PillMenu { plugin, .. } if &**plugin == id
    );
    let aux_open = app
        .kernel
        .slots
        .try_untracked(&crate::plugin_host::aux_windows::AUX_MANAGER)
        .is_some_and(|m| m.entries.iter().any(|((p, _), e)| &**p == id && e.phase.is_open()));
    let inspector_open = app
        .kernel
        .slots
        .try_untracked(&crate::plugin_host::ui::inspector::PLUGIN_INSPECTOR)
        .is_some_and(|s| {
            matches!(
                &s.state,
                crate::plugin_host::ui::inspector::InspectorState::Open(sess) if sess.plugin_id == id
            )
        });
    let app_any = |f: &dyn Fn(&Contribs) -> bool| {
        super::app_half::each(|a| (&*a.half.id == id).then(|| f(&a.half.contribs.borrow())))
            .into_iter()
            .any(|b| b)
    };
    let calls = plugins.mcp_calls.borrow();
    let mcp_busy = !calls.is_empty() && {
        let owns = |c: &Contribs| calls.values().any(|(call, _)| c.mcp_tools.iter().any(|t| t.spec.name == call.name));
        owns(&half.contribs.borrow()) || app_any(&owns)
    };
    drop(calls);
    let has_source = !half.contribs.borrow().server_sources.is_empty()
        || app_any(&|c| !c.server_sources.is_empty());
    let source_busy = has_source
        && (crate::plugin_host::server_sources::remembers(id)
            || crate::plugin_host::server_sources::all().iter().any(|(p, _, _)| p == id)
            || crate::plugin_host::server_sources::pending_sources().iter().any(|(p, _)| p == id));
    let app_half_busy = super::app_half::each(|a| {
        (&*a.half.id == id).then(|| {
            a.half.procs.is_busy()
                || a.half.sockets.is_busy()
                || a.half.watchers.is_busy()
                || !a.half.held.borrow().is_empty()
                || a.half.has_in_flight_async()
        })
    })
    .into_iter()
    .any(|b| b);
    half.procs.is_busy()
        || half.sockets.is_busy()
        || half.watchers.is_busy()
        || !half.held.borrow().is_empty()
        || half.has_in_flight_async()
        || app_half_busy
        || plugins.shared.audio.borrow().is_busy_for(id)
        || (id == "perf" && crate::shell::perf::is_slot_open(app))
        || (id == "debug" && crate::plugin_host::services::diag::memory_log_active())
        || has_native_browser_tabs(app, id)
        || plugins.dialog.as_ref().is_some_and(|d| &*d.plugin == id)
        || overlay
        || aux_open
        || inspector_open
        || mcp_busy
        || source_busy
        || crate::plugin_host::native::embeds::has_any(app, id)
        || crate::plugin_host::ui::prompt_dialog::is_open(app)
        || plugins.pending_requests.borrow().iter().any(|(p, _)| &**p == id)
        || plugins.model_badges.get(id).is_some_and(|(_, m)| !m.is_empty())
        || plugins.go_usage.contains_key(id)
        || app.settings.theme.strip_prefix(id).is_some_and(|r| r.starts_with(':'))
}