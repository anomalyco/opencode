//! Plugin discovery, staged startup (first screen before first frame, dormant records, and
//! one-per-turn deferred loading), plugin folder scanning, and tier adoption.

mod later;
#[cfg(target_arch = "wasm32")]
mod page_later;

pub use later::{ensure_plugin_running, has_more_mobile_views, wake_narrow_tab_panels};
pub(in crate::plugin_host) use later::{
    adopt_later_for_command, adopt_later_for_key, adopt_later_for_mcp, adopt_later_for_menu,
    adopt_later_for_panel_key, adopt_later_id, adopt_later_kinds, adopt_later_mobile_panels,
    adopt_later_signal,
};
#[cfg(target_arch = "wasm32")]
pub(super) use later::merge_fresh_dormant_records;
pub(super) use later::{adopt_asked_later, adopt_later_for_session, has_ready_asked};
use later::visible_session_tab_plugins;
#[cfg(target_arch = "wasm32")]
pub(crate) use page_later::PageLater;
pub(crate) use opencode_plugin_runtime::boot::{Boot, BootEffect, BootEvent, Doze};
use opencode_plugin_spec::Manifest;
use rune::{Tx, Waker};

use super::{app_half, dormant, first_screen, hot, plugin, sources};
use crate::App;
use crate::plugin_host::{
    Half, Hot, Life, LifeEvent, Plugin, Tier, Trust, contrib, drive, servers, services, stores, tasks,
};

/// Starts a single built-in plugin synchronously on `app` when not yet running (used by
/// standalone storybook stages, which construct a fresh `App` without booting every plugin).
pub fn boot_builtin(app: &mut App, id: &str) {
    if app.plugins.waker.is_none()
        && let Some(w) = (*app.waker).clone()
    {
        let _ = app.plugins.set_waker(w);
    }
    if app.plugins.find(id).is_some_and(|i| app.plugins.list[i].running()) {
        return;
    }
    if app.plugins.find(id).is_some() {
        dormant::wake(app, id, dormant::Why::Use);
        if app.plugins.find(id).is_some_and(|i| app.plugins.list[i].running()) {
            return;
        }
    }
    stores::begin();
    if let Some(found) = sources::builtin_by_id(id) {
        adopt_one(app, found, None, None);
    }
}

/// Discovers and starts the plugins once the window's waker exists (`--no-plugins` skips it).
pub fn setup(app: &mut App, waker: Waker) {
    let host = &mut app.plugins;
    let media = host.set_waker(waker);
    host.shared.images.borrow_mut().start(media.clone());
    host.shared.videos.borrow_mut().start(media.clone());
    host.shared.audio.borrow_mut().start(media);
    if host.boot.is_started() || crate::flag("--no-plugins") {
        return;
    }
    stores::begin();
    // Non-realtime headless runs (`--script`/`--snap`/`--tree` with `--harness-writes`) have no
    // `on_ready` hook to call `storage::presented()`, so join stage B here rather than stranding
    // `start_later` in `Phase::Booted` until process exit when SQLite WAL init is still running.
    if crate::headless() && !crate::realtime() {
        crate::storage::join_for_headless();
    }
    // What the user turned off and trusted: in memory, or in the boot record. A launch whose
    // plugin files weren't imported yet knows them only from stage B, so nothing starts before it.
    let known = ensure_records_known(app);
    // Plugins resolve commands via the host resolver (`OnceLock` fn pointer, zero threads or
    // syscalls); the process supervisor queue initializes lazily on the first `Process:Spawn`.
    #[cfg(not(target_arch = "wasm32"))]
    services::process::init_resolver();
    servers::read_own_version(app);
    // The built-ins this launch's first screen shows start now, the rest after its first frame
    // (`first_screen`); a headless run (no first-frame hook) starts them all.
    let builtins = sources::builtins();
    app.plugins.dormant.ensure_read();
    let first = (!crate::headless()).then(|| first_screen::plan(app, &builtins));
    let (now, later): (Vec<_>, Vec<_>) = builtins
        .into_iter()
        .partition(|f| first.as_ref().is_none_or(|p| p.full.contains(&f.manifest.id.as_str())));
    let start_now = known && stores::answers();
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
    app.plugins.boot.step(BootEvent::Start { later, doze });
    if !adopt_now.is_empty() {
        adopt(app, adopt_now);
    }
    if start_now && let Some(plan) = first {
        first_screen::boot_app_halves(app, plan.app_only);
    }
    // A desktop side panel open on New tab lists the sleeping built-ins' entries from their
    // records (`first_screen`): those go to sleep before this frame, not after it.
    if !app.narrow()
        && !app.settings_open()
        && app.active_session_id().is_some_and(|session| dormant::shows_launchers(app, session))
    {
        doze_owed(app);
    }
    // A headless run (a capture, a check) reads the plugin folders before it draws; a window
    // reads them on a worker after its first frame ([`first_frame`]).
    if crate::headless() {
        let found = sources::folders();
        if start_now {
            adopt(app, found);
        } else {
            app.plugins.boot.extend_later(found);
        }
        folders_read(app);
        app.plugins.boot.step(BootEvent::FoldersLoaded);
        // It has no first-frame hook either: what waits for the storage's records (a scratch
        // profile the harness writes to has none yet) starts once they're read.
        if !start_now {
            start_later(app);
        }
    }
}

/// Takes the plugins' enabled overrides and trust from the storage (memory or the boot record);
/// false when neither knows them yet.
fn refresh_records(app: &mut App) -> bool {
    let Some((overrides, trusted)) = crate::storage::plugin_records() else { return false };
    app.plugins.disabled = overrides.into_iter().filter(|(_, on)| !on).map(|(id, _)| id).collect();
    app.plugins.trusted = trusted;
    app.plugins.records_known = true;
    true
}

fn ensure_records_known(app: &mut App) -> bool {
    refresh_records(app) || (crate::storage::need() && refresh_records(app))
}

pub(super) type SaveRecordCallback = Box<dyn FnOnce(&mut App, &mut Tx, Result<(), String>) + Send>;

/// Writes plugin `id`'s record (its off switch and the files it's trusted for) as the window holds
/// it, in one durable commit; `then` gets how it went, on this window's thread.
pub(super) fn save_record(app: &App, id: &str, then: Option<SaveRecordCallback>) {
    let record = opencode_storage::PluginRecord {
        enabled: app.plugins.disabled.contains(id).then_some(false),
        trusted: app.plugins.trusted.get(id).cloned(),
    };
    let (deliver, who) = (app.deliverer(), id.to_owned());
    let line = format!(
        "{} enabled={} trusted={}",
        who,
        record.enabled.is_none(),
        record.trusted.as_deref().map_or("none", |h| &h[..h.floor_char_boundary(12)])
    );
    eprintln!("plugins: record saving: {line}");
    crate::storage::plugin_record(
        id,
        record,
        Box::new(move |result| {
            let result = result.map_err(|e| e.0);
            // Proof runs kill the app around this line: it says the record is on disk.
            match &result {
                Ok(()) => eprintln!("plugins: record saved: {line}"),
                Err(e) => eprintln!("plugins: record not saved: {line}: {e}"),
            }
            if let Some(then) = then {
                deliver(Box::new(move |app: &mut App, tx: &mut Tx| then(app, tx, result)));
            }
        }),
    );
}

/// Starts the plugins waiting for their values: one read for all of them on the storage thread,
/// then one per turn ([`start_one_later`]).
fn start_later(app: &mut App) {
    // Hydrate non-bundled plugins unconditionally (`plugin.schema.json:116`); for bundled plugins,
    // skip store-less/lazy namespaces unless a restored session holds an open `terminal:*` tab.
    let has_terminal_tab = app.kernel.slots.get(&crate::panels::SIDE).sessions.values().any(|st| {
        st.tab_state.tabs.all.iter().any(|k| k.starts_with("terminal:"))
    });
    let needs_store = |tier: Tier, id: &str, m: &Manifest| {
        tier != Tier::Bundled
            || (id == "terminal" && has_terminal_tab)
            || (!m.stores.is_empty() && !opencode_storage::is_lazy_plugin_namespace(&opencode_storage::plugin_namespace(id)))
    };
    let ids: Vec<String> = app
        .plugins
        .list
        .iter()
        .filter(|p| needs_store(p.tier, &p.manifest.id, &p.manifest))
        .map(|p| p.manifest.id.clone())
        .chain(
            app.plugins
                .boot
                .later()
                .iter()
                .filter(|f| needs_store(f.tier, &f.manifest.id, &f.manifest))
                .map(|f| f.manifest.id.clone()),
        )
        .collect();
    stores::load(app, ids, true, |app, tx| {
        // Stage B is in: what the record couldn't say about overrides and trust, it does now.
        refresh_records(app);
        settle_later(app);
        #[cfg(not(target_arch = "wasm32"))]
        crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
        first_screen::start_dormant_app_halves(app);
        if first_screen::debug_bar_shown() {
            adopt_later_id(app, "debug");
            dormant::wake(app, "debug", dormant::Why::Use);
        }
        for id in first_screen::dormant_route_slots(app) {
            dormant::wake(app, &id, dormant::Why::Use);
        }
        if app.kernel.slots.get(&crate::switcher::SWITCHER).is_open() {
            adopt_later_kinds(app, &["Command"]);
        }
        if app.settings_open() {
            dormant::wake_settings(app);
        } else if let Some(sid) = app.active_session_id().map(str::to_owned) {
            // Wake only plugins owning tabs currently visible on screen (the active narrow-view tab
            // on narrow windows, or visible side/split/bottom pane tabs on desktop) plus matching
            // file viewers for visible `file://` tabs; hidden panes stay dormant until opened
            // (`wake_for_pane` / `wake_shown_pane_plugins`).
            for id in visible_session_tab_plugins(app, &sid) {
                adopt_later_id(app, &id);
                dormant::wake(app, &id, dormant::Why::Use);
            }
        }
        if let Some(kind) = app.composer_ext.pickers.open() {
            crate::plugin_host::notify_picker_after_boot(app, kind, tx);
        }
        #[cfg(target_arch = "wasm32")]
        schedule_page_later(app, page_later::PAGE_LATER_AFTER);
        #[cfg(not(target_arch = "wasm32"))]
        start_one_later(app, tx);
    });
}

/// The built-ins the first screen doesn't draw: each with a record of this build of it in this
/// language sleeps until its first use (`dormant`), from before the first frame when the boot record
/// knows the plugins, else once stage B does; the rest start one per turn after the first frame and
/// record themselves. `--plugins-eager` starts them all, as before. A page does the same: its
/// records are in the boot record its storage reads before the first frame.
fn settle_later(app: &mut App) {
    if crate::flag("--plugins-eager") {
        return;
    }
    for found in app.plugins.boot.take_later() {
        let hash = (found.tier == Tier::Bundled)
            .then(|| sources::files_hash(&found.manifest.id, &found.origin, found.tier))
            .flatten();
        match hash.and_then(|h| app.plugins.dormant.record(&found.manifest.id, &h)) {
            Some(record) => adopt_one(app, found, Some(record), None),
            None => app.plugins.boot.push_later(found),
        }
    }
}

/// Whether built-in `id` has window-half work of its own to do from launch without a use (the
/// updater's What's New check on a new version). Pairing's `Power.KeepAwake` lives in `app.js`
/// and boots `app_half`-only via `first_screen`.
pub(super) fn background(id: &str) -> bool {
    id == "updater" && crate::updater::needs_whats_new()
}

/// Arms the single-flight `wasm32` deferred-boot timer via [`page_later::PageLater`].
#[cfg(target_arch = "wasm32")]
pub(super) fn resume_page_later(app: &App) {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if plugins.boot.is_started() && !plugins.boot.later().is_empty() && crate::storage::is_ready() {
        schedule_page_later(app, page_later::PAGE_LATER_GAP);
    }
}

#[cfg(target_arch = "wasm32")]
fn schedule_page_later(app: &App, after: std::time::Duration) {
    if super::engine::is_failed(app) {
        return;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    let has_more = !plugins.boot.later().is_empty();
    if let page_later::PageLaterEffect::ArmTimer { token, after } =
        plugins.page_later.step(page_later::PageLaterEvent::Schedule { after, has_more })
    {
        spawn_page_later(app, token, after);
    }
}

/// Spawns one `wasm32` `plugin-later` timer carrying generation `token` so stale callbacks are
/// ignored and consecutive boots always yield to browser input and painting.
#[cfg(target_arch = "wasm32")]
fn spawn_page_later(app: &App, token: u64, after: std::time::Duration) {
    let deliver = app.deliverer();
    let _ = rune::task::spawn_after("plugin-later", after, move || {
        deliver(Box::new(move |app: &mut App, tx: &mut Tx| start_one_later(app, tx, token)));
    });
}

/// The built-ins the first screen doesn't draw that have a record of this build go to sleep with
/// it, so their commands, keys and menus are listed: once, after the first frame is presented,
/// at its after-frame turn (`launch::ready`) or at the first key if that comes first.
pub fn doze_owed(app: &mut App) {
    if !matches!(app.plugins.boot, Boot::Started { doze: Doze::Owed, .. }) {
        return;
    }
    if !app.plugins.boot.step(BootEvent::Doze).contains(&BootEffect::Doze) {
        return;
    }
    rune::marks::mark("plugins.doze");
    settle_later(app);
    first_screen::start_dormant_app_halves(app);
    if app.settings_open() {
        dormant::wake_settings(app);
    }
    rune::marks::mark("plugins.dozed");
}

/// The window's first frame is up: the built-ins it didn't show start one per turn from the next
/// one, so the first key isn't held behind all of them, and its plugin folders are read now, off
/// the app's thread. True when some start (the window redraws for them).
pub fn first_frame(app: &mut App) -> bool {
    doze_owed(app);
    // What the routed session's screen draws that slept through the first frame (a composer
    // pill, `first_screen`) starts from the next turn, one per turn.
    if app.active_session_id().is_some()
        && dormant::want_pills(app)
        && let Some(wake) = &*app.waker
    {
        wake();
    }
    let later = !app.plugins.boot.later().is_empty();
    let effects = app.plugins.boot.step(BootEvent::FirstFrame);
    for effect in effects {
        match effect {
            BootEffect::Doze => {}
            BootEffect::StartLater => start_later(app),
            BootEffect::ReadFolders => spawn_read_folders(app),
        }
    }
    later
}

/// Both first-frame boot and the last macOS window can start a plugin before its window half.
pub(super) fn start_deferred_app_half(app: &App, found: &sources::Found, entry: &str) {
    if let Some(eng) = super::engine::ready(app) {
        (eng.start_deferred_app_half)(app, found, entry);
    }
}

/// Advances deferred post-first-frame boot by one piece: starts the front plugin's `app_half`
/// first when needed, otherwise pops and adopts the front plugin (putting newly-recorded bundled
/// built-ins straight to sleep and persisting partial records immediately on `wasm32`).
fn step_one_later(app: &mut App, tx: &mut Tx) {
    let Some(first) = app.plugins.boot.later().first() else { return };
    if let Some(entry) = first.manifest.app.as_deref()
        && first.error.is_none()
        && runs_here(&first.manifest)
        && !app.plugins.disabled.contains(&first.manifest.id)
        && first.manifest.id != "opencode"
        && !(matches!(first.tier, Tier::User | Tier::Package) && sources::builtin_ids().any(|b| b == first.manifest.id.as_str()))
        && Trust::at_launch(
            first.tier.needs_trust(),
            first.hash.as_deref().unwrap_or_default(),
            app.plugins.trusted.get(&first.manifest.id),
        )
        .allows()
        && !app_half::runs(&first.manifest.id)
        && stores::answers_for(&first.manifest.id)
        && (cfg!(not(all(target_arch = "wasm32", rune_wasm_split))) || super::engine::ready(app).is_some())
    {
        let entry = entry.to_owned();
        first_screen::migrate_pairing_keep_screen_active(app, &first.manifest.id.clone());
        let _ = super::engine::ensure_ready(app, Some(tx));
        if let Some(first) = app.plugins.boot.later().first() {
            start_deferred_app_half(app, first, &entry);
        }
        tx.instant();
        return;
    }
    let Some(found) = app.plugins.boot.pop_front_later() else { return };
    let (id, bundled) = (found.manifest.id.clone(), found.tier == Tier::Bundled);
    adopt(app, vec![found]);
    if bundled {
        #[cfg(target_arch = "wasm32")]
        if app.plugins.find(&id).is_some_and(|i| matches!(app.plugins.list[i].life, Life::Loading)) {
            app.plugins.sleep_after_record.insert(id);
            tx.instant();
            return;
        }
        super::dormant_sweep::sleep_recorded(app, &id);
        #[cfg(target_arch = "wasm32")]
        dormant::save(app);
    }
    tx.instant();
}

/// Starts the next built-in the first screen didn't show, pacing one step per quiet timer turn on
/// `wasm32` through [`page_later::PageLater`] so browser input, paint, scrolling, and transcript
/// loads are never stalled behind back-to-back JS VM boots.
#[cfg(target_arch = "wasm32")]
fn start_one_later(app: &mut App, tx: &mut Tx, token: u64) {
    if super::engine::is_failed(app) {
        let _ = rune::Tracked::untracked(&app.plugins)
            .page_later
            .step(page_later::PageLaterEvent::Drained);
        return;
    }
    let has_more = !rune::Tracked::untracked(&app.plugins).boot.later().is_empty();
    let defer = if has_more { page_later::defer_reason(app, tx) } else { page_later::DeferReason::None };
    let effect = rune::Tracked::untracked(&app.plugins).page_later.step(
        page_later::PageLaterEvent::TimerFired { token, has_more, defer },
    );
    match effect {
        page_later::PageLaterEffect::None => {}
        page_later::PageLaterEffect::ArmTimer { token, after } => spawn_page_later(app, token, after),
        page_later::PageLaterEffect::RunStep => {
            step_one_later(app, tx);
            let has_more = !rune::Tracked::untracked(&app.plugins).boot.later().is_empty();
            if let page_later::PageLaterEffect::ArmTimer { token, after } =
                rune::Tracked::untracked(&app.plugins)
                    .page_later
                    .step(page_later::PageLaterEvent::StepFinished { has_more })
            {
                spawn_page_later(app, token, after);
            }
        }
    }
}

/// Starts the next built-in the first screen didn't show, and queues the one after for the next turn.
#[cfg(not(target_arch = "wasm32"))]
fn start_one_later(app: &mut App, tx: &mut Tx) {
    if app.plugins.boot.later().is_empty() {
        return;
    }
    // The user's input waiting for this frame goes first: the start waits a turn, so the
    // input's frame comes without it.
    if tx.input_waiting() {
        app.later(Box::new(start_one_later));
        return;
    }
    step_one_later(app, tx);
    if !app.plugins.boot.later().is_empty() {
        app.later(Box::new(start_one_later));
    } else {
        super::poll_state::mark_dirty(app);
        crate::purge_free_pages_soft();
    }
}

fn spawn_read_folders(app: &mut App) {
    let deliver = app.deliverer();
    tasks::run(move || {
        let found = sources::folders();
        deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
            adopt(app, found);
            folders_read(app);
            app.plugins.boot.step(BootEvent::FoldersLoaded);
            super::poll_state::mark_dirty(app);
            tx.instant();
        }));
    });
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
fn adopt_pipelined(app: &mut App, found: Vec<sources::Found>) {
    use std::collections::HashSet;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};

    let available = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    if available <= 1 {
        for f in found {
            adopt_one(app, f, None, None);
        }
        return;
    }

    let builtins: HashSet<&str> = sources::builtin_ids().collect();
    let mut seen_ids: HashSet<&str> = HashSet::with_capacity(found.len());
    let mut slot_of: Vec<Option<usize>> = vec![None; found.len()];
    let mut jobs: Vec<(rune_psychoscript::Sources, Option<rune_psychoscript::Compiled>, bool)> =
        Vec::with_capacity(found.len());
    for (idx, f) in found.iter().enumerate() {
        let id = f.manifest.id.as_str();
        if !seen_ids.insert(id) {
            continue;
        }
        let shadows = matches!(f.tier, Tier::User | Tier::Package) && builtins.contains(id);
        let existing = app.plugins.find(id);
        let replaces = existing.filter(|&i| app.plugins.list[i].tier > f.tier);
        if existing.is_some() && replaces.is_none() && !shadows {
            continue;
        }
        let trust = Trust::at_launch(
            f.tier.needs_trust(),
            f.hash.as_deref().unwrap_or_default(),
            app.plugins.trusted.get(id),
        );
        if f.error.is_some()
            || shadows
            || id == "opencode"
            || !runs_here(&f.manifest)
            || app.plugins.disabled.contains(id)
            || !trust.allows()
        {
            continue;
        }
        let folder = super::lifecycle::plugin_folder(&f.origin, id);
        let sources = f.origin.own_scripts(&folder, &f.manifest.entry);
        let prev = app_half::compiled_for(id, &f.origin);
        let embedded = matches!(f.origin, crate::plugin_host::Origin::Embedded { .. });
        slot_of[idx] = Some(jobs.len());
        jobs.push((sources, prev, embedded));
    }
    if jobs.len() < 2 {
        for f in found {
            adopt_one(app, f, None, None);
        }
        return;
    }

    let bg_workers = available.saturating_sub(1).clamp(1, 3).min(jobs.len() - 1);
    let ready: Vec<(Mutex<CompileSlot>, Condvar)> =
        (0..jobs.len()).map(|_| (Mutex::new(CompileSlot::Pending), Condvar::new())).collect();
    let compile_job = |(sources, prev, embedded): &(rune_psychoscript::Sources, Option<rune_psychoscript::Compiled>, bool)| {
        super::lifecycle::compile_sources(sources, *embedded, prev.as_ref())
    };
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
                    procwatch::alloc::tag_thread("desktop.plugins");
                    let _worker_guard = WorkerGuard { live: live_ref, ready: ready_ref };
                    loop {
                        let slot = next_ref.fetch_add(1, Ordering::Relaxed);
                        if slot >= jobs_ref.len() {
                            break;
                        }
                        let slot_guard = SlotGuard(&ready_ref[slot]);
                        let compiled = catch_unwind(AssertUnwindSafe(|| compile_job(&jobs_ref[slot])))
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
            adopt_one(app, f, None, compiled.map(super::engine::box_compiled));
        }
    });
}

/// Takes plugins found in tier order (higher first) into the window and starts the ones that
/// may run. One from `--plugin-dir` or an override with a built-in's id replaces the built-in;
/// an installed one can't, and shows refused beside it.
fn adopt(app: &mut App, found: Vec<sources::Found>) {
    #[cfg(not(target_arch = "wasm32"))]
    if found.len() >= 2 {
        return adopt_pipelined(app, found);
    }
    for found in found {
        adopt_one(app, found, None, None);
    }
}

/// [`adopt`] for one plugin; with `record`, one that may run sleeps until its first use instead.
pub(super) fn adopt_one(
    app: &mut App,
    found: sources::Found,
    record: Option<dormant::Record>,
    precompiled: Option<super::engine::ErasedCompiled>,
) {
    let builtins: Vec<&str> = sources::builtin_ids().collect();
    let id = found.manifest.id.clone();
    let shadows = matches!(found.tier, Tier::User | Tier::Package) && builtins.contains(&id.as_str());
    let existing = app.plugins.find(&id);
    let replaces = existing.filter(|&i| app.plugins.list[i].tier > found.tier);
    if existing.is_some() && replaces.is_none() && !shadows {
        return;
    }
    let mut trust = Trust::at_launch(
        found.tier.needs_trust(),
        found.hash.as_deref().unwrap_or_default(),
        app.plugins.trusted.get(&id),
    );
    if matches!(
        &trust,
        Trust::Unknown { hash }
            if super::lifecycle::sync::is_trust_deferred(&id, found.tier, found.origin.dir(), hash)
    ) {
        let (deferred, _) = trust.step(crate::plugin_host::TrustEvent::Later);
        trust = deferred;
    }
    let first = if let Some(e) = found.error {
        LifeEvent::Refuse(e)
    } else if shadows || id == "opencode" {
        LifeEvent::Refuse("A built-in plugin already has this id".to_owned())
    } else if !runs_here(&found.manifest) {
        LifeEvent::Refuse("Not for this operating system".to_owned())
    } else if app.plugins.disabled.contains(&id) {
        LifeEvent::Disable
    } else if !trust.allows() {
        LifeEvent::NeedTrust
    } else {
        LifeEvent::Load
    };
    let caps = opencode_plugin_runtime::capabilities::CapabilitySet::from_manifest(&found.manifest, found.tier);
    let opts = std::sync::Arc::new(found.options.unwrap_or_else(|| serde_json::Value::Object(Default::default())));
    let plugin = Plugin {
        manifest: found.manifest,
        origin: found.origin,
        tier: found.tier,
        life: Life::Discovered,
        trust,
        hot: Hot::Idle,
        half: Half::new(&id, plugin::Kind::Window, found.tier, caps, opts, found.provenance),
        precompiled,
    };
    let i = match replaces {
        Some(i) => {
            #[cfg(target_arch = "wasm32")]
            super::psbc_web::cancel_loading(app, &id, "plugin replaced");
            dormant::forget(app, &id);
            drive(app, i, LifeEvent::Disable);
            app_half::stop(&id);
            app.plugins.list[i] = plugin;
            i
        }
        None => {
            app.plugins.list.push(plugin);
            app.plugins.list.len() - 1
        }
    };
    if !matches!(first, LifeEvent::Load) {
        app.plugins.dormant.catch_up.remove(&id);
    }
    match (first, record) {
        (LifeEvent::Load, Some(record)) => dormant::doze(app, i, record, background(&id)),
        (first, _) => drive(app, i, first),
    }
}

/// Rebuilds the folder hot-reload watcher keyed by `plugin_id` over only the live non-refused
/// non-package owner of each plugin ID (`Tier::Package` directories—including failed reads—are
/// watched by the coordinator's resync-only watcher in `runtime::sidecar`).
pub(super) fn refresh_watcher(app: &mut App) {
    if !(crate::flag("--plugin-hot") || (cfg!(debug_assertions) && !crate::headless())) {
        app.plugins.watcher = None;
        return;
    }
    let mut seen = std::collections::HashSet::new();
    let mut dirs = Vec::new();
    for p in &app.plugins.list {
        if matches!(p.life, Life::Refused(_)) {
            continue;
        }
        if !seen.insert(p.manifest.id.as_str()) {
            continue;
        }
        if p.tier == Tier::Package {
            continue;
        }
        if let Some(dir) = p.origin.dir() {
            dirs.push((p.manifest.id.clone(), dir.to_owned()));
        }
    }
    app.plugins.watcher = hot::spawn(dirs, app.plugins.waker.clone());
}

/// Every plugin is in: save-to-reload watches their folders, and `--plugin-index` lists them.
fn folders_read(app: &mut App) {
    refresh_watcher(app);
    if crate::flag("--plugin-index") {
        contrib::print_index(app);
    }
}

fn runs_here(m: &Manifest) -> bool {
    opencode_plugin_runtime::boot::runs_here(m, services::app::channel())
}
