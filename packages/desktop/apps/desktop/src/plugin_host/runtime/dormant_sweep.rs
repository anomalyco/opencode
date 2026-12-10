//! Periodic active-window dormancy sweep and busy/visibility guards for bundled plugins.
//!
//! Runs both from `App::on_rest` ([`sleep_unused`], sleeping all non-busy bundled plugins on Home)
//! and once per [`ACTIVE_SWEEP_SECS`] inside `lifecycle::poll` ([`poll_active_sleep`], putting at
//! most [`MAX_SLEEP_PER_SWEEP`] unused, non-busy, cold bundled plugin VM to sleep after
//! [`COLD_AFTER_SECS`], with zero idle wake timers so `App::on_rest` remains undisturbed).

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use opencode_plugin_runtime::dormant::{Entry, Record};
use rune::Tx;

use super::dormant::{code_block_languages, doze, is_new_tab_slot, launcher_needs, shows_launchers};
use super::first_screen::{CODE_BLOCK_SCAN_BUDGET_BYTES, messages_have_code_block, needs_file_viewer};
use crate::App;
use crate::plugin_host::{Life, LifeEvent, Overlay, Tier, drive};

/// Active-window dormancy check cadence (seconds). Piggybacks on existing polls with zero idle wakes.
const ACTIVE_SWEEP_SECS: f64 = 20.0;
/// Grace window (seconds) a running bundled plugin stays completely unused before sleeping.
const COLD_AFTER_SECS: f64 = 45.0;
/// Maximum cold idle window-half VMs put to sleep per active sweep (keeps teardown jitter bounded).
const MAX_SLEEP_PER_SWEEP: usize = 1;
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
    /// Per-plugin cached `(session_id, own_transcript_version, has_matching_code_block)`.
    code_block_cache: RefCell<BTreeMap<String, (String, u64, bool)>>,
    /// Confirmed no-goal `(server_id, session_id)` state machine for dormant `goal`.
    pub(super) goal_empty: RefCell<super::event_wakes::GoalDormancy>,
    /// `(server_id, composer_directory)` scope for each plugin's retained model badges / Go usage.
    pub(super) badge_scopes: RefCell<BTreeMap<String, (String, String)>>,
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
        self.code_block_cache.borrow_mut().remove(id);
        self.badge_scopes.borrow_mut().remove(id);
        if id == "goal" {
            let _ = self.goal_empty.borrow_mut().step(super::event_wakes::GoalEvent::Clear);
        }
    }

    pub(crate) fn clear_badge_scope(&self, id: &str) {
        self.badge_scopes.borrow_mut().remove(id);
    }

    fn reset_sweep(&self) {
        let mut phase = self.sweep.get();
        let _ = step_sweep(&mut phase, SweepEvent::Reset);
        self.sweep.set(phase);
    }

    pub(super) fn estimated_bytes(&self) -> usize {
        let mut total = 0usize;
        if let Ok(w) = self.warmth.try_borrow() {
            total = total.saturating_add(w.len().saturating_mul(std::mem::size_of::<(String, Warmth)>()));
            for id in w.keys() {
                total = total.saturating_add(id.capacity());
            }
        }
        if let Ok(cb) = self.code_block_cache.try_borrow() {
            total = total.saturating_add(
                cb.len().saturating_mul(std::mem::size_of::<(String, (String, u64, bool))>()),
            );
            for (id, (sid, _, _)) in cb.iter() {
                total = total.saturating_add(id.capacity()).saturating_add(sid.capacity());
            }
        }
        if let Ok(ge) = self.goal_empty.try_borrow() {
            total = total.saturating_add(ge.estimated_bytes());
        }
        if let Ok(bs) = self.badge_scopes.try_borrow() {
            total = total.saturating_add(super::event_wakes::badge_scopes_bytes(&bs));
        }
        total
    }
}

impl super::dormant::Dormant {
    /// Approximate heap bytes retained by dormant contribution records, sleeping plugin buffers,
    /// catch-up event queues, warmth tables, and precompile metadata.
    pub(crate) fn estimated_bytes(&self) -> usize {
        use opencode_plugin_runtime::dormant::{Asleep, Wait, json_value_bytes};

        let mut total = self
            .records
            .estimated_bytes()
            .saturating_add(self.active.estimated_bytes())
            .saturating_add(self.precompile.estimated_bytes())
            .saturating_add(self.asleep.len().saturating_mul(std::mem::size_of::<(String, Asleep)>()))
            .saturating_add(
                self.catch_up
                    .len()
                    .saturating_mul(std::mem::size_of::<(String, Vec<(String, String, serde_json::Value)>)>()),
            )
            .saturating_add(self.watchdog_retries.len().saturating_mul(std::mem::size_of::<(String, u8)>()));
        for (id, asleep) in &self.asleep {
            total = total.saturating_add(id.capacity()).saturating_add(asleep.estimated_bytes());
        }
        for (id, evs) in &self.catch_up {
            total = total
                .saturating_add(id.capacity())
                .saturating_add(evs.capacity().saturating_mul(std::mem::size_of::<(String, String, serde_json::Value)>()));
            for (srv, ty, data) in evs {
                total = total
                    .saturating_add(srv.capacity())
                    .saturating_add(ty.capacity())
                    .saturating_add(json_value_bytes(data));
            }
        }
        if let Ok(asked) = self.asked.try_borrow() {
            total = total.saturating_add(asked.capacity().saturating_mul(std::mem::size_of::<(String, Wait)>()));
            for (id, _) in asked.iter() {
                total = total.saturating_add(id.capacity());
            }
        }
        for id in self.watchdog_retries.keys() {
            total = total.saturating_add(id.capacity());
        }
        total
    }
}

/// Marks plugin `id` as actively used right now (e.g. command, action, or MCP tool dispatch)
/// without dirtying `Tracked<PluginHost>`.
pub fn note_in_use(app: &App, id: &str) {
    let now = *app.clock;
    rune::Tracked::untracked(&app.plugins).dormant.active.note_in_use(id, now);
}

fn sleep_one(app: &mut App, i: usize, id: &str, record: Record, now: f64, reason: &str) {
    // Only tear down the process-wide `app_half` when no other live window exists and nothing in
    // `app_half` is busy; this window's private `window_half` VM can always sleep independently.
    let stop_app = !app_half_busy(app, id);
    drive(app, i, LifeEvent::Sleep);
    if stop_app {
        super::app_half::stop(id);
    }
    doze(app, i, record, false);
    rune::Tracked::untracked(&app.plugins).dormant.active.note_slept(id, now);
    eprintln!("plugins: {id} sleeps again ({reason})");
}

/// Sleeps bundled plugin `id` right after `boot::start_one_later` finished booting it solely to
/// capture a missing or stale dormant contribution record (e.g. first launch after an update or
/// locale change), provided nothing in the window shows or uses it right now. Leaves warmth
/// cleared so a genuine first use right after launch does not trigger ping-pong backoff.
pub(super) fn sleep_recorded(app: &mut App, id: &str) -> bool {
    if crate::flag("--plugins-eager")
        || crate::headless()
        || app.settings_open()
        || super::boot::background(id)
        || !rune::Tracked::untracked(&app.plugins).events.borrow().is_empty()
        || app.kernel.slots.try_untracked(&crate::switcher::SWITCHER).is_some_and(|s| s.is_open())
        || app.kernel.slots.try_untracked(&crate::suggestions::SUGGEST).is_some_and(|s| s.state.is_open())
        || app.composer_ext.pickers.open().is_some()
    {
        return false;
    }
    let Some(i) = app.plugins.find(id) else { return false };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    if p.tier != Tier::Bundled || !matches!(p.life, Life::Running(_)) {
        return false;
    }
    let Some(hash) = super::sources::files_hash(id, &p.origin, p.tier) else { return false };
    let Some(record) = plugins.dormant.kept(id, &hash).cloned() else { return false };
    if busy(app, i, id) || shown_in_window(app, i, id, &record) {
        return false;
    }
    let stop_app = !app_half_busy(app, id);
    drive(app, i, LifeEvent::Sleep);
    if stop_app {
        super::app_half::stop(id);
    }
    doze(app, i, record, false);
    rune::Tracked::untracked(&app.plugins).dormant.active.forget(id);
    eprintln!("plugins: {id} sleeps again (recorded at boot)");
    true
}

/// A window at rest showing no session (`App::rest`): sleeps every non-busy bundled plugin's
/// private window half using its recorded contributions so commands, keys, and menus stay listed.
/// Process-wide `app_half` VMs stay alive while another live window exists or while they hold
/// active work (`app_half_busy`, including `pairing` holding `Power.KeepAwake`).
pub fn sleep_unused(app: &mut App) {
    rune::Tracked::untracked(&app.plugins).dormant.active.reset_sweep();
    if app.settings_open() {
        return;
    }
    let now = *app.clock;
    let running: Vec<(usize, String)> = app.plugins.list.iter().enumerate()
        .filter(|(_, p)| p.tier == Tier::Bundled && matches!(p.life, Life::Running(_)))
        .map(|(i, p)| (i, p.manifest.id.clone()))
        .collect();
    for (i, id) in running {
        if busy(app, i, &id) || has_visible_titlebar_item(app, i, &id) {
            continue;
        }
        let p = &app.plugins.list[i];
        let Some(hash) = super::sources::files_hash(&id, &p.origin, p.tier) else { continue };
        let Some(record) = app.plugins.dormant.record(&id, &hash) else { continue };
        sleep_one(app, i, &id, record, now, "nothing shows it");
    }
    reclaim_orphaned_app_halves(app);
}

/// Runs at the end of `lifecycle::poll` (after server event delivery and `requests::carry_out`):
/// at most once per [`ACTIVE_SWEEP_SECS`] with zero idle wakes, puts at most [`MAX_SLEEP_PER_SWEEP`]
/// unused, non-busy, cold (`>= COLD_AFTER_SECS`) bundled plugin window half VM back to sleep.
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
        || app.settings_open()
        || !plugins.boot.later().is_empty()
        || !plugins.events.borrow().is_empty()
    {
        return false;
    }
    plugins.dormant.active.code_block_cache.borrow_mut().retain(|id, _| plugins.list.iter().any(|p| p.manifest.id == *id));
    let mut warmth = plugins.dormant.active.warmth.borrow_mut();
    warmth.retain(|id, _| plugins.list.iter().any(|p| p.manifest.id == *id));
    let mut eligible: Vec<(usize, String, f64)> = Vec::new();
    for (i, p) in plugins.list.iter().enumerate() {
        if p.tier != Tier::Bundled || !matches!(p.life, Life::Running(_)) {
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
        if let WarmthEffect::Eligible(since) = eff { eligible.push((i, id.to_owned(), since)); }
    }
    drop(warmth);
    eligible.sort_by(|a, b| a.2.total_cmp(&b.2));
    eligible.truncate(MAX_SLEEP_PER_SWEEP);
    let mut slept = false;
    for (i, id, _) in eligible {
        let Some(p) = app.plugins.list.get(i).filter(|p| p.manifest.id == id && matches!(p.life, Life::Running(_))) else { continue };
        if let Some(hash) = super::sources::files_hash(&id, &p.origin, p.tier)
            && let Some(record) = app.plugins.dormant.record(&id, &hash)
        {
            if id == "goal" {
                super::event_wakes::note_goal_slept(app);
            }
            sleep_one(app, i, &id, record, now, "cold while active");
            slept = true;
        }
    }
    let _ = super::precompile::evict_loaded(app);
    let reclaimed = reclaim_orphaned_app_halves(app);
    if !slept && !reclaimed {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::purge_free_pages_soft();
    true
}

fn slot_at(e: &Entry) -> Option<&str> {
    e.spec.get("at").and_then(serde_json::Value::as_str)
}

fn has_mobile_panel(record: &Record) -> bool {
    record
        .window
        .get("panels")
        .is_some_and(|es| es.iter().any(|e| e.spec.get("mobile").is_some_and(|v| !v.is_null())))
}

/// Whether `session`'s loaded transcript (or still-displayed cold boot preview) contains a fenced
/// code block matching any language recorded by `record`'s `code_blocks` contribution.
/// Scans newest-first with a per-plugin `(session_id, own_transcript_version)` cache and a hard
/// [`CODE_BLOCK_SCAN_BUDGET_BYTES`] cap (returning conservative `true` past budget).
fn session_has_code_block(app: &App, id: &str, session: &str, record: &Record) -> bool {
    let Some(langs) = code_block_languages(record) else {
        return true;
    };
    if langs.is_empty() {
        return false;
    }
    let Some(transcript) = rune::Tracked::untracked(&app.transcripts).get(session) else {
        return rune::Tracked::untracked(&app.launch).cold_transcripts.contains_key(session);
    };
    let ver = app.own_transcript_version(session);
    let cache = &rune::Tracked::untracked(&app.plugins).dormant.active.code_block_cache;
    if let Some((sid, cached_ver, hit)) = cache.borrow().get(id)
        && sid == session
        && *cached_ver == ver
    {
        return *hit;
    }
    let found = messages_have_code_block(&transcript.messages, &langs, CODE_BLOCK_SCAN_BUDGET_BYTES);
    cache.borrow_mut().insert(id.to_owned(), (session.to_owned(), ver, found));
    found
}

/// Whether plugin `id` must stay awake for model-picker badges or OpenCode Go usage.
/// Workspace-scoped `model_badges` and `go_usage` survive `LifeEvent::Sleep`, so `usage` sleeps
/// once the Model Picker closes and wakes on `Composer.PickerChanged` or
/// `session.execution.succeeded` (where startup `ensureLimitsForActiveModel()` refreshes Console
/// models and catch-up `session.execution.succeeded` refreshes Go-only models).
fn usage_badge_visible(app: &App, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let has_any = plugins.model_badges.get(id).is_some_and(|(_, m)| !m.is_empty())
        || plugins.go_usage.contains_key(id);
    has_any && app.composer_ext.pickers.open() == Some(crate::pickers::Kind::Model)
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

/// Whether plugin `i` currently renders a visible titlebar item.
/// Only `updater` has a hide-aware wake gate in `slots::titlebar_pills`, so hidden (`null`)
/// `updater` items do not pin its window VM awake while any other titlebar-item plugin stays
/// conservatively pinned to avoid sleep/wake ping-pong with `dormant::want`.
fn has_visible_titlebar_item(app: &App, i: usize, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    let c = p.half.contribs.borrow();
    if c.titlebar_items.is_empty() {
        return false;
    }
    if id != "updater" {
        return true;
    }
    if crate::updater::pending_version_untracked(app).is_some() {
        return true;
    }
    let vm = p.half.adopted_vm.get();
    let answers = plugins.titlebar_answers.borrow();
    c.titlebar_items.iter().any(|item| {
        answers
            .iter()
            .find(|(k, e)| *k == item.key && e.vm == vm)
            .is_some_and(|(_, e)| e.value.is_some())
    })
}

/// Whether plugin `id` is shown on or backing the active route right now.
fn shown_in_window(app: &App, i: usize, id: &str, record: &Record) -> bool {
    if has_visible_titlebar_item(app, i, id) {
        return true;
    }
    if id == "debug"
        && (super::first_screen::debug_bar_shown() || crate::plugin_host::services::diag::memory_log_active())
    {
        return true;
    }
    let more_tab = app
        .layout
        .narrow
        .more
        .drawn_view()
        .and_then(crate::panels::tabs::split_panel_key);
    let more_owner = more_tab.map(|(owner, _)| owner);
    if more_owner == Some(id) {
        return true;
    }
    let slots = record.window.get("slots").map(Vec::as_slice).unwrap_or(&[]);
    let own_slot = id != "debug";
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
            // `code_block_actions` buttons render statically from recorded contributions
            // (`bridge/contrib.rs`) and wake their owner on click, so only matching `code_blocks`
            // need a live VM while idle.
            if (own_slot && slots.iter().any(|e| !is_new_tab_slot(e)))
                || super::event_wakes::has_visible_composer_pill(app, i, id, session, record)
                || session_has_code_block(app, id, session, record)
                || (shows_launchers(app, session) && launcher_needs(record))
            {
                return true;
            }
            let mut has_file = more_owner == Some("file");
            let mut file_instances: Vec<&str> = Vec::new();
            if let Some(("file", inst)) = more_tab {
                file_instances.push(inst);
            }
            if app.narrow() {
                if has_mobile_panel(record) {
                    return true;
                }
                if let Some((owner, inst)) = crate::panels::tabs::split_panel_key(app.narrow_view()) {
                    if owner == id {
                        return true;
                    }
                    if owner == "file" {
                        has_file = true;
                        file_instances.push(inst);
                    }
                }
            }
            // Match `dormant::for_session`: protect every plugin in `tabs.all` even when collapsed
            // so `features/panels/src/keys.rs` never prunes collapsed `transient: true` tabs.
            let side_state = app.kernel.slots.untracked(&crate::panels::SIDE);
            if let Some(side) = side_state.sessions.get(app.panel_root(session)) {
                for key in &side.tab_state.tabs.all {
                    if let Some((owner, inst)) = crate::panels::tabs::split_panel_key(key) {
                        if owner == id {
                            return true;
                        }
                        if owner == "file" {
                            has_file = true;
                            file_instances.push(inst);
                        }
                    }
                }
            }
            // `plugins/file` consumes `Contracts.Use("review.changes")` provided by `plugins/review`
            // for git status badges (`M`/`A`/`D`); keep `review` awake whenever `file` is open.
            // `file_viewers` (e.g. `microsoft-office`) only need a live VM when an open `file://`
            // tab matches their recorded extensions; opening one later wakes via `surfaces::file_viewer`.
            (has_file && id == "review") || needs_file_viewer(record, &file_instances)
        }
    }
}

/// Whether server-source plugin `id` has remembered, currently listed, or pending servers.
pub(super) fn source_active(id: &str) -> bool {
    crate::plugin_host::server_sources::remembers(id)
        || crate::plugin_host::server_sources::all().iter().any(|(p, _, _)| p == id)
        || crate::plugin_host::server_sources::pending_sources().iter().any(|(p, _)| p == id)
}

/// Whether plugin `id`'s source `source` registers a `cover` handler (live, asleep, or via `record`).
fn source_has_cover(app: &App, id: &str, source: &str, record: Option<&Record>) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) && p.running() {
        return p.half.contribs.borrow().server_sources.iter().any(|c| c.spec.id == source && c.f("cover").is_some());
    }
    let key = format!("{id}.{source}");
    let rec = record.or_else(|| plugins.dormant.asleep.get(id).map(|a| &a.record));
    rec.and_then(|r| r.window.get("server_sources"))
        .is_some_and(|es| es.iter().any(|e| e.key == key && e.fns.iter().any(|f| f == "cover")))
}

/// Whether the active route (`Route::Session` / `Route::Draft`) is currently viewing a non-`Ready`
/// server owned by plugin `id` whose source registers a `cover` renderer (keeping the cover and
/// its per-visit `offered` state live without waking or pinning cover-less plugins such as `wsl`).
pub(super) fn route_on_non_ready_server_cover(app: &App, id: &str, record: Option<&Record>) -> bool {
    let server_key = match rune::Tracked::untracked(&app.route) {
        crate::Route::Session { server, .. } => Some(server.as_str()),
        crate::Route::Draft(tab_id) => rune::Tracked::untracked(&app.tabs)
            .iter()
            .find(|t| t.id == *tab_id)
            .map(|t| t.server.as_str()),
        crate::Route::Home | crate::Route::Automations => None,
    };
    let Some((owner, server_id)) = server_key.and_then(|k| k.split_once(':')) else {
        return false;
    };
    owner == id
        && crate::plugin_host::server_sources::all().into_iter().any(|(plugin, _, rec)| {
            plugin == id
                && rec.id == server_id
                && rec.state != opencode_plugin_spec::ServerState::Ready
                && source_has_cover(app, id, &rec.source, record)
        })
}

/// Whether any server entry owned by plugin `id` is currently in a transitional `Starting` state.
fn source_starting(id: &str) -> bool {
    crate::plugin_host::server_sources::all().into_iter().any(|(plugin, _, rec)| {
        plugin == id && rec.state == opencode_plugin_spec::ServerState::Starting
    })
}

/// Whether plugin `id`'s running `app_half` has unsettled host async Promises in flight
/// (transient connect/install/retry work, excluding long-lived `Process.Spawn` tunnels/sidecars).
fn app_async_busy(id: &str) -> bool {
    super::app_half::each(|a| (&*a.half.id == id).then(|| a.half.has_in_flight_async()))
        .into_iter()
        .any(|b| b)
}

/// Whether plugin `id`'s process-wide `app_half` must stay running even if this window's private
/// `window_half` sleeps (another live window may share it, or it owns active server sources / I/O).
fn app_half_busy(app: &App, id: &str) -> bool {
    if app.any_other_live_window() {
        return true;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let calls = plugins.mcp_calls.borrow();
    let app_mcp_busy = !calls.is_empty()
        && super::app_half::each(|a| {
            (&*a.half.id == id).then(|| {
                let c = a.half.contribs.borrow();
                calls.values().any(|(call, _)| c.mcp_tools.iter().any(|t| t.spec.name == call.name))
            })
        })
        .into_iter()
        .any(|b| b);
    drop(calls);
    let app_has_source = super::app_half::each(|a| {
        (&*a.half.id == id).then(|| !a.half.contribs.borrow().server_sources.is_empty())
    })
    .into_iter()
    .any(|b| b);
    // Keep macOS app-half menubar owners (e.g. `updater`'s Check for Updates…) alive so
    // zero-window app menus stay intact even while the window half sleeps.
    #[cfg(target_os = "macos")]
    let app_has_menubar = super::app_half::each(|a| {
        (&*a.half.id == id).then(|| !a.half.contribs.borrow().menubar_items.is_empty())
    })
    .into_iter()
    .any(|b| b);
    #[cfg(not(target_os = "macos"))]
    let app_has_menubar = false;
    app_mcp_busy || app_has_menubar || (app_has_source && source_active(id)) || app_io_busy(id)
}

/// Whether plugin `id`'s running `app_half` has active processes, sockets, watchers, held refs,
/// or unsettled host async Promises in flight.
fn app_io_busy(id: &str) -> bool {
    super::app_half::each(|a| {
        (&*a.half.id == id).then(|| {
            a.half.procs.is_busy()
                || a.half.sockets.is_busy()
                || a.half.watchers.is_busy()
                || !a.half.held.borrow().is_empty()
                || a.half.has_in_flight_async()
        })
    })
    .into_iter()
    .any(|b| b)
}

/// When no sibling window remains, stops any running bundled `app_half` whose `window_half` is
/// not active in this window (kept alive earlier for a sibling window) and is no longer busy.
fn reclaim_orphaned_app_halves(app: &App) -> bool {
    if app.any_other_live_window() {
        return false;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let candidates: Vec<String> = super::app_half::each(|a| {
        if a.half.tier != Tier::Bundled {
            return None;
        }
        let id = &*a.half.id;
        let active_in_window = plugins.find(id).is_some_and(|i| {
            matches!(plugins.list[i].life, Life::Loading | Life::Running(_) | Life::Reloading(_))
        });
        (!active_in_window).then(|| id.to_owned())
    });
    let mut stopped = false;
    for id in candidates {
        if !app_half_busy(app, &id) {
            super::app_half::stop(&id);
            eprintln!("plugins: {id} app half stops (orphaned)");
            stopped = true;
        }
    }
    stopped
}

/// Whether plugin `i`'s private `window_half` VM is doing something a stop would end.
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
    let calls = plugins.mcp_calls.borrow();
    let mcp_busy = !calls.is_empty() && {
        let c = half.contribs.borrow();
        calls.values().any(|(call, _)| c.mcp_tools.iter().any(|t| t.spec.name == call.name))
    };
    drop(calls);
    // `server_sources::call` and `surfaces::server_cover` wake dormant window halves on demand, so
    // a dual-half server-source plugin's window half stays awake only while Settings › Servers is
    // open, the active route views a non-`Ready` server with a `cover` renderer, `app_half` has
    // transient async work (not long-lived `Process.Spawn` tunnels/sidecars), or any entry is
    // `Starting`. Window-only server-source plugins stay pinned whenever `source_active(id)`.
    let has_server_source = !half.contribs.borrow().server_sources.is_empty();
    let source_busy = has_server_source
        && if plugins.list[i].manifest.app.is_some() {
            (app.settings_open() && source_active(id))
                || route_on_non_ready_server_cover(app, id, None)
                || app_async_busy(id)
                || source_starting(id)
        } else {
            source_active(id)
        };
    // `opencode_plugin_runtime::contracts::CONTRACTS` is thread-local: if this window's VM is the
    // active provider of any `Kind::Window` contract (e.g. `review.*`, `browser.chrome`), keep it
    // awake while another live window exists so sleeping it cannot withdraw a sibling window's
    // contract. Non-provider VMs sleep freely because `lifecycle::stop` withdraws only `vm`.
    let shared_window_contract_busy = app.any_other_live_window()
        && half.adopted_vm.get().is_some_and(|vm| {
            crate::plugin_host::services::store::owns_contract_from_vm(
                id,
                crate::plugin_host::plugin::Kind::Window,
                vm,
            )
        });
    half.procs.is_busy()
        || half.sockets.is_busy()
        || half.watchers.is_busy()
        || !half.held.borrow().is_empty()
        || half.has_in_flight_async()
        || plugins.shared.audio.borrow().is_busy_for(id)
        || (id == "debug" && crate::plugin_host::services::diag::memory_log_active())
        || has_native_browser_tabs(app, id)
        || plugins.dialog.as_ref().is_some_and(|d| &*d.plugin == id)
        || overlay
        || aux_open
        || inspector_open
        || mcp_busy
        || source_busy
        || shared_window_contract_busy
        || crate::plugin_host::native::embeds::has_any(app, id)
        || crate::plugin_host::ui::prompt_dialog::is_open(app)
        || plugins.pending_requests.borrow().iter().any(|(p, _)| &**p == id)
        || usage_badge_visible(app, id)
        || app.settings.theme.strip_prefix(id).is_some_and(|r| r.starts_with(':'))
}
