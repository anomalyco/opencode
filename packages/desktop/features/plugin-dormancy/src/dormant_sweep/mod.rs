//! Periodic active-window dormancy sweep and busy/visibility guards for bundled plugins.
//!
//! Runs both from `App::on_rest` ([`sleep_unused`], sleeping all non-busy, non-visible bundled plugins)
//! and once per active sweep cadence inside `lifecycle::poll` ([`poll_active_sleep`], putting at
//! most [`MAX_SLEEP_PER_SWEEP`] unused, non-busy, cold bundled plugin VM to sleep after its grace
//! window, with zero idle wake timers so `App::on_rest` remains undisturbed).

#![forbid(unsafe_code)]

mod activity;
mod settings;

use opencode_plugin_runtime::dormant::Record;
use opencode_plugin_runtime::machines::LifeEvent;
use opencode_plugin_runtime::sources::Tier;
use opencode_runtime::machines::plugin_warmth::{
    SweepEffect, SweepEvent, WarmthEffect, WarmthEvent, step_sweep, step_warmth,
};
use rune::Tx;

use super::dormant::core::{code_block_languages, doze, kept_record, record_for};
use super::dormant::host::{
    ActiveRoute, DormancyAction, HostClock, HostQuery, HostText, HostU64,
    PluginDormancyHost, PluginLife, ReadMode, TimingQuery, TranscriptProbe,
};
use activity::{app_half_busy, busy, evict_idle_app_half_compiled, reclaim_orphaned_app_halves};
pub use activity::route_on_non_ready_server_cover;
pub(super) use settings::has_shown_dormant_settings;
pub use settings::{record_matches_active_settings_page, wake_settings};

/// Maximum cold idle window-half VMs put to sleep per active sweep (keeps teardown jitter bounded).
const MAX_SLEEP_PER_SWEEP: usize = 1;

/// Splits a panel tab key (`"<plugin>:<instance>"`), decoupled from `opencode-feature-panels`.
#[inline]
fn split_panel_key(key: &str) -> Option<(&str, &str)> {
    key.split_once(':')
}

/// Marks plugin `id` as actively used right now (e.g. command, action, or MCP tool dispatch)
/// without dirtying `Tracked<PluginHost>`.
pub fn note_in_use(host: &dyn PluginDormancyHost, id: &str) {
    let now = host.clock_secs(HostClock::Window);
    host.warmth_untracked().note_in_use(id, now);
}

fn sleep_window_half(host: &mut dyn PluginDormancyHost, i: usize, id: &str, record: Record) {
    // Only tear down the process-wide `app_half` when no other live window exists and nothing in
    // `app_half` is busy; this window's private `window_half` VM can always sleep independently.
    let stop_app = !app_half_busy(host, id);
    host.run(DormancyAction::Drive { index: i, event: LifeEvent::Sleep });
    if stop_app {
        host.run(DormancyAction::StopAppHalf(id));
    }
    doze(host, i, record, false);
}

fn sleep_one(
    host: &mut dyn PluginDormancyHost,
    i: usize,
    id: &str,
    record: Record,
    now: f64,
    #[cfg(not(target_arch = "wasm32"))] reason: &str,
) {
    sleep_window_half(host, i, id, record);
    host.warmth_untracked().note_slept(id, now);
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Write as _;
        writeln!(std::io::stderr(), "plugins: {id} sleeps again ({reason})").ok();
    }
}

/// Sleeps bundled plugin `id` right after `boot::start_one_later` finished booting it solely to
/// capture a missing or stale dormant contribution record (e.g. first launch after an update or
/// locale change), provided nothing in the window shows or uses it right now. Leaves warmth
/// cleared so a genuine first use right after launch does not trigger ping-pong backoff.
pub fn sleep_recorded(host: &mut dyn PluginDormancyHost, id: &str) -> bool {
    if host.query(HostQuery::FlagPluginsEager)
        || host.query(HostQuery::Headless)
        || host.query(HostQuery::IsBackground(id))
        || host.query(HostQuery::EventsPendingUntracked)
        || host.query(HostQuery::SwitcherOpen)
        || host.query(HostQuery::SuggestOpen)
        || host.query(HostQuery::AnyPickerOpen)
    {
        return false;
    }
    let Some(i) = host.find_plugin(id, ReadMode::Tracked) else { return false };
    let slot = host.plugin_slot(i, ReadMode::Untracked);
    if !slot.supports_dormancy || slot.life != PluginLife::Running {
        return false;
    }
    let Some(hash) = host.plugin_record_hash(i, ReadMode::Untracked) else { return false };
    let Some(record) = kept_record(host, ReadMode::Untracked, id, &hash).cloned() else {
        return false;
    };
    if busy(host, i, id) || shown_in_window(host, i, id, &record) {
        return false;
    }
    sleep_window_half(host, i, id, record);
    host.run(DormancyAction::ForgetActiveOnly(id));
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::io::Write as _;
        writeln!(std::io::stderr(), "plugins: {id} sleeps again (recorded at boot)").ok();
    }
    true
}

/// A window at rest (`App::rest`): sleeps the private window half of every non-busy bundled plugin
/// not currently shown in the window, using its recorded contributions so commands, keys, and menus
/// stay listed. Process-wide `app_half` VMs stay alive while another live window exists or while
/// they hold active work (`app_half_busy`, including `pairing` holding `Power.KeepAwake`).
pub fn sleep_unused(host: &mut dyn PluginDormancyHost) {
    if host.query(HostQuery::EventsPendingUntracked) {
        return;
    }
    host.warmth_untracked().reset_sweep();
    let now = host.clock_secs(HostClock::Window);
    let count = host.scalar(HostU64::PluginCount(ReadMode::Tracked)) as usize;
    let running: Vec<(usize, String)> = (0..count)
        .filter_map(|i| {
            let slot = host.plugin_slot(i, ReadMode::Tracked);
            (slot.supports_dormancy && slot.life == PluginLife::Running)
                .then(|| (i, slot.id.to_owned()))
        })
        .collect();
    for (i, id) in running {
        if busy(host, i, &id) {
            continue;
        }
        let Some(hash) = host.plugin_record_hash(i, ReadMode::Tracked) else { continue };
        let ro: &dyn PluginDormancyHost = host;
        let record = if let Some(record) = kept_record(ro, ReadMode::Untracked, &id, &hash) {
            if shown_in_window(ro, i, &id, record) {
                continue;
            }
            record.clone()
        } else {
            let Some(record) = record_for(host, &id, &hash) else { continue };
            if shown_in_window(host, i, &id, &record) {
                continue;
            }
            record
        };
        // Only mark the routed session confirmed empty when `goal` slept on a visible composer.
        if id == "goal" && !host.query(HostQuery::SettingsOpen) {
            host.run(DormancyAction::NoteGoalSlept);
        }
        sleep_one(
            host,
            i,
            &id,
            record,
            now,
            #[cfg(not(target_arch = "wasm32"))]
            "nothing shows it",
        );
    }
    reclaim_orphaned_app_halves(host);
    let _ = evict_idle_app_half_compiled(host);
}

/// Runs at the end of `lifecycle::poll` (after server event delivery and `requests::carry_out`):
/// on each sweep cadence tick with zero idle wakes, puts at most [`MAX_SLEEP_PER_SWEEP`]
/// unused, non-busy, cold bundled plugin window half VM back to sleep.
pub fn poll_active_sleep(host: &mut dyn PluginDormancyHost, tx: &Tx) -> bool {
    if tx.input_waiting() || host.timing(TimingQuery::LaunchTraceHeld).is_some() {
        return false;
    }
    let now = host.clock_secs(HostClock::Window);
    let warmth_refs = host.warmth_untracked();
    let mut phase = warmth_refs.sweep.get();
    let effect = step_sweep(&mut phase, SweepEvent::Poll(now));
    warmth_refs.sweep.set(phase);
    if !matches!(effect, SweepEffect::Check)
        || host.query(HostQuery::Headless)
        || host.scalar(HostU64::DeferredLen(ReadMode::Untracked)) > 0
        || host.query(HostQuery::EventsPendingUntracked)
    {
        return false;
    }
    let ro: &dyn PluginDormancyHost = host;
    let count = ro.scalar(HostU64::PluginCount(ReadMode::Untracked)) as usize;
    let has_plugin = |id: &String| {
        (0..count).any(|idx| ro.plugin_slot(idx, ReadMode::Untracked).id == id.as_str())
    };
    let warmth_refs = ro.warmth_untracked();
    warmth_refs.code_block_cache.borrow_mut().retain(|id, _| has_plugin(id));
    let mut warmth = warmth_refs.warmth.borrow_mut();
    warmth.retain(|id, _| has_plugin(id));
    let mut eligible: Vec<(usize, String, f64)> = Vec::new();
    for i in 0..count {
        let slot = ro.plugin_slot(i, ReadMode::Untracked);
        if !slot.supports_dormancy || slot.life != PluginLife::Running {
            continue;
        }
        let id = slot.id;
        let Some(hash) = ro.plugin_record_hash(i, ReadMode::Untracked) else { continue };
        let Some(record) = kept_record(ro, ReadMode::Untracked, id, &hash) else { continue };
        let ev = if busy(ro, i, id) || shown_in_window(ro, i, id, record) {
            WarmthEvent::InUse(now)
        } else {
            WarmthEvent::IdleCheck(now)
        };
        // Step in place when the plugin already has a record: only a first sighting allocates its key.
        let eff = match warmth.get_mut(id) {
            Some(entry) => {
                let (next, eff) = step_warmth(Some(*entry), ev);
                *entry = next;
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
        let len = host.scalar(HostU64::PluginCount(ReadMode::Tracked)) as usize;
        let still_running = i < len && {
            let slot = host.plugin_slot(i, ReadMode::Tracked);
            slot.id == id && slot.life == PluginLife::Running
        };
        if !still_running {
            continue;
        }
        if let Some(hash) = host.plugin_record_hash(i, ReadMode::Tracked)
            && let Some(record) = record_for(host, &id, &hash)
        {
            // Only mark the routed session confirmed empty when `goal` slept on a visible
            // composer (never when Settings simply covered the composer).
            if id == "goal" && !host.query(HostQuery::SettingsOpen) {
                host.run(DormancyAction::NoteGoalSlept);
            }
            sleep_one(
                host,
                i,
                &id,
                record,
                now,
                #[cfg(not(target_arch = "wasm32"))]
                "cold while active",
            );
            slept = true;
        }
    }
    host.run(DormancyAction::PrecompileEvictLoaded);
    let reclaimed = reclaim_orphaned_app_halves(host);
    let evicted_compiled = evict_idle_app_half_compiled(host);
    if !slept && !reclaimed && !evicted_compiled {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    host.run(DormancyAction::PurgeFreePagesSoft);
    slept || reclaimed
}

/// Whether `record` declares a mobile panel currently shown on narrow chrome: top-bar `tab`
/// entries always show, while `menu` / `drawer` entries only show while the More drawer is open
/// (matching `ui::panels::narrow_views`; an active narrow/more tab is pinned separately below).
pub(super) fn has_shown_mobile_panel(host: &dyn PluginDormancyHost, record: &Record) -> bool {
    let more_open = host.query(HostQuery::MoreDrawerOpen);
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
/// byte-budget cap (returning conservative `true` past budget).
fn session_has_code_block(
    host: &dyn PluginDormancyHost,
    id: &str,
    session: &str,
    record: &Record,
) -> bool {
    let Some(langs) = code_block_languages(record) else { return true };
    if langs.is_empty() {
        return false;
    }
    let ver = match host.transcript_probe(session) {
        TranscriptProbe::Loaded { version } => version,
        TranscriptProbe::ColdPreview => return true,
        TranscriptProbe::Missing => return false,
    };
    let cache = host.warmth_untracked().code_block_cache;
    {
        let cached = cache.borrow();
        if let Some((sid, cached_ver, hit)) = cached.get(id)
            && sid == session
            && *cached_ver == ver
        {
            return *hit;
        }
    }
    let found = host.query(HostQuery::TranscriptHasCodeBlock { session, langs: &langs });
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

/// Whether plugin `id` is shown on or backing the active route right now.
fn shown_in_window(host: &dyn PluginDormancyHost, i: usize, id: &str, record: &Record) -> bool {
    if host.query(HostQuery::HasVisibleTitlebarItem { index: i, id }) {
        return true;
    }
    if id == "debug"
        && (host.query(HostQuery::DebugBarShown) || host.query(HostQuery::MemoryLogActive))
    {
        return true;
    }
    // Window, sidebar, and active-route slots (shared with `first_screen::plan`; excludes
    // `session.panel.new*`, `home.main` / `new-session.composer.after` on other routes, and
    // `session.panel.end` while no desktop pane is open).
    if host.query(HostQuery::RecordSlotShown { id, record }) {
        return true;
    }
    if host.query(HostQuery::SettingsOpen) {
        return settings::shown_on_active_settings_page(host, i, id);
    }
    let more_tab = host.text(HostText::MoreDrawnView).and_then(split_panel_key);
    if more_tab.is_some_and(|(owner, _)| owner == id) {
        return true;
    }
    match host.active_route_untracked() {
        ActiveRoute::Home | ActiveRoute::Automations => false,
        ActiveRoute::Draft(draft_id) => {
            let draft_key = format!("draft:{draft_id}");
            host.query(HostQuery::HasVisibleComposerPill {
                index: i,
                id,
                session: &draft_key,
                record,
            })
        }
        ActiveRoute::Session(session) => {
            // `code_block_actions` buttons render statically from recorded contributions
            // and wake their owner on click, so only matching `code_blocks` need a live VM.
            if host.query(HostQuery::HasVisibleComposerPill { index: i, id, session, record })
                || session_has_code_block(host, id, session, record)
                || (!host.query(HostQuery::Narrow)
                    && host.query(HostQuery::ShowsLaunchers(session))
                    && host.query(HostQuery::LauncherNeeds {
                        id,
                        bundled: host.plugin_slot(i, ReadMode::Untracked).tier == Tier::Bundled,
                        record,
                    }))
                || (host.query(HostQuery::Narrow) && has_shown_mobile_panel(host, record))
            {
                return true;
            }
            let narrow_tab = host
                .query(HostQuery::Narrow)
                .then(|| host.text(HostText::NarrowView).and_then(split_panel_key))
                .flatten();
            let mut file_instances: Vec<&str> = Vec::new();
            // Only visible side/split/bottom pane tabs pin their plugins awake; dormant plugins'
            // collapsed `transient: true` tabs are never pruned while asleep.
            for (owner, inst) in
                more_tab.into_iter().chain(narrow_tab).chain(host.shown_panel_tabs(session))
            {
                if owner == id {
                    return true;
                }
                if owner == "file" {
                    file_instances.push(inst);
                }
            }
            host.query(HostQuery::NeedsFileViewer { record, file_instances: &file_instances })
        }
    }
}
