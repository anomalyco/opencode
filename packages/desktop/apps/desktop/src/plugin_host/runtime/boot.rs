//! Plugin discovery, staged startup (first screen before first frame, dormant records, and
//! one-per-turn deferred loading), plugin folder scanning, and tier adoption.

pub(crate) use opencode_plugin_runtime::boot::{Boot, BootEffect, BootEvent, Doze};
use opencode_plugin_spec::Manifest;
use rune::{Tx, Waker};

use super::{app_half, dormant, first_screen, hot, plugin, sources};
use crate::App;
use crate::plugin_host::{
    Half, Hot, Life, LifeEvent, Plugin, Tier, Trust, contrib, drive, process, servers, services, stores, tasks,
};

/// Starts a single built-in plugin synchronously on `app` when not yet running (used by
/// standalone storybook stages, which construct a fresh `App` without booting every plugin).
pub fn boot_builtin(app: &mut App, id: &str) {
    if app.plugins.waker.is_none() {
        app.plugins.waker = (*app.waker).clone();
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
    if let Some(found) = sources::builtins().into_iter().find(|f| f.manifest.id == id) {
        adopt_one(app, found, None, None);
    }
}

/// Discovers and starts the plugins once the window's waker exists (`--no-plugins` skips it).
pub fn setup(app: &mut App, waker: Waker) {
    let host = &mut app.plugins;
    host.shared.images.borrow_mut().start(waker.clone());
    host.shared.videos.borrow_mut().start(waker.clone());
    host.shared.audio.borrow_mut().start(waker.clone());
    host.waker = Some(waker);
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
    let known = refresh_records(app) || (crate::storage::need() && refresh_records(app));
    // Plugins start processes and compare against the app's own server's version.
    services::process::init_resolver();
    process::warm();
    servers::read_own_version(app);
    // The servers added by address are in the registry from launch, their health checked.
    crate::servers::refresh(app);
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
    app.plugins.boot.step(BootEvent::Start { later, doze });
    if !adopt_now.is_empty() {
        adopt(app, adopt_now);
    }
    if start_now && let Some(plan) = first {
        first_screen::boot_server_app_halves(app, plan.app_only);
    }
    // A side panel open on New tab lists the sleeping built-ins' entries from their records
    // (`first_screen`): those go to sleep before this frame, not after it.
    if app.active_session_id().is_some_and(|session| dormant::shows_launchers(app, session)) {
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
    true
}

pub(super) type SaveRecordCallback = Box<dyn FnOnce(&mut App, &mut Tx, Result<(), String>) + Send>;

/// Writes plugin `id`'s record (its off switch and the files it's trusted for) as the window holds
/// it, in one durable commit; `then` gets how it went, on this window's thread.
pub(super) fn save_record(
    app: &App,
    id: &str,
    then: Option<SaveRecordCallback>,
) {
    let record = opencode_storage::PluginRecord {
        enabled: app.plugins.disabled.contains(id).then_some(false),
        trusted: app.plugins.trusted.get(id).cloned(),
    };
    let (deliver, who) = (app.deliverer(), id.to_owned());
    let line = format!(
        "{} enabled={} trusted={}",
        who,
        record.enabled.is_none(),
        record.trusted.as_deref().map_or("none", |h| &h[..h.len().min(12)])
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
    let ids: Vec<String> = app.plugins.list.iter()
        .filter(|p| needs_store(p.tier, &p.manifest.id, &p.manifest))
        .map(|p| p.manifest.id.clone())
        .chain(app.plugins.boot.later().iter().filter(|f| needs_store(f.tier, &f.manifest.id, &f.manifest)).map(|f| f.manifest.id.clone()))
        .collect();
    stores::load(app, ids, true, |app, tx| {
        // Stage B is in: what the record couldn't say about overrides and trust, it does now.
        refresh_records(app);
        settle_later(app);
        first_screen::start_dormant_server_app_halves(app);
        if first_screen::debug_bar_shown() {
            adopt_later_id(app, "debug");
            dormant::wake(app, "debug", dormant::Why::Use);
        }
        if app.kernel.slots.get(&crate::switcher::SWITCHER).is_open() {
            adopt_later_kinds(app, &["Command"]);
        }
        if app.settings_open() {
            dormant::wake_settings(app);
        }
        if let Some(sid) = app.active_session_id().map(str::to_owned) {
            let root = app.panel_root(&sid).to_owned();
            let tab_plugins: Vec<String> = app
                .kernel
                .slots
                .get(&crate::panels::SIDE)
                .sessions
                .get(&root)
                .map(|st| {
                    st.tab_state
                        .tabs
                        .all
                        .iter()
                        .filter_map(|k| crate::panels::tabs::split_panel_key(k).map(|(p, _)| p.to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            for id in tab_plugins {
                adopt_later_id(app, &id);
                dormant::wake(app, &id, dormant::Why::Use);
            }
        }
        if let Some(kind) = app.composer_ext.pickers.open() {
            crate::plugin_host::notify_picker_after_boot(app, kind, tx);
        }
        #[cfg(target_arch = "wasm32")]
        {
            next_later(app, PAGE_LATER_AFTER);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            start_one_later(app, tx);
        }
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

/// Adopts, now, any queued plugins still in `later` whose static contribution kinds intersect
/// `kinds` (or non-bundled plugins, whose contributions aren't pre-scanned), so opening a surface
/// like the command palette, slash menu, Settings, or panel launchers on a first launch before
/// `start_one_later` reaches them lists their entries at once.
pub(in crate::plugin_host) fn adopt_later_kinds(app: &mut App, kinds: &[&str]) -> bool {
    if app.plugins.boot.later().is_empty() {
        return false;
    }
    if !refresh_records(app) && !(crate::storage::need() && refresh_records(app)) {
        return false;
    }
    let later = app.plugins.boot.take_later();
    let mut now = Vec::new();
    let mut keep = Vec::with_capacity(later.len());
    for found in later {
        let contrib_kinds = sources::contributions(&found.manifest.id);
        if found.tier != Tier::Bundled || kinds.iter().any(|k| contrib_kinds.contains(k)) {
            now.push(found);
        } else {
            keep.push(found);
        }
    }
    app.plugins.boot.set_later(keep);
    let any = !now.is_empty();
    if any {
        adopt(app, now);
    }
    any
}

/// Adopts, now, any queued plugins still in `later` that connect to watched host signal `signal`
/// (or non-bundled plugins, whose signals aren't pre-scanned), so opening a host surface before
/// `start_one_later` reaches them delivers the event in that same turn.
pub(in crate::plugin_host) fn adopt_later_signal(app: &mut App, signal: &str) -> bool {
    if app.plugins.boot.later().is_empty() {
        return false;
    }
    if !refresh_records(app) && !(crate::storage::need() && refresh_records(app)) {
        return false;
    }
    let later = app.plugins.boot.take_later();
    let mut now = Vec::new();
    let mut keep = Vec::with_capacity(later.len());
    for found in later {
        if found.tier != Tier::Bundled || sources::signals(&found.manifest.id).contains(&signal) {
            now.push(found);
        } else {
            keep.push(found);
        }
    }
    app.plugins.boot.set_later(keep);
    let any = !now.is_empty();
    if any {
        adopt(app, now);
    }
    any
}

/// Ensures plugin `id` is running now when it is an eligible dormant or deferred plugin (never
/// overriding user disable, trust refusal, or `--no-plugins`). Returns `true` if `id` is running.
pub fn ensure_plugin_running(app: &mut App, id: &str) -> bool {
    if app.plugins.find(id).is_some_and(|i| app.plugins.list[i].running()) {
        return true;
    }
    if !app.plugins.boot.is_started() {
        return false;
    }
    doze_owed(app);
    if let Some(i) = app.plugins.find(id) {
        if app.plugins.list[i].running() {
            return true;
        }
        return matches!(app.plugins.list[i].life, Life::Dormant)
            && dormant::wake(app, id, dormant::Why::Use);
    }
    adopt_later_id(app, id)
        && app.plugins.find(id).is_some_and(|i| app.plugins.list[i].running())
}

/// Adopts queued plugin `id` from `later` immediately when its enabled/trust records are known.
pub(in crate::plugin_host) fn adopt_later_id(app: &mut App, id: &str) -> bool {
    if !app.plugins.boot.later().iter().any(|f| f.manifest.id == id) {
        return false;
    }
    if !refresh_records(app) && !(crate::storage::need() && refresh_records(app)) {
        return false;
    }
    let later = app.plugins.boot.take_later();
    let mut now = Vec::new();
    let mut keep = Vec::with_capacity(later.len());
    for found in later {
        if found.manifest.id == id {
            now.push(found);
        } else {
            keep.push(found);
        }
    }
    app.plugins.boot.set_later(keep);
    if now.is_empty() {
        return false;
    }
    adopt(app, now);
    true
}

/// Whether built-in `id` has work of its own to do from launch, without a use: the updater's
/// What's New check on a new version, and Pairing while Keep screen active holds the display.
/// Those start in idle time rather than waiting for a use.
pub(super) fn background(id: &str) -> bool {
    match id {
        "updater" => crate::updater::needs_whats_new(),
        "pairing" => stores::text("pairing", "plugin.pairing", "keepScreenActive").is_some_and(|v| &*v == "true"),
        _ => false,
    }
}

/// In a page, how long after the first frame its other built-ins start: a key typed in that time
/// isn't held behind their JS start-up on the page's one thread (about 200 ms in all).
#[cfg(target_arch = "wasm32")]
const PAGE_LATER_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

/// In a page, how long without input before the next built-in starts (`start_one_later`).
#[cfg(target_arch = "wasm32")]
const PAGE_IDLE: std::time::Duration = std::time::Duration::from_secs(1);

/// In a page, the next built-in starts from a timer task of its own: the page takes the input that
/// came meanwhile first, where the next turn (`App::later`) runs before it.
#[cfg(target_arch = "wasm32")]
fn next_later(app: &App, after: std::time::Duration) {
    let deliver = app.deliverer();
    let _ = rune::task::spawn_after("plugin-later", after, move || deliver(Box::new(start_one_later)));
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
    first_screen::start_dormant_server_app_halves(app);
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
    if app.active_session_id().is_some() && dormant::want_pills(app)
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

/// Starts the next built-in the first screen didn't show, and queues the one after for the next turn.
fn start_one_later(app: &mut App, tx: &mut Tx) {
    if app.plugins.boot.later().is_empty() {
        return;
    }
    // In a page, a start waits for a second without input: Safari's engine takes 200-650 ms to
    // start a built-in (Chromium about 17), so one started between keys holds the next key that
    // long. Typing pushes them back; the first pause starts them, one per timer task.
    #[cfg(target_arch = "wasm32")]
    if let Some(wait) = rune::last_input()
        .map(|at| PAGE_IDLE.saturating_sub(at.elapsed()))
        .filter(|w| !w.is_zero())
    {
        next_later(app, wait);
        return;
    }
    // The user's input waiting for this frame goes first: the start waits a turn, so the
    // input's frame comes without it.
    if tx.input_waiting() {
        app.later(Box::new(start_one_later));
        return;
    }
    // In pieces, one a turn: its app half first, then the rest, so the input that comes meanwhile
    // waits for one piece.
    let Some(first) = app.plugins.boot.later().first() else { return };
    if let Some(entry) = first.manifest.app.clone()
        && !app_half::runs(&first.manifest.id)
        && stores::answers_for(&first.manifest.id)
    {
        let (manifest, catalogs) = (first.manifest.clone(), first.origin.own_catalogs());
        let folder = super::lifecycle::plugin_folder(&first.origin, &manifest.id);
        let sources = first.origin.own_scripts(&folder, &entry);
        app_half::ensure(app, first.tier, &manifest, catalogs, &first.origin, sources, None);
        app.later(Box::new(start_one_later));
        tx.instant();
        return;
    }
    let Some(found) = app.plugins.boot.pop_front_later() else { return };
    let (id, bundled) = (found.manifest.id.clone(), found.tier == Tier::Bundled);
    adopt(app, vec![found]);
    if bundled {
        super::dormant_sweep::sleep_recorded(app, &id);
    }
    if !app.plugins.boot.later().is_empty() {
        #[cfg(target_arch = "wasm32")]
        next_later(app, std::time::Duration::ZERO);
        #[cfg(not(target_arch = "wasm32"))]
        app.later(Box::new(start_one_later));
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        crate::purge_free_pages_soft();
    }
    tx.instant();
}

fn spawn_read_folders(app: &mut App) {
    let deliver = app.deliverer();
    tasks::run(move || {
        let found = sources::folders();
        deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
            adopt(app, found);
            folders_read(app);
            app.plugins.boot.step(BootEvent::FoldersLoaded);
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

    let available = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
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
        let shadows = f.tier == Tier::User && builtins.contains(id);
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
    let compile_job = |(sources, prev, embedded): &(rune_psychoscript::Sources, Option<rune_psychoscript::Compiled>, bool)| match (embedded, prev) {
        (true, Some(p)) => sources.compile_lazy_from(p).ok(),
        (true, None) => sources.compile_lazy().ok(),
        (false, Some(p)) => sources.compile_from(p).ok(),
        (false, None) => sources.compile().ok(),
    };
    let next = AtomicUsize::new(1);
    // Sentinel `1` represents the spawn loop itself so a fast worker exiting early cannot
    // prematurely fail untouched slots before sibling workers finish spawning.
    let live_workers = AtomicUsize::new(1);

    let fail_remaining = |ready_slice: &[(Mutex<CompileSlot>, Condvar)]| {
        for (lock, cv) in ready_slice.iter().skip(1) {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*guard, CompileSlot::Pending) {
                *guard = CompileSlot::Failed;
            }
            drop(guard);
            cv.notify_all();
        }
    };

    struct SlotGuard<'a>(&'a (Mutex<CompileSlot>, Condvar));
    impl Drop for SlotGuard<'_> {
        fn drop(&mut self) {
            let mut guard = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*guard, CompileSlot::Pending) {
                *guard = CompileSlot::Failed;
            }
            drop(guard);
            self.0.1.notify_all();
        }
    }

    struct WorkerGuard<'a> {
        live: &'a AtomicUsize,
        ready: &'a [(Mutex<CompileSlot>, Condvar)],
    }
    impl Drop for WorkerGuard<'_> {
        fn drop(&mut self) {
            if self.live.fetch_sub(1, Ordering::AcqRel) == 1 {
                for (lock, cv) in self.ready.iter().skip(1) {
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(*guard, CompileSlot::Pending) {
                        *guard = CompileSlot::Failed;
                    }
                    drop(guard);
                    cv.notify_all();
                }
            }
        }
    }

    std::thread::scope(|scope| {
        let jobs_ref = &jobs;
        let ready_ref = &ready;
        let next_ref = &next;
        let live_ref = &live_workers;
        for _ in 0..bg_workers {
            live_workers.fetch_add(1, Ordering::AcqRel);
            let spawn_res = std::thread::Builder::new()
                .name("plugin-compile".to_owned())
                .stack_size(COMPILE_WORKER_STACK_BYTES)
                .spawn_scoped(scope, move || {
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
                        *guard = match compiled {
                            Some(c) => CompileSlot::Ready(c),
                            None => CompileSlot::Failed,
                        };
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
            fail_remaining(&ready);
        }

        // Compile slot 0 directly on the main thread (no wake latency), then stream `adopt_one`
        // in exact `found` order while background workers finish compiling slots `1..`.
        let first_compiled = compile_job(&jobs[0]);
        *ready[0].0.lock().unwrap_or_else(|e| e.into_inner()) = match first_compiled {
            Some(c) => CompileSlot::Ready(c),
            None => CompileSlot::Failed,
        };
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
            adopt_one(app, f, None, compiled);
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
    precompiled: Option<rune_psychoscript::Compiled>,
) {
    let builtins: Vec<&str> = sources::builtin_ids().collect();
    let id = found.manifest.id.clone();
    let shadows = found.tier == Tier::User && builtins.contains(&id.as_str());
    let existing = app.plugins.find(&id);
    let replaces = existing.filter(|&i| app.plugins.list[i].tier > found.tier);
    if existing.is_some() && replaces.is_none() && !shadows {
        return;
    }
    let trust = Trust::at_launch(
        found.tier.needs_trust(),
        found.hash.as_deref().unwrap_or_default(),
        app.plugins.trusted.get(&id),
    );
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
    let plugin = Plugin {
        manifest: found.manifest,
        origin: found.origin,
        tier: found.tier,
        life: Life::Discovered,
        trust,
        hot: Hot::Idle,
        half: Half::new(&id, plugin::Kind::Window, found.tier),
        precompiled,
    };
    let i = match replaces {
        Some(i) => {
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
    match (first, record) {
        (LifeEvent::Load, Some(record)) => dormant::doze(app, i, record, background(&id)),
        (first, _) => drive(app, i, first),
    }
}

/// Every plugin is in: save-to-reload watches their folders, and `--plugin-index` lists them.
fn folders_read(app: &mut App) {
    if crate::flag("--plugin-hot") || (cfg!(debug_assertions) && !crate::headless()) {
        let dirs = app
            .plugins
            .list
            .iter()
            .enumerate()
            .filter_map(|(i, p)| Some((i, p.origin.dir()?.to_owned())))
            .collect();
        app.plugins.watcher = hot::spawn(dirs, app.plugins.waker.clone());
    }
    if crate::flag("--plugin-index") {
        contrib::print_index(app);
    }
}

fn runs_here(m: &Manifest) -> bool {
    opencode_plugin_runtime::boot::runs_here(m, services::app::channel())
}
