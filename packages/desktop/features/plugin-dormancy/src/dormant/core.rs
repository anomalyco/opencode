//! Host-independent dormancy lifecycle, contribution-record matching, wake scheduling, and
//! dormant app-half cache operating exclusively through [`PluginDormancyHost`].

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use opencode_plugin_runtime::contribs::Contribs;
use opencode_plugin_runtime::dormant::{
    Asleep, Entry, Record, RecordsEffect, RecordsEvent, Wait, Why, contribs_of,
};
use opencode_plugin_runtime::machines::LifeEvent;
use opencode_plugin_runtime::sources::Tier;
use rune::{Tx, WakeKey};
use rune::time::Instant;
use serde_json::Value;

use super::super::dormant_sweep;
use super::super::poll_state::DormantReadiness;
use super::host::{
    BoolAction, ContribsTarget, DormancyAction as A, HostClock, HostQuery as Q, HostText, HostU64,
    NextDefer, PluginDormancyHost, PluginLife, ReadMode, ReadSideEffect, TimingQuery,
};

/// Server events kept for one dormant plugin; the oldest go first past it.
const KEPT_EVENTS: usize = 256;
/// Defensive cap on interned `plugin.<id>.woke` perf-mark labels.
const MAX_WAKE_MARKS: usize = 128;
/// Replaceable, cancellable per-window wake key for deferred `Wait::Next` wakes (`"drm_next"`).
const NEXT_DEFER_WAKE_KEY: WakeKey = WakeKey::new(0x6472_6d5f_6e65_7874);
/// Replaceable, cancellable wake key for `Wait::Next` precompile backoff waits (`0x0700_0900_...`).
const PRECOMPILE_WAIT_WAKE_KEY: WakeKey = WakeKey::new(0x0700_0900_0000_0000);
/// Post-input quiet grace (120 ms, matching `HoverPrefetch`'s debounce and `NEXT_BUSY_RETRY`)
/// before waking a queued `Wait::Next` plugin on a throttled window.
const NEXT_QUIET_GRACE: Duration = Duration::from_millis(120);
/// Quiet-settle retry interval (120 ms, matching `restore.rs`, `persist_poll.rs`, and
/// `memory_reclaim/slice.rs`) so the follow-up wake clears tick-cadence's 80 ms
/// `QUIET_FULL_INTERVAL_SECS` instead of landing in `PollMode::Quiet` where
/// `interactive_frame` and `scroll_or_drag` stay unconditionally true.
const NEXT_BUSY_RETRY: Duration = Duration::from_millis(120);
/// Hard cap on `Wait::Next` deferral so sustained streaming or motion cannot starve a wake.
const NEXT_DEFER_MAX_SECS: f64 = 1.0;
const NEXT_DEFER_EPS_SECS: f64 = 1e-4;

fn panel_rows(record: &Record) -> impl Iterator<Item = &Entry> {
    record.window.get("menu_items").into_iter().flatten().filter(|e| e.spec.get("menu").and_then(|v| v.as_str()) == Some("session.panel"))
}

fn is_new_tab_slot(e: &Entry) -> bool {
    matches!(e.spec.get("at").and_then(|v| v.as_str()), Some("session.panel.new" | "session.panel.new.list"))
}

/// Whether `record`'s plugin must run for a session's New tab view to list its entries.
/// `handled(kind, key)` returns `true` when the host evaluates a dormant entry's `"enabled"`
/// (`"panels"`) or `"when"` (`"menu_items"`) predicate natively without a VM.
pub fn launcher_needs_with(record: &Record, handled: impl Fn(&str, &str) -> bool) -> bool {
    let asks = |e: &Entry, name: &str| e.fns.iter().any(|f| f == name);
    let panel = record.window.get("panels").is_some_and(|es| {
        es.iter().any(|e| {
            !asks(e, "list")
                && asks(e, "enabled")
                && e.spec.get("launcher").and_then(|v| v.as_bool()) != Some(false)
                && !handled("panels", &e.key)
        })
    });
    let new_tab_slot = record.window.get("slots").is_some_and(|es| es.iter().any(is_new_tab_slot));
    panel || new_tab_slot || panel_rows(record).any(|e| asks(e, "when") && !handled("menu_items", &e.key))
}

/// Whether `record`'s plugin must run for a session's New tab view to list its entries.
pub fn launcher_needs(record: &Record) -> bool {
    launcher_needs_with(record, |_, _| false)
}

fn is_bundled(host: &dyn PluginDormancyHost, id: &str, mode: ReadMode) -> bool {
    host.find_plugin(id, mode).is_some_and(|i| host.plugin_slot(i, mode).tier == Tier::Bundled)
}

/// Recorded `code_blocks` languages (`Some(empty)` when none; `None` when any lacks static strings).
pub fn code_block_languages(record: &Record) -> Option<Vec<&str>> {
    let Some(blocks) = record.window.get("code_blocks").filter(|es| !es.is_empty()) else { return Some(Vec::new()) };
    let mut out = Vec::new();
    for entry in blocks {
        let langs = entry.spec.get("languages").and_then(Value::as_array).filter(|a| !a.is_empty())?;
        for lang in langs {
            out.push(lang.as_str().filter(|s| !s.is_empty())?);
        }
    }
    Some(out)
}

/// Returns the already-loaded record for `id` matching `hash` and the active locale.
pub(in super::super) fn kept_record<'a>(host: &'a dyn PluginDormancyHost, mode: ReadMode, id: &str, hash: &str) -> Option<&'a Record> {
    let locale = opencode_i18n::locale().id();
    host.records(mode).get(id).filter(|r| r.hash == hash && r.locale == locale)
}

/// Ensures records are loaded and returns a clone of `id`'s record for `hash` in the active locale.
pub(in super::super) fn record_for(host: &mut dyn PluginDormancyHost, id: &str, hash: &str) -> Option<Record> {
    let locale = opencode_i18n::locale().id();
    host.ensure_records_mut().get(id).filter(|r| r.hash == hash && r.locale == locale).cloned()
}

/// Notes what plugin `i` contributed as it started, for its next launch's record.
pub fn note_started(host: &mut dyn PluginDormancyHost, i: usize) {
    let Some((id, record)) = host.build_started_record(i) else { return };
    let now = host.clock_secs(HostClock::Window);
    host.warmth_untracked().note_started(&id, now);
    let _ = host.ensure_records_mut().step(RecordsEvent::Note { id, record });
}

/// Writes the records back when changed (the storage writer commits off the app thread).
pub fn save(host: &mut dyn PluginDormancyHost) {
    // Read before it's taken: a write to the host rebuilds every region showing it.
    if !host.records(ReadMode::Tracked).is_dirty() { return; }
    #[cfg(target_arch = "wasm32")]
    host.run(A::MergeFreshRecords);
    if let Some(RecordsEffect::Write { json, forget_old_file }) = host.records_mut().step(RecordsEvent::Save) {
        host.run(A::WriteRecords { json, forget_old_file });
    }
}

/// Puts plugin `i` to sleep with `record`: its contributions come from it until it starts.
pub fn doze(host: &mut dyn PluginDormancyHost, i: usize, record: Record, background: bool) {
    let id = host.install_dormant_contribs(i, contribs_of(&record.window));
    let wait = if background { Wait::Idle } else { Wait::FirstUse };
    host.asleep_mut().insert(id, Asleep { record, wait, ..Asleep::default() });
    host.run(A::Drive { index: i, event: LifeEvent::Doze });
    let id = host.plugin_slot(i, ReadMode::Tracked).id.to_owned();
    let app_half = contribs_of(&host.asleep(ReadMode::Tracked)[&id].record.app);
    APP_HALVES.with_borrow_mut(|a| a.push((id, app_half)));
}

/// One window's dormant app half `id` is gone (started, turned off, or window closed).
pub fn release_app_half(id: &str) {
    APP_HALVES.with_borrow_mut(|a| {
        if let Some(at) = a.iter().position(|(owner, _)| owner == id) { a.remove(at); }
    });
}

thread_local! {
    /// Dormant app halves' recorded contributions, listed without a window (`commands::menubar_items`).
    static APP_HALVES: RefCell<Vec<(String, Contribs)>> = const { RefCell::new(Vec::new()) };
    /// Interned `plugin.<id>.woke` perf-mark labels (at most one allocation per plugin id).
    static WAKE_MARKS: RefCell<BTreeMap<String, &'static str>> = const { RefCell::new(BTreeMap::new()) };
}

fn wake_mark(id: &str) -> &'static str {
    WAKE_MARKS.with_borrow_mut(|m| {
        if let Some(&s) = m.get(id) { return s; }
        if m.len() >= MAX_WAKE_MARKS { return "plugin.woke"; }
        let s: &'static str = Box::leak(format!("plugin.{id}.woke").into_boxed_str());
        m.insert(id.to_owned(), s);
        s
    })
}

/// Runs `f` on each dormant app half's recorded contributions once per plugin, skipping `running`.
pub fn each_app_half<R>(running: &[String], mut f: impl FnMut(&str, &Contribs) -> Option<R>) -> Vec<R> {
    APP_HALVES.with_borrow(|a| {
        let mut seen: Vec<&str> = Vec::new();
        let mut out = Vec::new();
        for (id, c) in a {
            if running.contains(id) || seen.contains(&id.as_str()) { continue; }
            seen.push(id);
            out.extend(f(id, c));
        }
        out
    })
}

/// Debug-only scratch-root hold used to keep `updater` dormant while proving the Settings fallback.
pub(in super::super) fn debug_held(id: &str) -> bool {
    #[cfg(debug_assertions)]
    {
        id == "updater"
            && std::env::var_os("OPENCODE_RUNE_HOLD_UPDATER_DORMANT").is_some()
            && std::env::var_os("RUNE_DIRS_ROOT").is_some()
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = id;
        false
    }
}

fn wake_ids(host: &mut dyn PluginDormancyHost, ids: impl IntoIterator<Item = String>) -> bool {
    let mut any = false;
    for id in ids {
        any |= wake(host, &id, Why::Use);
    }
    any
}

/// Starts plugin `id` now, for `why`, if it's dormant; true when it was and runs now.
pub fn wake(host: &mut dyn PluginDormancyHost, id: &str, why: Why) -> bool {
    if debug_held(id) || (why != Why::Use && host.query(Q::EngineFailed)) { return false; }
    let Some(i) = host.find_plugin(id, ReadMode::Tracked).filter(|&i| host.plugin_slot(i, ReadMode::Tracked).life == PluginLife::Dormant) else { return false };
    if why == Why::Use { host.run(A::MarkEngineExplicit); }
    #[cfg(debug_assertions)]
    let started = Instant::now();
    let removed = host.asleep_mut().remove(id);
    if let Some(entry) = removed.as_ref() { clear_next_defer_if_drained(host, entry); }
    let asleep = removed.unwrap_or_default();
    release_app_half(id);
    host.run(A::ClearPluginContribs(i));
    host.run(A::Drive { index: i, event: LifeEvent::Load });
    let asleep_events = asleep.events.into_inner();
    let kept = if asleep_events.is_empty() { Vec::new() } else { host.filter_pending_events(asleep_events) };
    #[cfg(debug_assertions)]
    let caught = kept.len();
    if !kept.is_empty() {
        host.catch_up_mut().entry(id.to_owned()).or_default().extend(kept);
    }
    let running = host.plugin_slot(i, ReadMode::Tracked).running();
    #[cfg(debug_assertions)]
    {
        use std::io::Write as _;
        let when = match why { Why::Use => "first use", Why::Near => "next turn (a session near, or a surface showing it)", Why::Idle => "idle time" };
        writeln!(std::io::stderr(), "plugins: started {id} at its {when} in {} us; {caught} server events kept while it slept go to it", started.elapsed().as_micros()).ok();
    }
    #[cfg(not(debug_assertions))]
    let _ = why;
    rune::marks::mark(wake_mark(id));
    host.run(A::BumpEpoch);
    running
}

/// Plugin `id` was turned off or replaced while dormant: its recorded contributions go with it.
pub fn forget(host: &mut dyn PluginDormancyHost, id: &str) {
    host.catch_up_mut().remove(id);
    host.run(A::ForgetDesktopState(id));
    if let Some(removed) = host.asleep_mut().remove(id) {
        clear_next_defer_if_drained(host, &removed);
        host.run(A::ClearPluginContribsById(id));
        release_app_half(id);
        host.run(A::BumpContribEpoch);
    }
}

pub fn wake_owners_with_id(
    host: &mut dyn PluginDormancyHost,
    owns: &dyn Fn(&dyn PluginDormancyHost, &str, &Contribs) -> bool,
) -> bool {
    let ro: &dyn PluginDormancyHost = host;
    let ids: Vec<String> = ro
        .asleep(ReadMode::Tracked)
        .keys()
        .filter(|id| ro.with_contribs(ContribsTarget::ById(id), ReadMode::Tracked, &mut |c| owns(ro, id, c)))
        .cloned()
        .collect();
    let running = ro.running_app_half_ids();
    let app_ids: Vec<String> = each_app_half(&running, |id, c| owns(ro, id, c).then(|| id.to_owned()));
    wake_ids(host, ids.into_iter().chain(app_ids))
}

/// Wakes, now, each dormant plugin whose recorded signals contain `signal`; true when one woke.
pub fn wake_signal(host: &mut dyn PluginDormancyHost, signal: &str) -> bool {
    let ids: Vec<String> = host
        .asleep(ReadMode::Tracked)
        .iter()
        .filter(|(_, a)| a.record.signals.iter().any(|s| s == signal))
        .map(|(id, _)| id.clone())
        .collect();
    wake_ids(host, ids)
}

fn prepare_kind(host: &mut dyn PluginDormancyHost, kind: &str, fns: &[&str]) -> (bool, Vec<String>) {
    host.run(A::DozeOwed);
    let adopted = match kind {
        "commands" => host.run_bool(BoolAction::AdoptLaterKinds(&["Command"])),
        "menu_items" => host.run_bool(BoolAction::AdoptLaterKinds(&["MenuItem"])),
        _ => false,
    };
    let ids: Vec<String> = host
        .asleep(ReadMode::Untracked)
        .iter()
        .filter(|(id, a)| {
            let bundled = is_bundled(host, id, ReadMode::Untracked);
            host.query(Q::RecordNeedsWake { id, bundled, kind, record: &a.record, fns })
        })
        .map(|(id, _)| id.clone())
        .collect();
    (adopted, ids)
}

/// The palette, slash list, or a menu is opening: adopts queued built-ins for `kind` and wakes
/// dormant plugins whose rows answer one of `fns`.
pub fn wake_kind(host: &mut dyn PluginDormancyHost, kind: &str, fns: &[&str]) -> bool {
    let (adopted, ids) = prepare_kind(host, kind, fns);
    let woke = wake_ids(host, ids);
    adopted || woke
}

/// Like [`wake_kind`], but queues matching dormant plugins via [`want_now`] instead of starting
/// their VMs synchronously inside the opening input handler. Queued built-ins still awaiting
/// first-launch adoption stay synchronous so their rows do not flash empty on a fresh profile.
pub fn want_kind(host: &mut dyn PluginDormancyHost, kind: &str, fns: &[&str]) -> bool {
    let (adopted, ids) = prepare_kind(host, kind, fns);
    let mut queued = false;
    for id in ids {
        queued |= want_at(host, &id, Wait::Next);
    }
    adopted || queued
}

/// Whether dormant plugin `id`'s recorded contribution `key` of `kind` handed over function `name`.
pub fn recorded_fn(host: &dyn PluginDormancyHost, id: &str, kind: &str, key: &str, name: &str) -> bool {
    host.asleep(ReadMode::Untracked)
        .get(id)
        .and_then(|a| a.record.window.get(kind))
        .is_some_and(|es| es.iter().any(|e| e.key == key && e.fns.iter().any(|f| f == name)))
}

/// The side region's New tab view or `+` menu is opening: adopts queued launcher built-ins and
/// wakes dormant plugins whose entries require a live VM.
pub fn wake_launchers(host: &mut dyn PluginDormancyHost) -> bool {
    host.run(A::DozeOwed);
    let adopted = host.run_bool(BoolAction::AdoptLaterKinds(&["Panel", "MenuItem", "Slot"]));
    let ids: Vec<String> = host
        .asleep(ReadMode::Tracked)
        .iter()
        .filter(|(id, a)| {
            let bundled = is_bundled(host, id, ReadMode::Tracked);
            host.query(Q::LauncherNeeds { id, bundled, record: &a.record })
        })
        .map(|(id, _)| id.clone())
        .collect();
    let woke = wake_ids(host, ids);
    adopted || woke
}

fn want_at(host: &dyn PluginDormancyHost, id: &str, to: Wait) -> bool {
    if !wants(host, id, to) {
        return false;
    }
    let first = {
        let mut w = host.asked(ReadMode::Tracked).borrow_mut();
        let empty = w.is_empty();
        push_once(&mut w, id, to);
        empty
    };
    if first { host.note_event(ReadSideEffect::WakeWindow); }
    true
}

pub fn want(host: &dyn PluginDormancyHost, id: &str) { want_at(host, id, Wait::Idle); }
pub fn want_now(host: &dyn PluginDormancyHost, id: &str) { want_at(host, id, Wait::Next); }

fn wants(host: &dyn PluginDormancyHost, id: &str, to: Wait) -> bool {
    if (id == "debug" && !host.query(Q::DebugBarShown)) || host.query(Q::EngineFailed) { return false; }
    host.asleep(ReadMode::Untracked).get(id).is_some_and(|a| a.wait < to)
        || (to >= Wait::Next && host.query(Q::IsDeferred(id)))
}

fn push_once(list: &mut Vec<(String, Wait)>, id: &str, to: Wait) {
    match list.iter_mut().find(|(x, _)| x == id) {
        Some((_, w)) => *w = (*w).max(to),
        None => list.push((id.to_owned(), to)),
    }
}

/// The dormant plugins a session's screen draws: header slots, composer pills, visible tab owners,
/// matching file viewers, New tab launchers, and shown mobile panels.
fn for_session(host: &dyn PluginDormancyHost, session: &str, include_goal: bool) -> Vec<String> {
    let split_tabs = host.shown_panel_tabs(session);
    let with_tabs: Vec<&str> = split_tabs.iter().map(|&(plugin, _)| plugin).collect();
    let file_instances: Vec<&str> = split_tabs.iter().filter_map(|&(plugin, inst)| (plugin == "file").then_some(inst)).collect();
    let mobile = host.query(Q::Narrow);
    let on_new_tab = !mobile && host.query(Q::ShowsLaunchers(session));
    let has = |a: &Asleep, kind: &str| a.record.window.get(kind).is_some_and(|es| !es.is_empty());

    host.asleep(ReadMode::Tracked)
        .iter()
        .filter(|(id, a)| {
            let slot = (id.as_str() == "debug" && host.query(Q::DebugBarShown))
                || host.query(Q::RecordSlotShownForSession { id, session, record: &a.record });
            let launcher = on_new_tab
                && host.query(Q::LauncherNeeds {
                    id,
                    bundled: is_bundled(host, id, ReadMode::Tracked),
                    record: &a.record,
                });
            let mobile_panel = mobile && dormant_sweep::has_shown_mobile_panel(host, &a.record);
            let pills = has(a, "composer_pills") && host.query(Q::ComposerPillNeedsWake { id, session, include_goal });
            slot || pills || with_tabs.contains(&id.as_str())
                || host.query(Q::NeedsFileViewer { record: &a.record, file_instances: &file_instances })
                || launcher || mobile_panel
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Routes to `session`: prunes mismatched badges, refreshes `goal` warmth if running and needed,
/// adopts deferred plugins for `session`, and wakes what its screen draws.
pub fn wake_for_route(host: &mut dyn PluginDormancyHost, session: &str) {
    host.run(A::PruneMismatchedBadges);
    if !host.asleep(ReadMode::Untracked).contains_key("goal") && host.query(Q::GoalNeedsWake(session)) {
        dormant_sweep::note_in_use(host, "goal");
    }
    host.run(A::AdoptLaterForSession(session));
    let ids = for_session(host, session, false);
    let _ = wake_ids(host, ids);
}

/// A session row was hovered or highlighted: queues what its screen draws at `Wait::Next`.
pub fn near_session(host: &dyn PluginDormancyHost, session: &str) {
    if host.query(Q::EngineFailed) { return; }
    let mut asked = host.asked(ReadMode::Tracked).borrow_mut();
    for id in for_session(host, session, true) {
        push_once(&mut asked, &id, Wait::Next);
    }
}

/// Queues sleeping plugins with a composer pill at `Wait::Next`; returns true when any was queued.
pub fn want_pills(host: &dyn PluginDormancyHost) -> bool {
    if host.query(Q::EngineFailed) { return false; }
    let mut asked = host.asked(ReadMode::Tracked).borrow_mut();
    let session = host.text(HostText::ActiveSessionId);
    let ids: Vec<&String> = host
        .asleep(ReadMode::Tracked)
        .iter()
        .filter(|(id, a)| {
            a.wait < Wait::Next
                && a.record.window.get("composer_pills").is_some_and(|es| !es.is_empty())
                && session.is_some_and(|s| host.query(Q::ComposerPillNeedsWake { id, session: s, include_goal: true }))
        })
        .map(|(id, _)| id)
        .collect();
    for id in &ids {
        push_once(&mut asked, id, Wait::Next);
    }
    !ids.is_empty()
}

/// Keeps server event `ty` from `server_id` for each dormant plugin that listened for it.
pub fn buffer_event(host: &dyn PluginDormancyHost, server_id: &str, ty: &str, data: &Arc<Value>) {
    for a in host.asleep(ReadMode::Tracked).values().filter(|a| a.record.events.iter().any(|p| ty.starts_with(p.as_str()))) {
        let mut events = a.events.borrow_mut();
        if events.len() >= KEPT_EVENTS && let Some((_, _, old)) = events.pop_front() {
            host.note_event(ReadSideEffect::DropEventValue(old));
        }
        events.push_back((server_id.to_owned(), ty.to_owned(), Arc::clone(data)));
    }
}

/// Whether a dormant plugin listened for server event `ty`.
pub fn listens(host: &dyn PluginDormancyHost, ty: &str) -> bool {
    host.asleep(ReadMode::Untracked).values().any(|a| a.record.events.iter().any(|p| ty.starts_with(p.as_str())))
}

/// Untracked readiness query so `Wait::Idle` plugins arm a single keyed wake without breaking quiescence.
pub fn readiness(host: &dyn PluginDormancyHost, input_waiting: bool) -> DormantReadiness {
    if host.query(Q::EngineFailed) { return DormantReadiness::Idle; }
    if host.query(Q::HasReadyAsked) { return DormantReadiness::ReadyNow; }
    let needs_surface = dormant_sweep::has_shown_dormant_settings(host) || host.query(Q::HasShownDormantPane);
    let (mut any_next, mut any_idle) = (false, false);
    for (id, a) in host.asleep(ReadMode::Untracked) {
        if a.wait == Wait::FirstUse || debug_held(id) { continue; }
        if a.wait == Wait::Next { any_next = true; break; }
        any_idle = true;
    }
    if !needs_surface && !any_next && !any_idle { return DormantReadiness::Idle; }
    if let Some(left) = host.timing(TimingQuery::LaunchTraceHeld) { return DormantReadiness::DueAfter(left.as_secs_f64()); }
    if needs_surface || any_next { return DormantReadiness::ReadyNow; }
    let idle_after = host.timing(TimingQuery::IdleAfter).unwrap_or(Duration::ZERO);
    if input_waiting { return DormantReadiness::DueAfter(idle_after.as_secs_f64()); }
    let quiet = host.timing(TimingQuery::IdleQuietFor).unwrap_or(Duration::ZERO);
    if quiet < idle_after { DormantReadiness::DueAfter((idle_after - quiet).as_secs_f64()) } else { DormantReadiness::ReadyNow }
}

/// Syncs this window's unique keyed dormant wake for `readiness` and returns the armed `tx.clock()` deadline.
pub fn sync_idle_wake(host: &dyn PluginDormancyHost, readiness: DormantReadiness, tx: &mut Tx) -> Option<f64> {
    let event = if matches!(readiness, DormantReadiness::ReadyNow) {
        NextDeferEvent::FlushPendingCancel
    } else {
        NextDeferEvent::Clear { has_tx: true }
    };
    apply_next_defer_clear(host, event, tx);
    host.idle_wake_untracked().sync(readiness, tx)
}

fn kick_precompiles(host: &dyn PluginDormancyHost, wait: Wait, now: Instant) {
    let slots = host.scalar(HostU64::PrecompileAvailableSlots) as usize;
    if slots == 0 { return; }
    let to_start: Vec<String> = host
        .asleep(ReadMode::Untracked)
        .iter()
        .filter(|(id, a)| a.wait == wait && !debug_held(id) && host.query(Q::PrecompileNeeds(id)))
        .take(slots)
        .map(|(id, _)| id.clone())
        .collect();
    for id in to_start {
        host.note_event(ReadSideEffect::PrecompileStart { id, now });
    }
}

fn arm_next_wake(host: &dyn PluginDormancyHost, tx: &mut Tx, now: Instant, idle_delay: Duration) {
    let has_slot = host.scalar(HostU64::PrecompileAvailableSlots) > 0;
    let pool_wait = if has_slot { None } else { host.timing(TimingQuery::PrecompilePoolWait(now)) };
    let (mut next_ready, mut idle_ready, mut min_wait): (bool, bool, Option<Duration>) = (false, false, None);
    for (id, a) in host.asleep(ReadMode::Untracked) {
        if a.wait == Wait::FirstUse || debug_held(id) { continue; }
        if a.wait == Wait::Next {
            let wait_rem = host.timing(TimingQuery::PrecompileRemainingWait(id, now))
                .or_else(|| (!has_slot && host.query(Q::PrecompileNeeds(id))).then_some(pool_wait).flatten());
            if let Some(rem) = wait_rem {
                min_wait = Some(min_wait.map_or(rem, |cur| cur.min(rem)));
            } else {
                next_ready = true;
                break;
            }
        } else if !host.query(Q::PrecompileInFlight(id)) && (has_slot || !host.query(Q::PrecompileNeeds(id))) {
            idle_ready = true;
        }
    }
    let deferred_idle = !next_ready && min_wait.is_none() && idle_ready && !idle_delay.is_zero();
    let _ = host.idle_wake_untracked().sync(if deferred_idle { DormantReadiness::DueAfter(idle_delay.as_secs_f64()) } else { DormantReadiness::Idle }, tx);
    if next_ready || (min_wait.is_none() && idle_ready && idle_delay.is_zero()) {
        tx.cancel_wake(PRECOMPILE_WAIT_WAKE_KEY);
        tx.wake_after(Duration::ZERO);
    } else if let Some(rem) = min_wait {
        tx.wake_after_key(PRECOMPILE_WAIT_WAKE_KEY, rem);
    }
}

fn step_wait(host: &mut dyn PluginDormancyHost, tx: &mut Tx, wait: Wait, why: Why, now: Instant) -> (bool, bool) {
    if wait != Wait::Next { kick_precompiles(host, wait, now); }
    let pool_wait = (wait == Wait::Next && host.scalar(HostU64::PrecompileAvailableSlots) == 0)
        .then(|| host.timing(TimingQuery::PrecompilePoolWait(now)))
        .flatten();
    let (mut any, mut ready_id, mut min_wait): (bool, Option<String>, Option<Duration>) = (false, None, None);
    for (id, a) in host.asleep(ReadMode::Untracked) {
        if a.wait != wait || debug_held(id) { continue; }
        any = true;
        if wait == Wait::Next {
            if let Some(rem) = host.timing(TimingQuery::PrecompileRemainingWait(id, now)) {
                min_wait = Some(min_wait.map_or(rem, |cur| cur.min(rem)));
                continue;
            }
            if host.query(Q::PrecompileNeeds(id)) && let Some(rem) = pool_wait {
                min_wait = Some(min_wait.map_or(rem, |cur| cur.min(rem)));
                continue;
            }
        } else if host.query(Q::PrecompileInFlight(id)) || host.query(Q::PrecompileNeeds(id)) {
            continue;
        }
        if ready_id.is_none() { ready_id = Some(id.clone()); }
    }
    let Some(rid) = ready_id else {
        if let Some(rem) = min_wait {
            tx.wake_after_key(PRECOMPILE_WAIT_WAKE_KEY, rem);
        } else if wait == Wait::Next {
            tx.cancel_wake(PRECOMPILE_WAIT_WAKE_KEY);
        }
        return (any, false);
    };
    if (wait == Wait::Idle || !host.query(Q::Headless)) && host.run_bool(BoolAction::StartAppHalf(&rid)) {
        tx.wake_after(Duration::ZERO);
        return (true, false);
    }
    wake(host, &rid, why);
    if wait == Wait::Next { tx.cancel_wake(PRECOMPILE_WAIT_WAKE_KEY); }
    arm_next_wake(host, tx, now, Duration::ZERO);
    (true, true)
}

enum NextDeferEvent {
    Clear { has_tx: bool },
    FlushPendingCancel,
    Defer { now: f64, delay: f64 },
}

#[derive(Clone, Copy, PartialEq)]
enum NextDeferEffect {
    Run { cancel_wake: bool },
    Skip,
    WakeAt(f64),
}

fn step_next_defer(state: &mut NextDefer, event: NextDeferEvent) -> NextDeferEffect {
    match (*state, event) {
        (NextDefer::Idle, NextDeferEvent::Clear { .. }) => NextDeferEffect::Run { cancel_wake: false },
        (NextDefer::Deferred { .. } | NextDefer::PendingCancel, NextDeferEvent::Clear { has_tx: false }) => {
            *state = NextDefer::PendingCancel;
            NextDeferEffect::Run { cancel_wake: false }
        }
        (NextDefer::Deferred { .. } | NextDefer::PendingCancel, NextDeferEvent::Clear { has_tx: true })
        | (NextDefer::PendingCancel, NextDeferEvent::FlushPendingCancel) => {
            *state = NextDefer::Idle;
            NextDeferEffect::Run { cancel_wake: true }
        }
        (_, NextDeferEvent::FlushPendingCancel) => NextDeferEffect::Run { cancel_wake: false },
        (cur, NextDeferEvent::Defer { now, delay }) if !now.is_finite() || !delay.is_finite() => {
            *state = NextDefer::Idle;
            NextDeferEffect::Run { cancel_wake: !matches!(cur, NextDefer::Idle) }
        }
        (cur, NextDeferEvent::Defer { now, delay }) => {
            let (origin, prev_wake, had_wake) = match cur {
                NextDefer::Idle => (now, None, false),
                NextDefer::PendingCancel => (now, None, true),
                NextDefer::Deferred { first_deferred, wake_armed } => (first_deferred.min(now), Some(wake_armed), true),
            };
            let delay = delay.max(0.0);
            let hard_cap = origin + NEXT_DEFER_MAX_SECS;
            if !hard_cap.is_finite() || now + NEXT_DEFER_EPS_SECS >= hard_cap || delay <= NEXT_DEFER_EPS_SECS {
                *state = NextDefer::Idle;
                return NextDeferEffect::Run { cancel_wake: had_wake };
            }
            let next_due = (now + delay).min(hard_cap);
            if let Some(wake_armed) = prev_wake
                && wake_armed > now + NEXT_DEFER_EPS_SECS
                && wake_armed <= next_due + NEXT_DEFER_EPS_SECS
            {
                *state = NextDefer::Deferred { first_deferred: origin, wake_armed };
                NextDeferEffect::Skip
            } else {
                *state = NextDefer::Deferred { first_deferred: origin, wake_armed: next_due };
                NextDeferEffect::WakeAt(next_due)
            }
        }
    }
}

fn has_pending_next(host: &dyn PluginDormancyHost) -> bool {
    host.asleep(ReadMode::Untracked).iter().any(|(id, a)| a.wait == Wait::Next && !debug_held(id))
}

fn clear_next_defer_if_drained(host: &dyn PluginDormancyHost, removed: &Asleep) {
    if removed.wait != Wait::Next { return; }
    let Some(cell) = host.next_defer_cell() else { return };
    let mut state = cell.get();
    if matches!(state, NextDefer::Deferred { .. }) && !has_pending_next(host) {
        let _ = step_next_defer(&mut state, NextDeferEvent::Clear { has_tx: false });
        cell.set(state);
    }
}

fn apply_next_defer_clear(host: &dyn PluginDormancyHost, event: NextDeferEvent, tx: &mut Tx) {
    let Some(cell) = host.next_defer_cell() else { return };
    let prev = cell.get();
    let mut state = prev;
    let effect = step_next_defer(&mut state, event);
    if state != prev { cell.set(state); }
    if matches!(effect, NextDeferEffect::Run { cancel_wake: true }) { tx.cancel_wake(NEXT_DEFER_WAKE_KEY); }
}

fn clear_next_defer(host: &dyn PluginDormancyHost, tx: &mut Tx) {
    apply_next_defer_clear(host, NextDeferEvent::Clear { has_tx: true }, tx);
}

fn defer_next(host: &mut dyn PluginDormancyHost, tx: &mut Tx) -> bool {
    if !host.query(Q::CanThrottle) {
        clear_next_defer(host, tx);
        return false;
    }
    let quiet = host.timing(TimingQuery::IdleQuietFor).unwrap_or(NEXT_QUIET_GRACE);
    let quiet_rem = NEXT_QUIET_GRACE.saturating_sub(quiet);
    let busy = host.query(Q::FrameBusy);
    if !busy && quiet_rem.is_zero() {
        clear_next_defer(host, tx);
        return false;
    }
    let delay = quiet_rem.max(NEXT_BUSY_RETRY);
    let effect = {
        let cell = host.next_defer_cell_or_init();
        let mut state = cell.get();
        let effect = step_next_defer(&mut state, NextDeferEvent::Defer { now: tx.clock(), delay: delay.as_secs_f64() });
        cell.set(state);
        effect
    };
    match effect {
        NextDeferEffect::Run { cancel_wake } => {
            if cancel_wake { tx.cancel_wake(NEXT_DEFER_WAKE_KEY); }
            false
        }
        NextDeferEffect::Skip => true,
        NextDeferEffect::WakeAt(due) => {
            tx.wake_at_key(NEXT_DEFER_WAKE_KEY, due);
            true
        }
    }
}

/// Precompiles sleeping plugins off-thread and starts at most one ready plugin per turn.
pub fn poll(host: &mut dyn PluginDormancyHost, tx: &mut Tx) -> bool {
    if host.query(Q::EngineFailed) {
        let _ = sync_idle_wake(host, DormantReadiness::Idle, tx);
        return false;
    }
    // Borrowed untracked so taking an empty queue or re-hovering never marks `app.plugins` dirty.
    let asked = {
        let mut q = host.asked(ReadMode::Untracked).borrow_mut();
        if q.is_empty() { Vec::new() } else { std::mem::take(&mut *q) }
    };
    for (id, to) in &asked {
        let should_bump = host.asleep(ReadMode::Untracked).get(id).is_some_and(|a| a.wait < *to);
        if should_bump && let Some(a) = host.asleep_mut().get_mut(id) { a.wait = *to; }
    }
    if host.adopt_asked_later(asked, tx) {
        arm_next_wake(host, tx, rune::time::now(), Duration::ZERO);
        return true;
    }
    let needs_settings = dormant_sweep::has_shown_dormant_settings(host);
    if host.asleep(ReadMode::Untracked).is_empty() && !needs_settings {
        let _ = sync_idle_wake(host, DormantReadiness::Idle, tx);
        return false;
    }
    if let Some(left) = host.timing(TimingQuery::LaunchTraceHeld) {
        let held_work = needs_settings
            || host.query(Q::HasShownDormantPane)
            || host.asleep(ReadMode::Untracked).iter().any(|(id, a)| a.wait > Wait::FirstUse && !debug_held(id));
        let _ = sync_idle_wake(host, if held_work { DormantReadiness::DueAfter(left.as_secs_f64()) } else { DormantReadiness::Idle }, tx);
        return false;
    }
    let now = rune::time::now();
    if needs_settings && dormant_sweep::wake_settings(host) {
        clear_next_defer(host, tx);
        arm_next_wake(host, tx, now, Duration::ZERO);
        return true;
    }
    if host.run_bool(BoolAction::WakeShownPanePlugins) {
        clear_next_defer(host, tx);
        arm_next_wake(host, tx, now, Duration::ZERO);
        return true;
    }
    kick_precompiles(host, Wait::Next, now);
    if tx.input_waiting() {
        let idle_after = host.timing(TimingQuery::IdleAfter).unwrap_or(Duration::ZERO);
        arm_next_wake(host, tx, now, idle_after);
        return false;
    }
    if has_pending_next(host) {
        if defer_next(host, tx) {
            let _ = host.idle_wake_untracked().sync(DormantReadiness::Idle, tx);
            return false;
        }
        return step_wait(host, tx, Wait::Next, Why::Near, now).1;
    }
    let any_idle = host.asleep(ReadMode::Untracked).iter().any(|(id, a)| a.wait == Wait::Idle && !debug_held(id));
    if !any_idle {
        let _ = sync_idle_wake(host, DormantReadiness::Idle, tx);
        return false;
    }
    let idle_after = host.timing(TimingQuery::IdleAfter).unwrap_or(Duration::ZERO);
    let quiet = host.timing(TimingQuery::IdleQuietFor).unwrap_or(Duration::ZERO);
    if quiet < idle_after {
        let _ = sync_idle_wake(host, DormantReadiness::DueAfter((idle_after - quiet).as_secs_f64()), tx);
        return false;
    }
    let _ = sync_idle_wake(host, DormantReadiness::Idle, tx);
    step_wait(host, tx, Wait::Idle, Why::Idle, now).1
}

/// The language changed: records in the old one name things in it, so every dormant plugin starts
/// in idle time and records itself again.
pub fn locale_changed(host: &mut dyn PluginDormancyHost) {
    for a in host.asleep_mut().values_mut() {
        a.wait = a.wait.max(Wait::Idle);
    }
}
