//! Plugin discovery, staged startup (first screen before first frame, dormant records, and
//! one-per-turn deferred loading), plugin folder scanning, and tier adoption behind
//! [`PluginBootHost`].

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
use std::time::Duration;

use opencode_plugin_runtime::boot::{Boot, BootEffect, BootEvent, Doze};
use opencode_plugin_runtime::dormant::Record;
use opencode_plugin_runtime::machines::{LifeEvent, Trust, TrustEvent};
use opencode_plugin_runtime::sources::{Found, Tier};
use opencode_plugin_spec::Manifest;
use rune::{Tx, Waker};

#[cfg(not(target_arch = "wasm32"))]
use super::deferred::{
    BootSliceItem, TurnCommit, enqueue_slice_items, run_later_slice, schedule_later_slice,
    warm_next_slice_targets,
};
use super::deferred::spawn_read_folders;
#[cfg(not(target_arch = "wasm32"))]
use super::host::CompileJob;
use super::host::{
    AdoptedPlugin, BoolAction, BootAction, ErasedCompiled, FoundQuery, HostQuery, PluginBootHost,
    ReadMode, StringListQuery, TextQuery,
};
use super::later::{adopt_later_id, adopt_later_kinds};
#[cfg(target_arch = "wasm32")]
use super::page_later;
use super::watch_core::refresh_watcher;

/// Starts a single built-in plugin synchronously on `host` when not yet running (used by
/// standalone storybook stages, which construct a fresh window without booting every plugin).
pub fn boot_builtin(host: &mut dyn PluginBootHost, id: &str) {
    host.run(BootAction::SyncWakerFromWindow);
    if host.plugin_entry(id, ReadMode::Tracked).is_some_and(|e| e.running) {
        return;
    }
    if host.plugin_entry(id, ReadMode::Tracked).is_some() {
        let _ = host.run_bool(BoolAction::WakeUse(id));
        if host.plugin_entry(id, ReadMode::Tracked).is_some_and(|e| e.running) {
            return;
        }
    }
    host.run(BootAction::BeginStores);
    if let Some(found) = host.load_found(FoundQuery::BuiltinById(id)).into_iter().next() {
        adopt_one(host, found, None, None);
    }
}

/// Discovers and starts the plugins once the window's waker exists (`--no-plugins` skips it).
pub fn setup(host: &mut dyn PluginBootHost, waker: Waker) {
    host.run(BootAction::InstallWaker(waker));
    if host.boot(ReadMode::Tracked).is_started() || host.query(HostQuery::NoPlugins) {
        return;
    }
    host.run(BootAction::BeginStores);
    // Non-realtime headless runs (`--script`/`--snap`/`--tree` with `--harness-writes`) have no
    // `on_ready` hook to call `storage::presented()`, so join stage B here rather than stranding
    // `start_later` in `Phase::Booted` until process exit when SQLite WAL init is still running.
    if host.query(HostQuery::Headless) && !host.query(HostQuery::Realtime) {
        host.run(BootAction::JoinStorageForHeadless);
    }
    // What the user turned off and trusted: in memory, or in the boot record. A launch whose
    // plugin files weren't imported yet knows them only from stage B, so nothing starts before it.
    let known = ensure_records_known(host);
    // Plugins resolve commands via the host resolver (`OnceLock` fn pointer, zero threads or
    // syscalls); the process supervisor queue initializes lazily on the first `Process:Spawn`.
    #[cfg(not(target_arch = "wasm32"))]
    host.run(BootAction::InitProcessResolver);
    host.run(BootAction::ReadOwnVersion);
    // The built-ins this launch's first screen shows start now, the rest after its first frame
    // (`first_screen`). A headless run drops `on_ready` unless realtime, so it plans first-screen
    // built-ins only for non-realtime native captures and playback runs (plus loaded-transcript
    // and queued-playback code blocks) and settles owed dormant records before frame 0; eager,
    // scripted, indexed, profiled, realtime, writable, and overlay-open headless runs keep
    // starting every built-in up front.
    let builtins = host.load_found(FoundQuery::Builtins);
    host.run(BootAction::EnsureDormantRead);
    let first = (!host.query(HostQuery::Headless) || can_plan_headless(host))
        .then(|| host.plan_first_screen(&builtins));
    #[cfg(not(target_arch = "wasm32"))]
    let planned = first.is_some();
    let (now, later): (Vec<_>, Vec<_>) = builtins
        .into_iter()
        .partition(|f| first.as_ref().is_none_or(|p| p.full.contains(&f.manifest.id.as_str())));
    let start_now = known && host.query(HostQuery::StoresAnswerAll);
    // The ones with a record of this build go to sleep with it just after the first frame
    // (`doze_owed`): nothing they contribute draws in it (`first_screen`).
    let doze = if known && first.is_some() { Doze::Owed } else { Doze::Done };
    let (adopt_now, later) = if start_now {
        (now, later)
    } else {
        let mut queued = now;
        queued.extend(later);
        (Vec::new(), queued)
    };
    // On `wasm32`, order hidden `debug` last in deferred boot so user-facing built-ins record
    // first (when the debug bar is open, `first_screen::plan` already puts `debug` in `now`).
    #[cfg(target_arch = "wasm32")]
    let later = {
        let mut later = later;
        later.sort_by_key(|f| f.manifest.id == "debug");
        later
    };
    host.boot_mut().step(BootEvent::Start { later, doze });
    if !adopt_now.is_empty() {
        adopt(host, adopt_now);
    }
    if start_now && let Some(plan) = first {
        host.run(BootAction::BootAppHalves(plan.app_only));
    }
    // A desktop side panel open on New tab lists the sleeping built-ins' entries from their
    // records (`first_screen`): those go to sleep before this frame, not after it. Non-realtime
    // headless runs drop `on_ready` (so `first_frame` never calls `doze_owed`), so settle owed
    // records here too once initial stores can answer (otherwise `start_later` below settles them).
    #[cfg(not(target_arch = "wasm32"))]
    let deferred_browser_tab = !host.query(HostQuery::PluginsEager)
        && host.boot(ReadMode::Untracked).later().iter().any(|f| f.manifest.id == "browser")
        && host
            .text(TextQuery::ActiveSessionId)
            .map(str::to_owned)
            .is_some_and(|sid| {
                host.string_list(StringListQuery::VisibleTabPlugins(&sid))
                    .iter()
                    .any(|id| id == "browser")
            });
    // Overlap deferred `"browser"` precompilation (runtime image init + entry/mount modules) with
    // `doze_owed`, Frame 0 layout, and GPU present when first-screen planning deferred a visible
    // browser tab; skipped when no browser tab is visible or before records are known.
    #[cfg(not(target_arch = "wasm32"))]
    if planned
        && known
        && deferred_browser_tab
        && !host.query(HostQuery::SettingsOpen)
        && !host.query(HostQuery::IsDisabled { id: "browser", mode: ReadMode::Untracked })
    {
        host.run(BootAction::PrecompileDormant("browser"));
    }
    if (!host.query(HostQuery::Narrow)
        && !host.query(HostQuery::SettingsOpen)
        && host.query(HostQuery::ActiveSessionShowsLaunchers))
        || (host.query(HostQuery::Headless) && !host.query(HostQuery::Realtime) && start_now)
    {
        // Keep deferred `"browser"` in `boot.later()` when a visible tab (e.g. open bottom pane,
        // alongside a New-tab overlay, or on a multi-frame headless launch) is present so
        // pre-frame-0 dormancy polling cannot wake it synchronously; `finish_start_later` calls
        // `settle_later(host, None)` after frame 0, and non-realtime headless multi-frame runs
        // wake it on frame 1 via `browser_fallback_panel_render` -> `ensure_plugin_running`.
        #[cfg(not(target_arch = "wasm32"))]
        let skip = deferred_browser_tab.then_some("browser");
        #[cfg(target_arch = "wasm32")]
        let skip: Option<&str> = None;
        doze_owed_inner(host, skip);
    }
    // A headless run (a capture, a check) reads the plugin folders before it draws; a window
    // reads them on a worker after its first frame ([`first_frame`]).
    if host.query(HostQuery::Headless) {
        let found = host.load_found(FoundQuery::FoldersSync);
        if start_now {
            adopt(host, found);
        } else {
            host.boot_mut().extend_later(found);
        }
        folders_read(host);
        host.boot_mut().step(BootEvent::FoldersLoaded);
        // It has no first-frame hook either: what waits for the storage's records (a scratch
        // profile the harness writes to has none yet) starts once they're read.
        if !start_now {
            start_later(host);
        }
    }
}

/// Whether a headless launch may restrict synchronous built-in startup to `plan_first_screen`.
#[cfg(not(target_arch = "wasm32"))]
fn can_plan_headless(host: &dyn PluginBootHost) -> bool {
    !host.query(HostQuery::Realtime)
        && !host.query(HostQuery::PluginsEager)
        && !host.query(HostQuery::PluginIndex)
        && !host.query(HostQuery::SettingsOpen)
        && !host.query(HostQuery::SwitcherOpen)
        && !host.query(HostQuery::AnyPickerOpen)
        && !host.query(HostQuery::ActiveSessionShowsLaunchers)
        && host.query(HostQuery::CanPlanHeadless)
}

#[cfg(target_arch = "wasm32")]
fn can_plan_headless(_host: &dyn PluginBootHost) -> bool {
    false
}

/// Takes the plugins' enabled overrides and trust from the storage (memory or the boot record);
/// false when neither knows them yet.
fn refresh_records(host: &mut dyn PluginBootHost) -> bool {
    host.run_bool(BoolAction::RefreshRecords)
}

pub(super) fn ensure_records_known(host: &mut dyn PluginBootHost) -> bool {
    refresh_records(host) || (host.run_bool(BoolAction::NeedStorage) && refresh_records(host))
}

/// Starts the plugins waiting for their values: one read for all of them on the storage thread,
/// then within a bounded per-turn slice ([`super::deferred`]).
fn start_later(host: &mut dyn PluginBootHost) {
    // Hydrate non-bundled plugins unconditionally (`plugin.schema.json:116`); for bundled plugins,
    // skip store-less/lazy namespaces unless a restored session holds an open `terminal:*` tab.
    let has_terminal_tab = host.query(HostQuery::HasTerminalTab);
    let mut ids: Vec<String> = Vec::new();
    {
        let ro: &dyn PluginBootHost = &*host;
        let needs_store = |tier: Tier, id: &str, has_stores: bool| {
            tier != Tier::Bundled
                || (id == "terminal" && has_terminal_tab)
                || (has_stores && !ro.query(HostQuery::IsLazyStoreNamespace(id)))
        };
        ro.visit_plugins(&mut |p| {
            if needs_store(p.tier, p.id, p.has_stores) {
                ids.push(p.id.to_owned());
            }
        });
        for f in ro.boot(ReadMode::Tracked).later() {
            if needs_store(f.tier, &f.manifest.id, !f.manifest.stores.is_empty()) {
                ids.push(f.manifest.id.clone());
            }
        }
    }
    host.run(BootAction::LoadStoresForLater(ids));
    // Overlap off-thread precompilation for the plugins `finish_start_later` will wake with the
    // in-flight batch `stores::load` on live native windows.
    #[cfg(not(target_arch = "wasm32"))]
    if !host.query(HostQuery::Headless) {
        precompile_start_later_targets(host);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn is_headless_sync(host: &dyn PluginBootHost) -> bool {
    host.query(HostQuery::Headless) && !host.query(HostQuery::Realtime)
}

#[cfg(not(target_arch = "wasm32"))]
fn precompile_start_later_targets(host: &mut dyn PluginBootHost) {
    let mut targets = host.string_list(StringListQuery::DormantAppHalves);
    if host.query(HostQuery::DebugBarShown) {
        targets.push("debug".to_owned());
    }
    targets.extend(host.string_list(StringListQuery::DormantRouteSlots));
    if !host.query(HostQuery::SettingsOpen)
        && let Some(sid) = host.text(TextQuery::ActiveSessionId).map(str::to_owned)
    {
        targets.extend(host.string_list(StringListQuery::VisibleTabPlugins(&sid)));
    }
    let mut seen = std::collections::HashSet::with_capacity(targets.len());
    for id in &targets {
        if seen.insert(id.as_str()) {
            host.run(BootAction::PrecompileDormant(id));
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn enqueue_start_later_slices(host: &mut dyn PluginBootHost) {
    let mut batch = Vec::new();
    for id in host.string_list(StringListQuery::DormantAppHalves) {
        batch.push(BootSliceItem::AppHalf(id));
    }
    if host.query(HostQuery::DebugBarShown) {
        batch.push(BootSliceItem::AdoptAndWake("debug".to_owned()));
    }
    for id in host.string_list(StringListQuery::DormantRouteSlots) {
        batch.push(BootSliceItem::WakeUse(id));
    }
    if host.query(HostQuery::SwitcherOpen) {
        let ro: &dyn PluginBootHost = &*host;
        for f in ro.boot(ReadMode::Tracked).later() {
            if f.tier != Tier::Bundled
                || ro.query(HostQuery::BuiltinHasAnyContribution {
                    id: &f.manifest.id,
                    kinds: &["Command"],
                })
            {
                batch.push(BootSliceItem::AdoptLater(f.manifest.id.clone()));
            }
        }
    }
    if host.query(HostQuery::SettingsOpen) {
        batch.push(BootSliceItem::WakeSettings);
    } else if let Some(sid) = host.text(TextQuery::ActiveSessionId).map(str::to_owned) {
        for id in host.string_list(StringListQuery::VisibleTabPlugins(&sid)) {
            batch.push(BootSliceItem::AdoptAndWake(id));
        }
    }
    if host.query(HostQuery::AnyPickerOpen) {
        batch.push(BootSliceItem::NotifyOpenPicker);
    }
    if !batch.is_empty() {
        enqueue_slice_items(host, batch);
        warm_next_slice_targets(host);
    } else if !host.boot(ReadMode::Untracked).later().is_empty() {
        warm_next_slice_targets(host);
        schedule_later_slice(host);
    }
}

/// Continuation invoked on the window thread once [`start_later`]'s batch store hydration finishes.
pub fn finish_start_later(host: &mut dyn PluginBootHost, tx: &mut Tx) {
    // Stage B is in: what the record couldn't say about overrides and trust, it does now.
    refresh_records(host);
    settle_later(host, None);
    #[cfg(not(target_arch = "wasm32"))]
    host.run(BootAction::OnBrowserPluginChanged);
    #[cfg(not(target_arch = "wasm32"))]
    if !is_headless_sync(host) {
        enqueue_start_later_slices(host);
        return;
    }
    host.run(BootAction::StartDormantAppHalves);
    if host.query(HostQuery::DebugBarShown) {
        adopt_later_id(host, "debug");
        let _ = host.run_bool(BoolAction::WakeUse("debug"));
    }
    for id in host.string_list(StringListQuery::DormantRouteSlots) {
        let _ = host.run_bool(BoolAction::WakeUse(&id));
    }
    if host.query(HostQuery::SwitcherOpen) {
        adopt_later_kinds(host, &["Command"]);
    }
    if host.query(HostQuery::SettingsOpen) {
        host.run(BootAction::WakeSettings);
    } else if let Some(sid) = host.text(TextQuery::ActiveSessionId).map(str::to_owned) {
        // Wake only plugins owning tabs currently visible on screen (the active narrow-view tab
        // on narrow windows, or visible side/split/bottom pane tabs on desktop) plus matching
        // file viewers for visible `file://` tabs; hidden panes stay dormant until opened
        // (`wake_for_pane` / `wake_shown_pane_plugins`).
        for id in host.string_list(StringListQuery::VisibleTabPlugins(&sid)) {
            adopt_later_id(host, &id);
            let _ = host.run_bool(BoolAction::WakeUse(&id));
        }
    }
    host.run(BootAction::NotifyOpenPicker(tx));
    #[cfg(target_arch = "wasm32")]
    schedule_page_later(host, page_later::PAGE_LATER_AFTER);
    #[cfg(not(target_arch = "wasm32"))]
    if run_later_slice(host, tx) == TurnCommit::Visible {
        tx.instant();
    }
}

/// The built-ins the first screen doesn't draw: each with a record of this build of it in this
/// language sleeps until its first use (`dormant`), from before the first frame when the boot record
/// knows the plugins, else once stage B does; the rest start one per turn after the first frame and
/// record themselves. `--plugins-eager` starts them all, as before. A page does the same: its
/// records are in the boot record its storage reads before the first frame.
fn settle_later(host: &mut dyn PluginBootHost, skip: Option<&str>) {
    if host.query(HostQuery::PluginsEager) {
        return;
    }
    for found in host.boot_mut().take_later() {
        if skip == Some(found.manifest.id.as_str()) {
            host.boot_mut().push_later(found);
            continue;
        }
        let record = host.take_dormant_record(&found.manifest.id, &found.origin, found.tier);
        match record {
            Some(record) => adopt_one(host, found, Some(record), None),
            None => host.boot_mut().push_later(found),
        }
    }
}

/// Arms the single-flight `wasm32` deferred-boot timer via [`page_later::PageLater`].
#[cfg(target_arch = "wasm32")]
pub fn resume_page_later(host: &dyn PluginBootHost) {
    let boot = host.boot(ReadMode::Untracked);
    if boot.is_started() && !boot.later().is_empty() && host.query(HostQuery::StorageReady) {
        schedule_page_later(host, page_later::PAGE_LATER_GAP);
    }
}

#[cfg(target_arch = "wasm32")]
fn schedule_page_later(host: &dyn PluginBootHost, after: Duration) {
    if host.query(HostQuery::EngineFailed) {
        return;
    }
    let has_more = !host.boot(ReadMode::Untracked).later().is_empty();
    if let page_later::PageLaterEffect::ArmTimer { token, after } =
        host.step_page_later(page_later::PageLaterEvent::Schedule { after, has_more })
    {
        host.spawn_page_later(token, after);
    }
}

/// The built-ins the first screen doesn't draw that have a record of this build go to sleep with
/// it, so their commands, keys and menus are listed: once, after the first frame is presented,
/// at its after-frame turn (`launch::ready`) or at the first key if that comes first.
pub fn doze_owed(host: &mut dyn PluginBootHost) {
    doze_owed_inner(host, None);
}

fn doze_owed_inner(host: &mut dyn PluginBootHost, skip: Option<&str>) {
    if !matches!(host.boot(ReadMode::Tracked), Boot::Started { doze: Doze::Owed, .. }) {
        return;
    }
    if !host.boot_mut().step(BootEvent::Doze).contains(&BootEffect::Doze) {
        return;
    }
    rune::marks::mark("plugins.doze");
    settle_later(host, skip);
    host.run(BootAction::StartDormantAppHalves);
    if host.query(HostQuery::SettingsOpen) {
        host.run(BootAction::WakeSettings);
    }
    rune::marks::mark("plugins.dozed");
}

/// The window's first frame is up: the built-ins it didn't show start one per turn from the next
/// one, so the first key isn't held behind all of them, and its plugin folders are read now, off
/// the window's thread. True when some start (the window redraws for them).
pub fn first_frame(host: &mut dyn PluginBootHost) -> bool {
    doze_owed(host);
    // What the routed session's screen draws that slept through the first frame (a composer
    // pill, `first_screen`) starts from the next turn, one per turn.
    if host.text(TextQuery::ActiveSessionId).is_some() && host.query(HostQuery::WantPills) {
        host.run(BootAction::WakeWindow);
    }
    let later = !host.boot(ReadMode::Tracked).later().is_empty();
    let effects = host.boot_mut().step(BootEvent::FirstFrame);
    for effect in effects {
        match effect {
            BootEffect::Doze => {}
            BootEffect::StartLater => start_later(host),
            BootEffect::ReadFolders => spawn_read_folders(host),
        }
    }
    later
}

/// Explicit per-slot compilation state for [`adopt_pipelined`], avoiding nested `Option`s and
/// ensuring every slot terminates in either `Ready` or `Failed` so the UI thread can never hang.
#[cfg(not(target_arch = "wasm32"))]
enum CompileSlot {
    Pending,
    Failed,
    Ready(rune_psychoscript::Compiled),
}

/// Stack size for scoped plugin-compiler workers, matching the main thread's 8 MiB stack
/// (`apps/desktop/build.rs`) so deeply nested ASTs never overflow the Windows 1 MiB thread default.
#[cfg(not(target_arch = "wasm32"))]
const COMPILE_WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
fn fail_slot(slot: &(std::sync::Mutex<CompileSlot>, std::sync::Condvar)) {
    let mut guard = slot.0.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*guard, CompileSlot::Pending) {
        *guard = CompileSlot::Failed;
    }
    drop(guard);
    slot.1.notify_all();
}

#[cfg(not(target_arch = "wasm32"))]
fn fail_remaining_slots(ready: &[(std::sync::Mutex<CompileSlot>, std::sync::Condvar)]) {
    for slot in ready.iter().skip(1) {
        fail_slot(slot);
    }
}

/// Precompiles and adopts a multi-plugin batch in deterministic `found` order while pipelining
/// background compilation across CPU cores with main-thread VM startup:
/// - Background workers (`std::thread::scope`) compile jobs `1..` concurrently (capped at 3 outer
///   workers: empirically optimal on multi-core hosts to balance cross-plugin parallelism against
///   per-plugin `Sources::compile()` fan-out).
/// - The main thread compiles `jobs[0]` immediately, then boots VMs in `found` order as each
///   slot's `Compiled` bundle becomes ready — overlapping compilation with VM startup and
///   sharing each plugin's `Compiled` bundle across both app and window halves.
#[cfg(not(target_arch = "wasm32"))]
fn adopt_pipelined(host: &mut dyn PluginBootHost, found: Vec<Found>) {
    use std::collections::HashSet;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};

    let available = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    if available <= 1 {
        for f in found {
            adopt_one(host, f, None, None);
        }
        return;
    }

    let hooks = host.compile_hooks();
    let mut seen_ids: HashSet<&str> = HashSet::with_capacity(found.len());
    let mut slot_of: Vec<Option<usize>> = vec![None; found.len()];
    let mut jobs: Vec<CompileJob> = Vec::with_capacity(found.len());
    {
        let ro: &dyn PluginBootHost = &*host;
        for (idx, f) in found.iter().enumerate() {
            let id = f.manifest.id.as_str();
            if !seen_ids.insert(id) {
                continue;
            }
            let shadows = matches!(f.tier, Tier::User | Tier::Package)
                && ro.query(HostQuery::IsBuiltinId(id));
            let existing = ro.plugin_entry(id, ReadMode::Tracked);
            let replaces = existing.filter(|e| e.tier > f.tier);
            if existing.is_some() && replaces.is_none() && !shadows {
                continue;
            }
            let saved = ro
                .text(TextQuery::TrustedHash { id, mode: ReadMode::Tracked })
                .map(str::to_owned);
            let trust = Trust::at_launch(
                f.tier.needs_trust(),
                f.hash.as_deref().unwrap_or_default(),
                saved.as_ref(),
            );
            if f.error.is_some()
                || shadows
                || id == "opencode"
                || !runs_here(ro, &f.manifest)
                || ro.query(HostQuery::IsDisabled { id, mode: ReadMode::Tracked })
                || !trust.allows()
            {
                continue;
            }
            slot_of[idx] = Some(jobs.len());
            jobs.push((hooks.prepare)(id, &f.origin, &f.manifest.entry));
        }
    }
    if jobs.len() < 2 {
        for f in found {
            adopt_one(host, f, None, None);
        }
        return;
    }

    let bg_workers = available.saturating_sub(1).clamp(1, 3).min(jobs.len() - 1);
    let ready: Vec<(Mutex<CompileSlot>, Condvar)> =
        (0..jobs.len()).map(|_| (Mutex::new(CompileSlot::Pending), Condvar::new())).collect();
    let (compile_fn, tag_thread) = (hooks.compile, hooks.tag_thread);
    let compile_job = move |job: &CompileJob| compile_fn(&job.sources, job.embedded, job.prev.as_ref());
    let next = AtomicUsize::new(1);
    // Sentinel `1` represents the spawn loop itself so a fast worker exiting early cannot
    // prematurely fail untouched slots before sibling workers finish spawning.
    let live_workers = AtomicUsize::new(1);

    struct SlotGuard<'a>(&'a (Mutex<CompileSlot>, Condvar));
    impl Drop for SlotGuard<'_> {
        fn drop(&mut self) {
            fail_slot(self.0);
        }
    }

    struct WorkerGuard<'a> {
        live: &'a AtomicUsize,
        ready: &'a [(Mutex<CompileSlot>, Condvar)],
    }
    impl Drop for WorkerGuard<'_> {
        fn drop(&mut self) {
            if self.live.fetch_sub(1, Ordering::AcqRel) == 1 {
                fail_remaining_slots(self.ready);
            }
        }
    }

    std::thread::scope(|scope| {
        let (jobs_ref, ready_ref, next_ref, live_ref) = (&jobs, &ready, &next, &live_workers);
        for _ in 0..bg_workers {
            live_workers.fetch_add(1, Ordering::AcqRel);
            let spawn_res = std::thread::Builder::new()
                .name("plugin-compile".to_owned())
                .stack_size(COMPILE_WORKER_STACK_BYTES)
                .spawn_scoped(scope, move || {
                    tag_thread();
                    let _worker_guard = WorkerGuard { live: live_ref, ready: ready_ref };
                    loop {
                        let slot = next_ref.fetch_add(1, Ordering::Relaxed);
                        if slot >= jobs_ref.len() {
                            break;
                        }
                        let slot_guard = SlotGuard(&ready_ref[slot]);
                        let compiled =
                            catch_unwind(AssertUnwindSafe(|| compile_job(&jobs_ref[slot])))
                                .ok()
                                .flatten();
                        let mut guard = ready_ref[slot].0.lock().unwrap_or_else(|e| e.into_inner());
                        *guard = compiled.map_or(CompileSlot::Failed, CompileSlot::Ready);
                        drop(guard);
                        drop(slot_guard);
                    }
                });
            if spawn_res.is_err() {
                live_workers.fetch_sub(1, Ordering::AcqRel);
            }
        }

        // Release the spawn-loop sentinel: if 0 workers spawned (or all already exited), mark any
        // remaining `Pending` slots `Failed` so the main thread falls back cleanly without waiting.
        if live_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
            fail_remaining_slots(&ready);
        }

        // Compile slot 0 directly on the main thread (no wake latency), then stream `adopt_one`
        // in exact `found` order while background workers finish compiling slots `1..`.
        let first_compiled = compile_job(&jobs[0]);
        let mut guard0 = ready[0].0.lock().unwrap_or_else(|e| e.into_inner());
        *guard0 = first_compiled.map_or(CompileSlot::Failed, CompileSlot::Ready);
        drop(guard0);
        for (idx, f) in found.into_iter().enumerate() {
            let compiled = slot_of[idx].and_then(|slot| {
                let (lock, cv) = &ready[slot];
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                while matches!(*guard, CompileSlot::Pending) {
                    guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                match std::mem::replace(&mut *guard, CompileSlot::Failed) {
                    CompileSlot::Ready(c) => Some(c),
                    CompileSlot::Pending | CompileSlot::Failed => None,
                }
            });
            adopt_one(host, f, None, compiled.map(hooks.box_compiled));
        }
    });
}

/// Takes plugins found in tier order (higher first) into the window and starts the ones that
/// may run. One from `--plugin-dir` or an override with a built-in's id replaces the built-in;
/// an installed one can't, and shows refused beside it.
pub(super) fn adopt(host: &mut dyn PluginBootHost, found: Vec<Found>) {
    #[cfg(not(target_arch = "wasm32"))]
    if found.len() >= 2 {
        return adopt_pipelined(host, found);
    }
    for found in found {
        adopt_one(host, found, None, None);
    }
}

/// [`adopt`] for one plugin; with `record`, one that may run sleeps until its first use instead.
pub fn adopt_one(
    host: &mut dyn PluginBootHost,
    mut found: Found,
    record: Option<Record>,
    precompiled: Option<ErasedCompiled>,
) {
    let id = found.manifest.id.clone();
    let shadows = matches!(found.tier, Tier::User | Tier::Package)
        && host.query(HostQuery::IsBuiltinId(&id));
    let existing = match host.plugin_entry(&id, ReadMode::Tracked) {
        None if shadows => {
            adopt_shadowed_builtin(host, &id);
            host.plugin_entry(&id, ReadMode::Tracked)
        }
        existing => existing,
    };
    let replaces = existing.filter(|e| e.tier > found.tier).map(|e| e.index);
    if existing.is_some() && replaces.is_none() && !shadows {
        return;
    }
    let rec_key = opencode_plugin_runtime::sources::record_key(&id, found.server.as_deref());
    let saved = host
        .text(TextQuery::TrustedHash { id: &rec_key, mode: ReadMode::Tracked })
        .map(str::to_owned);
    let mut trust = Trust::at_launch(
        found.tier.needs_trust(),
        found.hash.as_deref().unwrap_or_default(),
        saved.as_ref(),
    );
    if matches!(
        &trust,
        Trust::Unknown { hash }
            if host.query(HostQuery::IsTrustDeferred {
                id: &id,
                tier: found.tier,
                dir: found.origin.dir(),
                hash,
            })
    ) {
        let (deferred, _) = trust.step(TrustEvent::Later);
        trust = deferred;
    }
    let first = if let Some(e) = found.error.take() {
        LifeEvent::Refuse(e)
    } else if shadows || id == "opencode" {
        LifeEvent::Refuse("A built-in plugin already has this id".to_owned())
    } else if !runs_here(host, &found.manifest) {
        LifeEvent::Refuse("Not for this operating system".to_owned())
    } else if host.query(HostQuery::IsDisabled { id: &rec_key, mode: ReadMode::Tracked }) {
        LifeEvent::Disable
    } else if !trust.allows() {
        LifeEvent::NeedTrust
    } else {
        LifeEvent::Load
    };
    let precompiled = precompiled.filter(|_| matches!(first, LifeEvent::Load));
    host.run(BootAction::CommitAdopted(Box::new(AdoptedPlugin {
        found,
        trust,
        precompiled,
        replaces,
        first,
        record,
    })));
}

/// Adopts (or dozes from its cached dormant record) a deferred `Tier::Bundled` plugin before a
/// shadowing `Tier::User` or `Tier::Package` entry is appended as `Life::Refused`, preserving
/// bundled-first precedence in `plugins.list` for `find`, `half`, `plugin_available`, and native
/// header triggers.
fn adopt_shadowed_builtin(host: &mut dyn PluginBootHost, id: &str) {
    let has_deferred = host
        .boot(ReadMode::Tracked)
        .later()
        .iter()
        .any(|f| f.tier == Tier::Bundled && f.manifest.id == id);
    if !has_deferred || !ensure_records_known(host) {
        return;
    }
    let queued = host.boot_mut().take_later();
    let (matched, keep): (Vec<_>, Vec<_>) =
        queued.into_iter().partition(|f| f.tier == Tier::Bundled && f.manifest.id == id);
    host.boot_mut().set_later(keep);
    let eager = host.query(HostQuery::PluginsEager);
    for builtin in matched {
        let record = (!eager)
            .then(|| host.take_dormant_record(&builtin.manifest.id, &builtin.origin, builtin.tier))
            .flatten();
        adopt_one(host, builtin, record, None);
    }
}

/// Every plugin is in: save-to-reload watches their folders, and `--plugin-index` lists them.
pub(super) fn folders_read(host: &mut dyn PluginBootHost) {
    refresh_watcher(host);
    if host.query(HostQuery::PluginIndex) {
        host.run(BootAction::PrintContribIndex);
    }
}

pub(super) fn runs_here(host: &dyn PluginBootHost, m: &Manifest) -> bool {
    host.query(HostQuery::RunsHere(m))
}
