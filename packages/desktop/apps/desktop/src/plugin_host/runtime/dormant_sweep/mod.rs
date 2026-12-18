//! Periodic active-window dormancy sweep and busy/visibility guards for bundled plugins.
//!
//! Runs both from `App::on_rest` ([`sleep_unused`], sleeping all non-busy bundled plugins on Home)
//! and once per active sweep cadence inside `lifecycle::poll` ([`poll_active_sleep`], putting at
//! most [`MAX_SLEEP_PER_SWEEP`] unused, non-busy, cold bundled plugin VM to sleep after its grace
//! window, with zero idle wake timers so `App::on_rest` remains undisturbed).

mod activity;
mod settings;

use opencode_plugin_runtime::dormant::Record;
#[cfg(feature = "perf-monitor")]
use opencode_plugin_runtime::dormant::Wait;
#[cfg(feature = "perf-monitor")]
use opencode_runtime::machines::plugin_warmth::btree_key_bytes;
use opencode_runtime::machines::plugin_warmth::{
    self, SweepEffect, SweepEvent, WarmthEffect, WarmthEvent, step_sweep, step_warmth,
};
use rune::Tx;

use super::dormant::{code_block_languages, doze, launcher_needs, shows_launchers};
use super::first_screen::{
    CODE_BLOCK_SCAN_BUDGET_BYTES, messages_have_code_block, needs_file_viewer, record_slot_shown,
};
use crate::App;
use crate::plugin_host::{Life, LifeEvent, drive};
use activity::{app_half_busy, busy, evict_idle_app_half_compiled, reclaim_orphaned_app_halves};
pub(super) use activity::{route_on_non_ready_server_cover, source_active};
pub use settings::wake_settings;
pub(super) use settings::{has_shown_dormant_settings, record_matches_active_settings_page};

/// Maximum cold idle window-half VMs put to sleep per active sweep (keeps teardown jitter bounded).
const MAX_SLEEP_PER_SWEEP: usize = 1;

/// Desktop wrapper over [`plugin_warmth::ActiveSleep`] binding `goal` dormancy and badge-scope
/// sizing.
#[derive(Default)]
pub(super) struct ActiveSleep(plugin_warmth::ActiveSleep<super::event_wakes::GoalDormancy>);

impl std::ops::Deref for ActiveSleep {
    type Target = plugin_warmth::ActiveSleep<super::event_wakes::GoalDormancy>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl ActiveSleep {
    pub(super) fn forget(&self, id: &str) {
        self.0.forget(id, |g| {
            g.step(super::event_wakes::GoalEvent::Clear);
        });
    }

    #[cfg(feature = "perf-monitor")]
    fn estimated_bytes(&self) -> usize {
        self.0.estimated_bytes(
            super::event_wakes::GoalDormancy::estimated_bytes,
            super::event_wakes::badge_scopes_bytes,
        )
    }
}

#[cfg(feature = "perf-monitor")]
impl super::dormant::Dormant {
    /// Approximate heap bytes retained by dormant contribution records, sleeping plugin buffers,
    /// catch-up event queues, warmth tables, and precompile metadata.
    pub(crate) fn estimated_bytes(&self) -> usize {
        use opencode_plugin_runtime::dormant::json_value_bytes;

        let mut total = self
            .records
            .estimated_bytes()
            .saturating_add(self.active.estimated_bytes())
            .saturating_add(self.precompile.estimated_bytes())
            .saturating_add(btree_key_bytes(&self.asleep))
            .saturating_add(btree_key_bytes(&self.catch_up))
            .saturating_add(btree_key_bytes(&self.watchdog_retries));
        for asleep in self.asleep.values() {
            total = total.saturating_add(asleep.estimated_bytes());
        }
        for evs in self.catch_up.values() {
            total = total.saturating_add(
                evs.capacity()
                    .saturating_mul(std::mem::size_of::<(String, String, std::sync::Arc<serde_json::Value>)>()),
            );
            for (srv, ty, data) in evs {
                total = total
                    .saturating_add(srv.capacity())
                    .saturating_add(ty.capacity())
                    .saturating_add(json_value_bytes(data));
            }
        }
        if let Ok(asked) = self.asked.try_borrow() {
            total = total.saturating_add(
                asked.capacity().saturating_mul(std::mem::size_of::<(String, Wait)>()),
            );
            for (id, _) in asked.iter() {
                total = total.saturating_add(id.capacity());
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            total = total.saturating_add(super::psbc_web::estimated_bytes());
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

fn sleep_window_half(app: &mut App, i: usize, id: &str, record: Record) {
    // Only tear down the process-wide `app_half` when no other live window exists and nothing in
    // `app_half` is busy; this window's private `window_half` VM can always sleep independently.
    let stop_app = !app_half_busy(app, id);
    drive(app, i, LifeEvent::Sleep);
    if stop_app {
        super::app_half::stop(id);
    }
    doze(app, i, record, false);
}

fn sleep_one(app: &mut App, i: usize, id: &str, record: Record, now: f64, reason: &str) {
    sleep_window_half(app, i, id, record);
    rune::Tracked::untracked(&app.plugins).dormant.active.note_slept(id, now);
    eprintln!("plugins: {id} sleeps again ({reason})");
}

/// Sleeps bundled plugin `id` right after `boot::start_one_later` finished booting it solely to
/// capture a missing or stale dormant contribution record (e.g. first launch after an update or
/// locale change), provided nothing in the window shows or uses it right now. Leaves warmth
/// cleared so a genuine first use right after launch does not trigger ping-pong backoff.
pub(super) fn sleep_recorded(app: &mut App, id: &str) -> bool {
    let slots = &app.kernel.slots;
    if crate::flag("--plugins-eager")
        || crate::headless()
        || super::boot::background(id)
        || !rune::Tracked::untracked(&app.plugins).events.borrow().is_empty()
        || slots.try_untracked(&crate::switcher::SWITCHER).is_some_and(|s| s.is_open())
        || slots.try_untracked(&crate::suggestions::SUGGEST).is_some_and(|s| s.state.is_open())
        || app.composer_ext.pickers.open().is_some()
    {
        return false;
    }
    let Some(i) = app.plugins.find(id) else { return false };
    let plugins = rune::Tracked::untracked(&app.plugins);
    let p = &plugins.list[i];
    if !super::sources::supports_dormancy(p.tier) || !matches!(p.life, Life::Running(_)) {
        return false;
    }
    let Some(hash) = super::sources::files_hash(id, &p.origin, p.tier) else { return false };
    let Some(record) = plugins.dormant.kept(id, &hash).cloned() else { return false };
    if busy(app, i, id) || shown_in_window(app, i, id, &record) {
        return false;
    }
    sleep_window_half(app, i, id, record);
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
    let now = *app.clock;
    let running: Vec<(usize, String)> = app
        .plugins
        .list
        .iter()
        .enumerate()
        .filter(|(_, p)| super::sources::supports_dormancy(p.tier) && matches!(p.life, Life::Running(_)))
        .map(|(i, p)| (i, p.manifest.id.clone()))
        .collect();
    for (i, id) in running {
        if busy(app, i, &id)
            || has_visible_titlebar_item(app, i, &id)
            || settings::shown_on_active_settings_page(app, i, &id)
        {
            continue;
        }
        let p = &app.plugins.list[i];
        let Some(hash) = super::sources::files_hash(&id, &p.origin, p.tier) else { continue };
        let Some(record) = app.plugins.dormant.record(&id, &hash) else { continue };
        sleep_one(app, i, &id, record, now, "nothing shows it");
    }
    reclaim_orphaned_app_halves(app);
    let _ = evict_idle_app_half_compiled(app);
}

/// Runs at the end of `lifecycle::poll` (after server event delivery and `requests::carry_out`):
/// on each sweep cadence tick with zero idle wakes, puts at most [`MAX_SLEEP_PER_SWEEP`]
/// unused, non-busy, cold bundled plugin window half VM back to sleep.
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
        || !plugins.boot.later().is_empty()
        || !plugins.events.borrow().is_empty()
    {
        return false;
    }
    let has_plugin = |id: &String| plugins.list.iter().any(|p| p.manifest.id == *id);
    plugins.dormant.active.code_block_cache.borrow_mut().retain(|id, _| has_plugin(id));
    let mut warmth = plugins.dormant.active.warmth.borrow_mut();
    warmth.retain(|id, _| has_plugin(id));
    let mut eligible: Vec<(usize, String, f64)> = Vec::new();
    for (i, p) in plugins.list.iter().enumerate() {
        if !super::sources::supports_dormancy(p.tier) || !matches!(p.life, Life::Running(_)) {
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
        // Step in place when the plugin already has a record: only a first sighting allocates its key.
        let eff = match warmth.get_mut(id) {
            Some(slot) => {
                let (next, eff) = step_warmth(Some(*slot), ev);
                *slot = next;
                eff
            }
            None => {
                let (next, eff) = step_warmth(None, ev);
                warmth.insert(id.to_owned(), next);
                eff
            }
        };
        if let WarmthEffect::Eligible(since) = eff {
            eligible.push((i, id.to_owned(), since));
        }
    }
    drop(warmth);
    eligible.sort_unstable_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    eligible.truncate(MAX_SLEEP_PER_SWEEP);
    let mut slept = false;
    for (i, id, _) in eligible {
        let Some(p) = app.plugins.list.get(i).filter(|p| p.manifest.id == id && matches!(p.life, Life::Running(_))) else {
            continue;
        };
        if let Some(hash) = super::sources::files_hash(&id, &p.origin, p.tier)
            && let Some(record) = app.plugins.dormant.record(&id, &hash)
        {
            // Only mark the routed session confirmed empty when `goal` slept on a visible
            // composer (never when Settings simply covered the composer).
            if id == "goal" && !app.settings_open() {
                super::event_wakes::note_goal_slept(app);
            }
            sleep_one(app, i, &id, record, now, "cold while active");
            slept = true;
        }
    }
    super::precompile::evict_loaded(app);
    let reclaimed = reclaim_orphaned_app_halves(app);
    let evicted_compiled = evict_idle_app_half_compiled(app);
    if !slept && !reclaimed && !evicted_compiled {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    crate::purge_free_pages_soft();
    slept || reclaimed
}

/// Whether `record` declares a mobile panel currently shown on narrow chrome: top-bar `tab`
/// entries always show, while `menu` / `drawer` entries only show while the More drawer is open
/// (matching `ui::panels::narrow_views`; an active narrow/more tab is pinned separately below).
pub(super) fn has_shown_mobile_panel(app: &App, record: &Record) -> bool {
    let more_open = app.layout.narrow.more.is_open();
    record.window.get("panels").is_some_and(|es| {
        es.iter().any(|e| {
            e.spec.get("mobile").is_some_and(|v| {
                !v.is_null()
                    && (more_open
                        || v.get("kind").and_then(serde_json::Value::as_str) == Some("tab"))
            })
        })
    })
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
    {
        let cached = cache.borrow();
        if let Some((sid, cached_ver, hit)) = cached.get(id)
            && sid == session
            && *cached_ver == ver
        {
            return *hit;
        }
    }
    let found = messages_have_code_block(&transcript.messages, &langs, CODE_BLOCK_SCAN_BUDGET_BYTES);
    let mut cached = cache.borrow_mut();
    match cached.get_mut(id) {
        // Reuse the plugin's entry and its session-id buffer on a miss (no key or value alloc).
        Some(entry) => {
            entry.0.clear();
            entry.0.push_str(session);
            entry.1 = ver;
            entry.2 = found;
        }
        None => {
            cached.insert(id.to_owned(), (session.to_owned(), ver, found));
        }
    }
    found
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
    if id != "updater" || crate::updater::pending_version_untracked(app).is_some() {
        return true;
    }
    let vm = p.half.adopted_vm.get();
    let answers = plugins.titlebar_answers.borrow();
    c.titlebar_items.iter().any(|item| {
        answers.iter().find(|(k, e)| *k == item.key && e.vm == vm).is_some_and(|(_, e)| e.value.is_some())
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
    // Window, sidebar, and active-route slots (shared with `first_screen::plan`; excludes
    // `session.panel.new*`, `home.main` / `new-session.composer.after` on other routes, and
    // `session.panel.end` while no desktop pane is open).
    if record_slot_shown(app, id, record) {
        return true;
    }
    if app.settings_open() {
        return settings::shown_on_active_settings_page(app, i, id);
    }
    let more_tab = app.layout.narrow.more.drawn_view().and_then(crate::panels::tabs::split_panel_key);
    if more_tab.is_some_and(|(owner, _)| owner == id) {
        return true;
    }
    match rune::Tracked::untracked(&app.route) {
        crate::Route::Home | crate::Route::Automations => false,
        crate::Route::Draft(draft_id) => super::event_wakes::has_visible_composer_pill(app, i, id, &format!("draft:{draft_id}"), record),
        crate::Route::Session { id: session, .. } => {
            // `code_block_actions` buttons render statically from recorded contributions
            // (`bridge/contrib.rs`) and wake their owner on click, so only matching `code_blocks`
            // need a live VM while idle.
            if super::event_wakes::has_visible_composer_pill(app, i, id, session, record)
                || session_has_code_block(app, id, session, record)
                || (!app.narrow() && shows_launchers(app, session) && launcher_needs(record))
                || (app.narrow() && has_shown_mobile_panel(app, record))
            {
                return true;
            }
            let narrow_tab =
                app.narrow().then(|| crate::panels::tabs::split_panel_key(app.narrow_view())).flatten();
            let mut file_instances: Vec<&str> = Vec::new();
            // Only visible side/split/bottom pane tabs pin their plugins awake; dormant plugins'
            // collapsed `transient: true` tabs are never pruned while asleep (`ui/panels.rs`).
            for (owner, inst) in more_tab
                .into_iter()
                .chain(narrow_tab)
                .chain(super::first_screen::shown_panel_tabs(app, session))
            {
                if owner == id {
                    return true;
                }
                if owner == "file" {
                    file_instances.push(inst);
                }
            }
            // `plugins/file` reads `Diff.Files(sid)` directly when no `review.changes` provider is
            // active, so open `file://` tabs do not pin `review`. `file_viewers` (e.g. `microsoft-office`)
            // only need a live VM when an open `file://` tab matches their recorded extensions; opening
            // one later wakes via `surfaces::file_viewer`.
            needs_file_viewer(record, &file_instances)
        }
    }
}
